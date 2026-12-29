// A single temporary take for both A/B buttons. Nothing is written to disk.
// Only the UI thread starts playback, so a late completion cannot play over
// a newly started screen recording after the job has been cancelled.
use crate::{
    audio,
    config::Settings,
    view::ProbeState,
    voice::{self, Frame},
};
use std::{
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

enum Output {
    Take(Vec<Frame>),
    Sound(Vec<u8>, bool),
    Stopped,
}
type ResultOf<T> = Result<T, String>;
struct Job {
    stop: Arc<AtomicBool>,
    rx: Receiver<ResultOf<Output>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}
impl Job {
    fn spawn(run: impl FnOnce(&AtomicBool) -> ResultOf<Output> + Send + 'static) -> ResultOf<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("mic-check".into())
            .spawn(move || {
                let _ = tx.send(run(&cancel));
            })
            .map_err(|_| "Не удалось начать пробу микрофона.".to_string())?;
        Ok(Self { stop, rx })
    }
}

struct Playback {
    // SND_MEMORY | SND_ASYNC borrows the allocation until playback is stopped.
    _data: Vec<u8>,
    start: Instant,
    processed: bool,
}
impl Drop for Playback {
    fn drop(&mut self) {
        unsafe {
            PlaySoundW(null(), null_mut(), 0);
        }
    }
}

#[derive(Default)]
pub struct Probe {
    take: Option<Arc<Vec<Frame>>>,
    peak: u16,
    monitor: bool,
    job: Option<Job>,
    sound: Option<Playback>,
}
impl Probe {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn monitor(&mut self, cfg: Settings) -> ResultOf<()> {
        self.stop();
        self.job = Some(Job::spawn(move |stop| {
            audio::monitor(&cfg, stop).map(|_| Output::Stopped)
        })?);
        self.monitor = true;
        Ok(())
    }
    pub fn stop(&mut self) {
        self.monitor = false;
        self.job = None;
        self.sound = None;
    }
    pub fn state(&self) -> ProbeState {
        if self.monitor {
            return ProbeState::Monitoring;
        }
        if let Some(s) = &self.sound {
            ProbeState::Listening(s.processed)
        } else if self.job.is_some() {
            if self.take.is_some() {
                ProbeState::Preparing
            } else {
                ProbeState::Recording
            }
        } else if self.take.is_some() {
            ProbeState::Ready(self.peak)
        } else {
            ProbeState::Idle
        }
    }
    pub fn busy(&self) -> bool {
        self.job.is_some() || self.sound.is_some()
    }
    pub fn record(&mut self, device: String) -> ResultOf<()> {
        self.clear();
        self.job = Some(Job::spawn(move |stop| {
            audio::sample_mic(&device, stop).map(Output::Take)
        })?);
        Ok(())
    }
    pub fn listen(&mut self, cfg: &Settings, processed: bool) -> ResultOf<()> {
        let raw = self.take.clone().ok_or("Сначала запишите пробу.")?;
        let gain = cfg.gain[2];
        if !(1..=200).contains(&gain) {
            return Err("Для прослушивания задайте громкость от 1 до 200 %.".into());
        }
        let mut mic = cfg.mic;
        mic.enabled &= processed;
        self.stop();
        self.job = Some(Job::spawn(move |_| {
            Ok(Output::Sound(voice::wave(&raw, mic, gain), processed))
        })?);
        Ok(())
    }
    // Poll only as long as the test or playback is active.
    pub fn tick(&mut self) -> ResultOf<bool> {
        if self
            .sound
            .as_ref()
            .is_some_and(|s| s.start.elapsed() >= Duration::from_millis(4300))
        {
            self.sound = None;
            return Ok(true);
        }
        let Some(job) = &self.job else {
            return Ok(false);
        };
        let output = match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => Err("Проба микрофона прервалась.".into()),
            Ok(output) => output,
        };
        self.job = None;
        self.monitor = false;
        match output? {
            Output::Stopped => {}
            Output::Take(frames) => {
                self.peak = frames
                    .iter()
                    .flatten()
                    .map(|v| v.unsigned_abs())
                    .max()
                    .unwrap_or(0);
                self.take = Some(Arc::new(frames));
            }
            Output::Sound(wav, processed) => {
                if unsafe {
                    PlaySoundW(
                        wav.as_ptr().cast(),
                        null_mut(),
                        SND_ASYNC | SND_MEMORY | SND_NODEFAULT,
                    )
                } == 0
                {
                    return Err("Не удалось воспроизвести пробу через устройство Windows.".into());
                }
                self.sound = Some(Playback {
                    _data: wav,
                    processed,
                    start: Instant::now(),
                });
            }
        }
        Ok(true)
    }
}
