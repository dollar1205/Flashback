use crate::{
    mkv,
    mp4::{self, Format},
    ring::Sample,
};
use std::{
    io,
    path::{Path, PathBuf},
};
// Matroska replays have no MP4 edit list. Keep the first decodable
// frame inside the requested window. If none exists retain the only GOP.
pub fn mkv_start(keys: impl Iterator<Item = (usize, u64)>, end: u64, seconds: u32) -> usize {
    let cut = end.saturating_sub(u64::from(seconds) * crate::ring::HZ);
    keys.filter(|(_, t)| *t < end)
        .find(|(_, t)| *t >= cut)
        .map_or(0, |(index, _)| index)
}
pub enum Writer {
    Fragment(mp4::fragment::Writer),
    Mp4(mp4::Writer),
    Mkv(mkv::Writer),
}
impl Writer {
    pub fn create(path: &Path, f: Format, header: Vec<u8>) -> io::Result<Self> {
        if path.extension().is_some_and(|s| s == "mkv") {
            mkv::Writer::create(path, f, header).map(Self::Mkv)
        } else {
            mp4::Writer::create(path, f, header).map(Self::Mp4)
        }
    }
    pub fn replay(&mut self, samples: Vec<Sample>, end: u64, seconds: u32) -> io::Result<()> {
        match self {
            Self::Mp4(w) => {
                w.range(end, seconds);
                for s in samples {
                    w.put(&s)?;
                }
                Ok(())
            }
            Self::Fragment(_) => Err(io::ErrorKind::InvalidInput.into()),
            Self::Mkv(w) => {
                let first = mkv_start(
                    samples
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| s.track == 0 && s.key)
                        .map(|(i, s)| (i, s.pts)),
                    end,
                    seconds,
                );
                let mut samples = samples;
                samples.drain(..first);
                samples.retain(|p| p.pts < end);
                w.write_replay(samples, end)
            }
        }
    }
    pub fn put(&mut self, p: &Sample) -> io::Result<()> {
        match self {
            Self::Fragment(w) => w.put(p),
            Self::Mp4(w) => w.put(p),
            Self::Mkv(w) => w.put(p),
        }
    }
    pub fn finish(self) -> io::Result<PathBuf> {
        match self {
            Self::Fragment(w) => w.finish(),
            Self::Mp4(w) => w.finish(),
            Self::Mkv(w) => w.finish(),
        }
    }
}
