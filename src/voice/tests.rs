use super::*;
use std::time::Instant;

fn db(x: f64) -> f64 {
    20. * x.log10()
}
fn rms(s: &[Frame]) -> f64 {
    (s.iter().map(|f| (f[0] as f64).powi(2)).sum::<f64>() / s.len() as f64).sqrt()
}
fn render(s: &[Frame], cfg: VoiceSettings, level: u32) -> Vec<Frame> {
    let b = wave(s, cfg, level);
    assert_eq!(&b[..4], b"RIFF");
    assert_eq!(b.len(), 44 + s.len() * 4);
    assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 48000);
    assert_eq!(
        u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize,
        s.len() * 4
    );
    b[44..]
        .chunks_exact(4)
        .map(|f| {
            [
                i16::from_le_bytes([f[0], f[1]]),
                i16::from_le_bytes([f[2], f[3]]),
            ]
        })
        .collect()
}
fn sine(f: f32) -> Vec<Frame> {
    (0..14400)
        .map(|t| [(5000. * (TAU * f * t as f32 / RATE).sin()) as i16; 2])
        .collect()
}
fn bed(n: usize) -> Vec<Frame> {
    let mut seed = 1u32;
    (0..n)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            [((seed >> 16) as i16) / 24; 2]
        })
        .collect()
}

#[test]
fn bypass_is_original_stereo_and_level() {
    let raw = [[1200, -3210], [-32768, 32767], [17, -13], [0, 0]];
    let off = VoiceSettings {
        enabled: false,
        ..Default::default()
    };
    assert_eq!(render(&raw, off, 100), raw);
    assert_eq!(render(&raw, off, 85)[2], [14, -11]);
    let all_off = VoiceSettings {
        enabled: true,
        noise: 0,
        tone: 0,
        low_cut: false,
        limiter: false,
        ..Default::default()
    };
    assert_eq!(render(&raw, all_off, 100), raw);
    let soft = VoiceSettings {
        limiter: true,
        ..all_off
    };
    let x = render(&raw, soft, 200);
    assert_eq!(x[0], [2400, -6420]);
    assert!(x[1][1] > 24000 && x[1][1] < 31200 && x[1][0] > -31200);
}

#[test]
fn tone_and_bass_cut() {
    for (hz, min, max) in [(30., -19., -16.), (380., -3.7, -3.4), (3200., 1.8, 2.1)] {
        let raw = sine(hz);
        let out = render(
            &raw,
            VoiceSettings {
                noise: 0,
                ..Default::default()
            },
            100,
        );
        let gain = db(rms(&out[4800..]) / rms(&raw[4800..]));
        println!("{hz} Hz {gain:.2} dB");
        assert!((min..max).contains(&gain));
    }
}

#[test]
fn reduces_stationary_noise_and_flushes_end() {
    let raw = bed(48131);
    let start = Instant::now();
    let out = render(&raw, VoiceSettings::default(), 100);
    let gain = db(rms(&out[12000..]) / rms(&raw[12000..]));
    println!(
        "1s noise, default preset {gain:.2} dB in {:?}",
        start.elapsed()
    );
    assert!(gain < -6.);
    let strong = VoiceSettings {
        noise: 3,
        ..Default::default()
    };
    let full = render(&raw, strong, 100);
    println!(
        "strong {:.2} dB",
        db(rms(&full[12000..]) / rms(&raw[12000..]))
    );
    assert!(rms(&full[12000..]) < rms(&out[12000..]));
    assert_eq!(render(&vec![[0; 2]; 960], strong, 100), vec![[0; 2]; 960]);
}

#[test]
fn mixer_matches_preview_across_frame_sizes_and_preserves_apps() {
    let raw = bed(5120);
    let cfg = VoiceSettings::default();
    let out = render(&raw, cfg, 85);
    let mut mic = Voice::new(cfg);
    let mut tracks = vec![vec![0; 2048]; 4];
    let mut q: VecDeque<_> = raw.into();
    for block in 0..5 {
        let mut game = VecDeque::from(vec![[200, -200]; 1024]);
        let mut chat = VecDeque::from(vec![[-60, 90]; 1024]);
        mix(
            [(0, &mut game), (1, &mut chat), (2, &mut q)].into_iter(),
            &mut tracks,
            [100, 50, 85],
            false,
            &mut mic,
        );
        for i in 0..1024 {
            assert_eq!(tracks[1][i * 2..i * 2 + 2], [200, -200]);
            assert_eq!(tracks[2][i * 2..i * 2 + 2], [-30, 45]);
            let s = out[block * 1024 + i];
            assert_eq!(tracks[3][i * 2..i * 2 + 2], s);
            assert_eq!(tracks[0][i * 2..i * 2 + 2], [s[0] + 170, s[1] - 155]);
        }
        assert_eq!(q.len(), (4 - block) * 1024);
    }
    mic.reset();
    let mut hot = VecDeque::from(vec![[10000; 2]; 2048]);
    for mute in [true, false] {
        mix(
            [(2, &mut hot)].into_iter(),
            &mut tracks[..2],
            [100, 50, if mute { 85 } else { 0 }],
            mute,
            &mut mic,
        );
        assert!(tracks[..2].iter().flatten().all(|s| *s == 0));
        assert!(mic.noise.is_none());
    }
    assert!(hot.is_empty());
    mic.configure(VoiceSettings {
        enabled: false,
        ..cfg
    });
    let mut fresh = VecDeque::from(vec![[150, 200]; 1024]);
    mix(
        [(2, &mut fresh)].into_iter(),
        &mut tracks[..1],
        [100; 3],
        false,
        &mut mic,
    );
    assert_eq!(tracks[0][0..2], [150, 200]);
}

// Synthesize the test fixture locally. Never requires access to a microphone.
#[test]
#[ignore = "optional speech fixture from FFmpeg flite"]
fn speech_latency() {
    let result=std::process::Command::new("ffmpeg").args([
        "-loglevel","error","-nostdin","-f","lavfi","-i",
        "flite=text='Testing the microphone on a video clip. Three two one. The quick brown fox jumps over the lazy dog.':voice=slt",
        "-ar","48000","-ac","1","-f","s16le","pipe:1"
    ]).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let input = result.stdout;
    let signal: Vec<_> = input
        .chunks_exact(2)
        .map(|b| [i16::from_le_bytes([b[0], b[1]]); 2])
        .collect();
    assert!(signal.len() > 48000);
    let start = Instant::now();
    let processed = render(
        &signal,
        VoiceSettings {
            noise: 3,
            ..Default::default()
        },
        100,
    );
    let elapsed = start.elapsed();
    let corr = |lag: isize| -> f64 {
        let mut sum = 0.;
        for i in (500..signal.len() - 500).step_by(5) {
            sum += signal[i][0] as f64 * processed[(i as isize + lag) as usize][0] as f64;
        }
        sum
    };
    let best = (-495..=495)
        .map(|lag| (lag, corr(lag)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    println!("strong mode {:.2}s voice, processing {:?}, RMS change {:.2} dB, peak correlation lag {} samples",
        signal.len() as f32/RATE,elapsed,db(rms(&processed)/rms(&signal)),best.0);
    assert!(best.0.abs() < 48);
    assert!(rms(&processed) > rms(&signal) * 0.25);

    // Add a steady low-frequency background beneath the words, with pauses at both ends.
    let mut noisy = bed(signal.len() + 96000);
    let mut lp = 0.;
    for (i, frame) in noisy.iter_mut().enumerate() {
        lp = 0.93 * lp + 0.07 * frame[0] as f32;
        let clean = i
            .checked_sub(48000)
            .and_then(|n| signal.get(n))
            .copied()
            .unwrap_or_default();
        *frame = clean.map(|v| v.saturating_add(lp as i16));
    }
    let filtered = render(&noisy, VoiceSettings::default(), 100);
    let start = db(rms(&filtered[12000..42000]) / rms(&noisy[12000..42000]));
    let end = db(rms(&filtered[filtered.len() - 32000..]) / rms(&noisy[noisy.len() - 32000..]));
    let spoken = db(rms(&filtered[48000..48000 + signal.len()]) / rms(&signal));
    println!("speech with fan, default preset: before speech {start:.2} dB, after {end:.2} dB, spoken interval {spoken:.2} dB");
    assert!(start < -5. && end < -5. && spoken.abs() < 4.);
}

#[test]
fn live_reconfiguration_does_not_carry_old_voice_into_silence() {
    let cfg = VoiceSettings::default();
    let mut mic = Voice::new(cfg);
    let mut q: VecDeque<_> = sine(900.).into();
    for _ in 0..997 {
        mic.next(&mut q, 100);
    }
    assert!(mic.noise.is_some());
    mic.configure(VoiceSettings {
        noise: 0,
        tone: 0,
        low_cut: false,
        limiter: false,
        ..cfg
    });
    assert!(mic.noise.is_none());
    let first = *q.front().unwrap();
    assert_eq!(mic.next(&mut q, 100), first.map(i32::from));
    mic.configure(cfg);
    for _ in 0..1327 {
        mic.next(&mut q, 100);
    }
    mic.reset();
    let mut silence = VecDeque::from(vec![[0i16; 2]; 3021]);
    while !silence.is_empty() {
        assert_eq!(mic.next(&mut silence, 100), [0, 0]);
    }
}
#[test]
fn gate_and_compressor() {
    let raw = VoiceSettings {
        low_cut: false,
        noise: 0,
        tone: 0,
        limiter: false,
        ..Default::default()
    };
    let gate = VoiceSettings {
        gate: true,
        gate_db: 40,
        ..raw
    };
    let mut s = vec![[100; 2]; 8000];
    s.extend(vec![[5000; 2]; 8000]);
    s.extend(vec![[90; 2]; 32000]);
    let y = render(&s, gate, 100);
    assert_eq!(y[7950][0], 0);
    assert!(y[8500][0] > 4990);
    assert!(y[47999][0] < 2);
    let c = VoiceSettings {
        compressor: true,
        threshold: 20,
        ratio: 40,
        attack: 3,
        release: 60,
        makeup: 0,
        ..raw
    };
    let y = render(&vec![[32767, -32767]; 9600], c, 100);
    assert!(y[0][0] > 32000);
    assert!((5800..5900).contains(&y[9500][0]));
    assert_eq!(y[9500][0], -y[9500][1]);
    assert!(render(&[[100; 2]], VoiceSettings { makeup: 6, ..c }, 100)[0][0] >= 199);
    for i in 0..5 {
        let cfg = VoiceSettings::preset(i);
        assert!(cfg.valid());
        assert_ne!(cfg.name(), "Свой");
    }
}

#[test]
fn disabled_filters_release_state() {
    let mut cfg = VoiceSettings::preset(2);
    let mut v = Voice::new(cfg);
    let mut pcm = VecDeque::from(bed(1024));
    v.next(&mut pcm, 100);
    assert!(v.noise.is_some() && v.gate.is_some() && v.comp.is_some());
    cfg.enabled = false;
    v.configure(cfg);
    assert!(v.noise.is_none() && v.gate.is_none() && v.comp.is_none());
    assert!(v
        .eq
        .iter()
        .all(|e| e.bells.is_none() && e.high_pass.is_none()));
    let raw = pcm[0];
    assert_eq!(v.next(&mut pcm, 100), raw.map(i32::from));
    assert!(v.noise.is_none());
}

#[test]
fn wrapped_pcm_and_short_source() {
    let mut q = VecDeque::with_capacity(1024);
    q.extend([[120, -240]; 1000]);
    q.drain(..930);
    q.extend([[300, -400]; 800]);
    assert!(!q.as_slices().1.is_empty());
    let mut tracks = vec![vec![44; 2048]; 2];
    let mut mic = Voice::new(VoiceSettings::preset(4));
    mix(
        [(2, &mut q)].into_iter(),
        &mut tracks,
        [50; 3],
        false,
        &mut mic,
    );
    assert_eq!(tracks[0], tracks[1]);
    assert_eq!(&tracks[0][138..142], &[60, -120, 150, -200]);
    assert!(tracks[0][1740..].iter().all(|v| *v == 0));
    assert!(q.is_empty());
}

#[test]
fn isolated_three_sources_match_combined_export() {
    let mut mic = Voice::new(VoiceSettings {
        enabled: false,
        ..Default::default()
    });
    let input = [
        VecDeque::from(vec![[120, -9]; 1024]),
        VecDeque::from(vec![[200, -300]; 991]),
        VecDeque::from(vec![[77, -20]; 1024]),
    ];
    for muted in [false, true] {
        let mut sources = input.clone();
        let mut with_mix = vec![vec![0; 2048]; 4];
        route(
            true,
            sources.iter_mut().enumerate(),
            &mut with_mix,
            [100, 50, 100],
            muted,
            &mut mic,
        );
        let mut sources = input.clone();
        let mut solo = vec![vec![111; 2048]; 3];
        route(
            false,
            sources.iter_mut().enumerate(),
            &mut solo,
            [100, 50, 100],
            muted,
            &mut mic,
        );
        assert_eq!(with_mix[1..], solo);
        assert_eq!(&solo[0][..2], &[120, -9]);
        assert_eq!(&solo[1][..2], &[100, -150]);
        assert_eq!(solo[2][0], if muted { 0 } else { 77 });
        assert_eq!(solo[1][2047], 0);
        assert!(sources.iter().all(|s| s.is_empty()));
    }
}

#[test]
fn one_pcm_source_uses_identical_data_for_mix_and_solo() {
    let mut mic = Voice::new(VoiceSettings {
        enabled: false,
        ..Default::default()
    });
    for gain in [0, 85, 100, 200] {
        let mut q = VecDeque::from(vec![[30000, -23000]; 1001]);
        let mut tracks = vec![vec![0; 2048]; 2];
        route(
            true,
            [(0, &mut q)].into_iter(),
            &mut tracks,
            [gain; 3],
            false,
            &mut mic,
        );
        assert_eq!(tracks[0], tracks[1]);
        assert_eq!(tracks[0][0], pcm(30000 * gain as i32 / 100));
        assert_eq!(tracks[0][1], pcm(-23000 * gain as i32 / 100));
        assert_eq!(tracks[0][2047], 0);
    }
}
