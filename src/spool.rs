// Compressed history. The queue is bounded so storage latency cannot stall capture.
use crate::{
    container::Writer,
    ring::{Sample, HZ},
};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc::{channel, sync_channel, Receiver, Sender, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};
#[derive(Clone)]
struct Segment {
    file: Arc<Mutex<BufWriter<File>>>,
    start: u64,
    len: usize,
}
impl Segment {
    fn new(start: u64) -> io::Result<Self> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "Flashback-{}-{}.tmp",
            std::process::id(),
            SERIAL.fetch_add(1, Relaxed)
        ));
        let mut opt = OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opt.custom_flags(0x04000000).share_mode(0); // FILE_FLAG_DELETE_ON_CLOSE
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opt.mode(0o600);
        }
        let f = opt.create_new(true).read(true).write(true).open(&path)?;
        #[cfg(unix)]
        std::fs::remove_file(path)?;
        Ok(Self {
            file: Arc::new(Mutex::new(BufWriter::with_capacity(32768, f))),
            start,
            len: 0,
        })
    }
    fn append(&mut self, s: &Sample) -> io::Result<()> {
        let mut f = self.file.lock().unwrap();
        let mut h = [0; 14];
        h[0] = s.track as u8;
        h[1] = s.key as u8;
        h[2..10].copy_from_slice(&s.pts.to_le_bytes());
        h[10..].copy_from_slice(&(s.data.len() as u32).to_le_bytes());
        // Readers restore the append cursor before releasing this lock.
        f.write_all(&h)?;
        f.write_all(&s.data)?;
        self.len += 14 + s.data.len();
        Ok(())
    }
    fn scan(&self, mut visit: impl FnMut(Sample) -> io::Result<()>) -> io::Result<()> {
        let mut offset = 0;
        while offset < self.len {
            let packet = {
                let mut h = [0; 14];
                let mut f = self.file.lock().unwrap();
                f.flush()?;
                let f = f.get_mut();
                let append = f.stream_position()?;
                let result = (|| -> io::Result<Sample> {
                    f.seek(SeekFrom::Start(offset as u64))?;
                    f.read_exact(&mut h)?;
                    let n = u32::from_le_bytes(h[10..].try_into().unwrap()) as usize;
                    offset += 14 + n;
                    if offset > self.len || n > 67108864 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    let mut data: Arc<[u8]> = Arc::from(vec![0u8; n]);
                    f.read_exact(Arc::get_mut(&mut data).unwrap())?;
                    Ok(Sample {
                        track: h[0] as usize,
                        key: h[1] != 0,
                        pts: u64::from_le_bytes(h[2..10].try_into().unwrap()),
                        data,
                    })
                })();
                f.seek(SeekFrom::Start(append))?;
                result
            };
            visit(packet?)?;
        }
        Ok(())
    }
}
pub struct Snapshot(Receiver<Vec<Segment>>);
pub struct Ready(Vec<Segment>);
impl Snapshot {
    pub fn resolve(self) -> io::Result<Ready> {
        let parts = self
            .0
            .recv()
            .map_err(|_| io::Error::other("Ошибка чтения буфера"))?;
        if parts.is_empty() {
            return Err(io::Error::other("Буфер ещё пуст"));
        }
        Ok(Ready(parts))
    }
}
impl Ready {
    pub fn export(
        self,
        w: &mut Writer,
        end: u64,
        seconds: u32,
        tail: Vec<Sample>,
    ) -> io::Result<()> {
        let mut parts = self.0;
        if matches!(w, Writer::Mkv(_)) {
            let i = crate::container::mkv_start(
                parts.iter().enumerate().map(|(i, p)| (i, p.start)),
                end,
                seconds,
            );
            parts.drain(..i);
        }
        let start = parts
            .first()
            .ok_or_else(|| io::Error::other("Буфер ещё пуст"))?
            .start;
        match w {
            Writer::Mp4(m) => m.range(end, seconds),
            Writer::Mkv(m) => m.replay(),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
        let mut pending = Vec::new();
        let mut flush = |batch: &mut Vec<Sample>, stop: u64| -> io::Result<()> {
            for s in batch.drain(..) {
                if let Writer::Mkv(m) = w {
                    m.timed(
                        &s,
                        if s.track == 0 {
                            stop.saturating_sub(s.pts)
                        } else {
                            0
                        },
                    )?
                } else {
                    w.put(&s)?
                }
            }
            Ok(())
        };
        for part in parts {
            part.scan(|s| {
                if s.pts >= start && s.pts < end {
                    if s.track == 0 {
                        flush(&mut pending, s.pts)?
                    }
                    pending.push(s)
                }
                Ok(())
            })?;
        }
        pending.extend(tail);
        flush(&mut pending, end)
    }
}
enum Work {
    Packet(Sample),
    Snap(u64, Sender<Vec<Segment>>),
}
#[derive(Default)]
struct Usage {
    bytes: AtomicUsize,
    oldest: AtomicU64,
}
pub struct Spool {
    tx: SyncSender<Work>,
    usage: Arc<Usage>,
}
impl Spool {
    pub fn new(seconds: u32, limit: usize, workers: &mut Vec<JoinHandle<()>>) -> io::Result<Self> {
        let (tx, rx) = sync_channel(128);
        let usage = Arc::<Usage>::default();
        let stats = usage.clone();
        workers.push(
            thread::Builder::new()
                .name("replay-cache".into())
                .spawn(move || {
                    let mut q = VecDeque::<Segment>::new();
                    let mut size = 0;
                    for msg in rx {
                        match msg {
                            Work::Packet(p) => {
                                if p.track == 0 && p.key {
                                    if let Some(prev) = q.back() {
                                        if prev.file.lock().unwrap().flush().is_err() {
                                            break;
                                        }
                                    }
                                    let Ok(file) = Segment::new(p.pts) else { break };
                                    q.push_back(file);
                                }
                                let Some(part) = q.back_mut() else { continue };
                                if part.append(&p).is_err() {
                                    break;
                                }
                                size += 14 + p.data.len();
                                while size > limit
                                    || q.get(1)
                                        .is_some_and(|s| s.start + u64::from(seconds) * HZ <= p.pts)
                                {
                                    size -= q.pop_front().unwrap().len;
                                }
                                stats
                                    .oldest
                                    .store(q.front().map_or(0, |s| s.start), Relaxed);
                                stats.bytes.store(size, Relaxed);
                            }
                            Work::Snap(cut, reply) => {
                                let i = q.iter().rposition(|s| s.start <= cut).unwrap_or_default();
                                let _ = reply.send(q.range(i..).cloned().collect());
                            }
                        }
                    }
                })?,
        );
        Ok(Self { tx, usage })
    }
    #[cfg(test)]
    pub fn tx_for_test(&self, p: &Sample) {
        self.tx.send(Work::Packet(p.clone())).unwrap();
    }
    #[cfg(test)]
    pub fn wait_until_drained_for_test(&self) {
        // A FIFO reply acknowledges all packets sent by the synthetic producer.
        let (tx, rx) = channel();
        self.tx.send(Work::Snap(0, tx)).unwrap();
        drop(rx.recv().unwrap());
    }
    pub fn push(&self, p: &Sample) -> bool {
        self.tx.try_send(Work::Packet(p.clone())).is_ok()
    }
    pub fn bytes(&self) -> usize {
        self.usage.bytes.load(Relaxed)
    }
    pub fn span(&self, now: u64) -> u64 {
        if self.bytes() == 0 {
            0
        } else {
            now.saturating_sub(self.usage.oldest.load(Relaxed)) * 1000 / HZ
        }
    }
    pub fn snapshot(&self, now: u64, seconds: u32) -> Result<Snapshot, String> {
        let (tx, rx) = channel();
        self.tx
            .try_send(Work::Snap(now.saturating_sub(u64::from(seconds) * HZ), tx))
            .map_err(|_| "Диск занят. Повторите сохранение.")?;
        Ok(Snapshot(rx))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_snapshot_fails_before_output_creation() {
        let mut workers = vec![];
        let s = Spool::new(5, 1024, &mut workers).unwrap();
        assert!(s.snapshot(HZ, 5).unwrap().resolve().is_err());
        drop(s);
        workers.pop().unwrap().join().unwrap();
    }
    #[test]
    fn snapshot_after_burst_larger_than_queue() {
        let mut workers = vec![];
        let s = Spool::new(30, 64_000_000, &mut workers).unwrap();
        for i in 0..256 {
            s.tx_for_test(&Sample {
                track: 0,
                key: i % 60 == 0,
                pts: i * HZ / 60,
                data: Arc::from([i as u8]),
            });
        }
        s.wait_until_drained_for_test();
        let ready = s.snapshot(5 * HZ, 30).unwrap().resolve().unwrap();
        drop(s);
        workers.pop().unwrap().join().unwrap();
        drop(ready);
    }
    #[test]
    fn immutable_snapshot_survives_rotation_and_shutdown() {
        let mut workers = vec![];
        let s = Spool::new(2, 80, &mut workers).unwrap();
        let send = |i: u64| {
            s.tx_for_test(&Sample {
                track: 0,
                key: i % 2 == 0,
                pts: i * HZ / 2,
                data: Arc::from([i as u8]),
            })
        };
        for i in 0..3 {
            send(i)
        }
        let a = s.snapshot(2 * HZ, 2).unwrap();
        for i in 3..10 {
            send(i)
        }
        let b = s.snapshot(5 * HZ, 1).unwrap();
        drop(s);
        workers.pop().unwrap().join().unwrap();
        for (snap, want) in [(a, vec![0, 1, 2]), (b, vec![8, 9])] {
            let mut got = vec![];
            for part in snap.0.recv().unwrap() {
                part.scan(|p| {
                    got.push(p.data[0]);
                    Ok(())
                })
                .unwrap();
            }
            assert_eq!(got, want);
        }
    }
}
