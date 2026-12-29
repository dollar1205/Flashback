#[path = "../src/mkv.rs"]
mod mkv;
#[path = "../src/mp4.rs"]
mod mp4;
#[path = "../src/remux.rs"]
mod remux;
#[path = "../src/ring.rs"]
mod ring;
use ring::{Ring, Sample, HZ};
use std::process::Command;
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
