// ISO BMFF writer for one low-delay AVC/HEVC/AV1 stream and up to four AAC-LC tracks.
// The large media payload goes straight to disk. Keep only the compact sample index.
use crate::ring::{Sample, HZ};
use std::{
    fs::{File, OpenOptions},
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
#[path = "fragment.rs"]
pub mod fragment;
type Bytes = Vec<u8>;
#[derive(Clone, Debug)]
pub struct Format {
    pub w: u16,
    pub h: u16,
    pub fps: u32,
    pub hevc: bool,
    pub av1: bool,
    pub audio: Vec<String>,
    pub kbps: u32,
}
fn u16b(b: &mut Bytes, v: u16) {
    b.extend(v.to_be_bytes())
}
fn u32b(b: &mut Bytes, v: u32) {
    b.extend(v.to_be_bytes())
}
fn u64b(b: &mut Bytes, v: u64) {
    b.extend(v.to_be_bytes())
}
fn atom(b: &mut Bytes, tag: &[u8; 4], f: impl FnOnce(&mut Bytes)) {
    let off = b.len();
    u32b(b, 0);
    b.extend(tag);
    f(b);
    let len = (b.len() - off) as u32;
    b[off..off + 4].copy_from_slice(&len.to_be_bytes())
}
fn matrix(b: &mut Bytes) {
    for v in [65536, 0, 0, 0, 65536, 0, 0, 0, 0x40000000] {
        u32b(b, v)
    }
}
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
pub fn nals(buf: &[u8]) -> impl Iterator<Item = &[u8]> {
    // Look only at 01 bytes. memchr can use the platform vector instructions.
    let mut starts =
        memchr::memchr_iter(1, buf).filter(move |&i| i >= 2 && buf[i - 2] == 0 && buf[i - 1] == 0);
    let mut first = starts.next();
    std::iter::from_fn(move || loop {
        let from = first? + 1;
        first = starts.next();
        let mut end = first.map_or(buf.len(), |i| i - 2);
        while end > from && buf[end - 1] == 0 {
            end -= 1
        }
        if end > from {
            return Some(&buf[from..end]);
        }
    })
}
#[derive(Default)]
pub struct Params {
    vps: Bytes,
    sps: Bytes,
    pps: Bytes,
}
impl Params {
    pub fn decode(&mut self, src: &[u8], hevc: bool) -> io::Result<(bool, std::sync::Arc<[u8]>)> {
        // Most access units contain a single slice. Format it directly in the
        // shared allocation while the hardware bitstream is still locked.
        let mut first: Option<&[u8]> = None;
        let mut out = Bytes::new();
        let mut key = false;
        for n in nals(src) {
            let ty = if hevc { (n[0] >> 1) & 63 } else { n[0] & 31 };
            let config = match (hevc, ty) {
                (true, 32) => &mut self.vps,
                (true, 33) | (false, 7) => &mut self.sps,
                (true, 34) | (false, 8) => &mut self.pps,
                (true, 35) | (false, 9) => continue,
                _ => {
                    key |= if hevc {
                        (16..=21).contains(&ty)
                    } else {
                        ty == 5
                    };
                    let Some(head) = first else {
                        first = Some(n);
                        continue;
                    };
                    if out.is_empty() {
                        out.reserve(src.len() + 16);
                        u32b(&mut out, head.len() as u32);
                        out.extend_from_slice(head);
                    }
                    u32b(&mut out, n.len() as u32);
                    out.extend_from_slice(n);
                    continue;
                }
            };
            config.clear();
            config.extend_from_slice(n)
        }
        let head = first.ok_or_else(|| bad("Кодировщик вернул пустой кадр."))?;
        if !out.is_empty() {
            return Ok((key, out.into()));
        }
        // The four bytes before a slice may include the tail of a parameter
        // set. Only the copy's prefix is replaced, never the driver's storage.
        let at = head.as_ptr() as usize - src.as_ptr() as usize;
        if at >= 4 {
            let mut data: std::sync::Arc<[u8]> = src[at - 4..at + head.len()].into();
            std::sync::Arc::get_mut(&mut data).unwrap()[..4]
                .copy_from_slice(&(head.len() as u32).to_be_bytes());
            return Ok((key, data));
        }
        out.reserve_exact(head.len() + 4);
        u32b(&mut out, head.len() as u32);
        out.extend_from_slice(head);
        Ok((key, out.into()))
    }
    pub fn config(&self, hevc: bool) -> io::Result<Bytes> {
        if self.sps.len() < 4 || self.pps.is_empty() {
            return Err(bad("Не получены параметры видео SPS/PPS."));
        }
        let mut c = vec![1];
        if !hevc {
            c.extend(&self.sps[1..4]);
            c.extend([255, 225]);
            u16b(&mut c, self.sps.len() as u16);
            c.extend(&self.sps);
            c.push(1);
            u16b(&mut c, self.pps.len() as u16);
            c.extend(&self.pps);
            if [100, 110, 122, 144].contains(&self.sps[1]) {
                c.extend([253, 248, 248, 0])
            }
        } else {
            let mut rb = Vec::new();
            let mut zeros = 0;
            for &x in self.sps.iter().skip(2) {
                if zeros == 2 && x == 3 {
                    zeros = 0;
                    continue;
                }
                zeros = if x == 0 { zeros + 1 } else { 0 };
                rb.push(x);
            }
            if self.vps.is_empty() || rb.len() < 13 {
                return Err(bad("Неполный заголовок HEVC."));
            }
            // general_profile_tier_level, Main 8-bit 4:2:0
            c.extend(&rb[1..13]);
            c.extend([240, 0, 252, 253, 248, 248, 0, 0]);
            let layers = ((rb[0] >> 1) & 7) + 1;
            c.extend([(layers << 3) | ((rb[0] & 1) << 2) | 3, 3]);
            for (kind, buf) in [(32, &self.vps), (33, &self.sps), (34, &self.pps)] {
                c.push(128 | kind);
                u16b(&mut c, 1);
                u16b(&mut c, buf.len() as u16);
                c.extend(buf)
            }
        }
        Ok(c)
    }
}
// Each column is already in MP4 byte order. Small clips stay in memory;
// long recordings flush whole pages on the existing writer thread.
#[derive(Default)]
struct Column {
    page: Bytes,
    spill: Option<File>,
    bytes: u32,
}
impl Column {
    fn push(&mut self, data: &[u8]) -> io::Result<()> {
        if self.page.len() >= 128 * 1024 {
            if self.spill.is_none() {
                self.spill = Some(index_file()?)
            }
            self.spill.as_mut().unwrap().write_all(&self.page)?;
            self.page.clear();
        }
        self.bytes = self
            .bytes
            .checked_add(data.len() as u32)
            .ok_or_else(|| bad("Индекс MP4 слишком велик."))?;
        self.page.extend_from_slice(data);
        Ok(())
    }
    fn emit(&mut self, out: &mut impl Write, tag: &[u8; 4], width: u32) -> io::Result<()> {
        let size = self.bytes + if tag == b"stsz" { 20 } else { 16 };
        out.write_all(&size.to_be_bytes())?;
        out.write_all(tag)?;
        out.write_all(&[0; 4])?;
        if tag == b"stsz" {
            out.write_all(&[0; 4])?
        }
        out.write_all(&(self.bytes / width).to_be_bytes())?;
        if let Some(mut f) = self.spill.take() {
            f.rewind()?;
            let n = io::copy(&mut f, out)?;
            if n + self.page.len() as u64 != u64::from(self.bytes) {
                return Err(bad("Индекс MP4 неполный."));
            }
        }
        out.write_all(&self.page)
    }
}
fn index_file() -> io::Result<File> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ID: AtomicU64 = AtomicU64::new(0);
    let mut opt = OpenOptions::new();
    opt.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opt.custom_flags(0x04000000).share_mode(0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    let path = std::env::temp_dir().join(format!(
        "Flashback-index-{}-{}.tmp",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    ));
    let f = opt.open(&path)?;
    #[cfg(unix)]
    std::fs::remove_file(path)?;
    Ok(f)
}
#[derive(Default)]
struct Track {
    name: String,
    tail: Option<u32>,
    first: u64,
    last: Option<u64>,
    run: u32,
    delta: u32,
    times: Column,
    keys: Column,
    sizes: Column,
    offsets: Column,
}
impl Track {
    fn flush_run(&mut self) -> io::Result<()> {
        if self.run > 0 {
            self.times.push(&self.run.to_be_bytes())?;
            self.times.push(&self.delta.to_be_bytes())?;
            self.run = 0;
        }
        Ok(())
    }
    fn tick(&mut self, dt: u32) -> io::Result<()> {
        if self.delta != dt {
            self.flush_run()?;
            self.delta = dt;
        }
        self.run += 1;
        Ok(())
    }
    fn append(&mut self, pts: u64, pos: u64, len: u32, key: bool) -> io::Result<()> {
        if let Some(prev) = self.last {
            if pts <= prev {
                return Err(bad("Ошибка времени кадра."));
            }
            self.tick((pts - prev).min(u32::MAX as u64) as u32)?;
        } else {
            self.first = pts;
        }
        self.last = Some(pts);
        self.sizes.push(&len.to_be_bytes())?;
        self.offsets.push(&pos.to_be_bytes())?;
        if key {
            self.keys.push(&(self.sizes.bytes / 4).to_be_bytes())?
        }
        Ok(())
    }
    fn tables(&mut self, out: &mut impl Write, i: usize) -> io::Result<()> {
        self.times.emit(out, b"stts", 8)?;
        if i == 0 {
            self.keys.emit(out, b"stss", 4)?
        }
        self.sizes.emit(out, b"stsz", 4)?;
        self.offsets.emit(out, b"co64", 8)
    }
    fn last_duration(&self, f: &Format, i: usize) -> u32 {
        if i == 0 {
            self.tail.unwrap_or(HZ as u32 / f.fps)
        } else {
            1024
        }
    }
    fn duration(&self, f: &Format, i: usize) -> u64 {
        self.last
            .map_or(0, |pts| pts + self.last_duration(f, i) as u64)
    }
    fn write(&self, b: &mut Bytes, f: &Format, conf: &[u8], i: usize, trim: (u64, u64)) {
        let audio = i != 0;
        let full = self.duration(f, i);
        let first = self.first;
        let (cut, end) = trim;
        let dur = full.min(end).saturating_sub(cut);
        let delay = first.saturating_sub(cut);
        let skip = cut.saturating_sub(first);
        if dur <= delay && self.last.is_some() {
            return;
        }
        let mut parents = [0usize; 4];
        parents[0] = b.len();
        atom(b, b"trak", |b| {
            atom(b, b"tkhd", |b| {
                u32b(b, 0x01000000 | if i <= 1 { 3 } else { 2 });
                b.extend([0; 16]);
                u32b(b, 1 + i as u32);
                u32b(b, 0);
                u64b(b, dur);
                b.extend([0; 10]);
                u16b(b, u16::from(audio));
                u16b(b, if audio { 256 } else { 0 });
                u16b(b, 0);
                matrix(b);
                u32b(b, if audio { 0 } else { (f.w as u32) << 16 });
                u32b(b, if audio { 0 } else { (f.h as u32) << 16 });
            });
            if delay > 0 || skip > 0 || end < full {
                atom(b, b"edts", |b| {
                    atom(b, b"elst", |b| {
                        u32b(b, 0x01000000);
                        u32b(b, if delay > 0 { 2 } else { 1 });
                        if delay > 0 {
                            u64b(b, delay);
                            u64b(b, u64::MAX);
                            u32b(b, 65536);
                        }
                        u64b(b, dur - delay);
                        u64b(b, skip);
                        u32b(b, 65536)
                    })
                })
            }
            parents[1] = b.len();
            atom(b, b"mdia", |b| {
                atom(b, b"mdhd", |b| {
                    u32b(b, 0x01000000);
                    b.extend([0; 16]);
                    u32b(b, HZ as u32);
                    u64b(b, full - first);
                    u16b(b, 0x55c4);
                    u16b(b, 0)
                });
                atom(b, b"hdlr", |b| {
                    b.extend([0; 8]);
                    b.extend(if audio { b"soun" } else { b"vide" });
                    b.extend([0; 12]);
                    b.extend(self.name.as_bytes());
                    b.push(0)
                });
                parents[2] = b.len();
                atom(b, b"minf", |b| {
                    if audio {
                        atom(b, b"smhd", |b| b.extend([0; 8]))
                    } else {
                        atom(b, b"vmhd", |b| {
                            u32b(b, 1);
                            b.extend([0; 8])
                        })
                    }
                    atom(b, b"dinf", |b| {
                        atom(b, b"dref", |b| {
                            u32b(b, 0);
                            u32b(b, 1);
                            atom(b, b"url ", |b| u32b(b, 1))
                        })
                    });
                    parents[3] = b.len();
                    atom(b, b"stbl", |b| {
                        atom(b, b"stsd", |b| {
                            u32b(b, 0);
                            u32b(b, 1);
                            if audio {
                                atom(b, b"mp4a", |b| {
                                    b.extend([0; 6]);
                                    u16b(b, 1);
                                    b.extend([0; 8]);
                                    u16b(b, 2);
                                    u16b(b, 16);
                                    u32b(b, 0);
                                    u32b(b, (HZ as u32) << 16);
                                    atom(b, b"esds", |b| {
                                        u32b(b, 0);
                                        b.extend([
                                            3,
                                            25,
                                            0,
                                            (i + 1) as u8,
                                            0,
                                            4,
                                            17,
                                            0x40,
                                            0x15,
                                            0,
                                            0x20,
                                            0,
                                        ]);
                                        u32b(b, f.kbps * 1000);
                                        u32b(b, f.kbps * 1000);
                                        b.extend([5, 2, 0x11, 0x90, 6, 1, 2]);
                                    })
                                })
                            } else {
                                atom(
                                    b,
                                    if f.av1 {
                                        b"av01"
                                    } else if f.hevc {
                                        b"hvc1"
                                    } else {
                                        b"avc1"
                                    },
                                    |b| {
                                        b.extend([0; 6]);
                                        u16b(b, 1);
                                        b.extend([0; 16]);
                                        u16b(b, f.w);
                                        u16b(b, f.h);
                                        u32b(b, 0x00480000);
                                        u32b(b, 0x00480000);
                                        u32b(b, 0);
                                        u16b(b, 1);
                                        b.extend([0; 32]);
                                        u16b(b, 24);
                                        u16b(b, 65535);
                                        atom(
                                            b,
                                            if f.av1 {
                                                b"av1C"
                                            } else if f.hevc {
                                                b"hvcC"
                                            } else {
                                                b"avcC"
                                            },
                                            |b| b.extend(conf),
                                        )
                                    },
                                )
                            }
                        });
                        atom(b, b"stsc", |b| {
                            if self.last.is_none() {
                                u64b(b, 0)
                            } else {
                                for v in [0, 1, 1, 1, 1] {
                                    u32b(b, v)
                                }
                            }
                        });
                        if self.last.is_none() {
                            // Initialization segment of a fragmented movie.
                            atom(b, b"stts", |b| u64b(b, 0));
                            if !audio {
                                atom(b, b"stss", |b| u64b(b, 0));
                            }
                            atom(b, b"stsz", |b| {
                                u64b(b, 0);
                                u32b(b, 0)
                            });
                            atom(b, b"co64", |b| u64b(b, 0));
                        }
                    })
                })
            })
        });
        // Sample tables are the final children of stbl, minf, mdia and trak.
        // Include their streamed bytes in all four ancestor box sizes.
        if self.last.is_some() {
            let extra = self.table_len(i);
            for pos in parents {
                let n = (b.len() - pos) as u64 + extra;
                b[pos..pos + 4].copy_from_slice(&(n as u32).to_be_bytes());
            }
        }
    }
    fn table_len(&self, i: usize) -> u64 {
        52 + u64::from(self.times.bytes)
            + u64::from(self.sizes.bytes)
            + u64::from(self.offsets.bytes)
            + if i == 0 {
                16 + u64::from(self.keys.bytes)
            } else {
                0
            }
    }
}
pub struct Writer {
    out: BufWriter<File>,
    part: PathBuf,
    pos: u64,
    header: u64,
    tracks: Vec<Track>,
    fmt: Format,
    conf: Bytes,
    base: Option<u64>,
    clip: Option<(u64, u64)>,
}
impl Writer {
    pub fn create(path: &Path, fmt: Format, conf: Bytes) -> io::Result<Self> {
        let part = path.with_extension("part");
        if path.exists() {
            return Err(bad("Файл уже существует."));
        }
        let mut out = BufWriter::with_capacity(
            256 * 1024,
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&part)?,
        );
        let mut b = vec![];
        atom(&mut b, b"ftyp", |b| {
            b.extend(b"isom");
            u32b(b, 512);
            b.extend(b"isomiso6mp41");
            b.extend(if fmt.av1 {
                b"av01"
            } else if fmt.hevc {
                b"hvc1"
            } else {
                b"avc1"
            })
        });
        let header = b.len() as u64;
        u32b(&mut b, 1);
        b.extend(b"mdat");
        u64b(&mut b, 0);
        out.write_all(&b)?;
        let tracks = std::iter::once("Flashback".into())
            .chain(fmt.audio.iter().cloned())
            .map(|name| Track {
                name,
                ..Default::default()
            })
            .collect();
        Ok(Self {
            out,
            part,
            pos: b.len() as u64,
            header,
            fmt,
            tracks,
            conf,
            base: None,
            clip: None,
        })
    }
    // An edit list hides decoder pre-roll between the preceding IDR and the requested start.
    pub fn trim(&mut self, start: u64, end: u64) {
        self.clip = Some((start, end));
    }
    pub fn range(&mut self, until: u64, seconds: u32) {
        self.clip = Some((until.saturating_sub(seconds as u64 * HZ), until));
    }
    pub fn put(&mut self, p: &Sample) -> io::Result<()> {
        self.packet(p.track, p.pts, p.key, &p.data)
    }
    pub fn packet(&mut self, track: usize, stamp: u64, key: bool, data: &[u8]) -> io::Result<()> {
        if self.base.is_none() {
            if track != 0 || !key {
                return Ok(());
            }
            self.base = Some(stamp)
        }
        let Some(pts) = stamp.checked_sub(self.base.unwrap()) else {
            return Ok(());
        };
        let t = self
            .tracks
            .get_mut(track)
            .ok_or_else(|| bad("Нет такой дорожки."))?;
        t.append(pts, self.pos, data.len() as u32, key && track == 0)?;
        self.out.write_all(data)?;
        self.pos += data.len() as u64;
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<PathBuf> {
        if self.base.is_none() {
            drop(self.out);
            let _ = std::fs::remove_file(&self.part);
            return Err(bad("Нет кадров для записи."));
        }
        let f = &self.fmt;
        let base = self.base.unwrap();
        let trim = self
            .clip
            .map(|(lo, hi)| (lo.saturating_sub(base), hi.saturating_sub(base)))
            .unwrap_or((0, u64::MAX));
        // stts already measures each picture to its successor. At the end
        // of a VFR clip, hold the last image to the hotkey / edit point.
        if self.clip.is_some() {
            if let Some(last) = self.tracks[0].last {
                let tail = trim.1.saturating_sub(last);
                if tail > 0 && tail <= u32::MAX as u64 {
                    self.tracks[0].tail = Some(tail as u32);
                }
            }
        }
        let duration = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| t.duration(f, i))
            .max()
            .unwrap()
            .min(trim.1)
            .saturating_sub(trim.0);
        if duration == 0 {
            return Err(bad("Недостаточно данных в буфере."));
        }
        let mut b = vec![];
        atom(&mut b, b"moov", |b| {
            atom(b, b"mvhd", |b| {
                u32b(b, 0x01000000);
                b.extend([0; 16]);
                u32b(b, HZ as u32);
                u64b(b, duration);
                u32b(b, 65536);
                u16b(b, 256);
                b.extend([0; 10]);
                matrix(b);
                b.extend([0; 24]);
                u32b(b, self.tracks.len() as u32 + 1)
            });
        });
        let mut headers = Vec::with_capacity(self.tracks.len());
        let mut total = b.len() as u64;
        for (i, t) in self.tracks.iter_mut().enumerate() {
            if t.last.is_none() {
                continue;
            }
            t.tick(t.last_duration(f, i))?;
            t.flush_run()?;
            let mut h = vec![];
            t.write(&mut h, f, &self.conf, i, trim);
            if h.is_empty() {
                continue;
            }
            total += h.len() as u64 + t.table_len(i);
            headers.push((i, h));
        }
        let size = u32::try_from(total).map_err(|_| bad("Индекс MP4 слишком велик."))?;
        b[..4].copy_from_slice(&size.to_be_bytes());
        self.out.write_all(&b)?;
        for (i, h) in headers {
            self.out.write_all(&h)?;
            self.tracks[i].tables(&mut self.out, i)?;
        }
        self.out.seek(SeekFrom::Start(self.header + 8))?;
        self.out
            .write_all(&(self.pos - self.header).to_be_bytes())?;
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        drop(self.out);
        let file = self.part.with_extension("mp4");
        if file.exists() {
            return Err(bad("Уже существует итоговый файл."));
        }
        std::fs::rename(&self.part, &file)?;
        Ok(file)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spill_writes_all_offsets_in_order() {
        let mut col = Column::default();
        for n in 0..40000u64 {
            col.push(&n.to_be_bytes()).unwrap();
        }
        assert!(col.spill.is_some() && col.page.len() <= 128 * 1024);
        let mut out = vec![];
        col.emit(&mut out, b"co64", 8).unwrap();
        assert_eq!(out.len(), 320016);
        for (i, val) in out[16..].chunks_exact(8).enumerate() {
            assert_eq!(val, (i as u64).to_be_bytes());
        }
    }
    #[test]
    fn split() {
        assert_eq!(
            nals(&[0, 0, 0, 1, 0x67, 2, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65]).collect::<Vec<_>>(),
            vec![&[0x67, 2][..], &[0x68], &[0x65]]
        );
    }
    #[test]
    fn mixed_slice_prefixes() {
        let mut h = Params::default();
        let (_, v) = h
            .decode(&[0, 0, 0, 1, 0x41, 4, 0, 0, 1, 0x41, 7, 0], false)
            .unwrap();
        assert_eq!(&*v, &[0, 0, 0, 2, 0x41, 4, 0, 0, 0, 2, 0x41, 7]);
        let mut input = [0, 0, 0, 1, 0x65, 2, 1, 3, 0, 0];
        let (key, v) = h.decode(&input, false).unwrap();
        input.fill(0);
        assert!(key);
        assert_eq!(&*v, &[0, 0, 0, 4, 0x65, 2, 1, 3]);
    }
    #[test]
    fn header_and_key() {
        let mut h = Params::default();
        assert!(h.config(false).is_err());
        let (k, v) = h
            .decode(
                &[0, 0, 1, 103, 100, 14, 42, 0, 0, 1, 104, 1, 0, 0, 1, 101, 68],
                false,
            )
            .unwrap();
        assert!(k);
        assert_eq!(&*v, &[0, 0, 0, 2, 101, 68]);
        assert_eq!(&h.config(false).unwrap()[..4], &[1, 100, 14, 42]);
    }
}
