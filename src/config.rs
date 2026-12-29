use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // Display device path or executable prefixed with win:
    pub source: String,
    pub cursor: bool,
    pub monitor_dxgi: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub hevc: bool,
    pub mkv: bool,
    pub av1: bool,
    pub encoder: u32,
    pub preset: u32,
    pub gop: u32,
    pub seconds: u32,
    pub limit_mb: u32,
    // off | default | id:<endpoint> | exe:<program> | except:<program>
    pub sound: [String; 3],
    pub gain: [u32; 3],
    pub mic: crate::voice::VoiceSettings,
    pub separate: bool,
    pub audio_kbps: u32,
    pub folder: PathBuf,
    pub hotkeys: [String; 4],
    pub notify: bool,
    pub startup: bool,
    pub arm_on_launch: bool,
    pub detect_games: bool,
    pub auto_update: bool,
    #[serde(skip)]
    pub start_muted: bool,
    pub games: Vec<Game>,
    pub idle_pause: bool,
    pub idle_minutes: u32,
    #[serde(skip)]
    pub game_window: usize,
    #[serde(skip)]
    pub game_pid: u32,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Game {
    pub exe: String,
    pub arm: bool,
    #[serde(default)]
    pub monitor: Option<String>,
    pub fps: u32,
    pub kbps: u32,
    pub seconds: u32,
    pub width: u32,
    pub height: u32,
    pub hevc: bool,
    pub av1: bool,
}
impl Game {
    pub fn preset(exe: String, c: &Settings) -> Self {
        Self {
            exe,
            arm: false,
            monitor: None,
            fps: c.fps,
            kbps: c.kbps,
            seconds: c.seconds,
            width: c.width,
            height: c.height,
            hevc: c.hevc,
            av1: c.av1,
        }
    }
    pub fn settings(&self, c: &Settings) -> Settings {
        let mut s = c.clone();
        s.games.clear();
        s.fps = self.fps;
        s.kbps = self.kbps;
        s.seconds = self.seconds;
        s.width = self.width;
        s.height = self.height;
        s.hevc = self.hevc;
        s.av1 = self.av1;
        if let Some(id) = &self.monitor {
            s.source.clone_from(id);
            s.monitor_dxgi = true;
        } else {
            s.source = format!("win:{}|{}", self.exe, self.exe);
        }
        s
    }
}
pub const ACTIONS: [&str; 4] = [
    "Сохранить клип",
    "Начать / закончить запись",
    "Включить / выключить буфер",
    "Микрофон в записи",
];
pub fn gpu(n: u32) -> &'static str {
    match n {
        0x10de => "NVENC",
        0x1002 => "AMD AMF",
        0x8086 => "Intel QSV",
        _ => "Авто",
    }
}
pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}
pub fn app_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(home)
        .join("Flashback")
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            source: "primary".into(),
            cursor: true,
            monitor_dxgi: true,
            width: 1920,
            height: 1080,
            fps: 60,
            kbps: 16000,
            hevc: false,
            mkv: false,
            av1: false,
            encoder: 0,
            preset: 4,
            gop: 1,
            seconds: 30,
            limit_mb: 80,
            sound: ["default".into(), "off".into(), "off".into()],
            gain: [100, 80, 85],
            mic: Default::default(),
            separate: false,
            audio_kbps: 192,
            folder: home().join("Videos").join("Flashback"),
            hotkeys: [
                "Ctrl+Shift+F10".into(),
                "Ctrl+Shift+F9".into(),
                "Ctrl+Shift+F8".into(),
                "Ctrl+Shift+F7".into(),
            ],
            notify: true,
            startup: false,
            arm_on_launch: false,
            detect_games: false,
            auto_update: false,
            start_muted: false,
            games: vec![],
            idle_pause: false,
            idle_minutes: 10,
            game_window: 0,
            game_pid: 0,
        }
    }
}
impl Settings {
    pub fn use_duplication(&self) -> bool {
        self.monitor_dxgi && !self.source.starts_with("win:")
    }
    pub fn tracks(&self) -> usize {
        let n = self.sound.iter().filter(|s| *s != "off").count();
        if self.separate && n > 0 {
            n + 1
        } else {
            usize::from(n > 0)
        }
    }
    pub fn payload_mb(&self) -> f32 {
        (self.kbps as f32 + self.tracks() as f32 * self.audio_kbps as f32) * self.seconds as f32
            / 8000.0
    }
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=240).contains(&self.idle_minutes) || self.games.len() > 96 {
            return Err("Простой от 1 до 240 минут. До 96 профилей.".into());
        }
        for g in &self.games {
            if g.monitor
                .as_ref()
                .is_some_and(|id| id.starts_with("win:") || id.is_empty())
            {
                return Err("Для захвата монитора выберите экран.".into());
            }
            if !g.exe.to_ascii_lowercase().ends_with(".exe") || g.exe.contains(['/', '\\', '|']) {
                return Err("Укажите имя игры с расширением .exe".into());
            }
            g.settings(self)
                .validate()
                .map_err(|e| format!("{} · {e}", g.exe))?;
        }
        if (self.width, self.height) != (0, 0)
            && (!(320..=4096).contains(&self.width)
                || !(240..=4096).contains(&self.height)
                || self.width % 2 != 0
                || self.height % 2 != 0)
        {
            return Err("Нужны чётные размеры от 320 × 240 до 4096 × 4096.".into());
        }
        if !(10..=120).contains(&self.fps)
            || !(1000..=100000).contains(&self.kbps)
            || !(1..=7).contains(&self.preset)
            || !(1..=5).contains(&self.gop)
        {
            return Err(
                "Проверьте FPS (10–120), битрейт (1000–100000), P1–P7 и интервал (1–5 с).".into(),
            );
        }
        if !(5..=600).contains(&self.seconds) || !(8..=4096).contains(&self.limit_mb) {
            return Err("Длина клипа от 5 до 600 с, лимит от 8 до 4096 МБ.".into());
        }
        if self.limit_mb as u64 * 8000 < self.kbps as u64 * self.gop as u64 * 2 {
            return Err("Увеличьте лимит буфера или уменьшите интервал ключевых кадров.".into());
        }
        if (self.av1 && self.hevc) || !matches!(self.encoder, 0 | 0x10de | 0x8086 | 0x1002) {
            return Err("Проверьте кодек и видеокарту.".into());
        }
        if !self.mic.valid() {
            return Err("Проверьте диапазоны параметров гейта и компрессора.".into());
        }
        if self.gain.iter().any(|v| *v > 200) || ![96, 128, 160, 192].contains(&self.audio_kbps) {
            return Err("Громкость от 0 до 200%, AAC 96, 128, 160 или 192 кбит/с.".into());
        }
        if self.sound[1] != "off"
            && (self.sound[0] == "default"
                || self.sound[0].starts_with("id:")
                || self.sound[0] == self.sound[1]
                || (self.sound[0].starts_with("except:")
                    && self.sound[0].strip_prefix("except:") != self.sound[1].strip_prefix("exe:")))
        {
            return Err("Вторая программа дублирует общий звук. В первой строке выберите одну программу или «Выкл.».".into());
        }
        if !self.folder.is_absolute() || self.folder.as_os_str().is_empty() {
            return Err("Выберите папку для видео.".into());
        }
        let mut keys = Vec::new();
        for k in &self.hotkeys {
            if k.is_empty() {
                continue;
            }
            let key = parse_key(k).ok_or_else(|| format!("Ошибка сочетания {k}"))?;
            if keys.contains(&key) {
                return Err("Сочетания клавиш должны отличаться.".into());
            }
            keys.push(key);
        }
        Ok(())
    }
    pub fn load() -> Result<Self, String> {
        let p = app_dir().join("settings.json");
        if !p.exists() {
            return Ok(Self::default());
        }
        let data = std::fs::read(p).map_err(|e| e.to_string())?;
        let cfg: Self = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        cfg.validate()?;
        Ok(cfg)
    }
    pub fn save(&self) -> Result<(), String> {
        self.validate()?;
        let d = app_dir();
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        let tmp = d.join("settings.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        std::fs::rename(tmp, d.join("settings.json")).map_err(|e| e.to_string())
    }
}
pub fn parse_key(s: &str) -> Option<(u32, u32)> {
    let mut mods = 0;
    let mut key = 0;
    for tok in s.split('+') {
        let t = tok.trim().to_ascii_uppercase();
        match &*t {
            "CTRL" => mods |= 2,
            "ALT" => mods |= 1,
            "SHIFT" => mods |= 4,
            "WIN" => mods |= 8,
            _ if key != 0 => return None,
            "SPACE" => key = 32,
            "INSERT" => key = 45,
            "HOME" => key = 36,
            "END" => key = 35,
            "PAUSE" => key = 19,
            _ if t.len() == 1 && t.as_bytes()[0].is_ascii_alphanumeric() => {
                key = t.as_bytes()[0] as u32
            }
            _ if t.starts_with('F') => {
                let f = t[1..].parse::<u32>().ok()?;
                if !(1..=24).contains(&f) || f == 12 {
                    return None;
                }
                key = 111 + f;
            }
            _ => return None,
        }
    }
    if key == 0 || (mods == 0 && key < 112) {
        None
    } else {
        Some((mods, key))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hotkeys() {
        assert_eq!(parse_key("Alt+f8"), Some((1, 119)));
        assert_eq!(parse_key("Ctrl+Shift+F10"), Some((6, 121)));
        assert!(parse_key("F12").is_none());
        assert!(parse_key("X").is_none());
        assert!(parse_key("alt+1+2").is_none());
    }
    #[test]
    fn upgrade_defaults_to_dxgi_only_for_monitors() {
        let mut cfg: Settings =
            serde_json::from_str(r#"{"source":"primary","cursor":false,"seconds":90,"fps":30}"#)
                .unwrap();
        assert!(cfg.use_duplication());
        assert!(!cfg.cursor);
        assert_eq!((cfg.seconds, cfg.fps), (90, 30));
        cfg.source = r"\\.\DISPLAY2".to_string();
        assert!(cfg.use_duplication());
        cfg.source = "win:GTA5.exe|GTA V".into();
        assert!(!cfg.use_duplication());
        cfg.source = "primary".into();
        cfg.monitor_dxgi = false;
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(!restored.use_duplication());
    }
    #[test]
    fn upgrade_keeps_device_and_volume() {
        let mut a: Settings =
            serde_json::from_str(r#"{"sound":["default","off","id:usb"],"gain":[80,60,91]}"#)
                .unwrap();
        assert_eq!(&a.sound[2], "id:usb");
        assert_eq!(a.gain, [80, 60, 91]);
        assert_eq!(a.mic, Default::default());
        assert!(a.validate().is_ok());
        a.mic.noise = 4;
        assert!(a.validate().is_err());
        a.mic.noise = 0;
        a.mic.tone = 4;
        assert!(a.validate().is_err());
        assert_eq!(Settings::default().sound[2], "off");
    }
    #[test]
    fn config_roundtrip() {
        let a = Settings::default();
        assert!(a.validate().is_ok());
        assert_eq!(
            a,
            serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap()
        );
        assert!((a.payload_mb() - 60.72).abs() < 0.001);
    }
    #[test]
    fn no_double_audio() {
        let mut a = Settings::default();
        a.sound[1] = "exe:Discord.exe".into();
        assert!(a.validate().is_err());
        a.sound[0] = "exe:GTA5.exe".into();
        a.separate = true;
        assert_eq!(a.tracks(), 3);
        assert!(a.validate().is_ok());
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mode {
    pub buffer: bool,
    pub record: bool,
    pub muted: bool,
    pub busy: bool,
}
impl Mode {
    pub fn active(&self) -> bool {
        self.record || self.buffer || self.busy
    }
}
#[cfg(test)]
mod game_tests {
    use super::*;
    #[test]
    fn profile_and_idle() {
        let mut cfg = Settings::default();
        assert!(!cfg.detect_games && !cfg.idle_pause);
        let mut game = Game::preset("GTA5.exe".into(), &cfg);
        game.fps = 30;
        game.seconds = 40;
        cfg.games.push(game.clone());
        cfg.detect_games = true;
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(cfg, restored);
        assert!(cfg.validate().is_ok());
        let derived = game.settings(&cfg);
        assert_eq!(derived.fps, 30);
        assert_eq!(cfg.fps, 60);
        assert!(!derived.use_duplication());
        assert_eq!(derived.seconds, 40);
        assert!(derived.games.is_empty());
        assert!(game.monitor.is_none());
        game.monitor = Some("primary".into());
        assert!(game.settings(&cfg).use_duplication());
        assert_eq!(game.settings(&cfg).source, "primary");
        assert!(!cfg.auto_update);
        cfg.games[0].fps = 0;
        assert!(cfg.validate().is_err());
        cfg.games.clear();
        cfg.idle_minutes = 0;
        assert!(cfg.validate().is_err());
    }
}
