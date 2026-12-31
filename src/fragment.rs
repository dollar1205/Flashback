// ISO BMFF movie fragments. A complete moof + mdat is a recovery boundary.
use super::*;
pub struct Writer {
    out: BufWriter<File>,
    part: PathBuf,
    path: PathBuf,
    base: Option<u64>,
    start: u64,
    tracks: Vec<Vec<Sample>>,
    seq: u32,
    dt: u32,
}
impl Writer {
    pub fn create(path: &Path, f: Format, conf: Bytes) -> io::Result<Self> {
        if path.exists() {
            return Err(bad("Файл уже существует."));
        }
        let part = path.with_extension("fmp4.partial");
        let mut out = BufWriter::with_capacity(
            256 * 1024,
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&part)?,
        );
        let mut b = vec![];
        let n = f.audio.len() + 1;
        atom(&mut b, b"ftyp", |b| b.extend(b"iso6\0\0\0\x01iso6isommp41"));
        atom(&mut b, b"moov", |b| {
            atom(b, b"mvhd", |b| {
                u32b(b, 0x01000000);
                b.extend([0; 16]);
                u32b(b, HZ as u32);
                u64b(b, 0);
                u32b(b, 65536);
                u16b(b, 256);
                b.extend([0; 10]);
                matrix(b);
                b.extend([0; 24]);
                u32b(b, n as u32 + 1)
            });
            for (i, name) in std::iter::once("Flashback".into())
                .chain(f.audio.iter().cloned())
                .enumerate()
            {
                Track {
                    rows: vec![],
                    name,
                    tail: None,
                }
                .write(b, &f, &conf, i, (0, 0))
            }
            atom(b, b"mvex", |b| {
                for i in 1..=n {
                    atom(b, b"trex", |b| {
                        for v in [0, i as u32, 1, 0, 0, 0] {
                            u32b(b, v)
                        }
                    })
                }
            })
        });
        out.write_all(&b)?;
        Ok(Self {
            out,
            part,
            path: path.to_owned(),
            base: None,
            start: 0,
            tracks: vec![vec![]; n],
            seq: 1,
            dt: HZ as u32 / f.fps,
        })
    }
    pub fn put(&mut self, s: &Sample) -> io::Result<()> {
        if self.base.is_none() {
            if s.track != 0 || !s.key {
                return Ok(());
            }
            self.base = Some(s.pts);
            self.start = s.pts;
        }
        if s.pts < self.base.unwrap() {
            return Ok(());
        }
        if s.track == 0 && !self.tracks[0].is_empty() && (s.key || s.pts >= self.start + HZ) {
            self.flush(Some(s.pts))?;
            self.start = s.pts;
        }
        self.tracks
            .get_mut(s.track)
            .ok_or_else(|| bad("Дорожка"))?
            .push(s.clone());
        Ok(())
    }
    fn flush(&mut self, next: Option<u64>) -> io::Result<()> {
        let base = self.base.ok_or_else(|| bad("Нет видеокадров"))?;
        let mut b = vec![];
        let mut patches = vec![];
        let mut size = 0usize;
        atom(&mut b, b"moof", |b| {
            atom(b, b"mfhd", |b| {
                u32b(b, 0);
                u32b(b, self.seq)
            });
            for (i, rows) in self.tracks.iter().enumerate() {
                let Some(first) = rows.first() else { continue };
                atom(b, b"traf", |b| {
                    atom(b, b"tfhd", |b| {
                        u32b(b, 0x020000);
                        u32b(b, i as u32 + 1)
                    });
                    atom(b, b"tfdt", |b| {
                        u32b(b, 0x01000000);
                        u64b(b, first.pts - base)
                    });
                    atom(b, b"trun", |b| {
                        u32b(b, 0x701);
                        u32b(b, rows.len() as u32);
                        patches.push((b.len(), size));
                        u32b(b, 0);
                        for (j, s) in rows.iter().enumerate() {
                            let dt = if i == 0 {
                                rows.get(j + 1)
                                    .map(|p| p.pts)
                                    .or(next)
                                    .map_or(self.dt, |t| {
                                        t.saturating_sub(s.pts).clamp(1, u32::MAX as u64) as u32
                                    })
                            } else {
                                1024
                            };
                            u32b(b, dt);
                            u32b(b, s.data.len() as u32);
                            u32b(
                                b,
                                if i != 0 || s.key {
                                    0x02000000
                                } else {
                                    0x01010000
                                },
                            );
                            size += s.data.len();
                        }
                    })
                })
            }
        });
        let offset = b.len() + 8;
        if offset + size > i32::MAX as usize {
            return Err(bad("Слишком большой фрагмент"));
        }
        for (p, prior) in patches {
            b[p..p + 4].copy_from_slice(&((offset + prior) as u32).to_be_bytes())
        }
        u32b(&mut b, size as u32 + 8);
        b.extend(b"mdat");
        self.out.write_all(&b)?;
        for rows in &mut self.tracks {
            for s in rows.drain(..) {
                self.out.write_all(&s.data)?
            }
        }
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        self.seq += 1;
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<PathBuf> {
        self.flush(None)?;
        drop(self.out);
        std::fs::rename(self.part, &self.path)?;
        Ok(self.path)
    }
}
