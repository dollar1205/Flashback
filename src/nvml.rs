//! A diagnostic view owns this subscription. All driver calls (including
//! library init and shutdown) stay off the UI and capture threads.
use std::{
    ffi::{c_char, c_void, CString},
    ptr::null_mut,
    sync::mpsc::{sync_channel, Receiver, SyncSender},
};
use windows_sys::Wdk::Graphics::Direct3D::*;
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE, LUID},
    System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
};

type Adapter = (u32, i32);
type Device = *mut c_void;
type Init = unsafe extern "C" fn() -> i32;
type ByBus = unsafe extern "C" fn(*const c_char, *mut Device) -> i32;
type Count = unsafe extern "C" fn(*mut u32) -> i32;
type ByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
type Query = unsafe extern "C" fn(Device, *mut u32, *mut u32) -> i32;

// D3D adapter order is unrelated to the ordering used by NVML.
fn bus_id((low, high): Adapter) -> Option<CString> {
    unsafe {
        let mut a = D3DKMT_OPENADAPTERFROMLUID {
            AdapterLuid: LUID {
                LowPart: low,
                HighPart: high,
            },
            hAdapter: 0,
        };
        if D3DKMTOpenAdapterFromLuid(&mut a) < 0 {
            return None;
        }
        let mut addr: D3DKMT_ADAPTERADDRESS = std::mem::zeroed();
        let result = D3DKMTQueryAdapterInfo(&mut D3DKMT_QUERYADAPTERINFO {
            hAdapter: a.hAdapter,
            Type: KMTQAITYPE_ADAPTERADDRESS,
            pPrivateDriverData: std::ptr::addr_of_mut!(addr).cast(),
            PrivateDriverDataSize: std::mem::size_of_val(&addr) as u32,
        });
        D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: a.hAdapter,
        });
        if result < 0 || addr.BusNumber > 255 || addr.DeviceNumber > 31 || addr.FunctionNumber > 7 {
            return None;
        }
        CString::new(format!(
            "00000000:{:02X}:{:02X}.{}",
            addr.BusNumber, addr.DeviceNumber, addr.FunctionNumber
        ))
        .ok()
    }
}

struct Library {
    module: HMODULE,
    shutdown: Option<Init>,
}
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            if let Some(shutdown) = self.shutdown {
                shutdown();
            }
            FreeLibrary(self.module);
        }
    }
}
struct Meter {
    _lib: Library,
    device: Device,
    query: Query,
}
impl Meter {
    fn open(id: Adapter) -> Option<Self> {
        unsafe {
            let module = LoadLibraryExW(
                windows_sys::core::w!("nvml.dll"),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if module.is_null() {
                return None;
            }
            let mut lib = Library {
                module,
                shutdown: None,
            };
            macro_rules! function {
                ($name:literal,$ty:ty) => {{
                    let symbol = GetProcAddress(module, concat!($name, "\0").as_ptr())?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(symbol)
                }};
            }
            let init = function!("nvmlInit_v2", Init);
            let stop = function!("nvmlShutdown", Init);
            let by_bus = function!("nvmlDeviceGetHandleByPciBusId_v2", ByBus);
            let query = function!("nvmlDeviceGetEncoderUtilization", Query);
            if init() != 0 {
                return None;
            }
            lib.shutdown = Some(stop);
            let mut device = null_mut();
            if bus_id(id).is_none_or(|pci| by_bus(pci.as_ptr(), &mut device) != 0) {
                // A one-device system is unambiguous if the PCI lookup is not
                // offered by WDDM. Never guess a device on multi-GPU systems.
                let count = function!("nvmlDeviceGetCount_v2", Count);
                let by_index = function!("nvmlDeviceGetHandleByIndex_v2", ByIndex);
                let mut n = 0;
                if count(&mut n) != 0 || n != 1 || by_index(0, &mut device) != 0 {
                    return None;
                }
            }
            if device.is_null() {
                return None;
            }
            Some(Self {
                _lib: lib,
                device,
                query,
            })
        }
    }
    fn read(&self) -> Option<u32> {
        let (mut value, mut period) = (0, 0);
        let rc = unsafe { (self.query)(self.device, &mut value, &mut period) };
        (rc == 0 && value <= 100).then_some(value)
    }
}

pub struct Subscription {
    id: Adapter,
    request: SyncSender<()>,
    answer: Receiver<Option<u32>>,
}
impl Subscription {
    fn start(id: Adapter) -> Option<Self> {
        let (request, work) = sync_channel(1);
        let (tx, answer) = sync_channel(1);
        std::thread::Builder::new()
            .name("nvenc-meter".into())
            .spawn(move || {
                let Some(meter) = Meter::open(id) else {
                    return;
                };
                while work.recv().is_ok() {
                    if tx.send(meter.read()).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            id,
            request,
            answer,
        })
    }
    pub fn tick(owner: &mut Option<Self>, id: Option<Adapter>) -> Option<u32> {
        if owner.as_ref().map(|s| s.id) != id {
            *owner = id.and_then(Self::start);
        }
        let s = owner.as_ref()?;
        let reading = s.answer.try_recv().ok().flatten();
        let _ = s.request.try_send(());
        reading
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subscription_requires_an_adapter_and_releases_it() {
        let mut owner = None;
        assert_eq!(Subscription::tick(&mut owner, None), None);
        assert!(owner.is_none());
        let id = (u32::MAX, -1);
        assert!(bus_id(id).is_none());
        for _ in 0..3 {
            let _ = Subscription::tick(&mut owner, Some(id));
            let reading = owner
                .as_ref()
                .unwrap()
                .answer
                .recv_timeout(std::time::Duration::from_secs(10));
            match reading {
                Ok(Some(n)) => assert!(n <= 100),
                Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
                Err(e) => panic!("{e}"),
            }
            assert_eq!(Subscription::tick(&mut owner, None), None);
            assert!(owner.is_none());
        }
    }
}
