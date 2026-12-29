//! Presentation slots are clock ticks, not submitted picture numbers.
//! Skipping a slot must never shorten audio, the history or a keyframe interval.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Submit {
    Hold,
    Picture,
    Key,
}

pub fn economical(enabled: bool, buffer: bool, recording: bool, game: bool) -> bool {
    enabled && buffer && !recording && !game
}

// Counts refer to 15,360 GPU samples, not all screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Adaptive {
    pub gpu: bool,
    pub low: u32,
    pub medium: u32,
    pub threshold: u32,
}
impl Default for Adaptive {
    fn default() -> Self {
        Self {
            gpu: true,
            low: 10,
            medium: 30,
            threshold: 5,
        }
    }
}
impl Adaptive {
    pub fn valid(self) -> bool {
        (1..=120).contains(&self.low)
            && (self.low..=120).contains(&self.medium)
            && (1..=30).contains(&self.threshold)
    }
}
#[derive(Default)]
pub struct Motion {
    last: u64,
    dirty: bool,
    level: u32,
    pub percent: Option<f64>,
}
impl Motion {
    pub fn select(
        &mut self,
        fresh: bool,
        result: i32,
        slot: u64,
        fps: u64,
        config: Adaptive,
    ) -> bool {
        if result == -1 {
            self.percent = None;
            if fresh {
                self.dirty = false;
                return true;
            }
        }
        if result >= 0 {
            self.percent = Some(result as f64 / 153.6);
            if result > 0 {
                self.dirty = true;
                let high = config.threshold * 15360 / 100;
                self.level = if result as u32 >= high {
                    fps as u32
                } else if result as u32 >= high.div_ceil(4) {
                    config.medium
                } else {
                    config.low
                };
            }
        }
        if self.dirty {
            let interval = fps.div_ceil(u64::from(self.level.max(1)).min(fps));
            if self.level as u64 >= fps || slot.saturating_sub(self.last) >= interval {
                return true;
            }
        }
        false
    }
    pub fn submitted(&mut self, slot: u64) {
        self.last = slot;
        self.dirty = false;
    }
}

pub struct Cadence {
    fps: u64,
    interval: u64,
    key: u64,
    change: u64,
    pub next: u64,
    pub held: u64,
    pub missed: u64,
}

impl Cadence {
    pub fn new(fps: u64, gop: u32) -> Self {
        Self {
            fps,
            interval: fps * u64::from(gop),
            key: 0,
            change: 0,
            next: 0,
            held: 0,
            missed: 0,
        }
    }

    // Only DXGI waits here. AcquireNextFrame wakes on the first presentation or
    // pointer change. Bound waits for WASAPI, user commands and the next IDR.
    pub fn wait_ms(&self, slot: u64, eco: bool, force: bool, audio: bool) -> u32 {
        if !eco || force || slot.saturating_sub(self.change) < self.fps.div_ceil(4) {
            return 0;
        }
        let left = (self.key + self.interval).saturating_sub(slot + 1);
        (left * 1000 / self.fps).min(if audio { 16 } else { 40 }) as u32
    }

    pub fn decide(
        &mut self,
        arrival: u64,
        slot: u64,
        fresh: bool,
        force: bool,
        eco: bool,
    ) -> Submit {
        debug_assert!(self.next <= arrival && arrival <= slot);
        self.missed += arrival - self.next;
        self.held += slot - arrival;
        self.next = slot + 1;
        if fresh || force || !eco {
            self.change = slot;
        }
        if force || slot == 0 || slot - self.key >= self.interval {
            Submit::Key
        } else if fresh || !eco {
            Submit::Picture
        } else {
            self.held += 1;
            Submit::Hold
        }
    }

    pub fn keyframe(&mut self, slot: u64) {
        self.key = slot;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gpu_classification_and_pending_motion() {
        let c = Adaptive::default();
        let mut m = Motion::default();
        assert!(m.select(true, -1, 0, 60, c));
        m.submitted(0);
        // unchanged screen even while the compositor sends frames
        for slot in 1..60 {
            assert!(!m.select(true, 0, slot, 60, c));
        }
        // gradual changes limited to 10 fps, preserve final update
        m.submitted(60);
        assert!(!m.select(true, 10, 61, 60, c));
        assert!(!m.select(false, -2, 65, 60, c));
        assert!(m.select(false, -2, 66, 60, c));
        m.submitted(66);
        assert!(!m.select(true, 200, 67, 60, c));
        assert!(m.select(true, 200, 68, 60, c));
        m.submitted(68);
        assert!(m.select(true, 800, 69, 60, c));
        m.submitted(69);
        assert!(m.select(true, -1, 70, 60, c));
        assert!(!m.select(false, -1, 71, 60, c));
    }
    #[test]
    fn synthetic_gpu_motion_delivery_count() {
        let cfg = Adaptive::default();
        for (name, score, expected) in [
            ("static", 0, 30),
            ("minor", 12, 300),
            ("medium", 250, 900),
            ("active", 1600, 1800),
        ] {
            let mut rate = Cadence::new(60, 1);
            let mut motion = Motion::default();
            let mut count = 0;
            for i in 0..1800 {
                let fresh = motion.select(true, score, i, 60, cfg);
                let decision = rate.decide(i, i, fresh, false, true);
                if decision != Submit::Hold {
                    motion.submitted(i);
                    count += 1;
                }
                if decision == Submit::Key {
                    rate.keyframe(i);
                }
            }
            println!("{name}: submitted={count}, held={}", rate.held);
            assert_eq!(count, expected);
        }
    }
    #[test]
    fn only_desktop_history_uses_savings() {
        for mask in 0..16 {
            assert_eq!(
                economical(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0),
                mask == 3
            );
        }
    }
    #[test]
    fn idle_wait_is_interruptible_and_never_crosses_gop() {
        let mut c = Cadence::new(120, 1);
        assert_eq!(c.wait_ms(28, true, false, true), 0);
        assert_eq!(c.wait_ms(60, true, false, true), 16);
        assert_eq!(c.wait_ms(60, true, false, false), 40);
        assert_eq!(c.wait_ms(60, true, true, false), 0);
        assert_eq!(c.wait_ms(60, false, false, false), 0);
        assert_eq!(c.wait_ms(119, true, false, false), 0);
        assert_eq!(c.decide(0, 0, false, false, true), Submit::Key);
        assert_eq!(c.decide(1, 1, false, false, true), Submit::Hold);
        assert_eq!(c.decide(2, 5, true, false, true), Submit::Picture);
        assert_eq!((c.held, c.missed), (4, 0));
        assert_eq!(c.decide(8, 8, true, false, true), Submit::Picture);
        assert_eq!(c.missed, 2);
        assert_eq!(c.decide(9, 9, false, true, true), Submit::Key);
    }
    #[test]
    fn synthetic_delivery_count() {
        for fps in [60, 90, 120] {
            for mode in ["fixed", "static", "mixed", "moving", "game", "record"] {
                let mut rate = Cadence::new(fps, 1);
                let mut calls = 0;
                let mut keys = 0;
                let mut first_change = None;
                let eco = economical(mode != "fixed", true, mode == "record", mode == "game");
                for slot in 0..30 * fps {
                    let fresh = mode == "moving"
                        || mode == "mixed" && (10 * fps + 1..20 * fps).contains(&slot);
                    let decision = rate.decide(slot, slot, fresh, false, eco);
                    if decision == Submit::Key {
                        rate.keyframe(slot);
                        keys += 1;
                    }
                    if decision != Submit::Hold {
                        calls += 1;
                        if fresh && first_change.is_none() {
                            first_change = Some(slot);
                        }
                    }
                }
                assert_eq!(calls + rate.held, 30 * fps);
                assert_eq!(keys, 30);
                match mode {
                    "static" => assert_eq!(calls, 30),
                    "mixed" => assert_eq!(first_change, Some(10 * fps + 1)),
                    _ => assert_eq!(calls, 30 * fps),
                }
                println!(
                    "scenario={mode} fps={fps} submissions={calls} held={} missed={} keys={keys}",
                    rate.held, rate.missed
                );
            }
        }
    }
    #[test]
    fn motion_resumes_on_first_frame_and_recording_has_no_gaps() {
        for fps in [10, 24, 30, 59, 60, 90, 120] {
            for gop in [1, 2, 5] {
                let mut c = Cadence::new(fps, gop);
                let mut submissions = 0;
                for i in 0..fps * 30 {
                    let moving = (fps * 10 + 1..fps * 15).contains(&i);
                    let recording = i >= fps * 20;
                    let action = c.decide(i, i, moving, i == fps * 20, !recording);
                    assert_eq!(
                        action == Submit::Hold,
                        !recording && !moving && i % (fps * gop as u64) != 0
                    );
                    if action == Submit::Key {
                        c.keyframe(i);
                    }
                    if action != Submit::Hold {
                        submissions += 1;
                    }
                }
                assert_eq!((c.held + submissions, c.missed), (fps * 30, 0));
            }
        }
    }
}
