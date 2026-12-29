// 8-bit 4:2:0 Main profile. NVENC/AMF/VPL low-overhead OBU streams.
use std::io;
fn bad() -> io::Error {
    io::Error::other("Неподдерживаемый заголовок AV1.")
}
struct Bits<'a>(&'a [u8], usize);
impl Bits<'_> {
    fn get(&mut self, n: usize) -> io::Result<u8> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | ((self.0.get(self.1 / 8).ok_or_else(bad)? >> (7 - self.1 % 8)) & 1);
            self.1 += 1;
        }
        Ok(v)
    }
}
#[derive(Default)]
pub struct Av1 {
    config: Vec<u8>,
}
impl Av1 {
    fn header(&mut self, body: &[u8], obu: &[u8]) -> io::Result<()> {
        let mut b = Bits(body, 0);
        let profile = b.get(3)?;
        b.get(1)?;
        if profile != 0 || b.get(1)? != 0 {
            return Err(bad());
        }
        if b.get(1)? != 0 {
            b.get(64)?;
            if b.get(1)? != 0 {
                let mut n = 0;
                while b.get(1)? == 0 {
                    n += 1;
                    if n > 31 {
                        return Err(bad());
                    }
                }
                b.get(n)?;
            }
            if b.get(1)? != 0 {
                b.get(47)?;
            }
        }
        b.get(1 + 5 + 12)?;
        let level = b.get(5)?;
        let tier = if level > 7 { b.get(1)? } else { 0 };
        self.config.clear();
        self.config
            .extend([0x81, (profile << 5) | level, (tier << 7) | 0x0c, 0]);
        self.config.extend_from_slice(obu);
        Ok(())
    }
    pub fn decode(&mut self, src: &[u8]) -> io::Result<(bool, std::sync::Arc<[u8]>)> {
        let (mut k, mut i, mut frame) = (false, 0, false);
        let (mut start, mut end) = (0, 0);
        let mut out = Vec::new();
        while i < src.len() {
            let a = i;
            let head = src[i];
            if head & 0x83 != 2 {
                return Err(bad());
            }
            i += 1 + usize::from(head & 4 != 0);
            let mut n = 0usize;
            for j in 0..8 {
                let v = *src.get(i).ok_or_else(bad)?;
                i += 1;
                n |= ((v & 127) as usize) << (j * 7);
                if v & 128 == 0 {
                    break;
                }
                if j == 7 {
                    return Err(bad());
                }
            }
            let body = src.get(i..i + n).ok_or_else(bad)?;
            i += n;
            match (head >> 3) & 15 {
                1 => self.header(body, &src[a..i])?,
                2 | 15 => continue,
                3 | 6 => {
                    k |= body.first().is_some_and(|h| h & 0xe0 == 0);
                    frame = true;
                }
                _ => {}
            }
            if end == 0 {
                start = a;
            } else if a != end {
                out.extend_from_slice(&src[start..end]);
                start = a;
            }
            end = i;
        }
        if !frame {
            return Err(bad());
        }
        if out.is_empty() {
            return Ok((k, src[start..end].into()));
        }
        out.extend_from_slice(&src[start..end]);
        Ok((k, out.into()))
    }
    pub fn config(&self) -> io::Result<Vec<u8>> {
        if self.config.len() < 5 {
            Err(bad())
        } else {
            Ok(self.config.clone())
        }
    }
}
