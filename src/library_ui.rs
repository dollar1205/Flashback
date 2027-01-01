use crate::{
    clips::{self, Catalog, Item},
    ring::HZ,
    system::wide,
};
use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{channel, Receiver, Sender},
        Arc,
    },
};
use tiny_skia::Pixmap;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::Com::*,
    UI::{Shell::*, WindowsAndMessaging::*},
};
pub const READY: u32 = WM_APP + 65;
pub const DONE: u32 = WM_APP + 66;
enum Response {
    List(Result<Vec<Item>, String>),
    Thumb(usize, Pixmap),
}
pub struct Scanner {
    stop: Arc<AtomicBool>,
    tx: Sender<Vec<(usize, PathBuf)>>,
    rx: Receiver<Response>,
}
impl Drop for Scanner {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}
fn thumbnail(path: &Path) -> Option<Pixmap> {
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::SIZE,
            UI::Shell::{
                IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY,
            },
        },
    };
    unsafe {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide(&path.to_string_lossy()).as_ptr()), None)
                .ok()?;
        let bitmap = item
            .GetImage(SIZE { cx: 160, cy: 100 }, SIIGBF_THUMBNAILONLY)
            .ok()?
            .0;
        let result = (|| {
            let mut info: BITMAP = zeroed();
            if GetObjectW(
                bitmap,
                size_of::<BITMAP>() as i32,
                (&mut info as *mut BITMAP).cast(),
            ) == 0
            {
                return None;
            }
            let (w, h) = (info.bmWidth, info.bmHeight);
            if !(1..=512).contains(&w) || !(1..=512).contains(&h) {
                return None;
            }
            let mut image = Pixmap::new(w as u32, h as u32)?;
            let mut dib: BITMAPINFO = zeroed();
            dib.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            dib.bmiHeader.biWidth = w;
            dib.bmiHeader.biHeight = -h;
            dib.bmiHeader.biPlanes = 1;
            dib.bmiHeader.biBitCount = 32;
            let dc = GetDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let n = GetDIBits(
                dc,
                bitmap,
                0,
                h as u32,
                image.data_mut().as_mut_ptr().cast(),
                &mut dib,
                DIB_RGB_COLORS,
            );
            ReleaseDC(null_mut(), dc);
            if n == 0 {
                return None;
            }
            for p in image.data_mut().chunks_exact_mut(4) {
                p.swap(0, 2);
                p[3] = 255;
            }
            Some(image)
        })();
        DeleteObject(bitmap);
        result
    }
}
impl Scanner {
    pub fn start(h: HWND, dir: PathBuf) -> Result<Self, String> {
        let (tx, requests) = channel::<Vec<(usize, PathBuf)>>();
        let (send, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let hwnd = h as usize;
        std::thread::Builder::new()
            .name("gallery".into())
            .spawn(move || {
                let notify = |msg| {
                    if send.send(msg).is_ok() {
                        unsafe {
                            PostMessageW(hwnd as HWND, READY, 0, 0);
                        }
                    }
                };
                let result = clips::scan(&dir, || flag.load(Relaxed));
                if flag.load(Relaxed) {
                    return;
                }
                notify(Response::List(result));
                if unsafe { CoInitializeEx(null_mut(), COINIT_MULTITHREADED as u32) } < 0 {
                    return;
                }
                while let Ok(jobs) = requests.recv() {
                    let jobs = requests.try_iter().last().unwrap_or(jobs);
                    for (i, path) in jobs {
                        if flag.load(Relaxed) {
                            break;
                        }
                        if let Some(image) = thumbnail(&path) {
                            notify(Response::Thumb(i, image));
                        }
                    }
                }
                unsafe {
                    CoUninitialize();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { stop, tx, rx })
    }
    pub fn page(&self, c: &mut Catalog) {
        let visible = c.visible().to_vec();
        for (i, item) in c.items.iter_mut().enumerate() {
            if !visible.contains(&i) {
                item.thumb = None;
            }
        }
        let _ = self.tx.send(
            visible
                .into_iter()
                .filter(|&i| !c.items[i].partial && c.items[i].thumb.is_none())
                .map(|i| (i, c.items[i].path.clone()))
                .collect(),
        );
    }
    pub fn update(&self, c: &mut Catalog) -> Result<(), String> {
        for event in self.rx.try_iter() {
            match event {
                Response::List(items) => {
                    c.loaded = true;
                    c.items = items?;
                    c.sort();
                    self.page(c);
                }
                Response::Thumb(i, p) => {
                    if c.visible().contains(&i) {
                        c.items[i].thumb = Some(p);
                    }
                }
            }
        }
        Ok(())
    }
}
extern "C" {
    fn preview_open(h: HWND, file: *const u16) -> *mut c_void;
    fn preview_close(p: *mut c_void);
    fn preview_control(p: *mut c_void, op: i32, at: i64) -> i64;
}
pub struct Player {
    window: HWND,
    p: *mut c_void,
}
impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            preview_close(self.p);
            DestroyWindow(self.window);
        }
    }
}
impl Player {
    pub fn open(parent: HWND, path: &Path, scale: f32) -> Option<Self> {
        unsafe {
            let h = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                null(),
                WS_CHILD | WS_VISIBLE | 4,
                0,
                0,
                1,
                1,
                parent,
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if h.is_null() {
                return None;
            }
            let player = Self {
                window: h,
                p: preview_open(h, wide(&path.to_string_lossy()).as_ptr()),
            };
            if player.p.is_null() {
                return None;
            }
            player.show(scale, true);
            Some(player)
        }
    }
    pub fn show(&self, scale: f32, on: bool) {
        unsafe {
            let d = |v: f32| (v * scale).round() as i32;
            SetWindowPos(
                self.window,
                HWND_TOP,
                d(26.),
                d(169.),
                d(376.),
                d(211.),
                SWP_NOACTIVATE | if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW },
            );
            if on {
                preview_control(self.p, 4, 0);
            }
        }
    }
    pub fn position(&self) -> Option<u64> {
        let n = unsafe { preview_control(self.p, 0, 0) };
        (n >= 0).then(|| (n as u64).saturating_mul(HZ) / 10_000_000)
    }
    pub fn control(&self, op: i32, at: u64) -> Result<(), String> {
        if unsafe { preview_control(self.p, op, (at.saturating_mul(10_000_000) / HZ) as i64) } < 0 {
            Err("Плеер Windows не поддерживает эту операцию.".into())
        } else {
            Ok(())
        }
    }
}
pub fn trash(h: HWND, item: &Item) -> Result<bool, String> {
    unsafe {
        if MessageBoxW(
            h,
            wide(&format!(
                "Удалить «{}»? Если корзина недоступна, файл будет удалён безвозвратно.",
                item.name
            ))
            .as_ptr(),
            wide("Flashback").as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) != IDYES
        {
            return Ok(false);
        }
        let mut name = wide(&item.path.to_string_lossy());
        name.push(0);
        let mut op: SHFILEOPSTRUCTW = zeroed();
        op.hwnd = h;
        op.wFunc = FO_DELETE;
        op.pFrom = name.as_ptr();
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI) as u16;
        if SHFileOperationW(&mut op) != 0 || op.fAnyOperationsAborted != 0 {
            Err("Файл не удалён.".into())
        } else {
            Ok(true)
        }
    }
}
pub struct Export(std::thread::JoinHandle<std::io::Result<PathBuf>>, bool);
impl Export {
    pub fn start(h: HWND, file: PathBuf, start: u64, end: Option<u64>) -> Result<Self, String> {
        let recovering = file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("partial"));
        let dest = clips::output(&file, end.is_some())?;
        let hwnd = h as usize;
        std::thread::Builder::new()
            .name("remux".into())
            .spawn(move || {
                let r = crate::remux::export(&file, &dest, start, end);
                unsafe {
                    PostMessageW(hwnd as HWND, DONE, 0, 0);
                }
                r
            })
            .map(|job| Self(job, recovering))
            .map_err(|e| e.to_string())
    }
    pub fn recovering(&self) -> bool {
        self.1
    }
    pub fn wait(self) -> Result<PathBuf, String> {
        self.0
            .join()
            .map_err(|_| "Ошибка экспорта.".to_string())?
            .map_err(|e| e.to_string())
    }
}
