#[path = "desktop.rs"]
mod desktop;
use crate::{
    config::Settings,
    mp4::Params,
    ring::Sample,
    system::{resolve, Target},
};
use desktop::{Desktop, Monitor};
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use windows::{
    core::{factory, IInspectable, Interface},
    Foundation::{EventRegistrationToken, TypedEventHandler},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::*,
        Graphics::{Direct3D::*, Direct3D11::*, Dxgi::*, Gdi::HMONITOR},
        System::WinRT::{Direct3D11::*, Graphics::Capture::*},
    },
};
type Res<T> = Result<T, String>;
fn allowed(id: u32, requested: u32) -> bool {
    matches!(id, 0x10de | 0x1002 | 0x8086) && (requested == 0 || id == requested)
}
// Check driver files without loading vendors just to populate the list.
// Capability of the requested codec is confirmed by the chosen encoder on start.
fn driver(vendor: u32) -> bool {
    let mut buf = [0u16; 512];
    let len = unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(buf.as_mut_ptr(), 512)
    } as usize;
    if len == 0 || len >= buf.len() {
        return true;
    }
    let system = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    match vendor {
        0x10de => system.join("nvEncodeAPI64.dll").is_file(),
        0x1002 => system.join("amfrt64.dll").is_file(),
        0x8086 => ["libvpl.dll", "vpl.dll"].iter().any(|name| {
            system.join(name).is_file()
                || std::env::current_exe().is_ok_and(|p| p.with_file_name(name).is_file())
        }),
        _ => false,
    }
}
pub fn adapters() -> Vec<(String, String)> {
    let mut v = vec![("0".into(), "Авто   ·   GPU монитора или окна".into())];
    unsafe {
        if let Ok(dx) = CreateDXGIFactory1::<IDXGIFactory1>() {
            for i in 0..16 {
                let Ok(a) = dx.EnumAdapters1(i) else { break };
                let Ok(d) = a.GetDesc1() else { continue };
                if allowed(d.VendorId, 0) && driver(d.VendorId) {
                    let id = d.VendorId.to_string();
                    if !v.iter().any(|(k, _)| k == &id) {
                        v.push((
                            id,
                            format!(
                                "{}   ·   {}",
                                crate::config::gpu(d.VendorId),
                                crate::system::string(&d.Description)
                            ),
                        ));
                    }
                }
            }
        }
    }
    v
}
fn err(e: windows::core::Error) -> String {
    format!("Windows Graphics Capture · {e}")
}
const PIXEL: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
extern "C" {
    fn fb_init(
        out: *mut *mut c_void,
        dev: *mut c_void,
        w: u32,
        h: u32,
        fps: u32,
        bits: u32,
        preset: u32,
        gop: u32,
        hevc: i32,
        vendor: u32,
        compatible: u32,
        asynchronous: u32,
        vbr: u32,
        status: *mut crate::nv_status::Status,
    ) -> i32;
    fn fb_close(ctx: *mut c_void);
    fn fb_copy(
        ctx: *mut c_void,
        source: *mut c_void,
        x: i32,
        y: i32,
        draw: i32,
        rotation: i32,
    ) -> i32;
    fn fb_pointer(ctx: *mut c_void, w: u32, h: u32, masked: u32, pixels: *const u8) -> i32;
    fn fb_encode(ctx: *mut c_void, idx: u64, force: i32, out: *mut *mut u8, len: *mut u32) -> i32;
    fn fb_motion(ctx: *mut c_void, fresh: i32, enabled: i32) -> i32;
    fn fb_release(ctx: *mut c_void) -> i32;
    fn fb_async_enabled(ctx: *mut c_void) -> i32;
    fn fb_async_submit(ctx: *mut c_void, idx: u64, force: i32) -> i32;
    fn fb_async_read(ctx: *mut c_void, wait: u32, out: *mut *mut u8, len: *mut u32) -> i32;
    fn fb_async_release(ctx: *mut c_void) -> i32;
}
struct Encoder(*mut c_void);
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { fb_close(self.0) }
    }
}
fn check(code: i32, where_: &str) -> Res<()> {
    if code == 0 {
        Ok(())
    } else if code == -200 {
        Err("Для Quick Sync нужен диспетчер Intel oneVPL 2.x (libvpl.dll).".into())
    } else if code == -100 {
        Err("Не найден AMD AMF. Проверьте драйвер Radeon.".into())
    } else if matches!(code, -2 | -3 | 15) {
        Err(format!(
            "Драйвер NVIDIA не поддерживает NVENC API 12.1. Обновите его. Код {code}."
        ))
    } else {
        Err(format!(
            "GPU · {where_} · код {code} (0x{code:08X}). Проверьте разрешение и драйвер."
        ))
    }
}
struct Graphics {
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    token: EventRegistrationToken,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    device: IDirect3DDevice,
    previous_time: Option<i64>,
    size: SizeInt32,
}
impl Drop for Graphics {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Graphics {
    fn start(target: Target, d: &ID3D11Device, cursor: bool) -> Res<Self> {
        unsafe {
            if !GraphicsCaptureSession::IsSupported().map_err(err)? {
                return Err("Windows не разрешает захват.".into());
            }
            let fac: IGraphicsCaptureItemInterop =
                factory::<GraphicsCaptureItem, _>().map_err(err)?;
            let item: GraphicsCaptureItem = match target {
                Target::Monitor(m) => fac.CreateForMonitor(HMONITOR(m)),
                Target::Window(h) => fac.CreateForWindow(HWND(h)),
            }
            .map_err(err)?;
            let size = item.Size().map_err(err)?;
            if size.Width <= 1 || size.Height <= 1 {
                return Err("Разверните окно для захвата.".into());
            }
            let device: IDirect3DDevice =
                CreateDirect3D11DeviceFromDXGIDevice(&d.cast::<IDXGIDevice>().map_err(err)?)
                    .and_then(|d| d.cast())
                    .map_err(err)?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, PIXEL, 2, size)
                .map_err(err)?;
            let session = pool.CreateCaptureSession(&item).map_err(err)?;
            session.SetIsCursorCaptureEnabled(cursor).map_err(err)?;
            let closed = Arc::new(AtomicBool::new(false));
            let flag = closed.clone();
            let token = item
                .Closed(
                    &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                        flag.store(true, Ordering::Release);
                        Ok(())
                    }),
                )
                .map_err(err)?;
            let camera = Self {
                item,
                closed,
                token,
                session,
                pool,
                device,
                previous_time: None,
                size,
            };
            camera.session.StartCapture().map_err(err)?;
            Ok(camera)
        }
    }
    fn grab(&mut self, encoder: &Encoder, eco: bool) -> Res<bool> {
        unsafe {
            if self.closed.load(Ordering::Acquire) {
                return Err("Источник захвата закрыт.".into());
            }
            let mut newest = None;
            for _ in 0..2 {
                match self.pool.TryGetNextFrame() {
                    Ok(frame) => {
                        if let Some(old) = newest.replace(frame) {
                            let _ = old.Close();
                        }
                    }
                    Err(e) if e.code().0 == 0 || e.code() == E_POINTER => break,
                    Err(e) => return Err(err(e)),
                }
            }
            if let Some(frame) = newest {
                let size = frame.ContentSize().map_err(err)?;
                if size != self.size {
                    frame.Close().map_err(err)?;
                    if size.Width > 1 && size.Height > 1 {
                        self.pool
                            .Recreate(&self.device, PIXEL, 2, size)
                            .map_err(err)?;
                        self.size = size;
                        self.previous_time = None;
                    }
                } else {
                    // Avoid a second copy for the same WGC presentation. A
                    // missing/zero timestamp must never suppress a new frame.
                    let stamp = if eco {
                        frame
                            .SystemRelativeTime()
                            .ok()
                            .map(|t| t.Duration)
                            .filter(|x| *x > 0)
                    } else {
                        None
                    };
                    if stamp.is_some() && self.previous_time == stamp {
                        frame.Close().map_err(err)?;
                        return Ok(false);
                    }
                    self.previous_time = stamp;
                    let access: IDirect3DDxgiInterfaceAccess =
                        frame.Surface().and_then(|x| x.cast()).map_err(err)?;
                    let tex: ID3D11Texture2D = access.GetInterface().map_err(err)?;
                    check(
                        fb_copy(encoder.0, tex.as_raw(), 0, 0, 0, 1),
                        "масштабирование",
                    )?;
                    drop(tex);
                    drop(access);
                    frame.Close().map_err(err)?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}
enum Input {
    Duplication(Desktop),
    Wgc(Graphics),
}
pub struct Camera {
    input: Input,
    encoder: Encoder,
    headers: Params,
    hevc: bool,
    av1: Option<crate::av1::Av1>,
    adapter: IDXGIAdapter,
    pub preset: u32,
    pub compatible: bool,
    pub vendor: u32,
    pub gpu: String,
    pub luid: (u32, i32),
    pub audio_pid: Option<u32>,
    pub w: u16,
    pub h: u16,
    pub fps: u32,
    pub refresh_unknown: bool,
    pub asynchronous: bool,
    queued: std::collections::VecDeque<(FrameJob, std::time::Instant)>,
}

pub struct FrameJob {
    pub slot: u64,
    pub pts: u64,
    pub force: bool,
    pub fresh: bool,
    pub timer: Option<std::time::Instant>,
}
impl Camera {
    pub fn start(cfg: &Settings) -> Res<Self> {
        unsafe {
            let target = if cfg.game_window != 0 {
                let h = cfg.game_window as windows_sys::Win32::Foundation::HWND;
                if !crate::games::identity(h).is_some_and(|(n, pid)| {
                    pid == cfg.game_pid
                        && (cfg.use_duplication()
                            || cfg.source.eq_ignore_ascii_case(&format!("win:{n}|{n}")))
                }) {
                    return Err("Игровое окно закрылось.".into());
                }
                if cfg.use_duplication() {
                    resolve(&cfg.source)?
                } else {
                    Target::Window(h)
                }
            } else {
                resolve(&cfg.source)?
            };
            let refresh = if cfg.fps == 0 {
                crate::system::refresh_rate(&target)
            } else {
                None
            };
            let refresh_unknown = cfg.fps == 0 && refresh.is_none();
            let mut actual = cfg.clone();
            actual.fps = crate::cadence::resolved_fps(cfg.fps, refresh);
            let cfg = &actual;
            let audio_pid = if cfg.game_pid != 0 {
                Some(cfg.game_pid)
            } else if let Target::Window(hwnd) = &target {
                let mut pid = 0;
                windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                    *hwnd, &mut pid,
                );
                (pid > 0).then_some(pid)
            } else {
                None
            };
            let dx: IDXGIFactory1 = CreateDXGIFactory1().map_err(err)?;
            let (adapter, monitor) = match &target {
                Target::Monitor(handle) if cfg.use_duplication() => {
                    let (adapter, m) = Monitor::find(&dx, HMONITOR(*handle), cfg.encoder)?;
                    (adapter, Some(m))
                }
                _ => {
                    let a = (0..16)
                        .filter_map(|i| dx.EnumAdapters1(i).ok())
                        .filter(|a| {
                            a.GetDesc1().is_ok_and(|d| {
                                allowed(d.VendorId, cfg.encoder)
                                    && (cfg.encoder != 0 || driver(d.VendorId))
                            })
                        })
                        .min_by_key(|a| {
                            a.GetDesc1().map_or(3, |d| match d.VendorId {
                                0x10de => 0,
                                0x1002 => 1,
                                _ => 2,
                            })
                        })
                        .ok_or("Не найден подходящий GPU с аппаратным кодированием.")?;
                    let adapter: IDXGIAdapter = a.cast().map_err(err)?;

                    (adapter, None)
                }
            };
            let desc = adapter.GetDesc().map_err(err)?;
            let vendor = desc.VendorId;
            let mut d = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                if vendor == 0x10de {
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT
                } else {
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                },
                None,
                D3D11_SDK_VERSION,
                Some(&mut d),
                None,
                None,
            )
            .map_err(err)?;
            let d = d.ok_or("Не удалось создать устройство Direct3D 11")?;
            let mt: ID3D11Multithread = d
                .GetImmediateContext()
                .and_then(|ctx| ctx.cast())
                .or_else(|_| d.cast())
                .map_err(err)?;
            let _ = mt.SetMultithreadProtected(true);

            let (input, size) = if let Some(monitor) = monitor {
                let size = monitor.size;
                (
                    Input::Duplication(Desktop::start(monitor, d.clone(), cfg.cursor)?),
                    size,
                )
            } else {
                let wgc = Graphics::start(target, &d, cfg.cursor)?;
                let size = wgc.size;
                (Input::Wgc(wgc), size)
            };
            if size.Width <= 1 || size.Height <= 1 {
                return Err("Источник не выдаёт кадры.".into());
            }
            let (w, h) = if cfg.width == 0 {
                (size.Width as u32 & !1, size.Height as u32 & !1)
            } else {
                (cfg.width, cfg.height)
            };
            if w > 4096 || h > 4096 {
                return Err("Выберите размер до 4096 × 4096.".into());
            }
            let gpu = crate::system::string(&desc.Description);
            let start = |compatible: bool, asynchronous: bool| {
                let mut encoder = Encoder(null_mut());
                let mut status = crate::nv_status::Status::default();
                let preset = if compatible {
                    4
                } else if vendor != 0x10de {
                    cfg.preset
                } else {
                    cfg.smart.preset(w, h, cfg.fps, cfg.preset)
                };
                let rc = fb_init(
                    &mut encoder.0,
                    d.as_raw(),
                    w,
                    h,
                    cfg.fps,
                    cfg.kbps * 1000,
                    preset,
                    cfg.gop,
                    if cfg.av1 { 2 } else { cfg.hevc as i32 },
                    vendor,
                    compatible as u32,
                    asynchronous as u32,
                    cfg.smart.vbr as u32,
                    &mut status,
                );
                (encoder, rc, status, preset)
            };
            let request_async = cfg.async_nvenc && vendor == 0x10de;
            let (mut encoder, mut rc, mut status, mut preset) = start(false, request_async);
            if request_async && rc != 0 {
                drop(encoder);
                (encoder, rc, status, preset) = start(false, false);
            }
            let compatible = status.retry(cfg.compatible_nvenc, vendor, rc);
            if compatible {
                let primary = status.error(cfg, rc, &gpu, (w, h));
                // The driver can retain the failed session. Release all its resources
                // before making the only retry on the same D3D device and codec.
                drop(encoder);
                (encoder, rc, status, preset) = start(true, false);
                if rc != 0 {
                    let mut second = cfg.clone();
                    second.preset = preset;
                    return Err(format!(
                        "{primary}\nПовтор P4 · {}",
                        status.error(&second, rc, &gpu, (w, h))
                    ));
                }
            }
            if rc != 0 && vendor == 0x10de && status.step != 0 {
                return Err(status.error(cfg, rc, &gpu, (w, h)));
            }
            check(rc, "запуск")?;

            let asynchronous = fb_async_enabled(encoder.0) != 0;
            Ok(Self {
                input,
                encoder,
                headers: Params::default(),
                hevc: cfg.hevc,
                av1: cfg.av1.then(crate::av1::Av1::default),
                gpu,
                adapter,
                luid: (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart),
                vendor,
                preset,
                compatible,
                audio_pid,
                w: w as u16,
                h: h as u16,
                fps: cfg.fps,
                refresh_unknown,
                asynchronous,
                queued: std::collections::VecDeque::with_capacity(if asynchronous { 4 } else { 0 }),
            })
        }
    }
    pub fn video_memory(&self) -> Option<u64> {
        unsafe {
            let monitor: IDXGIAdapter3 = self.adapter.cast().ok()?;
            let mut m = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            monitor
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut m)
                .ok()?;
            Some(m.CurrentUsage)
        }
    }
    pub fn grab(&mut self, timeout: u32, eco: bool) -> Res<bool> {
        let updated = match &mut self.input {
            Input::Duplication(desktop) => desktop.grab(&self.encoder, timeout)?,
            Input::Wgc(graphics) => graphics.grab(&self.encoder, eco)?,
        };
        Ok(updated)
    }
    pub fn motion(&mut self, fresh: bool, enabled: bool) -> i32 {
        unsafe { fb_motion(self.encoder.0, fresh as i32, enabled as i32) }
    }
    pub fn codec_config(&self) -> Res<Vec<u8>> {
        if let Some(av1) = &self.av1 {
            return av1.config().map_err(|e| e.to_string());
        }
        self.headers.config(self.hevc).map_err(|e| e.to_string())
    }
    // A full asynchronous queue drops this submission instead of allowing an
    // unbounded GPU allocation or blocking the capture clock.
    pub fn submit(&mut self, job: FrameJob) -> Res<bool> {
        debug_assert!(self.asynchronous);
        let rc = unsafe { fb_async_submit(self.encoder.0, job.slot, job.force as i32) };
        if rc == 1 {
            return Ok(false);
        }
        check(rc, "асинхронная отправка")?;
        self.queued.push_back((job, std::time::Instant::now()));
        Ok(true)
    }
    pub fn poll(&mut self, wait: bool) -> Res<Option<(Sample, FrameJob)>> {
        let Some((_, submitted)) = self.queued.front() else {
            return Ok(None);
        };
        if submitted.elapsed() >= std::time::Duration::from_secs(3) {
            return Err("NVENC: асинхронный кодировщик не отвечает. Отключите NVENC async.".into());
        }
        unsafe {
            let mut p = null_mut();
            let mut len = 0;
            let rc = fb_async_read(
                self.encoder.0,
                if wait { 2000 } else { 0 },
                &mut p,
                &mut len,
            );
            if rc == 1 {
                return if wait {
                    Err("NVENC: ожидание асинхронного кадра истекло.".into())
                } else {
                    Ok(None)
                };
            }
            check(rc, "асинхронное чтение")?;
            let (job, _) = self.queued.pop_front().unwrap();
            let decoded = self.decode(p, len, job.pts, job.force);
            check(
                fb_async_release(self.encoder.0),
                "освобождение асинхронного кадра",
            )?;
            decoded.map(|sample| Some((sample, job)))
        }
    }
    unsafe fn decode(&mut self, p: *mut u8, len: u32, pts: u64, force: bool) -> Res<Sample> {
        if p.is_null() || len == 0 {
            return Err("Кодировщик не выдал видеопоток.".into());
        }
        let buf = std::slice::from_raw_parts(p, len as usize);
        let decoded = if let Some(av1) = &mut self.av1 {
            av1.decode(buf)
        } else {
            self.headers.decode(buf, self.hevc)
        };
        let (key, bytes) = decoded.map_err(|e| e.to_string())?;
        if force && !key {
            return Err("Не удалось получить ключевой кадр.".into());
        }
        Ok(Sample {
            pts,
            track: 0,
            key,
            data: bytes,
        })
    }
    pub fn encode(&mut self, idx: u64, pts: u64, force: bool) -> Res<Sample> {
        unsafe {
            let mut p = null_mut();
            let mut len = 0;
            check(
                fb_encode(self.encoder.0, idx, force as i32, &mut p, &mut len),
                "кодирование",
            )?;
            let decoded = self.decode(p, len, pts, force);
            check(fb_release(self.encoder.0), "освобождение кадра")?;
            decoded
        }
    }
}

#[cfg(test)]
mod motion_tests {
    use super::*;
    #[test]
    fn warp_gpu_motion() {
        extern "C" {
            fn fb_motion_test(device: *mut c_void) -> i32;
        }
        unsafe {
            let mut dev = None;
            D3D11CreateDevice(
                None,
                windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
            .unwrap();
            assert_eq!(fb_motion_test(dev.unwrap().as_raw()), 1);
        }
    }
}
