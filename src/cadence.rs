//! Presentation slots are clock ticks, not submitted picture numbers.
//! Skipping a slot must never shorten audio, the history or a keyframe interval.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Submit {
    Hold,
    Picture,
    Key,
}

// Evaluate pressure in half-second windows. Isolated stalls never change the cap.
pub struct Guard {
    pub cap: u64,
    max: u64,
    start: u64,
    total: u64,
    late: u64,
    clean: u8,
}
impl Guard {
    pub fn new(fps: u64) -> Self {
        Self {
            cap: fps,
            max: fps,
            start: 0,
            total: 0,
            late: 0,
            clean: 0,
        }
    }
    pub fn observe(&mut self, frame: u64, late: bool) {
        self.total += 1;
        self.late += u64::from(late);
        if frame - self.start < self.max.div_ceil(2) {
            return;
        }
        if self.late >= 3 && self.late * 5 >= self.total {
            self.cap = (self.cap * 4 / 5).max(u64::from(MIN_FPS)).min(self.max);
            self.clean = 0;
        } else if self.late == 0 {
            self.clean += 1;
            if self.clean >= 4 {
                self.cap = (self.cap + self.max.div_ceil(10)).min(self.max);
                self.clean = 0;
            }
        } else {
            self.clean = 0;
        }
        self.total = 0;
        self.late = 0;
        self.start = frame;
    }
}
#[test]
fn pressure_is_bounded_and_recovers() {
    let mut guard = Guard::new(60);
    for i in 0..=30 {
        guard.observe(i, i == 3)
    }
    assert_eq!(guard.cap, 60);
    for i in 31..=180 {
        guard.observe(i, true)
    }
    assert_eq!(guard.cap, 30);
    for i in 181..=299 {
        guard.observe(i, false)
    }
    assert_eq!(guard.cap, 30);
    for i in 300..=800 {
        guard.observe(i, false)
    }
    assert_eq!(guard.cap, 60);
}
pub const MIN_FPS: u32 = 30;
pub const MAX_FPS: u32 = 360;
pub fn resolved_fps(selected: u32, refresh: Option<u32>) -> u32 {
    if selected == 0 {
        refresh
            .filter(|r| *r > 1)
            .unwrap_or(60)
            .clamp(MIN_FPS, MAX_FPS)
    } else {
        selected.clamp(MIN_FPS, MAX_FPS)
    }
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
            low: MIN_FPS,
            medium: 45,
            threshold: 5,
        }
    }
}
impl Adaptive {
    pub fn valid(self) -> bool {
        (MIN_FPS..=MAX_FPS).contains(&self.low)
            && (self.low..=MAX_FPS).contains(&self.medium)
            && (1..=30).contains(&self.threshold)
    }
}

#[derive(Default)]
pub struct Motion {
    high_until: u64,
    medium_until: u64,
    pub percent: Option<f64>,
    last_result: Option<u64>,
}
impl Motion {
    // Stay at the higher rate for 250 ms after movement, avoiding oscillation
    // when the compositor delivers intermittent updates. No frame is suppressed
    // below the minimum, even if the shader is unavailable or finds no change.
    pub fn rate(&mut self, fresh: bool, result: i32, slot: u64, fps: u64, config: Adaptive) -> u64 {
        let hold = fps.div_ceil(4);
        if result == -1 {
            self.percent = None;
            if fresh {
                self.high_until = slot + hold;
            }
        } else if result >= 0 {
            self.last_result = Some(slot);
            self.percent = Some(result as f64 / 153.6);
            let high = config.threshold * 15360 / 100;
            if result as u32 >= high {
                self.high_until = slot + hold;
            } else if result as u32 >= high.div_ceil(4) {
                self.medium_until = slot + hold;
            }
        }
        // Busy/readback pending is not evidence of motion. Only fall back
        // after a genuinely stale result; an unavailable shader (-1) is
        // still fail-open on new frames.
        if self
            .last_result
            .is_some_and(|last| slot.saturating_sub(last) >= hold)
        {
            self.percent = None;
        }
        let target = if slot < self.high_until {
            fps
        } else if slot < self.medium_until {
            u64::from(config.medium)
        } else {
            u64::from(config.low)
        };
        target.max(u64::from(MIN_FPS)).min(fps)
    }
}

/// Sample at most 60 times a second and preserve the latest image when
/// ticks are skipped. Pending GPU results can still be collected every tick.
#[derive(Default)]
pub struct AnalysisClock {
    dirty: bool,
    next: u64,
}
impl AnalysisClock {
    pub fn dispatch(&mut self, fresh: bool, slot: u64, fps: u64) -> bool {
        self.dirty |= fresh;
        if self.dirty && slot >= self.next {
            self.dirty = false;
            self.next = slot + fps.div_ceil(60);
            true
        } else {
            false
        }
    }
    pub fn retry(&mut self) {
        self.dirty = true;
    }
}
/// Adaptive presentation timestamps use an exact rational timebase rather
/// than alternating maximum-refresh intervals (e.g. 4/5 ticks at 144 Hz).
/// Forced frames and transitions stay monotonic and on the session timeline.
#[derive(Default)]
pub struct Presentation {
    last: Option<u64>,
    target: u64,
}
impl Presentation {
    pub fn pts(&mut self, slot: u64, fps: u64, target: u64, eco: bool, hz: u64) -> u64 {
        let target = if eco { target.min(fps).max(1) } else { fps };
        let clock = slot * hz / fps;
        let grid = (slot * target / fps) * hz / target;
        let pts = if self.target == target && self.last.is_none_or(|last| grid > last) {
            grid
        } else {
            clock
        };
        self.target = target;
        let pts = self.last.map_or(pts, |last| pts.max(last + 1));
        self.last = Some(pts);
        pts
    }
}

pub struct Cadence {
    fps: u64,
    interval: u64,
    key: u64,
    last: u64,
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
            last: 0,
            next: 0,
            held: 0,
            missed: 0,
        }
    }

    pub fn decide(
        &mut self,
        arrival: u64,
        slot: u64,
        target: u64,
        force: bool,
        eco: bool,
    ) -> Submit {
        debug_assert!(self.next <= arrival && arrival <= slot);
        self.missed += arrival - self.next;
        self.held += slot - arrival;
        self.next = slot + 1;
        let target = target.clamp(u64::from(MIN_FPS).min(self.fps), self.fps);
        // Phase-locked integer clock. At e.g. 144 Hz, 30 FPS alternates
        // four/five slots rather than rounding down to 28.8 FPS forever.
        let due = slot * target / self.fps > self.last * target / self.fps;
        // Keep periodic IDRs on the presentation grid. Explicit start/retry stays immediate.
        let decision = if force || slot == 0 || ((!eco || due) && slot - self.key >= self.interval)
        {
            Submit::Key
        } else if !eco || due {
            Submit::Picture
        } else {
            self.held += 1;
            Submit::Hold
        };
        if decision != Submit::Hold {
            self.last = slot;
        }
        decision
    }

    pub fn keyframe(&mut self, slot: u64) {
        self.key = self.key.max(slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_or_manual_maximum() {
        for hz in [30, 60, 75, 120, 144, 165, 240, 360] {
            assert_eq!(resolved_fps(0, Some(hz)), hz);
            assert_eq!(resolved_fps(90, Some(hz)), 90);
        }
        assert_eq!(resolved_fps(0, None), 60);
        assert_eq!(resolved_fps(0, Some(1)), 60);
        assert_eq!(resolved_fps(0, Some(480)), 360);
        assert_eq!(resolved_fps(0, Some(24)), 30);
    }
    #[test]
    fn motion_holds_high_then_returns_smoothly() {
        let cfg = Adaptive::default();
        let mut m = Motion::default();
        assert_eq!(m.rate(false, -2, 0, 60, cfg), 30);
        assert_eq!(m.rate(true, 12, 1, 60, cfg), 30);
        assert_eq!(m.rate(true, 250, 2, 60, cfg), 45);
        assert_eq!(m.rate(true, 800, 3, 60, cfg), 60);
        assert_eq!(m.rate(false, -2, 17, 60, cfg), 60);
        assert_eq!(m.rate(true, 0, 18, 60, cfg), 30);
        assert_eq!(m.rate(true, -1, 19, 60, cfg), 60);
        assert_eq!(m.rate(false, -1, 34, 60, cfg), 30);
    }
    #[test]
    fn thirty_fps_floor_and_fractional_pacing() {
        for fps in [30, 59, 60, 75, 90, 120, 144, 165, 240, 360] {
            for target in [30, 45, fps] {
                for gop in [1, 2, 5] {
                    let mut rate = Cadence::new(fps, gop);
                    let mut count = 0;
                    let mut last = 0;
                    for i in 0..30 * fps {
                        let action = rate.decide(i, i, target, false, true);
                        if action == Submit::Key {
                            rate.keyframe(i);
                        }
                        if action != Submit::Hold {
                            assert!(i - last <= fps.div_ceil(target.min(fps)));
                            count += 1;
                            last = i;
                        }
                    }
                    assert_eq!(count, 30 * target.min(fps));
                    assert_eq!(rate.missed, 0);
                    assert_eq!(count + rate.held, 30 * fps);
                }
            }
        }
    }
    #[test]
    fn fixed_recording_and_games_never_hold() {
        for mask in 0..16 {
            assert_eq!(
                economical(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0),
                mask == 3
            );
            let mut c = Cadence::new(144, 1);
            let eco = mask == 3;
            for i in 0..144 {
                let action = c.decide(i, i, 30, false, eco);
                if action == Submit::Key {
                    c.keyframe(i);
                }
                if !eco {
                    assert_ne!(action, Submit::Hold);
                }
            }
        }
    }
    #[test]
    fn busy_is_not_movement_and_readback_is_throttled() {
        let mut m = Motion::default();
        let cfg = Adaptive::default();
        assert_eq!(m.rate(true, 0, 0, 144, cfg), 30);
        for slot in 1..144 {
            assert_eq!(m.rate(true, -4, slot, 144, cfg), 30);
        }
        assert_eq!(m.percent, None);
        let mut a = AnalysisClock::default();
        assert_eq!((0..360).filter(|&s| a.dispatch(true, s, 360)).count(), 60);
        a.retry();
        assert!(a.dispatch(false, 360, 360));
        assert!(!a.dispatch(false, 366, 360));
    }
    #[test]
    fn adaptive_pts_are_uniform_and_monotonic() {
        for fps in [59, 75, 144, 165, 240, 360] {
            let mut cadence = Cadence::new(fps, 1);
            let mut p = Presentation::default();
            let mut pts = vec![];
            for slot in 0..fps * 4 {
                let action = cadence.decide(slot, slot, 30, false, true);
                if action == Submit::Key {
                    cadence.keyframe(slot);
                }
                if action != Submit::Hold {
                    pts.push(p.pts(slot, fps, 30, true, 48000));
                }
            }
            assert!(pts.windows(2).all(|pair| pair[1] - pair[0] == 1600));
            let x = p.pts(fps * 4, fps, fps, false, 48000);
            assert!(x > *pts.last().unwrap());
        }
    }
    #[test]
    fn rate_changes_and_missed_slots_remain_monotonic() {
        let mut p = Presentation::default();
        let mut end = None;
        for slot in (0..10000).filter(|s| s % 7 != 3) {
            let target = [30, 45, 165][(slot / 13) as usize % 3];
            let pts = p.pts(slot, 165, target, true, 48000);
            assert!(end.is_none_or(|x| pts > x));
            assert!(pts.abs_diff(slot * 48000 / 165) <= 1600);
            end = Some(pts);
        }
    }
    #[test]
    fn off_grid_idr_does_not_shift_periodic_frames() {
        for fps in [60, 144, 165] {
            let mut c = Cadence::new(fps, 1);
            let mut p = Presentation::default();
            let mut prev = None;
            let mut keys = vec![];
            for i in 0..fps * 4 {
                let a = c.decide(i, i, 30, i == 1, true);
                if a == Submit::Key {
                    c.keyframe(i);
                    keys.push(i)
                }
                if a != Submit::Hold {
                    let pts = p.pts(i, fps, 30, true, 48000);
                    if let Some(old) = prev {
                        assert_eq!(pts - old, 1600)
                    }
                    if i > 1 {
                        prev = Some(pts)
                    }
                }
            }
            assert_eq!(keys.len(), 5);
            assert_eq!(keys[1], 1);
            assert!(keys[2] > fps + 1 && keys[2] <= fps + fps.div_ceil(30));
        }
    }
    #[test]
    fn overload_is_measured_not_hidden() {
        let mut c = Cadence::new(60, 1);
        assert_eq!(c.decide(0, 0, 30, false, true), Submit::Key);
        assert_eq!(c.decide(1, 1, 30, false, true), Submit::Hold);
        assert_eq!(c.decide(5, 5, 30, false, true), Submit::Picture);
        assert_eq!((c.held, c.missed), (1, 3));
        assert_eq!(c.decide(6, 6, 30, true, true), Submit::Key);
    }
}
