use crate::{
    audio::Mixer,
    cadence::{economical, Cadence, Submit},
    config::Settings,
    container::Writer,
    mp4::Format,
    ring::{Ring, Sample, HZ},
    video::{Camera, FrameJob},
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc::{
            channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError,
        },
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
impl Disk {
    fn send(&self, p: Sample) -> Result<(), String> {
        self.tx.try_send(p).map_err(|_| {
            self.failed.store(true, Relaxed);
            "Запись прервана. Проверьте свободное место и скорость диска.".to_owned()
        })
    }
}
#[test]
fn full_writer_queue_marks_interruption_before_disconnect() {
    let (tx, rx) = sync_channel(1);
    let disk = Disk {
        tx,
        failed: Arc::new(AtomicBool::new(false)),
    };
    let status = disk.failed.clone();
    let p = Sample {
        pts: 0,
        track: 0,
        key: true,
        data: Arc::from([1]),
    };
    disk.send(p.clone()).unwrap();
    assert!(disk.send(p).is_err());
    drop(disk);
    assert!(rx.recv().is_ok());
    assert!(rx.recv().is_err());
    assert!(status.load(Relaxed));
}
struct Disk {
    failed: Arc<AtomicBool>,
    tx: SyncSender<Sample>,
}
fn disk_start(
    pipe: &Pipe,
    path: PathBuf,
    organized: bool,
    fragmented: bool,
    f: Format,
    header: Vec<u8>,
    files: &mut Vec<JoinHandle<()>>,
) -> Result<Disk, String> {
    // Keep folder creation, file opens and sync_data off the capture clock.
    let capacity = (f.fps as usize + 47 * f.audio.len()).clamp(128, 512);
    let (tx, rx) = sync_channel::<Sample>(capacity);
    let failed = Arc::new(AtomicBool::new(false));
    let interrupted = failed.clone();
    let report = pipe.clone();
    files.push(
        thread::Builder::new()
            .name("record-writer".into())
            .spawn(move || {
                let mut last = None;
                let write = || -> std::io::Result<PathBuf> {
                    if let Some(parent) = path.parent() {
                        if organized {
                            crate::clips::ensure_folder(parent)?;
                        } else {
                            std::fs::create_dir_all(parent)?;
                        }
                    }
                    let mut writer = if fragmented {
                        Writer::Fragment(crate::mp4::fragment::Writer::create(&path, f, header)?)
                    } else {
                        Writer::create(&path, f, header)?
                    };
                    while let Ok(packet) = rx.recv() {
                        writer.put(&packet)?;
                        if packet.track == 0 {
                            let start = last.map_or(packet.pts, |(s, _)| s);
                            last = Some((start, packet.pts));
                        }
                    }
                    writer.finish()
                };
                match write() {
                    Ok(path) if interrupted.load(Relaxed) => {
                        let span =
                            last.map_or(0.0, |(s, t)| t.saturating_sub(s) as f64 / HZ as f64);
                        report.err(format!(
                            "Неполная запись · последний кадр {span:.2} с · {}",
                            path.display()
                        ))
                    }
                    result => report.saved(result),
                }
            })
            .map_err(|e| format!("Не удалось запустить запись · {e}"))?,
    );
    Ok(Disk { tx, failed })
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
    cache: Option<crate::spool::Snapshot>,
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
            let mut span = None;
            let r = (|| {
                if let Some(parent) = self.path.parent() {
                    if self.organized {
                        crate::clips::ensure_folder(parent)?;
                    } else {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                let cache = self
                    .cache
                    .map(crate::spool::Snapshot::resolve)
                    .transpose()?;
                let mut w = Writer::create(&self.path, fmt, self.header)?;
                if let Some(cache) = cache {
                    cache.export(&mut w, self.until, self.seconds, self.samples)?
                } else {
                    w.replay(self.samples, self.until, self.seconds)?
                }
                if let Writer::Mkv(m) = &w {
                    span = Some(m.clip_ticks());
                }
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
            match (r, span) {
                (Ok(file), Some(ticks)) => {
                    let note = if ticks > u64::from(self.seconds) * HZ + 1024 {
                        " · есть более ранние кадры"
                    } else {
                        ""
                    };
                    p.info(format!(
                        "MKV · {:.2} с{note} · {}",
                        ticks as f64 / HZ as f64,
                        file.file_name().unwrap_or_default().to_string_lossy()
                    ))
                }
                (result, _) => p.saved(result),
            }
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
// Keep WASAPI and AAC on a single independent COM worker. The queue contains
// compressed packets only; it is bounded independently of the replay history.
// No worker or COM/MF startup when audio tracks are disabled.
enum AudioCmd {
    Mute(u64),
    Mix([u32; 3], crate::voice::VoiceSettings, u64),
    Finish(u64),
    Abort,
}
struct AudioWorker {
    control: Option<Sender<AudioCmd>>,
    output: Receiver<Sample>,
    thread: Option<JoinHandle<Result<(), String>>>,
    progress: Vec<u64>,
}
impl AudioWorker {
    fn open(
        cfg: &Settings,
        pid: Option<u32>,
        pipe: &Pipe,
    ) -> Result<(Self, Vec<String>, Instant), String> {
        let (packets, output) = sync_channel(if cfg.tracks() == 0 { 0 } else { 512 });
        if cfg.tracks() == 0 {
            return Ok((
                Self {
                    control: None,
                    output,
                    thread: None,
                    progress: vec![],
                },
                vec![],
                Instant::now(),
            ));
        }
        let (control, commands) = channel();
        let (ready, result) = sync_channel(1);
        let pipe = pipe.clone();
        let cfg = cfg.clone();
        let thread = thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let init = (|| -> Result<_, String> {
                    let runtime = Runtime::new(true)?;
                    let mut mixer = Mixer::open(&cfg, pid)?;
                    mixer.start(|slot| {
                        let name = if slot == 2 {
                            "Микрофон"
                        } else {
                            "Звук ПК"
                        };
                        pipe.err(format!(
                            "{name} недоступен. Записывается тишина до подключения."
                        ));
                    })?;
                    if cfg.start_muted {
                        mixer.toggle_mute(0);
                    }
                    Ok((runtime, mixer, Instant::now()))
                })();
                let (_runtime, mut mixer, epoch) = match init {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready.send(Err(e.clone()));
                        return Err(e);
                    }
                };
                if ready.send(Ok((mixer.labels.clone(), epoch))).is_err() {
                    return Ok(());
                }
                let now = || (epoch.elapsed().as_nanos() * HZ as u128 / 1_000_000_000) as u64;
                let mut deadline = epoch;
                fn send(
                    pipe: &Pipe,
                    mixer: &mut Mixer,
                    packets: &SyncSender<Sample>,
                    now: u64,
                    finish: bool,
                ) -> Result<(), String> {
                    for sample in mixer.pump(now, finish, |slot, online| {
                        let name = if slot == 2 {
                            "Микрофон"
                        } else {
                            "Звук ПК"
                        };
                        if online {
                            pipe.info(format!("{name} · подключение восстановлено"));
                        } else {
                            pipe.err(format!(
                                "{name} · устройство потеряно, временно пишется тишина"
                            ));
                        }
                    })? {
                        packets.try_send(sample).map_err(|_| {
                            "Очередь аудио переполнена: видеопоток не успевает принимать звук."
                                .to_owned()
                        })?;
                    }
                    Ok(())
                }
                // Commands wake the worker immediately; audio uses a fixed 10 ms
                // deadline rather than a poll per video frame (30–360 FPS).
                loop {
                    match commands.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(AudioCmd::Abort) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                        Ok(AudioCmd::Finish(end)) => {
                            return send(&pipe, &mut mixer, &packets, end, true)
                        }
                        Ok(AudioCmd::Mute(at)) => {
                            mixer.toggle_mute(at);
                        }
                        Ok(AudioCmd::Mix(g, v, at)) => mixer.configure(g, v, at),
                        Err(RecvTimeoutError::Timeout) => {
                            send(&pipe, &mut mixer, &packets, now(), false)?;
                            deadline = Instant::now() + Duration::from_millis(10);
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let initial = result
            .recv()
            .map_err(|_| "Поток звука не запустился.".to_owned())
            .and_then(|v| v);
        match initial {
            Ok((labels, epoch)) => Ok((
                Self {
                    control: Some(control),
                    output,
                    thread: Some(thread),
                    progress: vec![0; labels.len()],
                },
                labels,
                epoch,
            )),
            Err(e) => {
                let _ = thread.join();
                Err(e)
            }
        }
    }
    fn command(&self, cmd: AudioCmd) -> Result<(), String> {
        self.control.as_ref().map_or(Ok(()), |tx| {
            tx.send(cmd).map_err(|_| "Поток звука завершён.".into())
        })
    }
    fn drain(&mut self, mut emit: impl FnMut(Sample) -> Result<(), String>) -> Result<(), String> {
        loop {
            match self.output.try_recv() {
                Ok(p) => {
                    let track = p.track - 1;
                    let end = p.pts + 1024;
                    emit(p)?;
                    self.progress[track] = end;
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    return if let Some(t) = self.thread.take() {
                        t.join()
                            .map_err(|_| "Ошибка потока звука.".to_owned())?
                            .and(Err("Поток звука завершён.".into()))
                    } else {
                        Ok(())
                    };
                }
            }
        }
    }
    fn caught_up(&self, until: u64) -> bool {
        self.progress.iter().all(|&end| end >= until)
    }
    fn finish(&mut self, now: u64) -> Result<(), String> {
        if let Some(t) = self.thread.take() {
            let _ = self.command(AudioCmd::Finish(now));
            self.control = None;
            t.join()
                .map_err(|_| "Ошибка завершения звука.".to_owned())??;
        }
        Ok(())
    }
}
impl Drop for AudioWorker {
    fn drop(&mut self) {
        let _ = self.command(AudioCmd::Abort);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
struct Sink<'a> {
    ring: Option<Ring>,
    cache: Option<crate::spool::Spool>,
    disk: Option<Disk>,
    disk_failed: bool,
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
            let send = |packet| d.send(packet);
            if self.ring.is_none() {
                return send(p);
            }
            if let Err(e) = send(p.clone()) {
                // A slow/failing disk must not erase the independent replay history.
                self.disk = None;
                self.disk_failed = true;
                self.pipe.err(e);
            }
        }
        if let Some(cache) = &self.cache {
            if cache.push(&p) {
                self.pipe.bytes.store(cache.bytes(), Relaxed);
                return Ok(());
            }
            self.cache = None;
            self.pipe
                .err("Диск недоступен или перегружен. Буфер заново заполняется в ОЗУ.");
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
    let runtime = Runtime::new(false)?;
    let mut cam = Camera::start(&cfg)?;
    cfg.fps = cam.fps;
    if cfg.async_nvenc && cam.vendor == 0x10de && !cam.asynchronous {
        pipe.info("NVENC async недоступен. Используется обычное аппаратное кодирование.");
    }
    if cam.refresh_unknown {
        pipe.info("Частота монитора недоступна. Используется 60 FPS.");
    }
    let start = Instant::now();
    while !cam.grab(0, false)? {
        if start.elapsed() > Duration::from_secs(5) {
            return Err("Нет кадров. Проверьте, что окно открыто и захват разрешён.".into());
        }
        runtime.wait(Duration::from_millis(10));
    }
    let (mut audio, labels, epoch) = AudioWorker::open(&cfg, cam.audio_pid, pipe)?;
    let fmt = Format {
        w: cam.w,
        h: cam.h,
        fps: cfg.fps,
        hevc: cfg.hevc,
        av1: cfg.av1,
        audio: labels,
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
            } else if cam.asynchronous {
                "   ·   async"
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
    let cache = |on: bool, files: &mut Vec<JoinHandle<()>>| {
        if !on || !cfg.disk_history {
            return None;
        }
        match crate::spool::Spool::new(
            cfg.history_seconds(),
            cfg.limit_mb as usize * 1_000_000,
            files,
        ) {
            Ok(s) => Some(s),
            Err(e) => {
                pipe.err(format!("Буфер в ОЗУ. Диск недоступен — {e}"));
                None
            }
        }
    };
    let mut sink = Sink {
        cache: cache(buffer, files),
        ring: buffer.then(make),
        disk: None,
        disk_failed: false,
        pending: None,
        counts: pipe.metrics.then_some([0; 3]),
        pipe,
    };
    mode.muted = cfg.start_muted && cfg.sound[2] != "off";
    let fps = cfg.fps as u64;
    let mut guard = crate::cadence::Guard::new(fps);
    let mut rate = Cadence::new(fps, cfg.gop);
    let mut enabled = cfg.eco_buffer;
    let mut adaptive = cfg.adaptive;
    let mut motion = crate::cadence::Motion::default();
    let mut analyzing = false;
    let mut analysis_clock = crate::cadence::AnalysisClock::default();
    let mut presentation = crate::cadence::Presentation::default();
    let mut game = cfg.game_window != 0;
    let mut force = true;
    let mut encoded = 0u64;
    let mut repeated = 0u64;
    let mut last_report = 0u64;
    let mut cleanup = fps * 10;
    let mut window = crate::diagnostics::Window::default();
    let mut closing: Option<(Disk, u64)> = None;
    macro_rules! deliver {
        ($v:ident, $job:ident) => {{
            if let Some(t) = $job.timer { window.push(t.elapsed().as_micros() as u64); }
                if !$job.fresh && encoded > 0 {
                    repeated += 1;
                }
                if $v.key {
                    rate.keyframe($job.slot);
                }
                if mode.record && sink.disk.is_none() && !sink.disk_failed {
                    match disk_start(
                        pipe,
                        filename(&cfg, false),
                        cfg.organize,cfg.fragmented&&!cfg.mkv,fmt.clone(),
                        cam.codec_config()?,
                        files,
                    ) {
                        Ok(disk) => sink.disk = Some(disk),
                        Err(e) if sink.ring.is_some() => {
                            sink.disk_failed = true;
                            pipe.err(e);
                        }
                        Err(e) => return Err(e),
                    }
                }
                sink.emit($v)?;
                if std::mem::take(&mut sink.disk_failed) {
                    mode.record = false;
                    pipe.send(Notice::State(mode));
                }
                encoded += 1;
                if encoded == 1 {
                    pipe.send(Notice::State(mode));
                    if cam.compatible {
                        pipe.info("NVENC отклонил пресет. Захват запущен в совместимом режиме P4.");
                    }
                }
        }};
    }
    let result = (|| -> Result<(), String> {
        loop {
            let elapsed = epoch.elapsed().as_nanos() as u64;
            let now = (elapsed as u128 * HZ as u128 / 1_000_000_000) as u64;
            while let Some((v, job)) = cam.poll(false)? {
                deliver!(v, job);
            }
            for cmd in rx.try_iter() {
                // Pending video belongs to the old recording state. Drain it
                // before changing history, choosing a clip, or stopping.
                if matches!(
                    &cmd,
                    Cmd::Replay | Cmd::Record | Cmd::Clip(_) | Cmd::Quit | Cmd::Suspend
                ) {
                    while let Some((v, job)) = cam.poll(true)? {
                        deliver!(v, job);
                    }
                }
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
                        sink.cache = cache(mode.buffer, files);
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
                        let snapshot = match sink
                            .cache
                            .as_ref()
                            .map(|s| s.snapshot(now, seconds))
                            .transpose()
                        {
                            Ok(s) => s,
                            Err(e) => {
                                pipe.err(e);
                                continue;
                            }
                        };
                        let samples = sink.ring.as_ref().unwrap().last(now, seconds);
                        if samples.is_empty() && snapshot.is_none() {
                            pipe.info("Буфер заполняется. Повторите через секунду.");
                            continue;
                        }
                        sink.pending = Some(Pending {
                            cache: snapshot,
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
                        audio.command(AudioCmd::Mute(now))?;
                        mode.muted = !mode.muted;
                    }
                    Cmd::Mix(g, mic) => audio.command(AudioCmd::Mix(g, mic, now))?,
                }
                if !mode.active() {
                    return Ok(());
                }
                if old != mode {
                    pipe.send(Notice::State(mode))
                }
            }
            let elapsed = epoch.elapsed().as_nanos() as u64;
            let now = (elapsed as u128 * HZ as u128 / 1_000_000_000) as u64;
            let eco = economical(enabled, mode.buffer, mode.record, game);
            let arrival = rate.next.max(elapsed * fps / 1_000_000_000);
            // The high-resolution session clock paces every slot. Never
            // block DXGI beyond a frame deadline, even on a static desktop.
            let fresh = cam.grab(0, eco)?;
            let frame = arrival;
            let analyzing_now = eco && adaptive.gpu;
            if analyzing && !analyzing_now {
                cam.motion(false, false);
                analysis_clock = Default::default();
            }
            if !eco {
                motion = Default::default();
            }
            analyzing = analyzing_now;
            let target = if eco {
                let score = if analyzing {
                    let dispatch = analysis_clock.dispatch(fresh, frame, fps);
                    let score = cam.motion(dispatch, true);
                    if score == -4 && dispatch {
                        analysis_clock.retry();
                    }
                    score
                } else {
                    -1
                };
                motion.rate(fresh, score, frame, fps, adaptive)
            } else {
                fps
            };
            let target = target.min(guard.cap);
            let variable = eco || guard.cap < fps;
            let submit = rate.decide(arrival, frame, target, force, variable);
            let watching = pipe.telemetry.watching.load(Relaxed);
            if submit != Submit::Hold {
                let pts = presentation.pts(frame, fps, target, variable, HZ);
                let job = FrameJob {
                    slot: frame,
                    pts,
                    force: submit == Submit::Key,
                    fresh,
                    timer: (watching || (cfg.smart.protect && !cam.asynchronous))
                        .then(Instant::now),
                };
                if cam.asynchronous {
                    let is_key = job.force;
                    let ok = cam.submit(job)?;
                    if cfg.smart.protect {
                        guard.observe(frame, !ok);
                    }
                    if ok {
                        if is_key {
                            rate.keyframe(frame);
                        }
                        force = false;
                    } else {
                        // Bounded queue full or driver busy. Report the missed
                        // presentation and retry a requested IDR next tick.
                        rate.missed += 1;
                        force |= is_key;
                    }
                    while let Some((v, job)) = cam.poll(false)? {
                        deliver!(v, job);
                    }
                } else {
                    let v = cam.encode(frame, pts, job.force)?;
                    if cfg.smart.protect {
                        guard.observe(
                            frame,
                            job.timer.unwrap().elapsed().as_nanos() * u128::from(target)
                                > 1_000_000_000,
                        );
                    }
                    deliver!(v, job);
                    force = false;
                }
            }
            // WASAPI and queued clip writes always advance, including on Hold.
            audio.drain(|a| {
                if let Some((disk, end)) = &closing {
                    if a.pts < *end && disk.send(a.clone()).is_err() {
                        pipe.err("Не удалось записать конец аудиодорожки.");
                        closing = None;
                    }
                }
                sink.emit(a)
            })?;
            if std::mem::take(&mut sink.disk_failed) {
                mode.record = false;
                pipe.send(Notice::State(mode));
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
                .is_some_and(|p| audio.caught_up(p.until) || now >= p.until + HZ / 4)
            {
                sink.pending.take().unwrap().write(pipe, &fmt, files);
            }
            if rate.next >= cleanup {
                cleanup = rate.next + fps * 10;
                files.retain(|t| !t.is_finished())
            }
            if watching && (last_report == 0 || now >= last_report + HZ / 2) {
                let vram = cam.video_memory();
                if let Ok(mut r) = pipe.telemetry.report.try_lock() {
                    r.frames = encoded;
                    r.missed = rate.missed;
                    r.held = rate.held;
                    r.eco = eco;
                    r.throttled = guard.cap < fps;
                    r.motion = if analyzing { motion.percent } else { None };
                    r.repeated = repeated;
                    r.elapsed = epoch.elapsed().as_millis() as u64;
                    r.vram = vram;
                    r.encode_us = window.take();
                    r.history_ms = sink.cache.as_ref().map_or_else(
                        || sink.ring.as_ref().map_or(0, |b| b.span_ms(now)),
                        |s| s.span(now),
                    );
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
    if result.is_err() {
        if let Some(disk) = &sink.disk {
            disk.failed.store(true, Relaxed);
        }
    }
    if let Err(e) = audio.finish(now) {
        if let Some(disk) = &sink.disk {
            disk.failed.store(true, Relaxed);
        }
        pipe.err(e);
    }
    if let Err(e) = audio.drain(|a| {
        if let Some((disk, end)) = &closing {
            if a.pts < *end {
                disk.send(a.clone())
                    .map_err(|_| "Не удалось записать конец аудиодорожки.".to_owned())?;
            }
        }
        sink.emit(a)
    }) {
        pipe.err(e);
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
