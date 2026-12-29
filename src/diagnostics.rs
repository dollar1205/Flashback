// No timer or polling thread. The UI requests counters only while visible.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Mutex,
    },
    time::Instant,
};

#[derive(Default, Clone)]
pub struct Report {
    pub device: String,
    pub configuration: String,
    pub frames: u64,
    pub missed: u64,
    pub repeated: u64,
    pub elapsed: u64,
    pub vram: Option<u64>,
    pub encode_us: Option<(u64, u64)>,
    pub save_ms: Option<u64>,
    pub history_ms: u64,
    pub tracks: usize,
    pub target_fps: u32,
}
impl Report {
    pub fn fps(&self) -> Option<f64> {
        (self.elapsed >= 250).then(|| self.frames as f64 * 1000.0 / self.elapsed as f64)
    }
}
#[derive(Default)]
pub struct Telemetry {
    pub watching: AtomicBool,
    pub report: Mutex<Report>,
}
impl Telemetry {
    pub fn visible(&self, on: bool) {
        self.watching.store(on, Relaxed);
    }
    pub fn read(&self) -> Report {
        self.report.lock().unwrap().clone()
    }
}
#[derive(Default)]
pub struct Window {
    pub n: u64,
    total: u64,
    max: u64,
}
impl Window {
    pub fn push(&mut self, us: u64) {
        self.n += 1;
        self.total += us;
        self.max = self.max.max(us);
    }
    pub fn take(&mut self) -> Option<(u64, u64)> {
        let stats = std::mem::take(self);
        (stats.n != 0).then(|| (stats.total / stats.n, stats.max))
    }
}
#[derive(Default)]
pub struct Display {
    pub report: Report,
    pub cpu: Option<f64>,
    pub ram: Option<f64>,
    last: Option<(Instant, u64)>,
}
impl Display {
    fn sample(&mut self, t: Instant, ticks: u64, processors: u32) {
        if let Some((time, prev)) = self.last.replace((t, ticks)) {
            let seconds = t.duration_since(time).as_secs_f64();
            self.cpu = (seconds > 0. && ticks >= prev && processors > 0).then(|| {
                ((ticks - prev) as f64 / 100_000.0 / seconds / processors as f64).min(100.)
            });
        }
    }
    #[cfg(windows)]
    pub fn refresh(&mut self, telemetry: &Telemetry) {
        use windows_sys::Win32::{Foundation::FILETIME, System::Threading::*};
        self.report = telemetry.read();
        self.ram = crate::system::working_set_mb();
        unsafe {
            let mut t: [FILETIME; 4] = std::mem::zeroed();
            let bits = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
            if GetProcessTimes(
                GetCurrentProcess(),
                &mut t[0],
                &mut t[1],
                &mut t[2],
                &mut t[3],
            ) != 0
            {
                self.sample(
                    Instant::now(),
                    bits(t[2]) + bits(t[3]),
                    GetActiveProcessorCount(u16::MAX),
                )
            } else {
                self.cpu = None;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_time_and_frame_window() {
        let mut v = Display::default();
        let now = Instant::now();
        v.sample(now, 1, 12);
        assert!(v.cpu.is_none());
        v.sample(now + std::time::Duration::from_secs(1), 1_200_001, 12);
        assert_eq!(v.cpu, Some(1.0));
        let mut w = Window::default();
        w.push(23);
        w.push(27);
        assert_eq!(w.take(), Some((25, 27)));
        assert_eq!(w.take(), None);
        let t = Telemetry::default();
        assert!(!t.watching.load(Relaxed));
        let mut r = t.read();
        assert_eq!(r.fps(), None);
        r.frames = 120;
        r.elapsed = 2000;
        assert_eq!(r.fps(), Some(60.0));
    }
}
