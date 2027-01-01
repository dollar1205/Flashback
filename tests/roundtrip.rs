#[allow(dead_code)]
#[path = "../src/container.rs"]
mod container;
#[path = "../src/mkv.rs"]
mod mkv;
#[path = "../src/mp4.rs"]
mod mp4;
#[path = "../src/remux.rs"]
mod remux;
#[path = "../src/ring.rs"]
mod ring;
#[allow(dead_code)]
#[path = "../src/spool.rs"]
mod spool;
use ring::{Ring, Sample, HZ};
use std::process::Command;
// Five contiguous, decodable pictures on a sparse presentation clock. No
// re-encoding or copying old compressed P frames into new time slots.
fn quiet_ends(dir: &std::path::Path, f: &mp4::Format, config: Vec<u8>, source: &[Sample]) {
    let frag = dir.join("fragment.mp4");
    let mut fw = mp4::fragment::Writer::create(&frag, f.clone(), config.clone()).unwrap();
    for p in source {
        fw.put(p).unwrap();
    }
    fw.finish().unwrap();
    let full = remux::duration(&frag).unwrap();
    assert!(full > HZ);
    let partial = dir.join("broken.fmp4.partial");
    let mut padded = std::fs::read(&frag).unwrap();
    padded.extend([0; 32]);
    std::fs::write(&partial, &padded).unwrap();
    assert_eq!(remux::duration(&partial).unwrap(), full);
    let restored = remux::export(&partial, &dir.join("tail.mp4"), 0, None).unwrap();
    assert_eq!(remux::duration(&restored).unwrap(), full);
    let at = padded.windows(4).position(|w| w == b"moof").unwrap();
    padded[at] = 0;
    std::fs::write(&partial, &padded).unwrap();
    assert!(remux::duration(&partial).is_err());
    std::fs::copy(&frag, &partial).unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&partial)
        .unwrap();
    file.set_len(file.metadata().unwrap().len() - 13).unwrap();
    drop(file);
    let recovered = remux::duration(&partial).unwrap();
    assert!(recovered > 0 && recovered < full);
    let saved = dir.join("recovered.mp4");
    remux::export(&partial, &saved, 0, None).unwrap();
    for path in [&frag, &saved] {
        assert!(Command::new("ffmpeg")
            .args(["-v", "error", "-xerror", "-i"])
            .arg(path)
            .args(["-map", "0", "-f", "null", "-"])
            .status()
            .unwrap()
            .success());
    }
    let end = 90_000;
    let base = source[0].pts;
    let dt = HZ / u64::from(f.fps);
    let stamps = [0, 28_800, 28_800 + dt, 28_800 + dt * 2, 57_600];
    let mut list = Vec::new();
    for (s, pts) in source.iter().filter(|s| s.track == 0).zip(stamps) {
        list.push(Sample { pts, ..s.clone() });
    }
    assert!(list[0].key && !list[4].key);
    list.extend(
        source
            .iter()
            .filter(|s| s.track != 0 && s.pts >= base && s.pts < base + end)
            .map(|s| Sample {
                pts: s.pts - base,
                ..s.clone()
            }),
    );
    list.sort_by_key(|s| (s.pts, s.track));
    let mut workers = vec![];
    let cache = spool::Spool::new(30, 64_000_000, &mut workers).unwrap();
    for p in &list {
        cache.tx_for_test(p);
    }
    for file in ["disk.mp4", "disk.mkv"] {
        let ready = cache.snapshot(end, 30).unwrap().resolve().unwrap();
        let mut w = container::Writer::create(&dir.join(file), f.clone(), config.clone()).unwrap();
        ready.export(&mut w, end, 30, vec![]).unwrap();
        w.finish().unwrap();
    }
    drop(cache);
    workers.pop().unwrap().join().unwrap();
    let mut m = mkv::Writer::create(&dir.join("hold.mkv"), f.clone(), config.clone()).unwrap();
    m.write_replay(list.clone(), end).unwrap();
    let mk = m.finish().unwrap();
    let mut p = mp4::Writer::create(&dir.join("hold.mp4"), f.clone(), config).unwrap();
    p.range(end, 30);
    for s in &list {
        p.put(s).unwrap();
    }
    p.finish().unwrap();
    remux::export(&mk, &dir.join("hold-remux.mp4"), 0, Some(end)).unwrap();
    remux::export(
        &dir.join("hold.mp4"),
        &dir.join("cut-hold.mp4"),
        HZ / 8,
        Some(end - HZ / 4),
    )
    .unwrap();
    assert_eq!(
        remux::duration(&dir.join("cut-hold.mp4")).unwrap(),
        end - HZ / 8 - HZ / 4
    );
    for path in [
        "hold.mp4",
        "hold.mkv",
        "hold-remux.mp4",
        "disk.mp4",
        "disk.mkv",
    ] {
        let duration = remux::duration(&dir.join(path)).unwrap();
        assert!(
            duration.abs_diff(end) <= 1028,
            "{path}: {duration} != {end}"
        );
        let result = Command::new("ffprobe")
            .current_dir(dir)
            .args([
                "-v",
                "error",
                "-show_packets",
                "-show_entries",
                "packet=stream_index,pts_time,duration_time",
                "-of",
                "json",
                path,
            ])
            .output()
            .unwrap();
        assert!(result.status.success());
        let meta: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let packets = meta["packets"].as_array().unwrap();
        let mut video = 0;
        let mut ends = vec![0.0; 1 + f.audio.len()];
        for p in packets {
            let i = p["stream_index"].as_u64().unwrap() as usize;
            let number = |field: &str| p[field].as_str().unwrap_or("0").parse::<f64>().unwrap();
            let start = number("pts_time");
            if i == 0 {
                assert!(
                    (start - stamps[video] as f64 / HZ as f64).abs() < 0.001,
                    "{path} {p}"
                );
                video += 1;
            }
            ends[i] = start + number("duration_time");
        }
        assert_eq!(video, 5);
        for (i, t) in ends.iter().enumerate() {
            assert!(
                (t - end as f64 / HZ as f64).abs() < if i == 0 { 0.001 } else { 0.025 },
                "{path}: {ends:?}"
            );
        }
        assert!(Command::new("ffmpeg")
            .current_dir(dir)
            .args(["-v", "error", "-xerror", "-i", path, "-map", "0", "-f", "null", "-"])
            .status()
            .unwrap()
            .success());
    }
}

fn run(codec: &str, seconds: u64, fps: u64, span: u32) {
    let dir = std::env::temp_dir().join(format!(
        "flashback-test-{}-{codec}-{span}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let hevc = codec == "hevc";
    let ff = |args: &[&str]| {
        assert!(Command::new("ffmpeg")
            .current_dir(&dir)
            .args(["-loglevel", "error", "-nostdin", "-y", "-xerror"])
            .args(args)
            .status()
            .unwrap()
            .success())
    };
    ff(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size=320x240:rate={fps}"),
        "-t",
        &seconds.to_string(),
        "-c:v",
        if hevc { "libx265" } else { "libx264" },
        "-bf",
        "0",
        "-threads",
        "2",
        "-g",
        &fps.to_string(),
        "-preset",
        "ultrafast",
        if hevc { "-x265-params" } else { "-x264-params" },
        if hevc {
            "aud=1:repeat-headers=1:pools=none:frame-threads=1:log-level=error"
        } else {
            "aud=1:repeat-headers=1"
        },
        "-f",
        codec,
        "in.bin",
    ]);
    ff(&[
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=420:duration={seconds}"),
        "-ar",
        "48000",
        "-ac",
        "2",
        "-c:a",
        "aac",
        "-f",
        "adts",
        "a.aac",
    ]);
    let a = std::fs::read(dir.join("a.aac")).unwrap();
    let mut ad = &a[..];
    let mut ai = 0;
    let v = std::fs::read(dir.join("in.bin")).unwrap();
    let mut frames = Vec::<Vec<u8>>::new();
    for nal in mp4::nals(&v) {
        if if hevc {
            (nal[0] >> 1) & 63 == 35
        } else {
            nal[0] & 31 == 9
        } {
            frames.push(vec![])
        }
        let frame = frames.last_mut().unwrap();
        frame.extend([0, 0, 0, 1]);
        frame.extend(nal);
    }
    assert_eq!(frames.len(), (seconds * fps) as usize);
    let mut params = mp4::Params::default();
    let mut buffer = Ring::new(span, 80_000_000);
    let f = mp4::Format {
        w: 320,
        h: 240,
        fps: fps as u32,
        hevc,
        av1: false,
        audio: if span >= 30 {
            vec!["Игра".into(), "Discord.exe".into(), "Микрофон".into()]
        } else if hevc {
            vec![
                "Микс".into(),
                "Игра".into(),
                "Discord.exe".into(),
                "Микрофон".into(),
            ]
        } else {
            vec!["Mix".into(), "Game".into()]
        },
        kbps: 128,
    };
    let mut writer = None;
    for (i, data) in frames.iter().enumerate() {
        let (key, raw) = params.decode(data, hevc).unwrap();
        let w = writer.get_or_insert_with(|| {
            mp4::Writer::create(
                &dir.join("full.mp4"),
                f.clone(),
                params.config(hevc).unwrap(),
            )
            .unwrap()
        });
        let pts = i as u64 * HZ / fps;
        let p = Sample {
            pts,
            track: 0,
            key,
            data: raw,
        };
        w.put(&p).unwrap();
        buffer.push(p);
        while ai < pts + HZ / fps {
            let len =
                (((ad[3] & 3) as usize) << 11) | ((ad[4] as usize) << 3) | ((ad[5] as usize) >> 5);
            for track in 1..=f.audio.len() {
                let p = Sample {
                    track,
                    pts: ai,
                    key: false,
                    data: ad[7..len].into(),
                };
                w.put(&p).unwrap();
                buffer.push(p)
            }
            ai += 1024;
            ad = &ad[len..];
        }
    }
    writer.unwrap().finish().unwrap();
    let saved = buffer.snapshot();
    if span == 2 {
        quiet_ends(&dir, &f, params.config(hevc).unwrap(), &saved);
    }
    let mut mat = mkv::Writer::create(
        &dir.join("record.mkv"),
        f.clone(),
        params.config(hevc).unwrap(),
    )
    .unwrap();
    mat.replay();
    for s in &saved {
        mat.put(s).unwrap();
    }
    let mk = mat.finish().unwrap();
    let dur = remux::duration(&mk).unwrap();
    assert!(dur >= span as u64 * HZ);
    let mp = remux::export(&mk, &dir.join("converted.mp4"), 0, None).unwrap();
    assert!(remux::duration(&mp).unwrap().abs_diff(dur) < 12);
    // The OS may have persisted complete clusters but no duration, cues or final rename.
    let partial = dir.join("interrupted.mkv.partial");
    {
        let mut crash = mkv::Writer::create(
            &dir.join("interrupted.mkv"),
            f.clone(),
            params.config(hevc).unwrap(),
        )
        .unwrap();
        for s in &saved {
            crash.put(s).unwrap();
        }
        // Drop without finish(), then tear the very last packet.
    }
    assert_eq!(remux::duration(&partial).unwrap(), 0);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&partial)
        .unwrap();
    let cut = file.metadata().unwrap().len() - 13;
    file.set_len(cut).unwrap();
    drop(file);
    let fixed = remux::export(&partial, &dir.join("interrupted.mp4"), 0, None).unwrap();
    assert!(remux::duration(&fixed).unwrap().abs_diff(dur) < HZ / 10);
    assert_eq!(std::fs::metadata(&partial).unwrap().len(), cut);
    ff(&["-i", "interrupted.mp4", "-map", "0", "-f", "null", "-"]);
    let truncated = dir.join("broken.mkv.partial");
    std::fs::copy(&mk, &truncated).unwrap();
    let f2 = std::fs::OpenOptions::new()
        .write(true)
        .open(&truncated)
        .unwrap();
    f2.set_len(f2.metadata().unwrap().len() * 3 / 4 + 13)
        .unwrap();
    drop(f2);
    remux::export(&truncated, &dir.join("rescued.mp4"), 0, None).unwrap();
    remux::export(&mp, &dir.join("short.mp4"), HZ / 3, Some(HZ + HZ / 3)).unwrap();
    for v in ["record.mkv", "converted.mp4", "short.mp4", "rescued.mp4"] {
        ff(&["-i", v, "-map", "0", "-f", "null", "-"]);
    }
    assert_eq!(remux::duration(&dir.join("short.mp4")).unwrap(), HZ);
    let hashes = |p: &str, stream: &str| {
        Command::new("ffprobe")
            .current_dir(&dir)
            .args([
                "-loglevel",
                "error",
                "-select_streams",
                stream,
                "-show_entries",
                "packet=data_hash",
                "-show_data_hash",
                "sha256",
                "-of",
                "csv=p=0",
                p,
            ])
            .output()
            .unwrap()
            .stdout
    };
    for id in 0..=f.audio.len() {
        let label = if id == 0 {
            "v:0".to_string()
        } else {
            format!("a:{}", id - 1)
        };
        let stream = label.as_str();
        let from = hashes("record.mkv", stream);
        assert!(from.len() > 100);
        assert_eq!(
            from,
            hashes("converted.mp4", stream),
            "packet hashes for {stream}"
        );
    }
    let tracks = f.audio.len();
    if span >= 30 {
        let end = seconds * HZ;
        for short in [5, 15] {
            let samples = buffer.last(end, short);
            let name = format!("last-{short}.mp4");
            let mut small =
                mp4::Writer::create(&dir.join(&name), f.clone(), params.config(hevc).unwrap())
                    .unwrap();
            small.range(end, short);
            assert!(samples[0].key && samples[0].track == 0);
            assert!(samples.len() < saved.len());
            for s in &samples {
                small.put(s).unwrap();
            }
            small.finish().unwrap();
            let t = remux::duration(&dir.join(&name)).unwrap();
            assert_eq!(t, short as u64 * HZ);
            ff(&["-i", &name, "-map", "0", "-f", "null", "-"]);
        }
    }
    let mut clip =
        mp4::Writer::create(&dir.join("clip.mp4"), f, params.config(hevc).unwrap()).unwrap();
    clip.range(seconds * HZ, span);
    for s in buffer.snapshot() {
        clip.put(&s).unwrap()
    }
    clip.finish().unwrap();
    for (file, low, high) in [
        ("full.mp4", seconds as f32 - 0.05, seconds as f32 + 0.1),
        ("clip.mp4", span as f32 - 0.001, span as f32 + 0.001),
    ] {
        ff(&["-i", file, "-map", "0", "-f", "null", "-"]);
        let probe = Command::new("ffprobe")
            .current_dir(&dir)
            .args([
                "-v",
                "error",
                "-show_streams",
                "-show_format",
                "-of",
                "json",
                file,
            ])
            .output()
            .unwrap();
        let j: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert_eq!(j["streams"].as_array().unwrap().len(), 1 + tracks);
        for stream in &j["streams"].as_array().unwrap()[1..] {
            assert_eq!(stream["codec_name"], "aac");
            let audio = stream["duration"].as_str().unwrap().parse::<f32>().unwrap();
            let video = j["streams"][0]["duration"]
                .as_str()
                .unwrap()
                .parse::<f32>()
                .unwrap();
            assert!(
                (audio - video).abs() < 0.05,
                "A/V length difference {audio} vs {video}"
            );
        }
        assert_eq!(j["streams"][0]["codec_name"], codec);
        assert_eq!(j["streams"][1]["codec_name"], "aac");
        let sec = j["format"]["duration"]
            .as_str()
            .unwrap()
            .parse::<f32>()
            .unwrap();
        println!("{codec} {file} {sec}s");
        assert!(sec >= low && sec <= high);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
#[ignore = "requires ffmpeg + ffprobe"]
fn avc() {
    run("h264", 5, 30, 2)
}
#[test]
#[ignore = "requires ffmpeg + ffprobe"]
fn hevc() {
    run("hevc", 5, 30, 2)
}

#[test]
#[ignore = "requires ffmpeg + ffprobe"]
fn replay_30s_60fps() {
    run("h264", 37, 60, 30)
}
#[path = "../src/av1.rs"]
mod av1;
#[test]
#[ignore = "requires FFmpeg with libaom"]
fn av1_containers() {
    let dir = std::env::temp_dir().join(format!("av1-fb-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str]| {
        assert!(Command::new("ffmpeg")
            .current_dir(&dir)
            .args(["-v", "error", "-xerror", "-y"])
            .args(args)
            .status()
            .unwrap()
            .success())
    };
    run(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=24",
        "-t",
        "2",
        "-c:v",
        "libaom-av1",
        "-cpu-used",
        "8",
        "-threads",
        "2",
        "-g",
        "24",
        "-lag-in-frames",
        "0",
        "-f",
        "ivf",
        "test.ivf",
    ]);
    let bytes = std::fs::read(dir.join("test.ivf")).unwrap();
    let mut rest = &bytes[32..];
    let mut av = av1::Av1::default();
    let mut frames = vec![];
    while rest.len() >= 12 {
        let n = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let (key, packet) = av.decode(&rest[12..12 + n]).unwrap();
        frames.push(Sample {
            pts: frames.len() as u64 * 2000,
            track: 0,
            key,
            data: packet,
        });
        rest = &rest[12 + n..];
    }
    assert!(frames[0].key && frames[24].key);
    let f = mp4::Format {
        w: 320,
        h: 240,
        hevc: false,
        av1: true,
        fps: 24,
        audio: vec![],
        kbps: 192,
    };
    quiet_ends(&dir, &f, av.config().unwrap(), &frames);
    let mut w = mkv::Writer::create(&dir.join("a.mkv"), f, av.config().unwrap()).unwrap();
    for p in frames {
        w.put(&p).unwrap();
    }
    let input = w.finish().unwrap();
    remux::export(&input, &dir.join("a.mp4"), 3000, None).unwrap();
    for path in ["a.mkv", "a.mp4"] {
        run(&["-i", path, "-f", "null", "-"]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "accelerated clock, not a real-time soak"]
fn day_of_packet_timestamps() {
    // Reuse payloads. This checks GOP and time arithmetic only.
    let video: std::sync::Arc<[u8]> = vec![7; 33333].into();
    let audio: std::sync::Arc<[u8]> = vec![9; 512].into();
    let mut ring = Ring::new(30, 80_000_000);
    let mut tick = 0;
    for frame in 0..60 * 24 * 3600u64 {
        let t = frame * 800;
        ring.push(Sample {
            track: 0,
            pts: t,
            data: video.clone(),
            key: frame % 60 == 0,
        });
        while tick < t + 800 {
            ring.push(Sample {
                track: 1,
                pts: tick,
                data: audio.clone(),
                key: false,
            });
            tick += 1024;
        }
        if frame % 216000 == 215999 {
            let snap = ring.snapshot();
            assert!(ring.bytes() <= 80_000_000);
            assert!(
                snap[0].key
                    && snap[0].track == 0
                    && (30 * HZ..=31 * HZ).contains(&(t - snap[0].pts))
            );
            assert!(snap.len() < 3400);
        }
    }
    drop(ring);
    assert_eq!(std::sync::Arc::strong_count(&video), 1);
    assert_eq!(std::sync::Arc::strong_count(&audio), 1);
}

#[test]
fn replay_starts_at_next_in_range_key_for_ram_and_disk() {
    let dir = std::env::temp_dir().join(format!("fb-align-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = mp4::Format {
        w: 320,
        h: 240,
        fps: 30,
        av1: false,
        hevc: false,
        kbps: 128,
        audio: vec![],
    };
    let mut workers = vec![];
    let cache = spool::Spool::new(5, 8000000, &mut workers).unwrap();
    let mut ring = Ring::new(5, 8000000);
    for i in 0..270 {
        let s = Sample {
            pts: i * 1600,
            track: 0,
            key: i % 150 == 0,
            data: std::sync::Arc::from([1]),
        };
        cache.tx_for_test(&s);
        ring.push(s);
    }
    let end = 9 * HZ;
    // Synchronize this synthetic burst before testing the nonblocking hotkey.
    for _ in 0..1000 {
        if cache.bytes() == 270 * 15 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let ready = cache.snapshot(end, 5).unwrap().resolve().unwrap();
    drop(cache);
    workers.pop().unwrap().join().unwrap();
    for (name, src) in [("memory.mkv", None), ("disk.mkv", Some(ready))] {
        let mut w = container::Writer::create(&dir.join(name), f.clone(), vec![1]).unwrap();
        if let Some(snapshot) = src {
            snapshot.export(&mut w, end, 5, vec![]).unwrap()
        } else {
            w.replay(ring.last(end, 5), end, 5).unwrap()
        }
        if let container::Writer::Mkv(m) = &w {
            assert_eq!(m.clip_ticks(), 4 * HZ);
        }
        assert_eq!(remux::duration(&w.finish().unwrap()).unwrap(), 4 * HZ);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
