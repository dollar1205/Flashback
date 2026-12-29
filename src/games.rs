// Foreground events, not a process polling loop. Track only the configured EXEs.
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{SystemInformation::GetTickCount, Threading::*},
    UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
pub const CHANGE: u32 = WM_APP + 61;
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
unsafe extern "system" fn changed(
    _: HWINEVENTHOOK,
    event: u32,
    h: HWND,
    obj: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if h.is_null() || obj != 0 || child != 0 {
        return;
    }
    if event == EVENT_OBJECT_DESTROY && ACTIVE.load(Relaxed) != h as usize {
        return;
    }
    if event == EVENT_OBJECT_SHOW && (GetAncestor(h, GA_ROOT) != h || GetForegroundWindow() != h) {
        return;
    }
    let win = WINDOW.load(Relaxed);
    if win != 0 {
        PostMessageW(win as HWND, CHANGE, event as usize, h as isize);
    }
}
#[derive(Default)]
pub struct Hooks {
    hooks: Vec<HWINEVENTHOOK>,
    focus_only: bool,
}
impl Hooks {
    pub fn set(&mut self, hwnd: HWND, on: bool) -> bool {
        self.clear();
        if on {
            WINDOW.store(hwnd as usize, Relaxed);
            for event in [
                EVENT_SYSTEM_FOREGROUND,
                EVENT_OBJECT_DESTROY,
                EVENT_OBJECT_SHOW,
            ] {
                let hook = unsafe {
                    SetWinEventHook(
                        event,
                        event,
                        null_mut(),
                        Some(changed),
                        0,
                        0,
                        if event == EVENT_SYSTEM_FOREGROUND {
                            WINEVENT_OUTOFCONTEXT
                        } else {
                            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS
                        },
                    )
                };
                if hook.is_null() {
                    self.clear();
                    return false;
                }
                self.hooks.push(hook);
            }
            unsafe {
                PostMessageW(
                    hwnd,
                    CHANGE,
                    EVENT_SYSTEM_FOREGROUND as usize,
                    GetForegroundWindow() as isize,
                );
            }
        }
        true
    }
    // When profile detection is off, subscribe only for the lifetime of an
    // economical replay. Do not query process names in this mode.
    pub fn foreground(&mut self, hwnd: HWND, on: bool) -> bool {
        if self.focus_only && !on {
            self.clear();
        }
        if !on || !self.hooks.is_empty() {
            return true;
        }
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                null_mut(),
                Some(changed),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_null() {
            return false;
        }
        WINDOW.store(hwnd as usize, Relaxed);
        self.hooks.push(hook);
        self.focus_only = true;
        true
    }
    fn clear(&mut self) {
        self.focus_only = false;
        WINDOW.store(0, Relaxed);
        for hook in self.hooks.drain(..) {
            unsafe {
                UnhookWinEvent(hook);
            }
        }
    }
}
impl Drop for Hooks {
    fn drop(&mut self) {
        self.clear();
    }
}
pub fn watch(h: usize) {
    ACTIVE.store(h, Relaxed);
}
pub fn idle() -> u32 {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if GetLastInputInfo(&mut info) == 0 {
            return 0;
        }
        let age = GetTickCount().wrapping_sub(info.dwTime);
        if age > 0x7fff_ffff {
            0
        } else {
            age
        }
    }
}
pub fn identity(h: HWND) -> Option<(String, u32)> {
    unsafe {
        if h.is_null() || IsWindowVisible(h) == 0 {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut n = path.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut n);
        CloseHandle(proc);
        if ok == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&path[..n as usize]);
        Some((full.rsplit('\\').next()?.to_owned(), pid))
    }
}
// Cover unprofiled fullscreen games too. A fullscreen video also gets
// full cadence. The desktop itself must never trigger this override.
pub fn protected_foreground(
    h: HWND,
    cfg: &crate::config::Settings,
    session: &crate::config::Settings,
) -> bool {
    use windows_sys::Win32::Graphics::Gdi::*;
    unsafe {
        if h.is_null() || h == GetShellWindow() || h == GetDesktopWindow() || IsIconic(h) != 0 {
            return false;
        }
        if session.game_window != 0 && h as usize == session.game_window {
            return true;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(h, class.as_mut_ptr(), class.len() as i32);
        if ["WorkerW", "Progman", "Shell_TrayWnd"]
            .iter()
            .any(|name| class[..n as usize].iter().copied().eq(name.encode_utf16()))
        {
            return false;
        }
        let mut rect: RECT = std::mem::zeroed();
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONULL);
        if !monitor.is_null()
            && GetWindowRect(h, &mut rect) != 0
            && GetMonitorInfoW(monitor, &mut info) != 0
        {
            let m = info.rcMonitor;
            if rect.left <= m.left
                && rect.top <= m.top
                && rect.right >= m.right
                && rect.bottom >= m.bottom
            {
                return true;
            }
        }
        cfg.detect_games
            && !cfg.games.is_empty()
            && identity(h)
                .is_some_and(|(exe, _)| cfg.games.iter().any(|p| p.exe.eq_ignore_ascii_case(&exe)))
    }
}
pub fn choices(c: &crate::config::Settings) -> Vec<(String, String)> {
    let mut names: Vec<String> = c.games.iter().map(|p| p.exe.clone()).collect();
    for s in crate::system::sources() {
        if let Some((name, _)) = s.id.strip_prefix("win:").and_then(|s| s.split_once('|')) {
            names.push(name.into());
        }
    }
    for s in [
        "GTA5.exe",
        "GTA5_Enhanced.exe",
        "cs2.exe",
        "VALORANT-Win64-Shipping.exe",
        "FortniteClient-Win64-Shipping.exe",
        "r5apex.exe",
        "TslGame.exe",
        "RustClient.exe",
    ] {
        names.push(s.into());
    }
    names.sort_by_key(|s| s.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
        .into_iter()
        .map(|n| {
            let t = if c.games.iter().any(|p| p.exe.eq_ignore_ascii_case(&n)) {
                format!("{n}   ·   профиль")
            } else {
                n.clone()
            };
            (n, t)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_does_not_trigger_game_protection() {
        let cfg = crate::config::Settings::default();
        unsafe {
            assert!(!protected_foreground(GetDesktopWindow(), &cfg, &cfg));
            assert!(!protected_foreground(GetShellWindow(), &cfg, &cfg));
        }
    }
    #[test]
    fn focus_subscription_is_idempotent() {
        let mut hooks = Hooks::default();
        let h = unsafe { GetDesktopWindow() };
        for _ in 0..3 {
            let ok = hooks.foreground(h, true);
            if ok {
                assert!(hooks.foreground(h, true));
                assert_eq!(hooks.hooks.len(), 1);
            }
            assert!(hooks.foreground(h, false));
            assert!(hooks.hooks.is_empty());
            assert!(!hooks.focus_only);
        }
    }
}
