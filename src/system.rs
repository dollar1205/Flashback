use std::{path::PathBuf, ptr::*};
use windows::{
    core::*,
    Win32::{System::Com::*, UI::Shell::*},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{Diagnostics::ToolHelp::*, Registry::*},
    UI::WindowsAndMessaging::*,
};
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn string(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|x| *x == 0).unwrap_or(s.len())])
}
pub enum Target {
    Monitor(HMONITOR),
    Window(HWND),
}
/// Nominal current refresh of the exact selected monitor, or the monitor
/// containing most of the selected window at capture start.
pub fn refresh_rate(target: &Target) -> Option<u32> {
    unsafe {
        let monitor = match target {
            Target::Monitor(m) => *m,
            Target::Window(w) => MonitorFromWindow(*w, MONITOR_DEFAULTTONEAREST),
        };
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of_val(&info) as u32;
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info.monitorInfo) == 0 {
            return None;
        }
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = std::mem::size_of_val(&mode) as u16;
        if EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
            return None;
        }
        (mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
    }
}
pub struct Source {
    pub id: String,
    pub name: String,
    pub target: Target,
}
pub struct Proc {
    pub pid: u32,
    pub name: String,
    parent: u32,
}
pub fn processes() -> Vec<Proc> {
    unsafe {
        let mut out = vec![];
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut s: PROCESSENTRY32W = std::mem::zeroed();
        s.dwSize = std::mem::size_of_val(&s) as u32;
        let mut more = Process32FirstW(snap, &mut s);
        while more != 0 {
            if s.th32ProcessID > 4 {
                out.push(Proc {
                    pid: s.th32ProcessID,
                    name: string(&s.szExeFile),
                    parent: s.th32ParentProcessID,
                });
            }
            more = Process32NextW(snap, &mut s);
        }
        CloseHandle(snap);
        out.sort_by_cached_key(|p| p.name.to_lowercase());
        out
    }
}
pub fn app_pid(name: &str) -> Option<u32> {
    let list = processes();
    list.iter()
        .find(|x| {
            x.name.eq_ignore_ascii_case(name)
                && !list
                    .iter()
                    .any(|y| y.pid == x.parent && y.name.eq_ignore_ascii_case(name))
        })
        .map(|x| x.pid)
}
unsafe extern "system" fn mon(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    let out = &mut *(data as *mut Vec<Source>);
    let mut mi: MONITORINFOEXW = std::mem::zeroed();
    mi.monitorInfo.cbSize = std::mem::size_of_val(&mi) as u32;
    if GetMonitorInfoW(m, &mut mi.monitorInfo) != 0 {
        let r = mi.monitorInfo.rcMonitor;
        let dev = string(&mi.szDevice);
        let name = format!(
            "Монитор {}  ·  {} × {}",
            dev.trim_start_matches(r"\\.\DISPLAY"),
            r.right - r.left,
            r.bottom - r.top
        );
        if mi.monitorInfo.dwFlags & 1 != 0 {
            out.push(Source {
                id: "primary".into(),
                name: "Основной монитор".into(),
                target: Target::Monitor(m),
            })
        }
        out.push(Source {
            id: dev,
            name,
            target: Target::Monitor(m),
        })
    }
    1
}
struct WinList {
    proc: Vec<Proc>,
    out: Vec<Source>,
}
unsafe extern "system" fn win(h: HWND, ctx: LPARAM) -> BOOL {
    if IsWindowVisible(h) == 0
        || !GetWindow(h, GW_OWNER).is_null()
        || GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_TOOLWINDOW as isize != 0
    {
        return 1;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(h, &mut pid);
    if pid == std::process::id() {
        return 1;
    }
    let list = &mut *(ctx as *mut WinList);
    let Some(p) = list.proc.iter().find(|p| p.pid == pid) else {
        return 1;
    };
    let mut title = [0; 512];
    if GetWindowTextW(h, title.as_mut_ptr(), 512) == 0 {
        return 1;
    }
    let title = string(&title);
    let id = format!("win:{}|{}", p.name, title);
    if !list.out.iter().any(|s| s.id == id) {
        list.out.push(Source {
            id,
            name: format!("{}  ·  {title}", p.name),
            target: Target::Window(h),
        })
    }
    1
}
fn monitors() -> Vec<Source> {
    unsafe {
        let mut out: Vec<Source> = Vec::new();
        EnumDisplayMonitors(null_mut(), null(), Some(mon), &mut out as *mut _ as isize);
        out.sort_by_key(|s| s.id != "primary");
        out
    }
}
pub fn sources() -> Vec<Source> {
    unsafe {
        let mut out = monitors();
        let mut l = WinList {
            proc: processes(),
            out: vec![],
        };
        EnumWindows(Some(win), &mut l as *mut _ as isize);
        l.out.sort_by_cached_key(|s| s.name.to_lowercase());
        out.extend(l.out);
        out
    }
}
pub fn resolve(id: &str) -> std::result::Result<Target, String> {
    let all = if id.starts_with("win:") {
        sources()
    } else {
        monitors()
    };
    // Do not fall back to a whole display if a selected window went away.
    if let Some(i) = all.iter().position(|s| s.id == id) {
        return Ok(all.into_iter().nth(i).unwrap().target);
    }
    Err("Источник недоступен. Откройте нужное окно и выберите его заново.".into())
}
pub fn pick_dir(parent: HWND) -> Result<PathBuf> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dlg.SetOptions(
            dlg.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
        )?;
        dlg.Show(windows::Win32::Foundation::HWND(parent))?;
        let raw = dlg.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(PathBuf::from(path?))
    }
}
pub fn startup(enabled: bool) -> std::result::Result<(), String> {
    unsafe {
        let path = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut key = null_mut();
        let result = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(r"Software\Microsoft\Windows\CurrentVersion\Run").as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        );
        if result != 0 {
            return Err(format!("Автозапуск Windows недоступен ({result})"));
        }
        let name = wide("Flashback");
        let r = if enabled {
            let value = wide(&format!("\"{}\" --tray", path.display()));
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr() as *const u8,
                (2 * value.len()) as u32,
            )
        } else {
            RegDeleteValueW(key, name.as_ptr())
        };
        RegCloseKey(key);
        if r == 0 || (!enabled && r == ERROR_FILE_NOT_FOUND) {
            Ok(())
        } else {
            Err(format!("Ошибка автозапуска {r}"))
        }
    }
}
pub fn open_folder(path: &std::path::Path) -> std::result::Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
    unsafe {
        let r = windows_sys::Win32::UI::Shell::ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(&path.to_string_lossy()).as_ptr(),
            null(),
            null(),
            SW_NORMAL,
        );
        if r as isize <= 32 {
            return Err("Не удалось открыть папку.".into());
        }
    }
    Ok(())
}

// Sample once when opening the tray menu. No background polling.
pub fn working_set_mb() -> Option<f64> {
    use windows_sys::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        (K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0)
            .then(|| c.WorkingSetSize as f64 / 1_000_000.)
    }
}
