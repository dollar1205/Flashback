use crate::{
    audio::Mixer,
    config::Settings,
    container::Writer,
    mp4::Format,
    ring::{Ring, Sample, HZ},
    video::Camera,
};
use std::{
    path::{Path, PathBuf},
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
    Start(Box<Settings>, bool),
    Replay,
    Record,
    Clip,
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
    pub tx: Sender<Cmd>,
    pub rx: Receiver<Notice>,
    pub bytes: Arc<AtomicUsize>,
    worker: Option<JoinHandle<()>>,
}
impl Controller {
    pub fn new(window: HWND) -> Self {
        let (tx, rx) = channel();
        let (notify, mail) = channel();
        let bytes = Arc::new(AtomicUsize::new(0));
        let pipe = Pipe {
            window: window as usize,
            tx: notify,
            bytes: bytes.clone(),
            saving: Arc::new(AtomicBool::new(false)),
            metrics: std::env::args_os().any(|v| v == "--metrics"),
        };
        let worker = thread::spawn(move || {
            let mut files = vec![];
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    Cmd::Quit => break,
                    Cmd::Suspend => continue,
                    Cmd::Start(cfg, buffer) => {
                        files.retain(|t: &JoinHandle<()>| !t.is_finished());
                        let result = capture(*cfg, buffer, &rx, &pipe, &mut files);
                        pipe.bytes.store(0, Relaxed);
                        pipe.send(Notice::State(Mode::default()));
                        match result {
                            Err(e) => pipe.err(e),
                            Ok(true) => break,
                            _ => {}
                        }
                    }
                    _ => pipe.info("Сначала включите буфер клипов или запись."),
                }
            }
            for f in files {
                let _ = f.join();
            }
        });
        Self {
            tx,
            rx: mail,
            bytes,
            worker: Some(worker),
        }
    }
    pub fn shutdown(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn filename(dir: &Path, clip: bool, mkv: bool) -> PathBuf {
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) }
    let prefix = if clip { "Clip" } else { "Rec" };
    let name = format!(
        "{prefix}_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}_{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    );
    dir.join(name)
        .with_extension(if mkv { "mkv" } else { "mp4" })
}
struct Disk {
    tx: SyncSender<Sample>,
}
fn disk_start(
    pipe: &Pipe,
    path: PathBuf,
    f: Format,
    header: Vec<u8>,
    files: &mut Vec<JoinHandle<()>>,
) -> Result<Disk, String> {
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
    requested: Option<Instant>,
    samples: Vec<Sample>,
    until: u64,
    seconds: u32,
    header: Vec<u8>,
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
                let mut w = Writer::create(&self.path, fmt, self.header)?;
                w.range(self.until, self.seconds);
                let skip = if self.path.extension().is_some_and(|s| s == "mkv") {
                    self.samples
                        .iter()
                        .rposition(|s| {
                            s.track == 0
                                && s.key
                                && s.pts <= self.until.saturating_sub(self.seconds as u64 * HZ)
                        })
                        .unwrap_or(0)
                } else {
                    0
                };
                for s in self.samples.into_iter().skip(skip) {
                    w.put(&s)?;
                }
                w.finish()
            })();
            if let Some(when) = self.requested {
                metrics(format!(
                    "clip ok={} elapsed_us={}",
                    r.is_ok(),
                    when.elapsed().as_micros()
                ));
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
        if let Some(d) = &self.disk {
            d.tx.try_send(p.clone()).map_err(|_| {
                "Запись остановлена. Проверьте свободное место и скорость диска.".to_string()
            })?;
        }
        if let Some(c) = self.pending.as_mut() {
            c.audio(&p)
        }
        if let Some(r) = &mut self.ring {
            r.push(p);
            self.pipe.bytes.store(r.bytes(), Relaxed);
        }
        Ok(())
    }
}
fn capture(
    cfg: Settings,
    buffer: bool,
    rx: &Receiver<Cmd>,
    pipe: &Pipe,
    files: &mut Vec<JoinHandle<()>>,
) -> Result<bool, String> {
    cfg.validate()?;
    std::fs::create_dir_all(&cfg.folder).map_err(|e| format!("Папка записи · {e}"))?;
    let runtime = Runtime::new(cfg.tracks() != 0)?;
    let mut cam = Camera::start(&cfg)?;
    let mut mixer = Mixer::open(&cfg)?;
    let fmt = Format {
        w: cam.w,
        h: cam.h,
        fps: cfg.fps,
        hevc: cfg.hevc,
        av1: cfg.av1,
        audio: mixer.labels.clone(),
        kbps: cfg.audio_kbps,
    };
    let mut mode = Mode {
        buffer,
        record: !buffer,
        ..Mode::default()
    };
    let make = || Ring::new(cfg.seconds, cfg.limit_mb as usize * 1_000_000);
    let mut sink = Sink {
        ring: buffer.then(make),
        disk: None,
        pending: None,
        counts: pipe.metrics.then_some([0; 3]),
        pipe,
    };
    let start = Instant::now();
    while !cam.grab()? {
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
    let (mut idx, mut key_at, mut force) = (0u64, 0u64, true);
    let mut quitting = false;
    let mut closing: Option<(Disk, u64)> = None;
    let result = (|| -> Result<(), String> {
        loop {
            let elapsed = epoch.elapsed().as_nanos() as u64;
            let now = (elapsed as u128 * HZ as u128 / 1_000_000_000) as u64;
            for cmd in rx.try_iter() {
                let old = mode;
                match cmd {
                    Cmd::Suspend => return Ok(()),
                    Cmd::Quit => {
                        quitting = true;
                        return Ok(());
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
                    Cmd::Clip => {
                        if !mode.buffer {
                            pipe.info("Буфер выключен. Сначала включите его в трее.");
                            continue;
                        }
                        if pipe.saving.load(Relaxed) || sink.pending.is_some() {
                            pipe.info("Сохраняется предыдущий клип.");
                            continue;
                        }
                        let requested = pipe.metrics.then(Instant::now);
                        let samples = sink.ring.as_ref().unwrap().snapshot();
                        if samples.is_empty() {
                            pipe.info("Буфер заполняется. Повторите через секунду.");
                            continue;
                        }
                        sink.pending = Some(Pending {
                            requested,
                            samples,
                            until: now,
                            seconds: cfg.seconds,
                            header: cam.codec_config()?,
                            path: filename(&cfg.folder, true, cfg.mkv),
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
                    Cmd::Start(_, _) => {}
                }
                if !mode.active() {
                    return Ok(());
                }
                if old != mode {
                    pipe.send(Notice::State(mode))
                }
            }
            cam.grab()?;
            let frame = idx.max(elapsed * fps / 1_000_000_000);
            let pts = frame * HZ / fps;
            let v = cam.encode(frame, pts, force || frame - key_at >= fps * cfg.gop as u64)?;
            if v.key {
                key_at = frame
            }
            if mode.record && sink.disk.is_none() {
                sink.disk = Some(disk_start(
                    pipe,
                    filename(&cfg.folder, false, cfg.mkv),
                    fmt.clone(),
                    cam.codec_config()?,
                    files,
                )?);
            }
            sink.emit(v)?;
            if idx == 0 {
                pipe.send(Notice::State(mode));
            }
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
                .is_some_and(|p| now >= p.until + HZ / 4)
            {
                sink.pending.take().unwrap().write(pipe, &fmt, files);
            }
            if idx % (fps * 10) == 0 {
                files.retain(|t| !t.is_finished())
            }
            force = false;
            idx = frame + 1;
            let next = Duration::from_nanos(idx * 1_000_000_000 / fps);
            runtime.wait(next.saturating_sub(epoch.elapsed()));
        }
    })();
    let now = (epoch.elapsed().as_nanos() * HZ as u128 / 1_000_000_000) as u64;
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
        metrics(format!("session ok={} width={} height={} fps={} kbps={} tracks={} encoded={} missed_slots={} video_end_48k={} mix_end_48k={}",result.is_ok(),fmt.w,fmt.h,cfg.fps,cfg.kbps,fmt.audio.len(),encoded,idx.saturating_sub(encoded),last,audio_end));
    }
    result?;
    Ok(quitting)
}
