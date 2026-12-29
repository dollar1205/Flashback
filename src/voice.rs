// All microphone audio is 48 kHz signed PCM. Keep DSP out of the device and loopback paths.
use nnnoiseless::DenoiseState;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, f32::consts::TAU};

#[path = "voice/dynamics.rs"]
mod dynamics;
use dynamics::{Compressor, Gate};
pub type Frame = [i16; 2];
const N: usize = DenoiseState::FRAME_SIZE;
const RATE: f32 = 48_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct VoiceSettings {
    pub enabled: bool,
    pub noise: u8,
    pub tone: u8,
    pub low_cut: bool,
    pub limiter: bool,
    pub gate: bool,
    pub gate_db: u32,
    pub compressor: bool,
    pub threshold: u32,
    pub ratio: u32,
    pub attack: u32,
    pub release: u32,
    pub makeup: u32,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            noise: 2,
            tone: 2,
            low_cut: true,
            limiter: true,
            gate: false,
            gate_db: 45,
            compressor: false,
            threshold: 18,
            ratio: 30,
            attack: 8,
            release: 140,
            makeup: 3,
        }
    }
}

impl VoiceSettings {
    pub fn valid(self) -> bool {
        self.noise <= 3
            && self.tone <= 3
            && (10..=80).contains(&self.gate_db)
            && (1..=60).contains(&self.threshold)
            && (10..=200).contains(&self.ratio)
            && (1..=200).contains(&self.attack)
            && (10..=2000).contains(&self.release)
            && self.makeup <= 24
    }
    pub fn preset(i: u32) -> Self {
        match i {
            1 => Self {
                tone: 1,
                noise: 1,
                ..Self::default()
            },
            2 => Self {
                compressor: true,
                gate: true,
                ..Self::default()
            },
            3 => Self {
                noise: 3,
                gate: true,
                gate_db: 38,
                compressor: true,
                ratio: 40,
                attack: 5,
                release: 190,
                ..Self::default()
            },
            4 => Self {
                enabled: false,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }
    pub fn name(self) -> &'static str {
        [
            "Чёткий",
            "Тихая комната",
            "Игра и чат",
            "Шумная комната",
            "Без обработки",
        ]
        .into_iter()
        .enumerate()
        .find(|(i, _)| Self::preset(*i as u32) == self)
        .map_or("Свой", |(_, s)| s)
    }
    fn bypass(self) -> bool {
        !self.enabled
            || (self.noise == 0
                && self.tone == 0
                && !self.low_cut
                && !self.limiter
                && !self.gate
                && !self.compressor)
    }
    fn wet(self) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        match self.noise {
            1 => 0.50,
            2 => 0.78,
            3 => 1.0,
            _ => 0.0,
        }
    }
}

// Transposed direct form II. Identity sections require no per-sample work.
#[derive(Clone, Copy)]
struct Section {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}
impl Section {
    fn new(hz: f32, q: f32, bell_db: Option<f32>) -> Self {
        let (s, c) = (TAU * hz / RATE).sin_cos();
        let alpha = s / (2.0 * q);
        let (b, d) = if let Some(db) = bell_db {
            let a = 10f32.powf(db / 40.0);
            ([1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a], alpha / a)
        } else {
            let h = (1.0 + c) * 0.5;
            ([h, -2.0 * h, h], alpha)
        };
        let a0 = 1.0 + d;
        Self {
            b: b.map(|v| v / a0),
            a: [-2.0 * c / a0, (1.0 - d) / a0],
            z: [0.; 2],
        }
    }
    fn tick(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        // Don't spend cycles on denormals after a long silence.
        if self.z[0].abs() + self.z[1].abs() < 1.0e-18 {
            self.z = [0.0; 2];
        }
        y
    }
}

#[derive(Clone)]
struct Equalizer {
    high_pass: Option<Section>,
    bells: Option<[Section; 2]>,
}
impl Equalizer {
    fn new(cfg: VoiceSettings) -> Self {
        if !cfg.enabled {
            return Self {
                high_pass: None,
                bells: None,
            };
        }
        let amounts = match cfg.tone {
            1 => Some((-1.8, 0.8)),
            2 => Some((-3.5, 2.0)),
            3 => Some((-5.0, 3.0)),
            _ => None,
        };
        Self {
            high_pass: cfg
                .low_cut
                .then(|| Section::new(80.0, std::f32::consts::FRAC_1_SQRT_2, None)),
            bells: amounts.map(|(low, high)| {
                [
                    Section::new(380.0, 1.0, Some(low)),
                    Section::new(3200.0, 0.85, Some(high)),
                ]
            }),
        }
    }
    fn tick(&mut self, mut v: f32) -> f32 {
        if let Some(hp) = &mut self.high_pass {
            v = hp.tick(v)
        }
        if let Some([cut, presence]) = &mut self.bells {
            v = presence.tick(cut.tick(v))
        }
        v
    }
}

struct Noise {
    model: Box<DenoiseState<'static>>,
    wet: [f32; N],
    index: usize,
    primed: bool,
}
fn mono(s: Frame) -> f32 {
    (s[0] as f32 + s[1] as f32) * 0.5
}
impl Noise {
    fn new() -> Box<Self> {
        Box::new(Self {
            model: DenoiseState::new(),
            wet: [0.; N],
            index: N,
            primed: false,
        })
    }
    fn feed(&mut self, q: &VecDeque<Frame>, offset: usize) {
        // Broadband hiss above the voice band can confuse the model. 21-tap
        // 10 kHz low-pass sinc, Hamming window, normalized to unity at DC.
        // Read around the center sample, so this adds no wet/dry phase offset.
        let mut source = [0.0; N + 20];
        for (i, x) in source.iter_mut().enumerate() {
            if let Some(s) = (i + offset).checked_sub(10).and_then(|k| q.get(k)) {
                *x = mono(*s);
            }
        }
        let mut input = [0.; N];
        for (x, w) in input.iter_mut().zip(source.windows(21)) {
            *x = 0.41687226 * w[10] + 0.3006898 * (w[9] + w[11]) + 0.07262223 * (w[8] + w[12])
                - 0.06082995 * (w[7] + w[13])
                - 0.04703417 * (w[6] + w[14])
                + 0.008901934 * (w[5] + w[15])
                + 0.021117128 * (w[4] + w[16])
                + 0.003174773 * (w[3] + w[17])
                - 0.005786714 * (w[2] + w[18])
                - 0.002565016 * (w[1] + w[19])
                + 0.001273868 * (w[0] + w[20]);
        }
        self.model.process_frame(&mut self.wet, &input);
    }
    fn next(&mut self, q: &VecDeque<Frame>) -> f32 {
        // The model synthesizes the preceding 10 ms frame. Peek into the mixer's
        // 80 ms jitter reserve to align dry and wet without advancing the PCM clock.
        // On flush the end of the last window is zero padded.
        if self.index == N {
            if !self.primed {
                self.feed(q, 0);
                self.primed = true;
            }
            self.feed(q, N);
            self.index = 0;
        }
        let y = self.wet[self.index];
        self.index += 1;
        y
    }
}

// A smooth knee at -2.7 dBFS, with headroom for the AAC encoder.
fn limit(v: f32) -> f32 {
    let over = v.abs() - 24000.;
    if over <= 0. {
        v
    } else {
        v.signum() * (24000. + 7200. * over / (7200. + over))
    }
}

pub struct Voice {
    cfg: VoiceSettings,
    eq: [Equalizer; 2],
    noise: Option<Box<Noise>>,
    gate: Option<Gate>,
    comp: Option<Compressor>,
}
impl Voice {
    pub fn new(cfg: VoiceSettings) -> Self {
        Self {
            cfg,
            eq: std::array::from_fn(|_| Equalizer::new(cfg)),
            noise: None,
            gate: Gate::new(cfg),
            comp: Compressor::new(cfg),
        }
    }

    pub fn configure(&mut self, cfg: VoiceSettings) {
        if self.cfg == cfg {
            return;
        }
        if self.cfg.enabled != cfg.enabled
            || self.cfg.tone != cfg.tone
            || self.cfg.low_cut != cfg.low_cut
            || (self.cfg.noise == 0) != (cfg.noise == 0)
        {
            self.eq = std::array::from_fn(|_| Equalizer::new(cfg));
        }
        if cfg.wet() == 0. {
            self.noise = None
        }
        self.gate = Gate::new(cfg);
        self.comp = Compressor::new(cfg);
        self.cfg = cfg;
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.cfg);
    }

    pub fn next(&mut self, q: &mut VecDeque<Frame>, gain: u32) -> [i32; 2] {
        let cfg = self.cfg;
        if cfg.bypass() {
            return plain(q, gain);
        }
        let wet = cfg.wet();
        let signal = if wet > 0. {
            let denoised = self.noise.get_or_insert_with(Noise::new).next(q);
            let dry = mono(q.pop_front().unwrap_or_default());
            [dry + (denoised - dry) * wet; 2]
        } else {
            q.pop_front().unwrap_or_default().map(f32::from)
        };
        // RNNoise delivers identical L/R samples. In this case one EQ pass
        // suffices. Rebuild filter histories when crossing the mono boundary.
        let left = self.eq[0].tick(signal[0]);
        let sample = if wet > 0. {
            [left; 2]
        } else {
            [left, self.eq[1].tick(signal[1])]
        };
        let mut scale = gain as f32 * 0.01;
        if self.gate.is_some() || self.comp.is_some() {
            let mut peak = sample[0].abs().max(sample[1].abs());
            if let Some(g) = self.gate.as_mut() {
                let x = g.tick(peak);
                scale *= x;
                peak *= x;
            }
            if let Some(c) = self.comp.as_mut() {
                scale *= c.tick(peak);
            }
        }
        let finish = |s: f32| {
            let v = s * scale;
            (if cfg.limiter { limit(v) } else { v }).round() as i32
        };
        if wet > 0. {
            [finish(left); 2]
        } else {
            sample.map(finish)
        }
    }
}

fn plain(q: &mut VecDeque<Frame>, gain: u32) -> [i32; 2] {
    q.pop_front()
        .unwrap_or_default()
        .map(|s| s as i32 * gain as i32 / 100)
}

fn pcm(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

// Only slot 2 passes through Voice. The separate tracks and the mix receive
// the exact same processed samples, with no second pass through the model.
#[cfg(any(test, not(windows)))]
pub fn mix<'a>(
    inputs: impl Iterator<Item = (usize, &'a mut VecDeque<Frame>)>,
    tracks: &mut [Vec<i16>],
    levels: [u32; 3],
    mute: bool,
    mic: &mut Voice,
) {
    route(true, inputs, tracks, levels, mute, mic)
}
pub fn route<'a>(
    mix_track: bool,
    inputs: impl Iterator<Item = (usize, &'a mut VecDeque<Frame>)>,
    tracks: &mut [Vec<i16>],
    levels: [u32; 3],
    mute: bool,
    mic: &mut Voice,
) {
    if mix_track && inputs.size_hint() == (1, Some(1)) && tracks.len() == 2 {
        // Same routing as the one-encoder shortcut in the recording mixer.
        route_block::<false>(inputs, tracks, levels, mute, mic);
        let (mix, isolated) = tracks.split_at_mut(1);
        isolated[0].copy_from_slice(&mix[0]);
    } else if mix_track {
        route_block::<true>(inputs, tracks, levels, mute, mic)
    } else {
        route_block::<false>(inputs, tracks, levels, mute, mic)
    }
}
fn route_block<'a, const MIX: bool>(
    inputs: impl Iterator<Item = (usize, &'a mut VecDeque<Frame>)>,
    tracks: &mut [Vec<i16>],
    levels: [u32; 3],
    mute: bool,
    mic: &mut Voice,
) {
    let mut sum = [[0i32; 2]; 1024];
    for (i, (slot, q)) in inputs.enumerate() {
        let gain = levels[slot];
        let mut track = tracks.get_mut(i + usize::from(MIX));
        let count = q.len().min(sum.len());
        if gain == 0 || (slot == 2 && mute) {
            q.drain(..count);
            if let Some(t) = track {
                t.fill(0);
            }
            continue;
        }
        if slot != 2 || mic.cfg.bypass() {
            // With a unity gain and no mix, no summing, scaling or clipping is needed.
            if !MIX {
                let dest = track.unwrap();
                let (a, b) = q.as_slices();
                let n = a.len().min(count);
                let (one, two) = dest.split_at_mut(2 * n);
                for (src, dst) in [
                    (a[..n].as_flattened(), one),
                    (b[..count - n].as_flattened(), &mut two[..2 * (count - n)]),
                ] {
                    if gain == 100 {
                        dst.copy_from_slice(src);
                    } else {
                        for (s, d) in src.iter().zip(dst) {
                            *d = pcm(*s as i32 * gain as i32 / 100);
                        }
                    }
                }
                dest[2 * count..].fill(0);
                q.drain(..count);
                continue;
            }
            // Work with contiguous spans. Consume the deque only once per block.
            let (front, back) = q.as_slices();
            let mut t = 0;
            for span in [front, back] {
                let n = span.len().min(count - t);
                for (x, acc) in span[..n].iter().zip(&mut sum[t..t + n]) {
                    let v = x.map(|v| v as i32 * gain as i32 / 100);
                    if MIX {
                        acc[0] += v[0];
                        acc[1] += v[1];
                    }
                    if let Some(dest) = track.as_mut() {
                        dest[t * 2] = pcm(v[0]);
                        dest[t * 2 + 1] = pcm(v[1]);
                    }
                    t += 1;
                }
            }
            if let Some(dest) = track {
                dest[count * 2..].fill(0);
            }
            q.drain(..count);
        } else {
            for (t, acc) in sum.iter_mut().enumerate() {
                let v = mic.next(q, gain);
                if MIX {
                    acc[0] += v[0];
                    acc[1] += v[1];
                }
                if let Some(dest) = track.as_mut() {
                    dest[t * 2] = pcm(v[0]);
                    dest[t * 2 + 1] = pcm(v[1]);
                }
            }
        }
    }
    if !MIX {
        return;
    }
    for (out, frame) in tracks[0].chunks_exact_mut(2).zip(sum) {
        out.copy_from_slice(&frame.map(pcm));
    }
}

// Compare the same PCM both ways, with the same microphone level. No file is created.
pub fn wave(samples: &[Frame], cfg: VoiceSettings, gain: u32) -> Vec<u8> {
    let data_size = (samples.len() * 4) as u32;
    let mut out = Vec::with_capacity(data_size as usize + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(data_size + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&48000u32.to_le_bytes());
    out.extend_from_slice(&192000u32.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    let mut q = VecDeque::from(samples.to_vec());
    let mut voice = Voice::new(cfg);
    while !q.is_empty() {
        for channel in voice.next(&mut q, gain) {
            out.extend_from_slice(&pcm(channel).to_le_bytes());
        }
    }
    out
}

#[cfg(test)]
#[path = "voice/tests.rs"]
mod tests;
