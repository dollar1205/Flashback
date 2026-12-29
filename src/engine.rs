use crate::{
    audio::Mixer,
    cadence::{economical, Cadence, Submit},
    config::Settings,
    container::Writer,
    mp4::Format,
    ring::{Ring, Sample, HZ},
    video::Camera,
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc::{channel, sync_channel, Receiver, Sender, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{Media::MediaFoundation::*, System::WinRT::*};
use windows_sys::Win32::{
    Foundation::*,
    System::{SystemInformation::GetLocalTime, Threading::*},
    UI::WindowsAndMessaging::PostMessageW,
};

pub const UPDATE: u32 = 0x8000 + 22;
pub use crate::config::Mode;
pub enum Cmd {
    Replay,
    Economy {
        enabled: bool,
        game: bool,
        adaptive: crate::cadence::Adaptive,
    },
    Record,
    Clip(Option<u32>),
    Mute,
    Mix([u32; 3], crate::voice::VoiceSettings),
    Suspend,
    Quit,
}
pub enum Notice {
    State(Mode),
    Info(String),
    Error(String),
}
#[derive(Clone)]
struct Pipe {
    tx: Sender<Notice>,
    window: usize,
    bytes: Arc<AtomicUsize>,
    saving: Arc<AtomicBool>,
    metrics: bool,
    telemetry: Arc<crate::diagnostics::Telemetry>,
}
impl Pipe {
    fn send(&self, n: Notice) {
        if self.tx.send(n).is_ok() {
            unsafe {
                PostMessageW(self.window as HWND, UPDATE, 0, 0);
            }
        }
    }
    fn err(&self, msg: impl ToString) {
        self.send(Notice::Error(msg.to_string()));
    }
    fn info(&self, msg: impl ToString) {
        self.send(Notice::Info(msg.to_string()));
    }
    fn saved(&self, r: std::io::Result<PathBuf>) {
        match r {
            Ok(p) => self.info(format!(
                "Сохранено · {}",
                p.file_name().unwrap_or_default().to_string_lossy()
            )),
            Err(e) => self.err(format!("Ошибка сохранения · {e}")),
        }
    }
}
pub struct Controller {
    tx: Option<Sender<Cmd>>,
    pipe: Pipe,
    pub rx: Receiver<Notice>,
    pub bytes: Arc<AtomicUsize>,
    pub telemetry: Arc<crate::diagnostics::Telemetry>,
    worker: Option<JoinHandle<()>>,
}
impl Controller {
    pub fn new(window: HWND) -> Self {
        let (notify, mail) = channel();
        let bytes = Arc::new(AtomicUsize::new(0));
        let telemetry = Arc::<crate::diagnostics::Telemetry>::default();
        let pipe = Pipe {
            telemetry: telemetry.clone(),
            window: window as usize,
            tx: notify,
            bytes: bytes.clone(),
            saving: Arc::new(AtomicBool::new(false)),
            metrics: std::env::args_os().any(|v| v == "--metrics"),
        };
        Self {
            tx: None,
            pipe,
            rx: mail,
            bytes,
            telemetry,
            worker: None,
        }
    }
    // No capture thread, COM apartment or waitable timer in the idle tray.
    // A session ends only after all outstanding writers have flushed.
    pub fn start(&mut self, cfg: Settings, buffer: bool) -> Result<(), String> {
        if self.worker.is_some() {
            return Err("Завершается предыдущая запись.".into());
        }
        let (tx, rx) = channel();
        let pipe = self.pipe.clone();
        self.worker = Some(
            thread::Builder::new()
                .name("capture".into())
                .spawn(move || {
                    let mut files = Vec::new();
                    let result = capture(cfg, buffer, &rx, &pipe, &mut files);
                    pipe.bytes.store(0, Relaxed);
                    for f in files {
                        let _ = f.join();
                    }
                    pipe.send(Notice::State(Mode::default()));
                    if let Err(e) = result {
                        pipe.err(e);
                    }
                })
                .map_err(|e| e.to_string())?,
        );
        self.tx = Some(tx);
        Ok(())
    }
    pub fn send(&self, cmd: Cmd) -> Result<(), ()> {
        self.tx.as_ref().ok_or(())?.send(cmd).map_err(|_| ())
    }
    pub fn finished(&mut self) {
        self.tx = None;
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
    pub fn shutdown(&mut self) {
        let _ = self.send(Cmd::Quit);
        self.finished();
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn filename(cfg: &Settings, clip: bool) -> PathBuf {
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) }
    let prefix = if clip { "Clip" } else { "Rec" };
    let name = format!(
        "{prefix}_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}_{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    );
    let dir = if cfg.organize {
        cfg.folder
            .join(format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay))
            .join(crate::clips::bucket(cfg.game_exe()))
    } else {
        cfg.folder.clone()
    };
    dir.join(name)
        .with_extension(if cfg.mkv { "mkv" } else { "mp4" })
}
struct Disk {
    tx: SyncSender<Sample>,
}
fn disk_start(
    pipe: &Pipe,
    path: PathBuf,
    organized: bool,
    f: Format,
    header: Vec<u8>,
    files: &mut Vec<JoinHandle<()>>,
) -> Result<Disk, String> {
    if let Some(parent) = path.parent() {
        (if organized {
            crate::clips::ensure_folder(parent)
        } else {
            std::fs::create_dir_all(parent)
        })
        .map_err(|e| format!("Папка записи · {e}"))?;
    }
    let mut writer =
        Writer::create(&path, f, header).map_err(|e| format!("Не удалось начать запись · {e}"))?;
    let (tx, rx) = sync_channel::<Sample>(128);
    let report = pipe.clone();
    files.push(thread::spawn(move || {
        while let Ok(packet) = rx.recv() {
            if let Err(e) = writer.put(&packet) {
                report.err(format!("Ошибка диска · {e}"));
                return;
            }
        }
        report.saved(writer.finish());
    }));
    Ok(Disk { tx })
}
// Diagnostics are opt-in. A session summary and one line per completed
// replay, never a file write per frame. Do not log program names or filenames.
fn metrics(line: String) {
    use std::io::Write;
    let dir = crate::config::app_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("metrics.log"))
    {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = writeln!(f, "{time} {line}");
    }
}
struct Pending {
    requested: Instant,
    samples: Vec<Sample>,
    until: u64,
    seconds: u32,
    header: Vec<u8>,
    organized: bool,
    path: PathBuf,
}
impl Pending {
    fn audio(&mut self, p: &Sample) {
        if p.track != 0 && p.pts < self.until {
            self.samples.push(p.clone());
        }
    }
    fn write(self, pipe: &Pipe, f: &Format, files: &mut Vec<JoinHandle<()>>) {
        let p = pipe.clone();
        let fmt = f.clone();
        p.saving.store(true, Relaxed);
        files.push(thread::spawn(move || {
            let r = (|| {
                if let Some(parent) = self.path.parent() {
                    if self.organized {
                        crate::clips::ensure_folder(parent)?;
                    } else {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                let mut w = Writer::create(&self.path, fmt, self.header)?;
                w.replay(self.samples, self.until, self.seconds)?;
                w.finish()
            })();
            {
                let elapsed = self.requested.elapsed();
                if r.is_ok() {
                    p.telemetry.report.lock().unwrap().save_ms = Some(elapsed.as_millis() as u64);
                }
                if p.metrics {
                    metrics(format!(
                        "clip ok={} elapsed_us={}",
                        r.is_ok(),
                        elapsed.as_micros()
                    ));
                }
            }
            p.saving.store(false, Relaxed);
            p.saved(r)
        }));
    }
}
struct Runtime {
    timer: HANDLE,
    mf: bool,
}
impl Runtime {
    fn new(audio: bool) -> Result<Self, String> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED).map_err(|e| e.to_string())?;
            if audio {
                if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                    RoUninitialize();
                    return Err(e.to_string());
                }
            }
            let timer = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            Ok(Self { timer, mf: audio })
        }
    }
    fn wait(&self, d: Duration) {
        unsafe {
            if d.is_zero() {
                return;
            }
            let ticks = -((d.as_nanos() / 100).max(1) as i64);
            if !self.timer.is_null()
                && SetWaitableTimer(self.timer, &ticks, 0, None, std::ptr::null(), 0) != 0
            {
                WaitForSingleObject(self.timer, 250);
            } else {
                thread::sleep(d)
            }
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            if !self.timer.is_null() {
                CloseHandle(self.timer);
            }
            if self.mf {
                let _ = MFShutdown();
            }
            RoUninitialize();
        }
    }
}
struct Sink<'a> {
    ring: Option<Ring>,
    disk: Option<Disk>,
    pending: Option<Pending>,
    pipe: &'a Pipe,
    counts: Option<[u64; 3]>,
}
impl Sink<'_> {
    fn emit(&mut self, p: Sample) -> Result<(), String> {
        if let Some(c) = &mut self.counts {
            if p.track == 0 {
                c[0] += 1;
                c[1] = p.pts;
            } else if p.track == 1 {
                c[2] = p.pts + 1024;
            }
        }
        if let Some(c) = self.pending.as_mut() {
            c.audio(&p)
        }
        // Ownership moves straight to the writer in record-only sessions.
        if let Some(d) = &self.disk {
            let send = |packet| {
                d.tx.try_send(packet).map_err(|_| {
                    "Запись остановлена. Проверьте свободное место и скорость диска.".to_string()
                })
            };
            if self.ring.is_none() {
                return send(p);
            }
            send(p.clone())?;
        }
        if let Some(r) = &mut self.ring {
            r.push(p);
            self.pipe.bytes.store(r.bytes(), Relaxed);
        }
        Ok(())
    }
}
fn capture(
    mut cfg: Settings,
    buffer: bool,
    rx: &Receiver<Cmd>,
    pipe: &Pipe,
    files: &mut Vec<JoinHandle<()>>,
) -> Result<(), String> {
    *pipe.telemetry.report.lock().unwrap() = Default::default();
    cfg.validate()?;
    let runtime = Runtime::new(cfg.tracks() != 0)?;
    let mut cam = Camera::start(&cfg)?;
    cfg.fps = cam.fps;
    if cam.refresh_unknown {
        pipe.info("Частота монитора недоступна. Используется 60 FPS.");
    }
    let mut mixer = Mixer::open(&cfg, cam.audio_pid)?;
    let fmt = Format {
        w: cam.w,
        h: cam.h,
        fps: cfg.fps,
        hevc: cfg.hevc,
        av1: cfg.av1,
        audio: mixer.labels.clone(),
        kbps: cfg.audio_kbps,
    };
    {
        let mut r = pipe.telemetry.report.lock().unwrap();
        r.device = cam.gpu.clone();
        r.nvidia = (cam.vendor == 0x10de).then_some(cam.luid);
        r.tracks = fmt.audio.len();
        r.target_fps = cfg.fps;
        r.configuration = format!(
            "{} × {}   ·   {} FPS   ·   {}   ·   {}   ·   P{}{}",
            cam.w,
            cam.h,
            cfg.fps,
            crate::config::gpu(cam.vendor),
            if cfg.av1 {
                "AV1"
            } else if cfg.hevc {
                "HEVC"
            } else {
                "H.264"
            },
            cam.preset,
            if cam.compatible {
                "   ·   совместимый режим"
            } else {
                ""
            }
        );
    }
    let mut mode = Mode {
        buffer,
        record: !buffer,
        ..Mode::default()
    };
    let make = || Ring::new(cfg.history_seconds(), cfg.limit_mb as usize * 1_000_000);
    let mut sink = Sink {
        ring: buffer.then(make),
        disk: None,
        pending: None,
        counts: pipe.metrics.then_some([0; 3]),
        pipe,
    };
    let start = Instant::now();
    while !cam.grab(0, false)? {
        if start.elapsed() > Duration::from_secs(5) {
            return Err("Нет кадров. Проверьте, что окно открыто и захват разрешён.".into());
        }
        runtime.wait(Duration::from_millis(10));
    }
    mixer.start()?;
    if cfg.start_muted {
        mode.muted = mixer.toggle_mute(0);
    }
    let epoch = Instant::now();
    let fps = cfg.fps as u64;
    let mut rate = Cadence::new(fps, cfg.gop);
    let mut enabled = cfg.eco_buffer;
    let mut adaptive = cfg.adaptive;
    let mut motion = crate::cadence::Motion::default();
    let mut analyzing = false;
    let mut game = cfg.game_window != 0;
    let mut force = true;
    let mut encoded = 0u64;
    let mut repeated = 0u64;
    let mut last_report = 0u64;
    let mut cleanup = fps * 10;
    let mut window = crate::diagnostics::Window::default();
    let mut closing: Option<(Disk, u64)> = None;
    let result = (|| -> Result<(), String> {
        loop {
            let elapsed = epoch.elapsed().as_nanos() as u64;
            let now = (elapsed as u128 * HZ as u128 / 1_000_000_000) as u64;
            for cmd in rx.try_iter() {
                let old = mode;
                match cmd {
                    Cmd::Suspend | Cmd::Quit => return Ok(()),
                    Cmd::Economy {
                        enabled: on,
                        game: focus,
                        adaptive: settings,
                    } => {
                        enabled = on;
                        game = focus;
                        adaptive = settings;
                    }
                    Cmd::Replay => {
                        mode.buffer = !mode.buffer;
                        sink.ring = mode.buffer.then(make);
                        pipe.bytes.store(0, Relaxed);
                        if mode.buffer {
                            force = true
                        }
                    }
                    Cmd::Record => {
                        mode.record = !mode.record;
                        if mode.record {
                            force = true
                        } else if mode.buffer {
                            closing = sink.disk.take().map(|d| (d, now));
                        }
                    }
                    Cmd::Clip(duration) => {
                        if !mode.buffer {
                            pipe.info("Буфер выключен. Сначала включите его в трее.");
                            continue;
                        }
                        if pipe.saving.load(Relaxed) || sink.pending.is_some() {
                            pipe.info("Сохраняется предыдущий клип.");
                            continue;
                        }
                        let requested = Instant::now();
                        let seconds = duration.unwrap_or(cfg.seconds);
                        let samples = sink.ring.as_ref().unwrap().last(now, seconds);
                        if samples.is_empty() {
                            pipe.info("Буфер заполняется. Повторите через секунду.");
                            continue;
                        }
                        sink.pending = Some(Pending {
                            requested,
                            samples,
                            until: now,
                            seconds,
                            header: cam.codec_config()?,
                            organized: cfg.organize,
                            path: filename(&cfg, true),
                        });
                    }
                    Cmd::Mute => {
                        if cfg.sound[2] == "off" {
                            pipe.info("Сначала выберите микрофон в настройках.");
                            continue;
                        }
                        mode.muted = mixer.toggle_mute(now);
                    }
                    Cmd::Mix(g, mic) => mixer.configure(g, mic, now),
                }
                if !mode.active() {
                    return Ok(());
                }
                if old != mode {
                    pipe.send(Notice::State(mode))
                }
            }
            let eco = economical(enabled, mode.buffer, mode.record, game);
            let arrival = rate.next.max(elapsed * fps / 1_000_000_000);
            // The high-resolution session clock paces every slot. Never
            // block DXGI beyond a frame deadline, even on a static desktop.
            let fresh = cam.grab(0, eco)?;
            let frame = arrival;
            let analyzing_now = eco && adaptive.gpu;
            if analyzing && !analyzing_now {
                cam.motion(false, false);
            }
            if !eco {
                motion = Default::default();
            }
            analyzing = analyzing_now;
            let target = if eco {
                let score = if analyzing {
                    cam.motion(fresh, true)
                } else {
                    -1
                };
                motion.rate(fresh, score, frame, fps, adaptive)
            } else {
                fps
            };
            let submit = rate.decide(arrival, frame, target, force, eco);
            let watching = pipe.telemetry.watching.load(Relaxed);
            if submit != Submit::Hold {
                let pts = frame * HZ / fps;
                let timer = watching.then(Instant::now);
                // Keep hardware timestamps on the presentation clock, including
                // unsubmitted slots. NVENC numbers pictures separately.
                let v = cam.encode(frame, pts, submit == Submit::Key)?;
                if let Some(t) = timer {
                    window.push(t.elapsed().as_micros() as u64);
                }
                if !fresh && encoded > 0 {
                    repeated += 1;
                }
                if v.key {
                    rate.keyframe(frame);
                }
                if mode.record && sink.disk.is_none() {
                    sink.disk = Some(disk_start(
                        pipe,
                        filename(&cfg, false),
                        cfg.organize,
                        fmt.clone(),
                        cam.codec_config()?,
                        files,
                    )?);
                }
                sink.emit(v)?;
                encoded += 1;
                if encoded == 1 {
                    pipe.send(Notice::State(mode));
                    if cam.compatible {
                        pipe.info("NVENC отклонил пресет. Захват запущен в совместимом режиме P4.");
                    }
                }
            }
            // WASAPI and queued clip writes always advance, including on Hold.
            for a in mixer.pump(now, false)? {
                if let Some((disk, end)) = &closing {
                    if a.pts < *end {
                        let _ = disk.tx.try_send(a.clone());
                    }
                }
                sink.emit(a)?
            }
            if closing
                .as_ref()
                .is_some_and(|(_, end)| now >= *end + HZ / 4)
            {
                closing = None;
            }
            if sink
                .pending
                .as_ref()
                .is_some_and(|p| mixer.caught_up(p.until) || now >= p.until + HZ / 4)
            {
                sink.pending.take().unwrap().write(pipe, &fmt, files);
            }
            if rate.next >= cleanup {
                cleanup = rate.next + fps * 10;
                files.retain(|t| !t.is_finished())
            }
            force = false;
            if watching && (last_report == 0 || now >= last_report + HZ / 2) {
                let vram = cam.video_memory();
                if let Ok(mut r) = pipe.telemetry.report.try_lock() {
                    r.frames = encoded;
                    r.missed = rate.missed;
                    r.held = rate.held;
                    r.eco = eco;
                    r.motion = if analyzing { motion.percent } else { None };
                    r.repeated = repeated;
                    r.elapsed = epoch.elapsed().as_millis() as u64;
                    r.vram = vram;
                    r.encode_us = window.take();
                    r.history_ms = sink.ring.as_ref().map_or(0, |b| b.span_ms(now));
                    last_report = now;
                }
            } else if !watching && last_report != 0 {
                window.take();
                last_report = 0;
            }
            let next = Duration::from_nanos(rate.next * 1_000_000_000 / fps);
            runtime.wait(next.saturating_sub(epoch.elapsed()));
        }
    })();
    let now = (epoch.elapsed().as_nanos() * HZ as u128 / 1_000_000_000) as u64;
    {
        let mut r = pipe.telemetry.report.lock().unwrap();
        r.frames = encoded;
        r.missed = rate.missed;
        r.held = rate.held;
        r.nvidia = None;
        r.eco = false;
        r.motion = None;
        r.repeated = repeated;
        r.elapsed = epoch.elapsed().as_millis() as u64;
        r.history_ms = 0;
        r.vram = None;
        if window.n > 0 {
            r.encode_us = window.take();
        }
    }
    if let Ok(packets) = mixer.pump(now, true) {
        for a in packets {
            if let Some((disk, end)) = &closing {
                if a.pts < *end {
                    let _ = disk.tx.try_send(a.clone());
                }
            }
            let _ = sink.emit(a);
        }
    }
    if let Some(clip) = sink.pending.take() {
        clip.write(pipe, &fmt, files);
    }
    if let Some([encoded, video_pts, audio_end]) = sink.counts {
        let last = if encoded > 0 { video_pts + HZ / fps } else { 0 };
        metrics(format!("session ok={} width={} height={} fps={} kbps={} tracks={} encoded={} missed_slots={} saved_slots={} video_end_48k={} mix_end_48k={}",result.is_ok(),fmt.w,fmt.h,cfg.fps,cfg.kbps,fmt.audio.len(),encoded,rate.missed,rate.held,last,audio_end));
    }
    result
}
