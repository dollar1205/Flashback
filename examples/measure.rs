#![allow(dead_code)]
#[path = "../src/mkv.rs"]
mod mkv;
#[path = "../src/mp4.rs"]
mod mp4;
#[path = "../src/ring.rs"]
mod ring;
#[path = "../src/voice.rs"]
mod voice;
use ring::*;
use std::{sync::Arc, time::Instant};
fn main() {
    let what = std::env::args().nth(1).unwrap();
    let start = Instant::now();
    if what == "ring" || what == "mkv" {
        let mut r = Ring::new(30, 80000000);
        let mut a = 0;
        for i in 0..3600 {
            let t = i * 800;
            r.push(Sample {
                pts: t,
                track: 0,
                key: i % 60 == 0,
                data: Arc::from(vec![1; 33333]),
            });
            while a < t + 800 {
                r.push(Sample {
                    pts: a,
                    track: 1,
                    key: true,
                    data: vec![2; 512].into(),
                });
                a += 1024;
            }
        }
        let then = Instant::now();
        let s = r.snapshot();
        let snap = then.elapsed();
        let file = std::env::temp_dir().join(format!("bench-{}.mp4", std::process::id()));
        let fmt = mp4::Format {
            w: 1920,
            h: 1080,
            hevc: false,
            av1: false,
            fps: 60,
            audio: vec!["Mix".into()],
            kbps: 192,
        };
        let now = Instant::now();
        if what == "mkv" {
            let file = file.with_extension("mkv");
            let mut w = mkv::Writer::create(&file, fmt, vec![1; 40]).unwrap();
            w.replay();
            for p in &s {
                w.put(p).unwrap();
            }
            w.finish().unwrap();
            println!(
                "{} {} {} {}",
                r.bytes(),
                snap.as_micros(),
                now.elapsed().as_micros(),
                s.len()
            );
            std::fs::remove_file(file).unwrap();
            return;
        }
        let mut writer = mp4::Writer::create(&file, fmt, vec![1; 40]).unwrap();
        writer.range(60 * HZ, 30);
        for p in &s {
            writer.put(p).unwrap();
        }
        writer.finish().unwrap();
        println!(
            "{} {} {} {}",
            r.bytes(),
            snap.as_micros(),
            now.elapsed().as_micros(),
            s.len()
        );
        std::fs::remove_file(file).unwrap();
    } else {
        let mut cfg = voice::VoiceSettings::default();
        cfg.enabled = what != "off";
        if what == "dynamics" {
            cfg = voice::VoiceSettings::preset(2);
        }
        let mut m = voice::Voice::new(cfg);
        let mut q = std::collections::VecDeque::with_capacity(4096);
        let mut tracks = vec![vec![0; 2048]; 2];
        let mut x = 1u32;
        for _ in 0..1407 {
            while q.len() < 3072 {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                q.push_back([(x as i16) / 16; 2]);
            }
            voice::route(
                true,
                [(2, &mut q)].into_iter(),
                &mut tracks,
                [85; 3],
                false,
                &mut m,
            );
            std::hint::black_box(&tracks);
        }
        println!("{}", start.elapsed().as_micros());
    }
}
