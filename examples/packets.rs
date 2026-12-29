#![allow(dead_code)]
#[path = "../src/mp4.rs"]
mod mp4;
#[path = "../src/ring.rs"]
mod ring;
use std::{hint::black_box, sync::Arc, time::Instant};
fn main() {
    let mut params = mp4::Params::default();
    let mut r = ring::Ring::new(30, 80_000_000);
    let mut src = vec![0x49; 33333];
    // Deterministic payload without accidental Annex B prefixes. This is
    // deliberately a parser throughput test, not a valid decodable video.
    if std::env::args().nth(1).as_deref() == Some("mixed") {
        let mut x = 13u32;
        for b in &mut src {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = ((x >> 24) as u8).max(1);
        }
    }
    src[..5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
    let start = Instant::now();
    for i in 0..7200 {
        src[4] = if i % 60 == 0 { 0x65 } else { 0x41 };
        let (key, buf) = params.decode(black_box(&src), false).unwrap();
        #[allow(clippy::useless_conversion)]
        let data: Arc<[u8]> = buf.into();
        r.push(ring::Sample {
            track: 0,
            pts: i * 800,
            key,
            data,
        });
    }
    let elapsed = start.elapsed().as_micros();
    let then = Instant::now();
    for _ in 0..200 {
        black_box(r.snapshot());
    }
    println!("{} {} {}", elapsed, then.elapsed().as_micros(), r.bytes())
}
