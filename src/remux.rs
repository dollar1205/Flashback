// Demux only the framing produced by Flashback. No codec or decoder in this path.
use crate::{
    mp4::{Format, Writer},
    ring::HZ,
};
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
type Result<T> = io::Result<T>;
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Нужен файл Flashback с доступными кадрами.",
    )
}
fn check(ok: bool) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(invalid())
    }
}
fn num(b: &[u8]) -> u64 {
    b.iter().fold(0, |n, &x| n << 8 | x as u64)
}
fn vint(r: &mut impl Read, id: bool) -> Result<u64> {
    let mut h = [0u8; 8];
    r.read_exact(&mut h[..1])?;
    let n = h[0].leading_zeros() as usize;
    check(n < 8 && (!id || n < 4))?;
    if !id {
        h[0] &= !(128 >> n);
    }
    r.read_exact(&mut h[1..=n])?;
    Ok(num(&h[..=n]))
}
fn ebml(mut b: &[u8]) -> Result<Vec<(u64, &[u8])>> {
    let mut result = vec![];
    while !b.is_empty() {
        let k = vint(&mut b, true)?;
        let n = vint(&mut b, false)? as usize;
        check(n <= b.len() && result.len() < 256)?;
        result.push((k, &b[..n]));
        b = &b[n..];
    }
    Ok(result)
}
fn elem(b: &[u8], id: u64) -> Result<&[u8]> {
    ebml(b)?
        .into_iter()
        .find(|e| e.0 == id)
        .map(|e| e.1)
        .ok_or_else(invalid)
}
#[derive(Default)]
struct Table {
    rows: Vec<Row>,
    conf: Vec<u8>,
    width: u16,
    height: u16,
    fps: u32,
    hevc: bool,
    av1: bool,
    names: Vec<String>,
    length: u64,
}
#[derive(Clone, Copy)]
struct Row {
    pos: u64,
    time: i64,
    len: u32,
    track: u8,
    key: bool,
}
fn block(r: &mut impl Read, n: u64) -> Result<Vec<u8>> {
    check(n <= 512 * 1024 * 1024)?;
    let mut b = vec![0; n as usize];
    r.read_exact(&mut b)?;
    Ok(b)
}
type Input = BufReader<File>;
fn matroska(r: &mut Input, size: u64, quick: bool) -> Result<Table> {
    let mut t = Table::default();
    let mut ts = 0;
    let mut started = false;
    loop {
        let head = (|| Ok::<_, io::Error>((vint(r, true)?, vint(r, false)?)))();
        let Ok((k, n)) = head else {
            break;
        };
        let pos = r.stream_position()?;
        if k == 0x18538067 || k == 0x1f43b675 {
            continue;
        }
        if n > size.saturating_sub(pos) {
            break;
        }
        match k {
            0x1549a966 => {
                check(n < 65536)?;
                let b = block(r, n)?;
                check(num(elem(&b, 0x2ad7b1)?) == 100000)?;
                let duration =
                    f64::from_be_bytes(elem(&b, 0x4489)?.try_into().map_err(|_| invalid())?);
                check((0.0..1e13).contains(&duration))?;
                t.length = (duration * HZ as f64 / 10000.) as u64;
                if quick {
                    return Ok(t);
                }
            }
            0x1654ae6b => {
                check(n < 1024 * 1024 && !started)?;
                let b = block(r, n)?;
                for (k, e) in ebml(&b)? {
                    if k != 0xae {
                        continue;
                    }
                    let codec = elem(e, 0x86)?;
                    if codec == b"A_AAC" {
                        check(elem(e, 0x63a2)? == [0x11, 0x90] && t.names.len() < 4)?;
                        t.names
                            .push(String::from_utf8_lossy(elem(e, 0x536e)?).into_owned());
                    } else {
                        t.hevc = codec == b"V_MPEGH/ISO/HEVC";
                        t.av1 = codec == b"V_AV1";
                        check(t.hevc || t.av1 || codec == b"V_MPEG4/ISO/AVC")?;
                        t.conf = elem(e, 0x63a2)?.to_vec();
                        let v = elem(e, 0xe0)?;
                        t.width = num(elem(v, 0xb0)?) as u16;
                        t.height = num(elem(v, 0xba)?) as u16;
                        let dt = num(elem(e, 0x23e383)?);
                        check((1_000_000..=1_000_000_000).contains(&dt))?;
                        t.fps = ((1_000_000_000 + dt / 2) / dt) as u32;
                    }
                }
                started = true;
            }
            0xe7 if n <= 8 => {
                ts = num(&block(r, n)?);
                check(ts < 10_000_000_000_000)?;
            }
            0xa3 | 0xa0 if started && (5..=67108900).contains(&n) => {
                let (pos, n, group) = if k == 0xa0 {
                    // Only the bounded BlockGroup layout emitted by Flashback.
                    // Validate lengths before indexing the original payload.
                    check(n >= 16)?;
                    let mut meta = [0u8; 6];
                    r.read_exact(&mut meta)?;
                    check(meta[..2] == [0x9b, 0x84])?;
                    let duration = num(&meta[2..]);
                    check(duration > 0 && duration <= u32::MAX as u64)?;
                    let mut element = vint(r, true)?;
                    let key = element != 0xfb;
                    if !key {
                        check(n >= 22 && vint(r, false)? == 4)?;
                        r.seek_relative(4)?;
                        element = vint(r, true)?;
                    }
                    check(element == 0xa1)?;
                    let len = vint(r, false)?;
                    let payload = r.stream_position()?;
                    check((5..=67108868).contains(&len) && payload + len == pos + n)?;
                    (payload, len, Some((key, (duration * 48 + 5) / 10)))
                } else {
                    (pos, n, None)
                };
                let mut h = [0; 4];
                r.read_exact(&mut h)?;
                if h[0] < 129 || h[0] as usize > 129 + t.names.len() || h[3] & 6 != 0 {
                    break;
                }
                let track = h[0] - 129;
                let stamp = ts as i64 + i16::from_be_bytes([h[1], h[2]]) as i64;
                if stamp < 0 {
                    break;
                }
                let time = (stamp * 48 + 5) / 10;
                check(track == 0 || group.is_none())?;
                let dt = if track == 0 {
                    group.map_or(HZ / t.fps.max(1) as u64, |g| g.1)
                } else {
                    1024
                };
                t.length = t.length.max(time as u64 + dt);
                t.rows.push(Row {
                    pos: pos + 4,
                    len: n as u32 - 4,
                    time,
                    track,
                    key: group.map_or(h[3] & 128 != 0, |g| g.0),
                });
                r.seek_relative(n as i64 - 4)?;
            }
            0x1c53bb6b => break,
            0x114d9b74 | 0xec | 0x1a45dfa3 => r.seek_relative(n as i64)?,
            _ => break,
        }
    }
    Ok(t)
}
fn atom<'a>(b: &'a [u8], tag: &[u8]) -> Result<&'a [u8]> {
    atoms(b, tag)?.into_iter().next().ok_or_else(invalid)
}
fn atoms<'a>(mut b: &'a [u8], tag: &[u8]) -> Result<Vec<&'a [u8]>> {
    let mut result = vec![];
    while b.len() >= 8 {
        let n = num(&b[..4]) as usize;
        check((8..=b.len()).contains(&n))?;
        if &b[4..8] == tag {
            result.push(&b[8..n]);
            check(result.len() <= 10)?;
        }
        b = &b[n..];
    }
    Ok(result)
}
fn iso(r: &mut Input, size: u64, quick: bool, recover: bool) -> Result<Table> {
    let mut t = Table::default();
    let moov = loop {
        let p = r.stream_position()?;
        let mut h = [0; 8];
        r.read_exact(&mut h)?;
        let mut n = num(&h[..4]);
        if n == 1 {
            n = num(&block(r, 8)?);
            check(n >= 16)?;
        }
        check(n >= 8 && n <= size - p)?;
        if &h[4..] == b"moov" {
            check(n >= 56)?;
            if quick {
                let b = block(r, 48)?;
                check(&b[4..8] == b"mvhd" && num(&b[28..32]) == HZ)?;
                t.length = num(&b[32..40]);
                if t.length != 0 {
                    return Ok(t);
                }
                r.seek(SeekFrom::Current(-48))?;
            }
            break block(r, n - 8)?;
        }
        r.seek(SeekFrom::Start(p + n))?;
    };
    let h = atom(&moov, b"mvhd")?;
    check(h.len() >= 32 && num(&h[20..24]) == HZ)?;
    t.length = num(&h[24..32]);
    check(t.length < 1 << 50)?;
    for (i, trak) in atoms(&moov, b"trak")?.into_iter().enumerate() {
        check(i <= 4)?;
        let mut time = 0i64;
        if let Ok(edts) = atom(trak, b"edts") {
            let e = atom(edts, b"elst")?;
            check(e.len() >= 28 && e[0] == 1)?;
            let start = num(&e[16..24]) as i64;
            if start == -1 {
                time = num(&e[8..16]) as i64;
            } else {
                check((0..(1i64 << 48)).contains(&start))?;
                time = -start;
            }
            check(time.abs_diff(0) < 1 << 48)?;
        }
        let media = atom(trak, b"mdia")?;
        let st = atom(atom(media, b"minf")?, b"stbl")?;
        let sd = atom(st, b"stsd")?;
        if i == 0 {
            check(sd.len() >= 94)?;
            t.av1 = &sd[12..16] == b"av01";
            t.hevc = &sd[12..16] == b"hvc1";
            check(t.av1 || t.hevc || &sd[12..16] == b"avc1")?;
            t.width = num(&sd[40..42]) as u16;
            t.height = num(&sd[42..44]) as u16;
            t.conf = atom(
                &sd[94..],
                if t.av1 {
                    b"av1C"
                } else if t.hevc {
                    b"hvcC"
                } else {
                    b"avcC"
                },
            )?
            .to_vec();
        } else {
            let name = atom(media, b"hdlr")?.get(24..).ok_or_else(invalid)?;
            t.names.push(
                String::from_utf8_lossy(name)
                    .trim_end_matches('\0')
                    .to_string(),
            );
        }
        let sizes = atom(st, b"stsz")?.get(12..).ok_or_else(invalid)?;
        let offsets = atom(st, b"co64")?.get(8..).ok_or_else(invalid)?;
        let times = atom(st, b"stts")?.get(8..).ok_or_else(invalid)?;
        let mut keys = if i == 0 {
            atom(st, b"stss")?.get(8..).ok_or_else(invalid)?
        } else {
            &[]
        };
        let mut j = 0usize;
        check(sizes.len() * 2 == offsets.len())?;
        for run in times.chunks_exact(8) {
            let count = num(&run[..4]) as usize;
            let dt = num(&run[4..]);
            check(dt > 0 && count + j <= sizes.len() / 4)?;
            if i == 0 {
                // A quiet start may be represented by one long first sample.
                t.fps = t.fps.max(((HZ + dt / 2) / dt).clamp(1, 360) as u32);
            }
            check(time.abs_diff(0) < 1 << 50 && count as u64 * dt < 1 << 50)?;
            for _ in 0..count {
                let key = keys.len() >= 4 && num(&keys[..4]) as usize == j + 1;
                if key {
                    keys = &keys[4..];
                }
                let pos = num(&offsets[j * 8..j * 8 + 8]);
                let len = num(&sizes[j * 4..j * 4 + 4]) as u32;
                check(len <= 67108864 && len > 0 && pos <= size.saturating_sub(len as u64))?;
                t.rows.push(Row {
                    pos,
                    len,
                    time,
                    track: i as u8,
                    key,
                });
                time = time.checked_add(dt as i64).ok_or_else(invalid)?;
                j += 1;
            }
        }
    }
    if atom(&moov, b"mvex").is_ok() {
        let mut committed = false;
        loop {
            let p = r.stream_position()?;
            if p == size {
                break;
            }
            let checkpoint = (t.rows.len(), t.length, t.fps);
            let parse = (|| -> Result<()> {
                check(size.saturating_sub(p) >= 16)?;
                let h = block(r, 8)?;
                let n = num(&h[..4]);
                check(n + 8 <= size - p)?;
                check(&h[4..] == b"moof" && (8..=1048576).contains(&n))?;
                let moof = block(r, n - 8)?;
                let h = block(r, 8)?;
                let payload = num(&h[..4]);
                check(n + payload <= size - p)?;
                check(&h[4..] == b"mdat" && payload >= 8)?;
                let end = p + n + payload;
                let mut cursor = p + n + 8;
                let mut previous = 0;
                for traf in atoms(&moof, b"traf")? {
                    let head = atom(traf, b"tfhd")?;
                    let clock = atom(traf, b"tfdt")?;
                    let run = atom(traf, b"trun")?;
                    check(
                        head.len() == 8
                            && num(&head[..4]) == 0x20000
                            && clock.len() == 12
                            && clock[0] == 1
                            && run.len() >= 12
                            && num(&run[..4]) == 0x701,
                    )?;
                    let id = num(&head[4..]);
                    let mut time = num(&clock[4..]);
                    let mut pos = p + num(&run[8..12]);
                    check(
                        id > previous
                            && (previous != 0 || id == 1)
                            && id <= 1 + t.names.len() as u64
                            && pos == cursor
                            && run.len() > 12
                            && time < 1 << 48
                            && num(&run[4..8]) * 12 == run.len() as u64 - 12,
                    )?;
                    previous = id;
                    if !committed && id == 1 {
                        check(num(&run[20..24]) & 0x10000 == 0)?;
                    }
                    for sample in run[12..].chunks_exact(12) {
                        let dt = num(&sample[..4]);
                        let len = num(&sample[4..8]);
                        check(dt > 0 && len > 0 && len <= 67108864 && pos + len <= end)?;
                        if id == 1 {
                            t.fps = t.fps.max(((HZ + dt / 2) / dt).clamp(1, 360) as u32)
                        }
                        if !quick {
                            t.rows.push(Row {
                                pos,
                                len: len as u32,
                                time: time as i64,
                                track: id as u8 - 1,
                                key: id == 1 && num(&sample[8..]) & 0x10000 == 0,
                            })
                        }
                        time += dt;
                        pos += len;
                    }
                    cursor = pos;
                    t.length = t.length.max(time);
                }
                check(previous > 0 && cursor == end)?;
                r.seek(SeekFrom::Start(end))?;
                Ok(())
            })();
            if let Err(e) = parse {
                if !recover
                    || !committed
                    || !matches!(
                        e.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                    )
                {
                    return Err(e);
                }
                // Never keep rows or duration from a partially validated fragment.
                t.rows.truncate(checkpoint.0);
                t.length = checkpoint.1;
                t.fps = checkpoint.2;
                break;
            }
            committed = true;
        }
        check(committed)?;
        if quick {
            return Ok(t);
        }
    }
    t.rows.sort_unstable_by_key(|r| r.pos);
    Ok(t)
}
fn read(path: &Path, quick: bool) -> Result<(Input, Table)> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut r = BufReader::with_capacity(128 * 1024, file);
    let t = if path
        .to_string_lossy()
        .to_ascii_lowercase()
        .ends_with(".fmp4.partial")
        || path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
    {
        iso(
            &mut r,
            size,
            quick,
            path.extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("partial")),
        )?
    } else {
        matroska(&mut r, size, quick)?
    };
    Ok((r, t))
}
pub fn duration(p: &Path) -> Result<u64> {
    Ok(read(p, true)?.1.length)
}
// Preserve the original compressed access units. Start on a preceding sync
// sample and use an ISO edit list for the user-selected presentation interval.
pub fn export(path: &Path, out: &Path, start: u64, stop: Option<u64>) -> Result<PathBuf> {
    let (mut r, t) = read(path, false)?;
    check(
        t.fps > 0
            && t.width > 0
            && t.height > 0
            && !t.conf.is_empty()
            && start < (1 << 50)
            && t.length < (1 << 50),
    )?;
    let end = stop.unwrap_or(t.length).min(t.length);
    check(start < end)?;
    let base = t
        .rows
        .iter()
        .filter(|s| s.track == 0 && s.key && s.time <= start as i64)
        .map(|s| s.time)
        .max()
        .ok_or_else(invalid)?;
    let fmt = Format {
        w: t.width,
        h: t.height,
        hevc: t.hevc,
        av1: t.av1,
        fps: t.fps,
        audio: t.names,
        kbps: 192,
    };
    let mut writer = Writer::create(out, fmt, t.conf)?;
    writer.trim((start as i64 - base) as u64, (end as i64 - base) as u64);
    let mut head = r.stream_position()?;
    let mut buffer = Vec::new();
    for row in t.rows {
        if row.time < base || row.time >= end as i64 {
            continue;
        }
        if row.pos != head {
            r.seek_relative(row.pos as i64 - head as i64)?;
        }
        let count = row.len as usize;
        if count > buffer.len() {
            buffer.resize(count, 0);
        }
        r.read_exact(&mut buffer[..count])?;
        head = row.pos + row.len as u64;
        writer.packet(
            row.track as usize,
            (row.time - base) as u64,
            row.key,
            &buffer[..count],
        )?;
    }
    writer.finish()
}
