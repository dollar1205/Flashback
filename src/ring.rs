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
#[cfg(any(windows, test))]
#[allow(dead_code)]
pub fn mirror_aac(packets: &mut Vec<Sample>) {
    let n = packets.len();
    if n == 0 {
        return;
    }
    if n == 1 {
        packets.push(Sample {
            track: 2,
            ..packets[0].clone()
        });
        return;
    }
    packets.reserve(n);
    // Fill in reverse so a delayed encoder flush stays interleaved.
    packets.resize(n * 2, packets[n - 1].clone());
    for i in (0..n).rev() {
        if i != 0 {
            packets[2 * i] = packets[i].clone();
        }
        packets[2 * i + 1] = Sample {
            track: 2,
            ..packets[2 * i].clone()
        };
    }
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
    #[cfg(any(windows, test))]
    pub fn span_ms(&self, until: u64) -> u64 {
        self.keys
            .front()
            .map_or(0, |start| until.saturating_sub(*start) * 1000 / HZ)
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    #[allow(dead_code)]
    pub fn snapshot(&self) -> Vec<Sample> {
        self.last(0, 0)
    }
    pub fn last(&self, until: u64, seconds: u32) -> Vec<Sample> {
        let cut = until.saturating_sub(seconds as u64 * HZ);
        let index = if self.keys.get(1).is_some_and(|k| *k <= cut) {
            self.q
                .iter()
                .rposition(|p| p.track == 0 && p.key && p.pts <= cut)
                .unwrap_or(0)
        } else {
            0
        };
        let q = self.q.range(index..);

        let Some(start) = self.q.get(index).map(|s| s.pts) else {
            return Vec::new();
        };
        let mut refs = Vec::with_capacity(q.len());
        refs.extend(q.filter(|s| s.pts >= start).cloned());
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
    fn duplicated_aac_is_interleaved_without_copying_payload() {
        let mut packets = vec![];
        mirror_aac(&mut packets);
        for n in [1, 2, 17] {
            packets.clear();
            for t in 0..n {
                packets.push(Sample {
                    track: 1,
                    ..packet(t, false, 5)
                });
            }
            mirror_aac(&mut packets);
            assert_eq!(packets.len(), 2 * n as usize);
            for (k, chunk) in packets.chunks_exact(2).enumerate() {
                assert_eq!((chunk[0].track, chunk[1].track), (1, 2));
                assert_eq!(chunk[0].pts, k as u64 * HZ / 2);
                assert_eq!(chunk[0].pts, chunk[1].pts);
                assert!(Arc::ptr_eq(&chunk[0].data, &chunk[1].data));
            }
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
        assert_eq!(b.span_ms(125 * HZ / 2), 30_500);
        assert_eq!(b.span_ms(0), 0);
    }
    #[test]
    fn one_history_multiple_durations() {
        let mut b = Ring::new(120, 99999);
        for i in 0..=300 {
            b.push(packet(i, i % 4 == 0, 7));
        }
        let short = b.last(150 * HZ, 15);
        let long = b.last(150 * HZ, 120);
        assert_eq!(short[0].pts, 134 * HZ);
        assert_eq!(long[0].pts, 30 * HZ);
        assert!(
            short[0].key && Arc::ptr_eq(&short.last().unwrap().data, &long.last().unwrap().data)
        );
        assert_eq!(b.last(150 * HZ, 600).len(), long.len());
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
