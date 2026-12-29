// DXGI Desktop Duplication for an explicitly selected, locally attached monitor.
// No WGC capture item is created on this path, even on failure.
use super::{check, fb_copy, fb_pointer, Encoder, Res};
use crate::pointer;
use std::time::{Duration, Instant};
use windows::{
    core::{Error, Interface},
    Graphics::SizeInt32,
    Win32::{
        Foundation::E_ACCESSDENIED,
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Texture2D},
            Dxgi::*,
            Gdi::HMONITOR,
        },
    },
};

const FALLBACK: &str = "В разделе «Видео» выключите «Монитор без рамки (DXGI)».";
fn problem(e: Error) -> String {
    match e.code() {
        E_ACCESSDENIED => "Windows не разрешает захват этого рабочего стола.".into(),
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => {
            format!("Заняты сеансы DXGI. Закройте другую программу записи. {FALLBACK}")
        }
        _ => format!("Захват монитора DXGI · {e}. {FALLBACK}"),
    }
}
pub struct Monitor {
    output: IDXGIOutput1,
    monitor: HMONITOR,
    pub size: SizeInt32,
}
impl Monitor {
    pub fn find(dx: &IDXGIFactory1, monitor: HMONITOR, vendor: u32) -> Res<(IDXGIAdapter, Self)> {
        unsafe {
            for i in 0.. {
                let a = match dx.EnumAdapters1(i) {
                    Ok(a) => a,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(problem(e)),
                };
                if !super::allowed(a.GetDesc1().map_err(problem)?.VendorId, vendor) {
                    continue;
                }
                for j in 0.. {
                    let out = match a.EnumOutputs(j) {
                        Ok(o) => o,
                        Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                        Err(e) => return Err(problem(e)),
                    };
                    let info = out.GetDesc().map_err(problem)?;
                    if info.Monitor != monitor || !info.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let r = info.DesktopCoordinates;
                    return Ok((
                        a.cast().map_err(problem)?,
                        Self {
                            output: out.cast().map_err(problem)?,
                            monitor,
                            size: SizeInt32 {
                                Width: r.right - r.left,
                                Height: r.bottom - r.top,
                            },
                        },
                    ));
                }
            }
        }
        Err(format!(
            "Выбранный GPU не обслуживает этот монитор. {FALLBACK}"
        ))
    }
    fn duplicate(&self, device: &ID3D11Device) -> windows::core::Result<IDXGIOutputDuplication> {
        unsafe {
            let info = self.output.GetDesc()?;
            if info.Monitor != self.monitor || !info.AttachedToDesktop.as_bool() {
                return Err(Error::from_hresult(DXGI_ERROR_NOT_FOUND));
            }
            self.output.DuplicateOutput(device)
        }
    }
}

#[derive(Default)]
struct Pointer {
    pos: DXGI_OUTDUPL_POINTER_POSITION,
    bytes: Vec<u8>,
    valid: bool,
}
impl Pointer {
    unsafe fn update(
        &mut self,
        d: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        encoder: &Encoder,
    ) {
        if info.LastMouseUpdateTime != 0 {
            self.pos = info.PointerPosition;
        }
        if info.PointerShapeBufferSize == 0 {
            return;
        }
        self.valid = false;
        let n = info.PointerShapeBufferSize as usize;
        if n > pointer::MAX_BYTES {
            return;
        }
        self.bytes.resize(n, 0);
        let mut required = 0;
        let mut meta = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        if d.GetFramePointerShape(
            n as u32,
            self.bytes.as_mut_ptr().cast(),
            &mut required,
            &mut meta,
        )
        .is_err()
        {
            return;
        }
        let Some(bytes) = self.bytes.get(..required as usize) else {
            return;
        };
        if let Some(shape) = pointer::unpack(meta.Type, meta.Width, meta.Height, meta.Pitch, bytes)
        {
            self.valid = fb_pointer(
                encoder.0,
                shape.width,
                shape.height,
                shape.masked as u32,
                shape.pixels.as_ptr(),
            ) == 0;
        }
    }
}
pub struct Desktop {
    monitor: Monitor,
    device: ID3D11Device,
    session: Option<IDXGIOutputDuplication>,
    pointer: Pointer,
    cursor: bool,
    have_surface: bool,
    rotation: i32,
    recovery: Option<(Instant, Instant)>,
}
impl Desktop {
    pub fn start(monitor: Monitor, device: ID3D11Device, cursor: bool) -> Res<Self> {
        let session = monitor.duplicate(&device).map_err(problem)?;
        let rotation = unsafe { session.GetDesc() }.Rotation.0;
        Ok(Self {
            session: Some(session),
            monitor,
            device,
            cursor,
            have_surface: false,
            rotation,
            pointer: Pointer::default(),
            recovery: None,
        })
    }
    fn lost(&mut self) {
        self.session = None;
        self.have_surface = false;
        self.pointer = Pointer::default();
        let now = Instant::now();
        let first = self.recovery.map_or(now, |(first, _)| first);
        self.recovery = Some((first, now + Duration::from_millis(100)));
    }
    // On fullscreen mode switches re-open only the same output. Do not block the
    // audio clock or retry on a secure desktop or another screen.
    fn restore(&mut self) -> Res<bool> {
        let Some((first, next)) = self.recovery else {
            return Ok(true);
        };
        if first.elapsed() > Duration::from_secs(3) {
            return Err(format!("Монитор недоступен после смены режима. {FALLBACK}"));
        }
        if self.session.is_some() {
            return Ok(true);
        }
        if Instant::now() < next {
            return Ok(false);
        }
        match self.monitor.duplicate(&self.device) {
            Ok(session) => {
                self.rotation = unsafe { session.GetDesc() }.Rotation.0;
                self.session = Some(session);
                Ok(true)
            }
            Err(e)
                if matches!(
                    e.code(),
                    DXGI_ERROR_ACCESS_LOST
                        | DXGI_ERROR_UNSUPPORTED
                        | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
                ) =>
            {
                self.lost();
                Ok(false)
            }
            Err(e) => Err(problem(e)),
        }
    }
    pub fn grab(&mut self, encoder: &Encoder, timeout: u32) -> Res<bool> {
        if !self.restore()? {
            return Ok(false);
        }
        let Some(dup) = self.session.as_ref() else {
            return Ok(false);
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut surface = None;
        unsafe {
            match dup.AcquireNextFrame(timeout, &mut info, &mut surface) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    self.lost();
                    return Ok(false);
                }
                Err(e) => return Err(problem(e)),
            }
            // ReleaseFrame is unconditional after a successful acquire, including on a
            // failed interface query, allocation error or a failed GPU copy.
            // Pointer-only notifications have LastPresentTime == 0. If the
            // pointer is excluded or stays hidden, the target texture is valid.
            let copied = (|| -> Res<bool> {
                let previous = self.pointer.pos;
                if self.cursor {
                    self.pointer.update(dup, &info, encoder);
                }
                let pos = self.pointer.pos;
                let visible_change = self.cursor
                    && (previous.Visible != pos.Visible
                        || pos.Visible.as_bool()
                            && (info.PointerShapeBufferSize > 0
                                || previous.Position != pos.Position));
                if self.have_surface && info.LastPresentTime == 0 && !visible_change {
                    return Ok(false);
                }
                let raw = surface
                    .as_ref()
                    .ok_or("DXGI не вернул изображение монитора.")?;
                let tex: ID3D11Texture2D = raw.cast().map_err(problem)?;
                let draw = self.cursor && pos.Visible.as_bool() && self.pointer.valid;
                check(
                    fb_copy(
                        encoder.0,
                        tex.as_raw(),
                        pos.Position.x,
                        pos.Position.y,
                        draw as i32,
                        self.rotation,
                    ),
                    "DXGI / масштабирование",
                )?;
                Ok(true)
            })();
            drop(surface);
            if let Err(e) = dup.ReleaseFrame() {
                if e.code() == DXGI_ERROR_ACCESS_LOST {
                    self.lost();
                    return Ok(false);
                }
                return Err(problem(e));
            }
            let updated = copied?;
            self.have_surface |= updated;
            self.recovery = None;
            Ok(updated)
        }
    }
}
