// Packet timestamps are on the same 48 kHz clock. Only compressed bytes are retained.
use std::{collections::VecDeque, sync::Arc};
pub const HZ: u64 = 48000;
#[derive(Clone, Debug)]
pub struct Sample {
    pub track: usize,
    pub pts: u64,
    pub key: bool,
    pub data: Arc<[u8]>,
}
#[derive(Default)]
pub struct Ring {
    q: VecDeque<Sample>,
    bytes: usize,
    keys: VecDeque<u64>,
    max_age: u64,
    cap: usize,
}
impl Ring {
    pub fn new(seconds: u32, bytes: usize) -> Self {
        Self {
            max_age: seconds as u64 * HZ,
            cap: bytes,
            ..Self::default()
        }
    }
    fn pop(&mut self) {
        if let Some(p) = self.q.pop_front() {
            self.bytes -= p.data.len();
            if p.track == 0 && p.key {
                self.keys.pop_front();
            }
        }
    }
    fn drop_gop(&mut self) {
        self.pop();
        while self.q.front().is_some_and(|s| s.track != 0 || !s.key) {
            self.pop();
        }
    }
    pub fn push(&mut self, s: Sample) {
        let idr = s.track == 0 && s.key;
        if self.q.is_empty() && !idr {
            return;
        }
        let now = s.pts;
        if idr {
            self.keys.push_back(now);
        }
        self.bytes += s.data.len();
        self.q.push_back(s);
        // Retain one independent GOP before the requested cut. Discard whole GOPs only.
        while self.bytes > self.cap {
            self.drop_gop()
        }
        while self
            .keys
            .get(1)
            .is_some_and(|pts| *pts + self.max_age <= now)
        {
            self.drop_gop()
        }
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn snapshot(&self) -> Vec<Sample> {
        let Some(start) = self.q.front().map(|s| s.pts) else {
            return Vec::new();
        };
        let mut refs = Vec::with_capacity(self.q.len());
        refs.extend(self.q.iter().filter(|s| s.pts >= start).cloned());
        refs
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn packet(t: u64, k: bool, n: usize) -> Sample {
        Sample {
            pts: t * HZ / 2,
            key: k,
            track: 0,
            data: vec![1; n].into(),
        }
    }
    #[test]
    fn duration_and_refs() {
        let mut b = Ring::new(30, 99999);
        for i in 0..=125 {
            b.push(packet(i, i % 2 == 0, 7))
        }
        let s = b.snapshot();
        assert_eq!(s[0].pts, 32 * HZ);
        assert!(s[0].key);
        assert!(Arc::ptr_eq(&s[0].data, &b.q[0].data));
        assert_eq!(s.len(), 62);
        assert_eq!(b.bytes(), 434);
    }
    #[test]
    fn cap_and_recovery() {
        let mut b = Ring::new(30, 12);
        for i in 0..80 {
            b.push(packet(i, i % 2 == 0, 5));
            assert!(b.bytes() <= 12);
            assert!(b.q.front().is_some_and(|s| s.key))
        }
        b.push(packet(80, true, 30));
        assert!(b.q.is_empty());
        b.push(packet(81, false, 1));
        assert!(b.q.is_empty());
        b.push(packet(82, true, 4));
        assert_eq!(b.bytes(), 4);
    }
    #[test]
    fn delayed_audio() {
        let mut b = Ring::new(1, 500);
        b.push(packet(4, true, 1));
        let mut a = packet(3, false, 3);
        a.track = 1;
        b.push(a);
        assert_eq!(b.snapshot().len(), 1);
    }
}
