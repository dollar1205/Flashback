use crate::config::Settings;

// Matches FbNvStatus in native/nv_start.h. Captured before destroying the session.
#[repr(C)]
pub struct Status {
    pub step: u32,
    codecs: u32,
    offered: u32,
    written: u32,
    count_rc: i32,
    list_rc: i32,
    reason: [u8; 192],
}
impl Default for Status {
    fn default() -> Self {
        Self {
            step: 0,
            codecs: 0,
            offered: 0,
            written: 0,
            count_rc: -1,
            list_rc: -1,
            reason: [0; 192],
        }
    }
}
impl Status {
    pub fn retry(&self, enabled: bool, vendor: u32, code: i32) -> bool {
        enabled && vendor == 0x10de && matches!(self.step, 3 | 4) && matches!(code, 8 | 12)
    }
    pub fn error(&self, cfg: &Settings, code: i32, gpu: &str, (w, h): (u32, u32)) -> String {
        let codec = if cfg.av1 {
            "AV1"
        } else if cfg.hevc {
            "HEVC"
        } else {
            "H.264"
        };
        let (stage, api) = match self.step {
            1 => ("драйвер", "NvEncodeAPICreateInstance"),
            2 => ("сеанс", "nvEncOpenEncodeSessionEx"),
            3 => ("пресет", "nvEncGetEncodePresetConfigEx"),
            4 => ("запуск", "nvEncInitializeEncoder"),
            5 => ("текстура", "nvEncRegisterResource"),
            _ => ("буфер", "nvEncCreateBitstreamBuffer"),
        };
        let profile = if cfg.game_window != 0 {
            "Игра · "
        } else {
            ""
        };
        let complete = self.count_rc == 0
            && self.list_rc == 0
            && self.offered > 0
            && self.offered == self.written
            && self.offered <= 32;
        let hint = match code {
            -2 => "Не найдена nvEncodeAPI64.dll.",
            -3 | 15 => "Проверьте версию драйвера NVIDIA.",
            8 | 12 | 2
                if cfg.av1
                    && matches!(self.step, 3 | 4)
                    && complete
                    && self.codecs & 4 == 0
                    && self.codecs & 1 != 0 =>
            {
                "AV1 нет в списке GPU. Выберите H.264."
            }
            10 | 18 => "Проверьте другие сеансы записи.",
            _ => "Подробности в last-error.txt.",
        };
        let n = self
            .reason
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.reason.len());
        let details = String::from_utf8_lossy(&self.reason[..n]);
        let listed = [(1, "H.264"), (2, "HEVC"), (4, "AV1")]
            .into_iter()
            .filter_map(|(flag, name)| (self.codecs & flag != 0).then_some(name))
            .collect::<Vec<_>>()
            .join(", ");
        let listed = if listed.is_empty() { "—" } else { &listed };
        format!(
            "{profile}NVENC · {codec} · {stage} · код {code}. {hint}\n\
            Flashback {} · {gpu}\n\
            {w}×{h} · {} FPS · {} кбит/с · P{} · GOP {} с · {}\n\
            {api} = {code} (0x{code:08X})\n\
            nvEncGetEncodeGUIDCount = {} · {}\n\
            nvEncGetEncodeGUIDs = {} · {} · {listed}\n\
            -1 = вызов пропущен\n{}",
            env!("CARGO_PKG_VERSION"),
            cfg.fps,
            cfg.kbps,
            cfg.preset,
            cfg.gop,
            if cfg.use_duplication() { "DXGI" } else { "WGC" },
            self.count_rc,
            self.offered,
            self.list_rc,
            self.written,
            details.trim()
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_only_for_rejected_profile() {
        let mut s = Status {
            step: 3,
            ..Default::default()
        };
        assert!(s.retry(true, 0x10de, 8));
        assert!(!s.retry(false, 0x10de, 8));
        assert!(!s.retry(true, 0x1002, 8));
        for code in [0, 2, 10, 15, 18, 20] {
            assert!(!s.retry(true, 0x10de, code));
        }
        s.step = 4;
        assert!(s.retry(true, 0x10de, 12));
        s.step = 5;
        assert!(!s.retry(true, 0x10de, 12));
    }
    #[test]
    fn actual_h264_settings_are_reported() {
        assert_eq!(std::mem::size_of::<Status>(), 216);
        let mut s = Status {
            step: 4,
            ..Default::default()
        };
        s.reason[..8].copy_from_slice(b"bad mode");
        let cfg = Settings {
            fps: 90,
            preset: 7,
            seconds: 60,
            limit_mb: 1024,
            ..Default::default()
        };
        let e = s.error(&cfg, 8, "RTX 2060", (1920, 1080));
        for part in [
            "H.264",
            "код 8",
            "P7",
            "90 FPS",
            "RTX 2060",
            "nvEncInitializeEncoder",
            "bad mode",
        ] {
            assert!(e.contains(part));
        }
        assert!(!e.contains("Выберите H.264") && !e.contains("не поддерживает"));
    }
    #[test]
    fn av1_hint_needs_driver_rejection_and_complete_list() {
        let mut d = Status {
            step: 3,
            codecs: 3,
            count_rc: 0,
            list_rc: 0,
            offered: 2,
            written: 2,
            ..Default::default()
        };
        let cfg = Settings {
            av1: true,
            game_window: 1,
            ..Default::default()
        };
        let e = d.error(&cfg, 12, "GPU", (1920, 1080));
        assert!(e.contains("Игра · NVENC · AV1") && e.contains("Выберите H.264"));
        assert!(!d
            .error(&cfg, 10, "GPU", (1920, 1080))
            .contains("Выберите H.264"));
        d.written = 1;
        assert!(!d
            .error(&cfg, 12, "GPU", (1920, 1080))
            .contains("Выберите H.264"));
    }
}
