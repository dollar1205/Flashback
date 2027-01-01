// Streaming Matroska, no B frames. The segment and clusters have unknown length.
// Every SimpleBlock has its own finite length. A torn final packet is disposable.
use crate::{
    mp4::Format,
    ring::{Sample, HZ},
};
use std::{
    fs::{File, OpenOptions},
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
fn id(b: &mut Vec<u8>, n: u32) {
    b.extend(&n.to_be_bytes()[n.leading_zeros() as usize / 8..]);
}
fn tag(b: &mut Vec<u8>, n: u32, data: &[u8]) {
    id(b, n);
    let v = data.len() as u64;
    let mut s = 1;
    while v >= (1u64 << (7 * s)) - 1 {
        s += 1;
    }
    b.extend(&(v | (1u64 << (7 * s))).to_be_bytes()[8 - s..]);
    b.extend(data);
}
fn val(b: &mut Vec<u8>, n: u32, v: u64) {
    let start = (v.leading_zeros() / 8).min(7) as usize;
    tag(b, n, &v.to_be_bytes()[start..]);
}
fn group(b: &mut Vec<u8>, n: u32, f: impl FnOnce(&mut Vec<u8>)) {
    let mut tmp = Vec::new();
    f(&mut tmp);
    tag(b, n, &tmp);
}
pub struct Writer {
    file: BufWriter<File>,
    path: PathBuf,
    part: PathBuf,
    offset: u64,
    segment: u64,
    duration: u64,
    fps: u64,
    start: Option<u64>,
    cluster: u64,
    last_sync: u64,
    last_video: u64,
    clip: bool,
    end: u64,
    cues: Vec<(u64, u64)>,
}
const UNKNOWN: [u8; 8] = [1, 255, 255, 255, 255, 255, 255, 255];
impl Writer {
    pub fn create(path: &Path, f: Format, conf: Vec<u8>) -> io::Result<Self> {
        if path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Файл уже существует.",
            ));
        }
        let part = path.with_extension("mkv.partial");
        let mut file = BufWriter::with_capacity(
            128 * 1024,
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&part)?,
        );
        let mut b = vec![];
        group(&mut b, 0x1a45dfa3, |b| {
            val(b, 0x4286, 1);
            val(b, 0x42f7, 1);
            val(b, 0x42f2, 4);
            val(b, 0x42f3, 8);
            tag(b, 0x4282, b"matroska");
            val(b, 0x4287, 4);
            val(b, 0x4285, 2);
        });
        id(&mut b, 0x18538067);
        b.extend(UNKNOWN);
        let segment = b.len() as u64;
        tag(&mut b, 0xec, &[0; 62]); // space for SeekHead after a clean shutdown
        let info = b.len() as u64 - segment;
        group(&mut b, 0x1549a966, |b| {
            val(b, 0x2ad7b1, 100000);
            tag(b, 0x4d80, b"Flashback");
            tag(b, 0x5741, b"Flashback");
            tag(b, 0x4489, &0f64.to_be_bytes());
        });
        let duration = b.len() as u64 - 8;
        let tracks = b.len() as u64 - segment;
        group(&mut b, 0x1654ae6b, |b| {
            group(b, 0xae, |b| {
                val(b, 0xd7, 1);
                val(b, 0x73c5, 1);
                val(b, 0x83, 1);
                val(b, 0x9c, 0);
                tag(
                    b,
                    0x86,
                    if f.av1 {
                        b"V_AV1"
                    } else if f.hevc {
                        b"V_MPEGH/ISO/HEVC"
                    } else {
                        b"V_MPEG4/ISO/AVC"
                    },
                );
                tag(b, 0x63a2, &conf);
                val(b, 0x23e383, 1_000_000_000 / f.fps as u64);
                group(b, 0xe0, |b| {
                    val(b, 0xb0, f.w as u64);
                    val(b, 0xba, f.h as u64);
                });
            });
            for (i, name) in f.audio.iter().enumerate() {
                group(b, 0xae, |b| {
                    val(b, 0xd7, i as u64 + 2);
                    val(b, 0x73c5, i as u64 + 2);
                    val(b, 0x83, 2);
                    val(b, 0x9c, 0);
                    val(b, 0x88, u64::from(i == 0));
                    tag(b, 0x536e, name.as_bytes());
                    tag(b, 0x86, b"A_AAC");
                    tag(b, 0x63a2, &[0x11, 0x90]);
                    val(b, 0x23e383, 21333333);
                    group(b, 0xe1, |b| {
                        tag(b, 0xb5, &48000f64.to_be_bytes());
                        val(b, 0x9f, 2);
                    });
                });
            }
        });
        file.write_all(&b)?;
        file.flush()?;
        Ok(Self {
            file,
            path: path.into(),
            part,
            segment,
            offset: b.len() as u64,
            duration,
            fps: f.fps as u64,
            start: None,
            cluster: 0,
            last_sync: 0,
            last_video: 0,
            clip: false,
            end: 0,
            cues: vec![(info, tracks)],
        })
    }
    // Replay exports already have all packets in memory. One durable write at finish.
    pub fn clip_ticks(&self) -> u64 {
        self.end
    }
    pub fn replay(&mut self) {
        self.clip = true;
    }
    pub fn write_replay(&mut self, samples: Vec<Sample>, until: u64) -> io::Result<()> {
        self.replay();
        // Look only as far as the next video packet. Each intervening audio
        // packet is visited once, without another queue or payload copy.
        let mut iter = samples.into_iter();
        while let Some(s) = iter.next() {
            let duration = if s.track == 0 {
                let next = iter
                    .as_slice()
                    .iter()
                    .find(|p| p.track == 0)
                    .map_or(until, |p| p.pts.min(until));
                next.saturating_sub(s.pts)
            } else {
                0
            };
            self.timed(&s, duration)?;
        }
        Ok(())
    }
    pub fn put(&mut self, s: &Sample) -> io::Result<()> {
        self.timed(s, 0)
    }
    pub(crate) fn timed(&mut self, s: &Sample, duration: u64) -> io::Result<()> {
        let key = s.track == 0 && s.key;
        if self.start.is_none() {
            if !key {
                return Ok(());
            }
            self.start = Some(s.pts);
        }
        let Some(t) = s.pts.checked_sub(self.start.unwrap()) else {
            return Ok(());
        };
        let ts = (t * 10000 + HZ / 2) / HZ;
        if key || ts.abs_diff(self.cluster) > 20000 {
            if key {
                self.cues.push((ts, self.offset - self.segment));
            }
            if !self.clip && ts >= self.last_sync + 20000 {
                self.file.flush()?;
                self.file.get_ref().sync_data()?;
                self.last_sync = ts;
            }
            self.cluster = ts;
            let mut b = Vec::with_capacity(24);
            id(&mut b, 0x1f43b675);
            b.extend(UNKNOWN);
            val(&mut b, 0xe7, ts);
            self.file.write_all(&b)?;
            self.offset += b.len() as u64;
        }
        if s.data.len() > 64 * 1024 * 1024 {
            return Err(io::Error::other("Пакет слишком велик."));
        }
        let mut h = [0u8; 9];
        h[0] = 0xa3;
        h[1..5].copy_from_slice(&(0x10000000 | (s.data.len() as u32 + 4)).to_be_bytes());
        h[5] = 0x81 + s.track as u8;
        h[6..8].copy_from_slice(&((ts as i64 - self.cluster as i64) as i16).to_be_bytes());
        h[8] = if key || s.track != 0 { 128 } else { 0 };
        if s.track == 0 && duration > HZ.div_ceil(self.fps) {
            // A SimpleBlock has no explicit duration. For held pictures use
            // BlockGroup(BlockDuration, [ReferenceBlock], Block) instead.
            let dt = ((t + duration) * 10000 + HZ / 2) / HZ - ts;
            let dt = u32::try_from(dt).map_err(|_| io::Error::other("Слишком длинный кадр."))?;
            let mut prefix = [0u8; 17];
            let used = if key { 11 } else { 17 };
            let size = (used - 5 + 9 + s.data.len()) as u32;
            prefix[0] = 0xa0;
            prefix[1..5].copy_from_slice(&(0x10000000 | size).to_be_bytes());
            prefix[5..7].copy_from_slice(&[0x9b, 0x84]);
            prefix[7..11].copy_from_slice(&dt.to_be_bytes());
            if !key {
                prefix[11..13].copy_from_slice(&[0xfb, 0x84]);
                let reference = (self.last_video as i64 - ts as i64) as i32;
                prefix[13..17].copy_from_slice(&reference.to_be_bytes());
            }
            h[0] = 0xa1;
            h[8] = 0;
            self.file.write_all(&prefix[..used])?;
            self.offset += used as u64;
        }
        if s.track == 0 {
            self.last_video = ts;
        }
        self.file.write_all(&h)?;
        self.file.write_all(&s.data)?;
        self.offset += 9 + s.data.len() as u64;
        self.end = self.end.max(
            t + if s.track == 0 {
                if duration > 0 {
                    duration
                } else {
                    HZ / self.fps
                }
            } else {
                1024
            },
        );
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<PathBuf> {
        if self.start.is_none() {
            drop(self.file);
            let _ = std::fs::remove_file(self.part);
            return Err(io::Error::other("Нет ключевого кадра."));
        }
        let mut b = vec![];
        group(&mut b, 0x1c53bb6b, |b| {
            for &(ts, pos) in &self.cues[1..] {
                group(b, 0xbb, |b| {
                    val(b, 0xb3, ts);
                    group(b, 0xb7, |b| {
                        val(b, 0xf7, 1);
                        val(b, 0xf1, pos);
                    });
                });
            }
        });
        self.file.write_all(&b)?;
        self.file.seek(SeekFrom::Start(self.duration))?;
        self.file
            .write_all(&(self.end as f64 * 10000. / HZ as f64).to_be_bytes())?;
        b.clear();
        group(&mut b, 0x114d9b74, |b| {
            for (k, v) in [
                (0x1549a966u32, self.cues[0].0),
                (0x1654ae6b, self.cues[0].1),
                (0x1c53bb6b, self.offset - self.segment),
            ] {
                group(b, 0x4dbb, |b| {
                    tag(b, 0x53ab, &k.to_be_bytes());
                    val(b, 0x53ac, v);
                });
            }
        });
        if b.len() <= 62 {
            let pad = 62 - b.len();
            tag(&mut b, 0xec, &vec![0; pad]);
            self.file.seek(SeekFrom::Start(self.segment))?;
            self.file.write_all(&b)?;
        }
        self.file.flush()?;
        self.file.get_ref().sync_all()?;
        drop(self.file);
        if self.path.exists() {
            return Err(io::Error::other("Файл уже существует."));
        }
        std::fs::rename(self.part, &self.path)?;
        Ok(self.path)
    }
}
