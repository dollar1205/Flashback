use super::{VoiceSettings, RATE};
fn linear(db: f32) -> f32 {
    10f32.powf(db * 0.05)
}
fn coefficient(ms: u32) -> f32 {
    1. - (-1000. / (ms as f32 * RATE)).exp()
}
pub(super) struct Gate {
    open: f32,
    hold: u32,
    gain: f32,
    attack: f32,
    release: f32,
}
impl Gate {
    pub fn new(c: VoiceSettings) -> Option<Self> {
        (c.enabled && c.gate).then(|| Self {
            open: 32768. * linear(-(c.gate_db as f32)),
            hold: 0,
            gain: 0.,
            attack: coefficient(1),
            release: coefficient(45),
        })
    }
    pub fn tick(&mut self, peak: f32) -> f32 {
        if peak >= self.open || (self.hold > 0 && peak > self.open * 0.6) {
            self.hold = 4800;
        }
        if self.hold > 0 {
            self.hold -= 1;
            self.gain += (1. - self.gain) * self.attack;
        } else {
            self.gain -= self.gain * self.release;
            if self.gain < 0.00001 {
                self.gain = 0.;
            }
        }
        self.gain
    }
}
pub(super) struct Compressor {
    attack: f32,
    release: f32,
    threshold: f32,
    slope: f32,
    makeup: f32,
    peak: f32,
    gain: f32,
    target: f32,
    count: u32,
}
impl Compressor {
    pub fn new(c: VoiceSettings) -> Option<Self> {
        (c.enabled && c.compressor).then(|| Self {
            attack: coefficient(c.attack),
            release: coefficient(c.release),
            threshold: 32768. * linear(-(c.threshold as f32)),
            slope: 10. / c.ratio as f32 - 1.,
            makeup: linear(c.makeup as f32),
            peak: 0.,
            gain: 1.,
            target: 1.,
            count: 0,
        })
    }
    // A 0.5 ms peak detector drives a linked stereo gain envelope. No audio lookahead.
    pub fn tick(&mut self, peak: f32) -> f32 {
        self.peak = self.peak.max(peak);
        self.count += 1;
        if self.count == 24 {
            self.target = if self.peak > self.threshold {
                (self.peak / self.threshold).powf(self.slope)
            } else {
                1.
            };
            self.count = 0;
            self.peak = 0.;
        }
        self.gain += (self.target - self.gain)
            * if self.target < self.gain {
                self.attack
            } else {
                self.release
            };
        self.gain * self.makeup
    }
}
