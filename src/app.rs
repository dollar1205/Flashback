use crate::{
    audio,
    config::{parse_key, Mode, Settings},
    engine::{Cmd, Controller, Notice, UPDATE},
    system::{self, wide},
    view::{self, Action as A, Field as F, Panel},
};
use ab_glyph::FontArc;
use std::{
    cell::RefCell,
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::atomic::Ordering::Relaxed,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

fn window_visibility(hwnd: HWND, hide: bool) -> Result<(), String> {
    let mode = if hide {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    if unsafe { SetWindowDisplayAffinity(hwnd, mode) } == 0 {
        return Err(format!(
            "Windows не изменила видимость окна в захвате. Код {}",
            unsafe { GetLastError() }
        ));
    }
    Ok(())
}
const TRAY: u32 = WM_APP + 31;
const SHOW: u32 = WM_APP + 32;

const ICON: u32 = 1;
const CLASS: &str = "Flashback.Recorder.Tray.CB349CDA";
thread_local! {static APP:RefCell<Option<App>>=const{RefCell::new(None)};}
struct App {
    hwnd: HWND,
    cfg: Settings,
    ctl: Controller,
    checking: Option<crate::update::Job>,
    deferred_update: bool,
    release: Option<std::sync::Arc<crate::update::Release>>,
    install: Option<crate::update::Staged>,
    scan: Option<crate::library_ui::Scanner>,
    player: Option<crate::library_ui::Player>,
    export: Option<crate::library_ui::Export>,
    mode: Mode,
    probe: crate::probe::Probe,
    hooks: crate::games::Hooks,
    last_game: usize,
    live: Option<Box<Settings>>,
    paused: bool,
    resume_record: bool,
    asleep: bool,
    want_buffer: bool,
    panel: Option<Panel>,
    draft: Option<Settings>,
    scale: f32,
    taskbar: u32,
    last: String,
    error: bool,
}
fn copy(dst: &mut [u16], s: &str) {
    for (d, v) in dst.iter_mut().rev().skip(1).rev().zip(s.encode_utf16()) {
        *d = v
    }
}
fn fonts() -> Option<[FontArc; 2]> {
    let d = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()))
        .join("Fonts");
    let load = |s: &str| FontArc::try_from_vec(std::fs::read(d.join(s)).ok()?).ok();
    let reg = load("segoeui.ttf").or_else(|| load("arial.ttf"))?;
    let bold = load("seguisb.ttf")
        .or_else(|| load("segoeuib.ttf"))
        .unwrap_or_else(|| reg.clone());
    Some([reg, bold])
}
fn pressed(k: u16) -> bool {
    unsafe { GetKeyState(k as i32) < 0 }
}
fn hotkey(k: u32) -> Option<String> {
    let name = match k {
        48..=57 | 65..=90 => char::from_u32(k)?.to_string(),
        112..=135 => format!("F{}", k - 111),
        19 => "Pause".into(),
        32 => "Space".into(),
        35 => "End".into(),
        36 => "Home".into(),
        45 => "Insert".into(),
        _ => return None,
    };
    let mut s = String::new();
    for (key, label) in [
        (VK_CONTROL, "Ctrl+"),
        (VK_SHIFT, "Shift+"),
        (VK_MENU, "Alt+"),
        (VK_LWIN, "Win+"),
    ] {
        if pressed(key) || (key == VK_LWIN && pressed(VK_RWIN)) {
            s.push_str(label)
        }
    }
    s.push_str(&name);
    parse_key(&s).map(|_| s)
}
fn options(f: F) -> Vec<(String, String)> {
    let mut v = view::preselect(f);
    match f {
        F::Game => v = crate::games::choices(&Settings::default()),
        F::Encoder => v = crate::video::adapters(),
        F::Source => {
            v = system::sources()
                .into_iter()
                .map(|s| (s.id, s.name))
                .collect();
            if v.is_empty() {
                v.push(("primary".into(), "Основной монитор".into()))
            }
        }
        F::Sound(i) => {
            v.push(("off".into(), "Выкл.".into()));
            if i == 0 {
                v.push(("video".into(), "Только выбранное окно или игра".into()));
            }
            if i != 1 {
                v.push(("default".into(), "Устройство по умолчанию".into()));
                if let Ok(list) = audio::endpoints(i == 2) {
                    v.extend(list)
                }
            }
            if i != 2 {
                let mut names = system::processes()
                    .into_iter()
                    .filter(|p| p.pid != std::process::id())
                    .map(|p| p.name)
                    .collect::<Vec<_>>();
                names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
                for n in &names {
                    v.push((format!("exe:{n}"), format!("Только {n}")))
                }
                if i == 0 {
                    for n in &names {
                        v.push((format!("except:{n}"), format!("Всё, кроме {n}")))
                    }
                }
            }
        }
        _ => {}
    }
    v
}
fn refresh_labels(p: &mut Panel) {
    for i in [0, 2] {
        if p.draft.sound[i].starts_with("id:") {
            p.labels[i] = audio::endpoints(i == 2)
                .unwrap_or_default()
                .into_iter()
                .find(|(k, _)| k == &p.draft.sound[i])
                .map(|x| x.1)
                .unwrap_or_else(|| "Устройство отключено".into())
        }
    }
}
impl App {
    fn display_timer(&self) {
        unsafe {
            let page = self.panel.as_ref().map(|p| p.page);
            let watch = page == Some(11);
            self.ctl.telemetry.visible(watch);
            if watch || page == Some(0) && self.mode.buffer {
                SetTimer(self.hwnd, 1, 1000, None);
            } else {
                KillTimer(self.hwnd, 1);
            }
        }
    }
    fn invalidate(&self) {
        if self.panel.is_some() {
            unsafe {
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
    }
    fn tray(&self, cmd: u32, note: Option<(&str, bool)>) -> bool {
        unsafe {
            let mut d: NOTIFYICONDATAW = zeroed();
            d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            d.hWnd = self.hwnd;
            d.uID = ICON;
            d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            d.uCallbackMessage = TRAY;
            let m = self.mode;
            let icon = if m.record {
                3
            } else if m.buffer {
                2
            } else {
                1
            };
            d.hIcon = LoadIconW(GetModuleHandleW(null()), icon as *const u16);
            let status = if self.paused {
                "Пауза буфера"
            } else if m.busy {
                "Подключение"
            } else if m.record && m.buffer {
                "Запись и буфер"
            } else if m.record {
                "Запись"
            } else if m.buffer {
                "Буфер"
            } else {
                "Ожидание"
            };
            let mut tip = format!("Flashback  ·  {status}");
            if m.buffer {
                tip.push_str(&format!(" {} с", self.session().seconds))
            }
            if m.muted {
                tip.push_str("  ·  Микрофон выключен")
            }
            if self.error {
                tip.push_str("  ·  Ошибка")
            }
            copy(&mut d.szTip, &tip);
            if let Some((s, bad)) = note {
                d.uFlags |= NIF_INFO;
                copy(&mut d.szInfo, s);
                copy(
                    &mut d.szInfoTitle,
                    if bad {
                        "Flashback · Ошибка"
                    } else {
                        "Flashback"
                    },
                );
                d.dwInfoFlags = if bad {
                    NIIF_ERROR
                } else {
                    NIIF_INFO | NIIF_NOSOUND
                };
            }
            Shell_NotifyIconW(cmd, &d) != 0
        }
    }
    fn report(&mut self, msg: impl Into<String>, bad: bool, toast: bool) {
        let mut s = msg.into();
        if bad {
            let path = crate::config::app_dir();
            let _ = std::fs::create_dir_all(&path);
            let _ = std::fs::write(path.join("last-error.txt"), &s);
            // Detailed driver diagnostics stay in the log. The footer has one line.
            if let Some(line) = s.find('\n') {
                s.truncate(line);
            }
        }
        if let Some(p) = self.panel.as_mut() {
            p.status = s.clone();
            p.error = bad;
        }
        self.last = s;
        self.error = bad;
        self.tray(
            NIM_MODIFY,
            if toast && (bad || self.cfg.notify) {
                Some((&self.last, bad))
            } else {
                None
            },
        );
        self.invalidate()
    }
    fn messages(&mut self) {
        while let Ok(n) = self.ctl.rx.try_recv() {
            match n {
                Notice::Error(s) => self.report(s, true, true),
                Notice::Info(s) => self.report(s, false, true),
                Notice::State(m) => {
                    let old = self.mode;
                    self.mode = m;
                    if old.buffer != m.buffer || old.record != m.record {
                        self.refresh_economy();
                    }
                    if !m.active() {
                        self.ctl.finished();
                        self.try_deferred_update();
                    }
                    self.display_timer();
                    if !m.active() && !self.paused {
                        self.live = None;
                        self.want_buffer = false;
                    }
                    self.schedule_idle();
                    if m.active() && self.panel.as_ref().is_some_and(|p| p.page == 3) {
                        unsafe {
                            SetTimer(self.hwnd, 2, 100, None);
                        }
                    }
                    let text = if self.paused && !m.active() {
                        "Захват на паузе. История очищена."
                    } else if m.muted != old.muted && m.active() {
                        if m.muted {
                            "Микрофон заглушён в записи"
                        } else {
                            "Микрофон включён в записи"
                        }
                    } else if m.record && m.buffer {
                        "Идёт запись, буфер включён"
                    } else if m.record {
                        "Идёт запись экрана"
                    } else if m.buffer {
                        "Буфер клипов включён"
                    } else {
                        "Захват остановлен"
                    };
                    self.report(text, false, m.active() || old.active() && !old.busy);
                }
            }
        }
    }
    fn unregister(&self) {
        unsafe {
            for i in 0..6 {
                UnregisterHotKey(self.hwnd, 10 + i);
            }
        }
    }
    fn register(&self, cfg: &Settings) -> Result<(), String> {
        let mut failed = vec![];
        for (i, s) in cfg.keys().enumerate() {
            if let Some((mods, key)) = parse_key(s) {
                if unsafe { RegisterHotKey(self.hwnd, 10 + i as i32, mods | MOD_NOREPEAT, key) }
                    == 0
                {
                    failed.push(s.clone())
                }
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(format!("Сочетание занято · {}", failed.join(", ")))
        }
    }
    fn apply(&mut self) -> Result<(), String> {
        let next = self.panel.as_ref().unwrap().draft.clone();
        next.validate()?;
        let mut base = next.clone();
        base.gain = self.cfg.gain;
        base.mic = self.cfg.mic;
        base.eco_buffer = self.cfg.eco_buffer;
        base.adaptive = self.cfg.adaptive;
        base.resume_record = self.cfg.resume_record;
        base.idle_pause = self.cfg.idle_pause;
        base.idle_minutes = self.cfg.idle_minutes;
        base.games.clone_from(&self.cfg.games);
        base.detect_games = self.cfg.detect_games;
        base.notify = self.cfg.notify;
        base.hide_window_in_capture = self.cfg.hide_window_in_capture;
        base.auto_update = self.cfg.auto_update;
        base.startup = self.cfg.startup;
        base.arm_on_launch = self.cfg.arm_on_launch;
        base.hotkeys = self.cfg.hotkeys.clone();
        if next.history_seconds() == self.cfg.history_seconds()
            && next.extra_seconds == self.cfg.extra_seconds
        {
            base.extra_keys = self.cfg.extra_keys.clone();
        }
        if self.mode.active() && base != self.cfg {
            return Err("Сначала остановите запись и буфер.".into());
        }
        if self.mode.active()
            && self.session().game_window != 0
            && (next.games != self.cfg.games || next.detect_games != self.cfg.detect_games)
        {
            return Err("Перед сменой игрового профиля остановите захват.".into());
        }
        let rebind = next.hotkeys != self.cfg.hotkeys || next.extra_keys != self.cfg.extra_keys;
        if rebind {
            self.unregister();
        }
        let startup = next.startup != self.cfg.startup;
        let result = (|| {
            if rebind {
                self.register(&next)?
            }
            if startup {
                system::startup(next.startup)?;
            }
            let changed = next.hide_window_in_capture != self.cfg.hide_window_in_capture;
            let visibility = if changed {
                window_visibility(self.hwnd, next.hide_window_in_capture)
            } else {
                Ok(())
            };
            let applied = changed && visibility.is_ok();
            if let Err(e) = visibility.and_then(|_| next.save()) {
                if startup {
                    let _ = system::startup(self.cfg.startup);
                }
                if applied {
                    window_visibility(self.hwnd, self.cfg.hide_window_in_capture)?;
                }
                return Err(e);
            }
            Ok(())
        })();
        if result.is_err() && rebind {
            self.unregister();
            let _ = self.register(&self.cfg);
        }
        result?;
        if self.mode.active() && (next.gain != self.cfg.gain || next.mic != self.cfg.mic) {
            let _ = self.ctl.send(Cmd::Mix(next.gain, next.mic));
        }
        let hook = self.cfg.games != next.games || self.cfg.detect_games != next.detect_games;
        if self.paused && (base != self.cfg || hook && self.session().game_window != 0) {
            self.paused = false;
            self.live = None;
        }
        let update_changed = self.cfg.auto_update != next.auto_update;
        if self.paused && self.resume_record && !next.resume_record {
            self.resume_record = false;
            self.paused = self.want_buffer;
            if !self.paused {
                self.live = None;
            }
        }
        self.cfg = next;
        if update_changed {
            self.deferred_update = false;
            self.schedule_update(true);
        }
        if hook {
            self.last_game = 0;
            crate::games::watch(0);
            self.hook_games();
        }
        self.refresh_economy();
        self.schedule_idle();
        self.report("Настройки сохранены", false, false);
        Ok(())
    }
    fn schedule_update(&mut self, immediate: bool) {
        unsafe {
            KillTimer(self.hwnd, 5);
            if self.cfg.auto_update {
                SetTimer(self.hwnd, 5, 24 * 60 * 60 * 1000, None);
                if immediate {
                    PostMessageW(self.hwnd, WM_TIMER, 5, 0);
                }
            }
        }
    }
    fn try_deferred_update(&mut self) {
        if self.deferred_update
            && self.cfg.auto_update
            && self.checking.is_none()
            && self.install.is_none()
            && self.can_update(true)
        {
            self.deferred_update = false;
            if let Err(e) = self.check(true, true) {
                self.report(e, true, false)
            }
        }
    }
    fn can_update(&self, automatic: bool) -> bool {
        !self.mode.active()
            && !self.paused
            && !self.asleep
            && !self.probe.busy()
            && self.export.is_none()
            && self.player.is_none()
            && self.panel.as_ref().map_or(self.draft.is_none(), |p| {
                !automatic && p.page == 8 && p.modal.is_none() && p.draft == self.cfg
            })
    }
    fn check(&mut self, auto: bool, install: bool) -> Result<(), String> {
        if self.checking.is_some() {
            return Ok(());
        }
        if install && !self.can_update(auto) {
            return Err("Сохраните настройки и остановите захват.".into());
        }
        let file = if install {
            Some(
                self.release
                    .as_ref()
                    .and_then(|r| r.file.clone())
                    .ok_or("Нет файла для установки.")?,
            )
        } else {
            self.release = None;
            if let Some(p) = self.panel.as_mut() {
                p.notes = 0;
            }
            None
        };
        self.checking = Some(crate::update::start(self.hwnd, auto, file)?);
        self.deferred_update = false;
        if !auto {
            self.report(
                if install {
                    "Загрузка и проверка сборки…"
                } else {
                    "Проверка GitHub Releases…"
                },
                false,
                false,
            )
        }
        Ok(())
    }
    fn checked(&mut self) {
        use crate::update::ResultKind::*;
        let Some(job) = &self.checking else { return };
        let Ok(result) = job.rx.try_recv() else {
            return;
        };
        let auto = job.auto;
        self.checking = None;
        self.invalidate();
        if auto && !self.cfg.auto_update {
            return;
        }
        match result {
            Err(e) => self.report(e, true, false),
            Ok(Checked(None)) => {
                if !auto {
                    self.report("Установлена актуальная версия.", false, false)
                }
            }
            Ok(Checked(Some(r))) => {
                let ok = r.file.is_some();
                self.release = Some(std::sync::Arc::new(r));
                if auto && ok && self.can_update(true) {
                    if let Err(e) = self.check(true, true) {
                        self.report(e, true, false);
                    }
                } else {
                    self.deferred_update = auto && ok;
                    self.report("Доступна новая версия Flashback.", false, auto);
                }
            }
            Ok(Verified(s)) => {
                if self.can_update(auto) {
                    self.install = Some(s);
                    unsafe {
                        PostQuitMessage(0);
                    }
                } else {
                    self.deferred_update = auto;
                    self.report(
                        if auto {
                            "Обновление отложено до завершения работы."
                        } else {
                            "Приложение занято. Повторите установку позже."
                        },
                        false,
                        true,
                    )
                }
            }
        }
    }
    fn hook_games(&mut self) {
        if !self.hooks.set(
            self.hwnd,
            self.cfg.detect_games && !self.cfg.games.is_empty(),
        ) {
            self.report("Не удалось подключить события игровых окон.", true, true)
        }
    }
    fn refresh_economy(&mut self) {
        let eligible = self.mode.buffer && !self.mode.record && self.cfg.eco_buffer;
        let ok = self.hooks.foreground(self.hwnd, eligible);
        if self.mode.buffer && !self.mode.record {
            let h = unsafe { GetForegroundWindow() };
            let _ = self.ctl.send(Cmd::Economy {
                enabled: eligible && ok,
                adaptive: self.cfg.adaptive,
                game: eligible && crate::games::protected_foreground(h, &self.cfg, self.session()),
            });
        }
        if !ok {
            self.report(
                "События окон недоступны. Оставлена полная частота кадров.",
                true,
                true,
            );
        }
    }
    fn session(&self) -> &Settings {
        self.live.as_deref().unwrap_or(&self.cfg)
    }
    fn begin(&mut self, chosen: Settings, buffer: bool) {
        self.probe.clear();
        self.paused = false;
        self.resume_record = false;
        self.mode.busy = true;
        self.want_buffer = buffer;
        if chosen.game_window != 0 {
            self.last_game = chosen.game_window;
            crate::games::watch(self.last_game);
        }
        self.live = Some(Box::new(chosen.clone()));
        self.report("Подключение к источнику…", false, false);
        if let Err(e) = self.ctl.start(chosen, buffer) {
            self.mode = Mode::default();
            self.live = None;
            self.want_buffer = false;
            self.report(format!("Модуль записи недоступен · {e}"), true, true);
        }
    }
    fn selected_game(&self, window: HWND, automatic: bool) -> Option<Settings> {
        if !self.cfg.detect_games || self.cfg.games.is_empty() {
            return None;
        }
        let (name, pid) = crate::games::identity(window)?;
        let game = self
            .cfg
            .games
            .iter()
            .find(|g| g.exe.eq_ignore_ascii_case(&name) && (!automatic || g.arm))?;
        let mut chosen = game.settings(&self.cfg);
        chosen.game_window = window as usize;
        chosen.game_pid = pid;
        Some(chosen)
    }
    fn change(&mut self, event: u32, h: HWND) {
        if event == EVENT_SYSTEM_FOREGROUND
            && self.cfg.eco_buffer
            && self.mode.buffer
            && !self.mode.record
            && unsafe { GetForegroundWindow() } == h
        {
            self.refresh_economy();
        }
        if !self.cfg.detect_games {
            return;
        }
        if event == EVENT_OBJECT_DESTROY {
            if self.last_game == h as usize {
                self.last_game = 0;
                crate::games::watch(0);
                if self
                    .live
                    .as_ref()
                    .is_some_and(|s| s.game_window == h as usize)
                {
                    self.paused = false;
                    if self.mode.active() {
                        let _ = self.ctl.send(Cmd::Suspend);
                    } else {
                        self.live = None;
                    }
                    self.schedule_idle();
                }
            }
            return;
        }
        if self.mode.active()
            || self.paused
            || self.asleep
            || self.last_game == h as usize
            || self.probe.busy()
        {
            return;
        }
        if unsafe { GetForegroundWindow() } != h {
            return;
        }
        if let Some(s) = self.selected_game(h, true) {
            self.begin(s, true);
        }
    }
    fn schedule_idle(&self) {
        unsafe {
            KillTimer(self.hwnd, 3);
            if self.asleep {
                return;
            }
            if self.paused {
                SetTimer(self.hwnd, 3, 1000, None);
            } else if self.cfg.idle_pause && self.mode.buffer && !self.mode.record {
                let wait = (self.cfg.idle_minutes * 60000)
                    .saturating_sub(crate::games::idle())
                    .max(250);
                SetTimer(self.hwnd, 3, wait, None);
            }
        }
    }
    fn pause_capture(&mut self, sleep: bool) {
        if sleep {
            self.asleep = true;
        }
        if self.mode.active() && (sleep || self.mode.buffer && !self.mode.record) {
            (self.want_buffer, self.resume_record) =
                self.mode
                    .resume_after(sleep, self.cfg.resume_record, self.want_buffer);
            self.paused = self.want_buffer || self.resume_record;
            if let Some(live) = self.live.as_mut() {
                live.start_muted = self.mode.muted;
            }
            let _ = self.ctl.send(Cmd::Suspend);
        }
        self.schedule_idle();
    }
    fn resume_settings(&mut self) -> Settings {
        self.live
            .take()
            .map(|b| (*b).resume_settings(&self.cfg))
            .unwrap_or_else(|| self.cfg.clone())
    }
    fn check_idle(&mut self) {
        if self.asleep {
            return;
        }
        let idle = self.cfg.idle_pause && crate::games::idle() >= self.cfg.idle_minutes * 60000;
        if self.paused && !self.mode.active() && (!idle || self.resume_record) {
            let chosen = self.resume_settings();
            let record = self.resume_record;
            let buffer = self.want_buffer;
            self.begin(chosen, buffer);
            if buffer && record && self.mode.busy {
                let _ = self.ctl.send(Cmd::Record);
            }
        } else if idle && !self.paused {
            self.pause_capture(false);
        }
        self.schedule_idle();
    }
    fn command(&mut self, act: A) {
        if self.mode.busy {
            return;
        }
        let cmd = match act {
            A::Record | A::Arm if !self.mode.active() => {
                let chosen = if self.paused {
                    Some(self.resume_settings())
                } else {
                    self.selected_game(unsafe { GetForegroundWindow() }, false)
                }
                .unwrap_or_else(|| self.cfg.clone());
                self.begin(chosen, act == A::Arm);
                self.schedule_idle();
                return;
            }
            A::Record => Cmd::Record,
            A::Arm => Cmd::Replay,
            A::Clip => Cmd::Clip(None),
            A::Quick(i) => Cmd::Clip(Some(self.session().extra_seconds[i])),
            A::Mute => Cmd::Mute,
            _ => return,
        };
        if !self.mode.active() {
            self.report("Сначала включите буфер или запись.", false, true);
        } else if self.ctl.send(cmd).is_err() {
            self.report("Завершается сохранение записи.", false, false);
        }
    }
    fn fit(&mut self, proposed: Option<RECT>, dpi: u32) {
        unsafe {
            let m = if let Some(r) = &proposed {
                MonitorFromRect(r, MONITOR_DEFAULTTONEAREST)
            } else {
                MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTOPRIMARY)
            };
            let mut mi: MONITORINFO = zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            GetMonitorInfoW(m, &mut mi);
            let r = mi.rcWork;
            let (aw, ah) = (r.right - r.left, r.bottom - r.top);
            self.scale = (dpi as f32 / 96.)
                .min((aw - 12) as f32 / view::W as f32)
                .min((ah - 12) as f32 / view::H as f32)
                .clamp(0.6, 4.);
            let (w, h) = (
                (view::W as f32 * self.scale).round() as i32,
                (view::H as f32 * self.scale).round() as i32,
            );
            let x = proposed
                .map_or(r.left + (aw - w) / 2, |p| p.left)
                .min(r.right - w)
                .max(r.left);
            let y = proposed
                .map_or(r.top + (ah - h) / 2, |p| p.top)
                .min(r.bottom - h)
                .max(r.top);
            SetWindowPos(
                self.hwnd,
                null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
    fn show(&mut self) {
        unsafe {
            if self.panel.is_none() {
                let Some(f) = fonts() else {
                    MessageBoxW(
                        self.hwnd,
                        wide("Не найдены системные шрифты Segoe UI и Arial.").as_ptr(),
                        wide("Flashback").as_ptr(),
                        MB_OK | MB_ICONERROR,
                    );
                    return;
                };
                let mut panel = Panel::new(self.draft.as_ref().unwrap_or(&self.cfg), f);
                panel.status = self.last.clone();
                panel.error = self.error;
                self.panel = Some(panel);
                self.draft = None;
                self.fit(None, GetDpiForWindow(self.hwnd));
                self.display_timer();
            }
            if let Err(err) = window_visibility(self.hwnd, self.cfg.hide_window_in_capture) {
                self.report(err, true, true);
            }
            ShowWindow(self.hwnd, SW_SHOWNORMAL);
            SetForegroundWindow(self.hwnd);
            self.invalidate();
        }
    }
    fn hide(&mut self) {
        self.ctl.telemetry.visible(false);
        self.player = None;
        self.scan = None;
        unsafe {
            KillTimer(self.hwnd, 4);
        }
        self.probe.clear();
        audio::METER.store(false, Relaxed);
        unsafe {
            KillTimer(self.hwnd, 2);
            if let Some(p) = self.panel.take() {
                if p.modal.as_ref().is_some_and(|d| d.key()) {
                    let _ = self.register(&self.cfg);
                }
                self.draft = (p.draft != self.cfg).then_some(p.draft)
            }
            KillTimer(self.hwnd, 1);
            ShowWindow(self.hwnd, SW_HIDE);
        }
        self.try_deferred_update();
    }
    fn menu(&mut self) {
        unsafe {
            let h = CreatePopupMenu();
            if h.is_null() {
                return;
            }
            let add = |id: usize, title: &str, flags: u32| {
                AppendMenuW(h, MF_STRING | flags, id, wide(title).as_ptr());
            };
            let sep = || {
                AppendMenuW(h, MF_SEPARATOR, 0, null());
            };
            let m = self.mode;
            let opt = |yes: bool| if yes { 0 } else { MF_GRAYED };
            let label = |s: &str, k: usize| {
                if self.cfg.hotkeys[k].is_empty() {
                    s.into()
                } else {
                    format!("{s}\t{}", self.cfg.hotkeys[k])
                }
            };
            add(1, "Открыть Flashback", 0);
            SetMenuDefaultItem(h, 1, 0);
            if let Some(mb) = system::working_set_mb() {
                let extra = if m.buffer {
                    format!(
                        "    ·    Буфер {:.1} МБ",
                        self.ctl.bytes.load(Relaxed) as f64 / 1_000_000.
                    )
                } else {
                    String::new()
                };
                add(0, &format!("ОЗУ процесса {mb:.1} МБ{extra}"), MF_GRAYED);
            }
            sep();
            add(
                2,
                &label(
                    if m.record {
                        "Остановить запись"
                    } else {
                        "Начать запись"
                    },
                    1,
                ),
                opt(!m.busy),
            );
            add(
                3,
                &label(
                    if m.buffer {
                        "Выключить буфер"
                    } else {
                        "Включить буфер"
                    },
                    2,
                ),
                opt(!m.busy),
            );
            add(
                4,
                &label(
                    &format!("Сохранить последние {} с", self.session().seconds),
                    0,
                ),
                opt(m.buffer),
            );
            for (i, key) in self.cfg.extra_keys.iter().enumerate() {
                if !key.is_empty() {
                    add(
                        20 + i,
                        &format!(
                            "Сохранить последние {} с\t{key}",
                            self.session().extra_seconds[i]
                        ),
                        opt(m.buffer),
                    );
                }
            }
            add(
                5,
                &label(
                    if m.muted {
                        "Включить микрофон"
                    } else {
                        "Заглушить микрофон"
                    },
                    3,
                ),
                opt(m.active() && self.cfg.sound[2] != "off"),
            );
            sep();
            if self.paused {
                add(12, "Отменить возобновление захвата", 0);
            }
            add(13, "Диагностика", 0);
            add(10, "Обновления", 0);
            add(11, "Игры и простой", 0);
            add(9, "Галерея и монтаж", 0);
            add(6, "Папка видео", 0);
            add(7, "Настройки", 0);
            sep();
            add(8, "Выход", 0);
            let mut p: POINT = zeroed();
            GetCursorPos(&mut p);
            SetForegroundWindow(self.hwnd);
            let n = TrackPopupMenu(
                h,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                p.x,
                p.y,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(h);
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            match n {
                1 => self.show(),
                2 => self.command(A::Record),
                3 => self.command(A::Arm),
                4 => self.command(A::Clip),
                20 | 21 => self.command(A::Quick(n as usize - 20)),
                13 => {
                    self.show();
                    self.act(A::Page(11));
                }
                5 => self.command(A::Mute),
                10 => {
                    self.show();
                    self.act(A::Page(8));
                }
                11 => {
                    self.show();
                    self.act(A::Page(7));
                }
                12 => {
                    self.paused = false;
                    self.live = None;
                    self.schedule_idle();
                    self.report("Буфер выключен", false, false);
                }
                9 => {
                    self.show();
                    self.act(A::Page(9));
                }
                6 => self.open(),
                7 => {
                    self.show();
                    self.act(A::Page(1));
                }
                8 => PostQuitMessage(0),
                _ => {}
            }
            self.messages();
        }
    }
    fn open(&mut self) {
        if let Err(e) = system::open_folder(&self.cfg.folder) {
            self.report(e, true, true)
        }
    }
    fn paint(&mut self) {
        unsafe {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.hwnd, &mut ps);
            if let Some(p) = self.panel.as_mut() {
                p.checking = self.checking.is_some();
                p.release = self.release.clone();
                p.probe = self.probe.state();
                p.paused = self.paused;
                if p.page == 0 {
                    let profile = self.live.as_ref().filter(|s| s.game_window != 0);
                    if profile != p.session.as_ref() {
                        p.session = profile.cloned();
                    }
                }
                let mut pix = view::render(
                    p,
                    &self.cfg,
                    self.mode,
                    self.ctl.bytes.load(Relaxed),
                    self.scale,
                );
                for pixel in pix.data_mut().chunks_exact_mut(4) {
                    pixel.swap(0, 2)
                }
                let mut info: BITMAPINFO = zeroed();
                let h = &mut info.bmiHeader;
                h.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                h.biWidth = pix.width() as i32;
                h.biHeight = -(pix.height() as i32);
                h.biPlanes = 1;
                h.biBitCount = 32;
                h.biCompression = BI_RGB;
                SetDIBitsToDevice(
                    dc,
                    0,
                    0,
                    pix.width(),
                    pix.height(),
                    0,
                    0,
                    0,
                    pix.height(),
                    pix.data().as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                );
                p.surface = Some(pix);
            }
            EndPaint(self.hwnd, &ps);
        }
    }
    fn act(&mut self, a: A) {
        if self.panel.is_none() {
            return;
        }
        let result = self.action(a);
        if let Err(e) = result {
            self.report(e, true, false);
        }
        self.messages();
        self.invalidate();
    }
    fn action(&mut self, a: A) -> Result<(), String> {
        let p = self.panel.as_mut().unwrap();
        p.hover = None;
        match a {
            A::Hide => self.hide(),
            A::Update(install) => self.check(false, install)?,
            A::Notes(n) => {
                if let Some(r) = &self.release {
                    p.notes = p
                        .notes
                        .saturating_add_signed(n as isize)
                        .min(r.lines.len().saturating_sub(1) / 5);
                }
            }
            A::Page(i) => {
                self.player = None;
                self.scan = None;
                p.gallery = None;
                unsafe {
                    KillTimer(self.hwnd, 4);
                }
                if i == 9 {
                    self.scan = Some(crate::library_ui::Scanner::start(
                        self.hwnd,
                        self.cfg.folder.clone(),
                    )?);
                    p.gallery = Some(Default::default());
                    p.status.clear();
                    p.error = false;
                }
                if i != 3 && i != 6 {
                    self.probe.clear();
                }
                if i == 6 {
                    self.probe.stop();
                }
                audio::METER.store(i == 3, Relaxed);
                audio::PEAK.store(0, Relaxed);
                p.peak = 0;
                if i == 3 && self.mode.active() {
                    unsafe {
                        SetTimer(self.hwnd, 2, 100, None);
                    }
                }
                p.page = i;
                if p.draft != self.cfg {
                    p.status.clear();
                    p.error = false
                }
                if i == 2 || i == 3 {
                    refresh_labels(p);
                }
                p.diagnostics = Default::default();
                if i == 11 {
                    p.diagnostics.refresh(&self.ctl.telemetry);
                }
                self.display_timer();
            }
            A::Record | A::Arm if !self.mode.active() && p.draft != self.cfg => {
                return Err("Примените изменения или отмените их.".into())
            }
            A::Record | A::Arm | A::Mute | A::Clip | A::Quick(_) => self.command(a),
            A::MonitorMic | A::RecordProbe | A::Listen(_) => {
                if self.mode.active() {
                    return Err("Остановите запись и буфер для пробы.".into());
                }
                if p.page != 3 || p.draft.sound[2] == "off" {
                    return Err("Выберите микрофон.".into());
                }
                if a == A::MonitorMic {
                    self.probe.monitor(p.draft.clone())?;
                } else if let A::Listen(processed) = a {
                    self.probe.listen(&p.draft, processed)?;
                } else {
                    self.probe.record(p.draft.sound[2].clone())?;
                }
                p.status.clear();
                p.error = false;
                if unsafe { SetTimer(self.hwnd, 2, 80, None) } == 0 {
                    self.probe.clear();
                    return Err("Не удалось запустить таймер пробы.".into());
                }
            }
            A::StopProbe => self.probe.stop(),
            A::BrowseBy(d) => {
                if let Some(g) = &mut p.gallery {
                    g.pages(d);
                    if let Some(s) = &self.scan {
                        s.page(g);
                    }
                }
            }
            A::BackGallery => {
                self.player = None;
                p.page = 9;
                unsafe {
                    KillTimer(self.hwnd, 4);
                }
                p.status.clear();
                p.error = false;
            }
            A::Inspect(i) => {
                let Some(g) = p.gallery.as_mut().filter(|g| g.items.len() > i) else {
                    return Ok(());
                };
                g.select(i);
                p.page = 10;
                p.error = false;
                p.status.clear();
                if !g.current().partial {
                    self.player =
                        crate::library_ui::Player::open(self.hwnd, &g.current().path, self.scale);
                    g.player = self.player.is_some();
                    g.playing = g.player;
                    if g.player {
                        unsafe {
                            SetTimer(self.hwnd, 4, 150, None);
                        }
                    }
                }
            }
            A::Reveal | A::Play | A::Mark(_) | A::SeekAt(_) | A::DeleteClip | A::Export(_) => {
                let Some(g) = p.gallery.as_mut().filter(|g| g.selected < g.items.len()) else {
                    return Ok(());
                };
                let item = g.current();
                let path = item.path.clone();
                let duration = item.duration;
                match a {
                    A::Play => {
                        if let Some(player) = &self.player {
                            if g.position >= duration.saturating_sub(2400) {
                                player.control(3, g.a)?;
                                g.position = g.a;
                            }
                            player.control(if g.playing { 2 } else { 1 }, 0)?;
                            g.playing = !g.playing;
                            unsafe {
                                if g.playing {
                                    SetTimer(self.hwnd, 4, 150, None);
                                } else {
                                    KillTimer(self.hwnd, 4);
                                }
                            }
                        }
                    }
                    A::Mark(end) => {
                        if end && g.position > g.a {
                            g.b = g.position;
                        } else if !end && g.position < g.b {
                            g.a = g.position;
                        } else {
                            return Err("Начало должно быть раньше конца.".into());
                        }
                        p.status.clear();
                        p.error = false;
                    }
                    A::SeekAt(x) => {
                        g.position = (duration / 692 * x as u64 + duration % 692 * x as u64 / 692)
                            .min(duration);
                        if let Some(player) = &self.player {
                            if g.playing {
                                player.control(2, 0)?;
                                g.playing = false;
                                unsafe {
                                    KillTimer(self.hwnd, 4);
                                }
                            }
                            player.control(3, g.position.min(duration.saturating_sub(48)))?;
                        }
                    }
                    A::DeleteClip => {
                        if self.export.is_some() || item.partial && self.mode.active() {
                            return Err("Завершите запись или экспорт перед удалением.".into());
                        }
                        self.player = None;
                        g.player = false;
                        g.playing = false;
                        if crate::library_ui::trash(self.hwnd, g.current())? {
                            self.action(A::Page(9))?;
                        }
                    }
                    A::Export(trim) => {
                        if item.partial && self.mode.active() {
                            return Err("Сначала остановите активную запись и буфер.".into());
                        }
                        if self.export.is_some() {
                            return Err("Дождитесь сохранения первой копии.".into());
                        }
                        self.export = Some(crate::library_ui::Export::start(
                            self.hwnd,
                            path,
                            if trim { g.a } else { 0 },
                            trim.then_some(g.b),
                        )?);
                        p.status = "Сохранение MP4 без перекодирования…".into();
                        p.error = false;
                    }
                    _ => {
                        std::process::Command::new("explorer.exe")
                            .arg("/select,")
                            .arg(path)
                            .spawn()
                            .map_err(|e| e.to_string())?;
                    }
                }
            }
            A::SaveProfile => {
                if let Some(g) = p.draft.games.get(p.game) {
                    let mut new = crate::config::Game::preset(g.exe.clone(), &p.draft);
                    new.arm = g.arm;
                    new.monitor.clone_from(&g.monitor);
                    p.draft.games[p.game] = new;
                }
            }
            A::DropProfile => {
                if p.game < p.draft.games.len() {
                    p.draft.games.remove(p.game);
                    p.game = 0;
                }
            }
            A::Open => self.open(),
            A::Browse => {
                if let Ok(path) = system::pick_dir(self.hwnd) {
                    p.draft.folder = path;
                    p.status.clear();
                    p.error = false;
                }
            }
            A::Toggle(i) => {
                let c = &mut p.draft;
                if (6..=10).contains(&i) && self.probe.state() != view::ProbeState::Recording {
                    self.probe.stop();
                }
                if i == 7 && !c.mic.enabled {
                    c.mic.low_cut = false;
                    c.mic.enabled = true;
                }
                if i == 8 && !c.mic.enabled {
                    c.mic.limiter = false;
                    c.mic.enabled = true;
                }
                if i == 9 && !c.mic.enabled {
                    c.mic.gate = false;
                    c.mic.enabled = true;
                }
                if i == 10 && !c.mic.enabled {
                    c.mic.compressor = false;
                    c.mic.enabled = true;
                }
                if i == 15 {
                    let g = c.games.get_mut(p.game).ok_or("Выберите игру.")?;
                    if g.monitor.is_some() {
                        g.monitor = None;
                    } else if c.source.starts_with("win:") {
                        return Err("Сначала выберите монитор в разделе «Видео».".into());
                    } else {
                        g.monitor = Some(c.source.clone());
                    }
                    p.status.clear();
                    p.error = false;
                    return Ok(());
                }
                let val = match i {
                    0 => &mut c.cursor,
                    1 => &mut c.separate,
                    2 => &mut c.startup,
                    3 => &mut c.arm_on_launch,
                    5 => &mut c.monitor_dxgi,
                    6 => &mut c.mic.enabled,
                    7 => &mut c.mic.low_cut,
                    8 => &mut c.mic.limiter,
                    9 => &mut c.mic.gate,
                    10 => &mut c.mic.compressor,
                    14 => &mut c.auto_update,
                    16 => &mut c.organize,
                    17 => &mut c.compatible_nvenc,
                    18 => &mut c.tracks_only,
                    19 => &mut c.eco_buffer,
                    20 => &mut c.adaptive.gpu,
                    22 => &mut c.resume_record,
                    23 => &mut c.smart.auto_preset,
                    24 => &mut c.smart.vbr,
                    25 => &mut c.smart.protect,
                    26 => &mut c.disk_history,
                    27 => &mut c.hide_window_in_capture,
                    21 => &mut c.async_nvenc,
                    11 => &mut c.detect_games,
                    12 => &mut c.idle_pause,
                    13 => &mut c.games.get_mut(p.game).ok_or("Выберите игру.")?.arm,
                    _ => &mut c.notify,
                };
                *val = !*val;
                p.status.clear();
                p.error = false;
            }
            A::Edit(f) => {
                if f == F::Rename {
                    if self.export.is_some() {
                        return Err("Дождитесь экспорта.".into());
                    }
                    self.player = None;
                    unsafe {
                        KillTimer(self.hwnd, 4);
                    }
                    if let Some(g) = &mut p.gallery {
                        g.player = false;
                        g.playing = false;
                    }
                }
                let opts = if f == F::Game {
                    crate::games::choices(&p.draft)
                } else {
                    options(f)
                };
                p.dialog(f, opts);
                if matches!(f, F::Key(_)) {
                    self.unregister();
                }
            }
            A::Apply => self.apply()?,
            A::Undo => {
                if p.draft.sound[2] != self.cfg.sound[2] {
                    self.probe.clear();
                } else {
                    self.probe.stop();
                }
                p.draft = self.cfg.clone();
                p.game = 0;
                p.status.clear();
                p.error = false;
                refresh_labels(p)
            }
            A::Submit | A::Cancel | A::Choice(_) | A::Clear => {
                let Some(d) = p.modal.take() else {
                    return Ok(());
                };
                let key = d.key();
                if a != A::Cancel {
                    let custom = d.custom_value();
                    let data = match a {
                        A::Choice(i) => d.options.get(i).map(|v| v.0.as_str()),
                        A::Clear => Some(""),
                        _ if custom.is_some() => custom.as_deref(),
                        _ if !d.options.is_empty() => d
                            .matches()
                            .get(d.selected)
                            .map(|i| d.options[*i].0.as_str()),
                        _ => Some(d.text.as_str()),
                    };
                    if let Some(v) = data {
                        if d.field == F::Sound(2) && p.draft.sound[2] != v {
                            self.probe.clear();
                        } else if matches!(d.field, F::Gain(2) | F::Noise | F::Tone)
                            && self.probe.state() != view::ProbeState::Recording
                        {
                            self.probe.stop();
                        }
                        if d.field == F::Rename {
                            if let Some(g) = &p.gallery {
                                let src = &g.current().path;
                                let dest = crate::clips::new_name(src, v)?;
                                std::fs::rename(src, &dest).map_err(|e| e.to_string())?;
                            }
                            return self.action(A::Page(9));
                        }
                        p.set(d.field, v)?;
                        if matches!(d.field, F::Search | F::Sort) {
                            if let (Some(g), Some(s)) = (&mut p.gallery, &self.scan) {
                                s.page(g);
                            }
                        }
                        p.status.clear();
                        p.error = false;
                        if let F::Sound(i) = d.field {
                            if let Some((_, s)) = d.options.iter().find(|(k, _)| k == v) {
                                p.labels[i] = s.clone()
                            }
                        }
                    }
                }
                if key {
                    self.register(&self.cfg)?;
                }
            }
        }
        Ok(())
    }
    fn key(&mut self, k: u32) {
        let Some(p) = self.panel.as_mut() else { return };
        if k == 27 {
            let a = if p.modal.is_some() {
                A::Cancel
            } else {
                A::Hide
            };
            self.act(a);
            return;
        }
        if let Some(d) = p.modal.as_mut() {
            if d.key() {
                if let Some(name) = hotkey(k) {
                    d.text = name;
                    self.act(A::Submit)
                }
            } else {
                match k {
                    13 => self.act(A::Submit),
                    38 => d.move_by(-1),
                    40 => d.move_by(1),
                    33 => d.move_by(-8),
                    34 => d.move_by(8),
                    _ => {}
                }
            }
        } else if k == 9 {
            p.focus(if pressed(VK_SHIFT) { -1 } else { 1 })
        } else if k == 13 || k == 32 {
            if let Some(a) = p.hover {
                self.act(a)
            }
        }
        self.invalidate();
    }
    fn xy(&self, l: isize) -> (i32, i32) {
        let x = l as i16;
        let y = (l >> 16) as i16;
        (
            (x as f32 / self.scale).floor() as i32,
            (y as f32 / self.scale).floor() as i32,
        )
    }
    unsafe fn handle(&mut self, msg: u32, w: usize, l: isize) -> Option<isize> {
        if msg == self.taskbar {
            self.tray(NIM_ADD, None);
            return Some(0);
        }
        match msg {
            TRAY => match l as u32 {
                WM_LBUTTONUP | NIN_SELECT | 1025 => self.show(),
                WM_RBUTTONUP | WM_CONTEXTMENU => self.menu(),
                NIN_BALLOONUSERCLICK => {
                    if self.error {
                        self.show()
                    } else {
                        self.open()
                    }
                }
                _ => {}
            },
            crate::games::CHANGE => self.change(w as u32, l as HWND),
            crate::library_ui::READY => {
                if let (Some(scan), Some(c)) = (
                    &self.scan,
                    self.panel.as_mut().and_then(|p| p.gallery.as_mut()),
                ) {
                    if let Err(e) = scan.update(c) {
                        self.report(e, true, false);
                    }
                    self.invalidate();
                }
            }
            crate::library_ui::DONE => {
                if let Some(job) = self.export.take() {
                    let recovered = job.recovering();
                    match job.wait() {
                        Ok(p) => {
                            if self.panel.as_ref().is_some_and(|p| p.page == 9) {
                                self.act(A::Page(9));
                            }
                            self.report(
                                format!(
                                    "{} · {}",
                                    if recovered {
                                        "Восстановлена целая часть записи"
                                    } else {
                                        "Сохранено"
                                    },
                                    p.file_name().unwrap_or_default().to_string_lossy()
                                ),
                                false,
                                true,
                            );
                        }
                        Err(e) => self.report(e, true, true),
                    }
                }
                self.try_deferred_update();
            }
            WM_TIMER if w == 4 => {
                if let (Some(player), Some(g)) = (
                    &self.player,
                    self.panel.as_mut().and_then(|p| p.gallery.as_mut()),
                ) {
                    if g.playing {
                        if let Some(t) = player.position() {
                            let n = t.min(g.current().duration);
                            if n != g.position {
                                g.position = n;
                                if n >= g.current().duration.saturating_sub(2400) {
                                    g.playing = false;
                                    KillTimer(self.hwnd, 4);
                                }
                                self.invalidate();
                            }
                        }
                    }
                } else {
                    KillTimer(self.hwnd, 4);
                }
            }
            crate::update::READY => self.checked(),
            WM_TIMER if w == 5 => {
                if self.cfg.auto_update && !self.asleep && self.install.is_none() {
                    if let Err(e) = self.check(true, false) {
                        self.report(e, true, false);
                    }
                }
            }
            WM_TIMER if w == 3 => self.check_idle(),
            WM_POWERBROADCAST => {
                match w as u32 {
                    PBT_APMSUSPEND => {
                        self.probe.clear();
                        self.pause_capture(true);
                    }
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL => {
                        self.asleep = false;
                        self.schedule_idle();
                    }
                    _ => {}
                }
                return Some(1);
            }
            SHOW => self.show(),
            UPDATE => self.messages(),
            WM_HOTKEY if (14..=15).contains(&w) => self.command(A::Quick(w - 14)),
            WM_HOTKEY if (10..=13).contains(&w) => {
                self.command([A::Clip, A::Record, A::Arm, A::Mute][w - 10])
            }
            WM_CLOSE => self.hide(),
            WM_SYSCOMMAND if w & 0xfff0 == SC_MINIMIZE as usize => self.hide(),
            WM_ERASEBKGND => return Some(1),
            WM_TIMER if w == 2 => {
                match self.probe.tick() {
                    Ok(true) => {
                        if let Some(p) = self.panel.as_mut() {
                            p.hover = None;
                        }
                        self.invalidate();
                    }
                    Ok(false) => {}
                    Err(e) => self.report(e, true, false),
                }
                let active = self.mode.active()
                    && self
                        .panel
                        .as_ref()
                        .is_some_and(|p| p.page == 3 && p.draft.sound[2] != "off");
                if let Some(p) = self.panel.as_mut().filter(|p| p.page == 3) {
                    let level = audio::PEAK.swap(0, Relaxed);
                    let next = if level == 0 && !self.probe.busy() && !active {
                        0
                    } else {
                        level.max(p.peak * 2 / 3)
                    };
                    if next != p.peak {
                        p.peak = next;
                        self.invalidate();
                    }
                }
                if !self.probe.busy() && !active {
                    KillTimer(self.hwnd, 2);
                }
            }
            WM_TIMER if w == 1 => {
                if let Some(p) = self
                    .panel
                    .as_mut()
                    .filter(|p| p.page == 11 && p.modal.is_none())
                {
                    p.diagnostics.refresh(&self.ctl.telemetry);
                    self.invalidate();
                } else if self.mode.buffer
                    && self
                        .panel
                        .as_ref()
                        .is_some_and(|p| p.page == 0 && p.modal.is_none())
                {
                    self.invalidate();
                }
            }
            WM_PAINT => self.paint(),
            WM_DPICHANGED => {
                self.fit(Some(*(l as *const RECT)), (w & 65535) as u32);
                if let Some(p) = &self.player {
                    p.show(self.scale, true);
                }
                self.invalidate()
            }
            WM_NCHITTEST => {
                let mut pt = POINT {
                    x: l as i16 as i32,
                    y: (l >> 16) as i16 as i32,
                };
                ScreenToClient(self.hwnd, &mut pt);
                let drag = pt.y < (58. * self.scale) as i32
                    && pt.x < (661. * self.scale) as i32
                    && !(302.0..447.).contains(&(pt.x as f32 / self.scale))
                    && self.panel.as_ref().is_some_and(|p| p.modal.is_none());
                return Some(if drag { HTCAPTION } else { HTCLIENT } as isize);
            }
            WM_LBUTTONDOWN | WM_MOUSEMOVE => {
                let (x, y) = self.xy(l);
                if let Some(p) = self.panel.as_mut() {
                    let action = p.at(x, y);
                    if msg == WM_LBUTTONDOWN {
                        if let Some(a) = action {
                            self.act(if matches!(a, A::SeekAt(_)) {
                                A::SeekAt((x - 26).clamp(0, 692) as u16)
                            } else {
                                a
                            })
                        }
                    } else if action != p.hover {
                        p.hover = action;
                        self.invalidate();
                    }
                }
            }
            WM_MOUSEWHEEL => {
                if self
                    .panel
                    .as_ref()
                    .is_some_and(|p| p.page == 9 && p.modal.is_none())
                {
                    self.act(A::BrowseBy(if (w >> 16) as i16 > 0 { -1 } else { 1 }));
                    return Some(0);
                }
                if let Some(d) = self.panel.as_mut().and_then(|p| p.modal.as_mut()) {
                    d.move_by(if (w >> 16) as i16 > 0 { -3 } else { 3 });
                    self.invalidate();
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if msg == WM_SYSKEYDOWN && w == VK_F4 as usize {
                    return None;
                }
                self.key(w as u32)
            }
            WM_CHAR => {
                if let Some(d) = self.panel.as_mut().and_then(|p| p.modal.as_mut()) {
                    if let Some(c) = char::from_u32(w as u32) {
                        d.input(c);
                        self.invalidate()
                    }
                }
            }
            WM_QUERYENDSESSION => return Some(1),
            WM_ENDSESSION if w != 0 => {
                self.ctl.shutdown();
                PostQuitMessage(0);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return None,
        }
        Some(0)
    }
}
unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    let result = APP.with(|slot| {
        let Ok(mut state) = slot.try_borrow_mut() else {
            if msg == WM_ERASEBKGND {
                return Some(1);
            }
            return None;
        };
        state.as_mut().and_then(|a| a.handle(msg, w, l))
    });
    result.unwrap_or_else(|| DefWindowProcW(hwnd, msg, w, l))
}
pub fn run() {
    unsafe {
        let class = wide(CLASS);
        let name = wide("Flashback");
        let guard = CreateMutexW(null(), 0, wide("Local\\FlashbackCB349CDA").as_ptr());
        if !guard.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            let prev = FindWindowW(class.as_ptr(), null());
            if !prev.is_null() {
                PostMessageW(prev, SHOW, 0, 0);
            }
            CloseHandle(guard);
            return;
        }
        let _ = CoInitializeEx(
            null(),
            COINIT_APARTMENTTHREADED as u32 | COINIT_DISABLE_OLE1DDE as u32,
        );
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(window),
            hInstance: instance,
            hIcon: LoadIconW(instance, std::ptr::without_provenance(1)),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            name.as_ptr(),
            WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
            0,
            0,
            view::W,
            view::H,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            MessageBoxW(
                null_mut(),
                wide("Не удалось создать окно Flashback.").as_ptr(),
                name.as_ptr(),
                MB_ICONERROR,
            );
            return;
        }
        let pref = 2u32;
        DwmSetWindowAttribute(hwnd, 33, (&pref as *const u32).cast(), 4);

        let settings = Settings::load();
        let fault = settings.as_ref().err().cloned();
        let cfg = settings.unwrap_or_default();
        let first = !crate::config::app_dir().join("settings.json").exists();
        let mut app = App {
            hwnd,
            cfg,
            mode: Mode::default(),
            probe: Default::default(),
            hooks: Default::default(),
            last_game: 0,
            live: None,
            paused: false,
            resume_record: false,
            asleep: false,
            want_buffer: false,
            ctl: Controller::new(hwnd),
            checking: None,
            deferred_update: false,
            release: None,
            install: None,
            scan: None,
            player: None,
            export: None,
            panel: None,
            draft: None,
            scale: 1.,
            taskbar: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            last: String::new(),
            error: false,
        };
        let tray = app.tray(NIM_ADD, None);
        let binding = app.register(&app.cfg);
        let trial_ok = tray && fault.is_none() && binding.is_ok();
        if let Some(err) = fault {
            app.report(format!("Ошибка настроек · {err}"), true, true);
        } else if let Err(err) = binding {
            app.report(err, true, true)
        } else if first {
            let _ = app.cfg.save();
            app.report(
                "Левый клик открывает настройки. Правый клик показывает команды записи.",
                false,
                true,
            )
        }
        app.hook_games();
        if app.cfg.arm_on_launch {
            app.command(A::Arm);
        }
        let rollback = std::env::args_os().any(|v| v == "--rollback");
        let trial = crate::update::is_trial();
        app.schedule_update(!rollback && !trial);
        APP.with(|slot| *slot.borrow_mut() = Some(app));
        if std::env::args_os().any(|v| v == "--settings") || !tray {
            PostMessageW(hwnd, SHOW, 0, 0);
        }
        // Confirm only after the message loop can actually process events.
        let mut confirm = trial && trial_ok;
        if confirm {
            PostMessageW(hwnd, WM_NULL, 0, 0);
        }
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if confirm
                && APP.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .is_some_and(|app| !app.cfg.arm_on_launch || app.mode.buffer)
                })
            {
                confirm = false;
                crate::update::acknowledge();
            }
        }
        let mut app = APP.with(|slot| slot.borrow_mut().take().unwrap());
        app.probe.clear();
        app.player = None;
        app.scan = None;
        if let Some(job) = app.export.take() {
            let _ = job.wait();
        }
        app.unregister();
        app.tray(NIM_DELETE, None);
        app.ctl.shutdown();
        DestroyWindow(hwnd);
        CoUninitialize();
        if !guard.is_null() {
            CloseHandle(guard);
        }
        let install = app.install.take();
        drop(app);
        if let Some(stage) = install {
            crate::update::install(stage);
        }
    }
}
