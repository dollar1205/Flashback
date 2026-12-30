// WASAPI loopback, process loopback and microphone. All streams are clocked from QPC,
// converted by the Windows audio engine and mixed into a 48 kHz stereo timeline.
use crate::{
    config::Settings,
    ring::{Sample, HZ},
    system::{app_pid, wide},
    voice::{self, Voice, VoiceSettings},
};
use std::{
    collections::VecDeque,
    mem::ManuallyDrop,
    ptr::null_mut,
    sync::mpsc::{sync_channel, SyncSender},
    time::Duration,
};
use windows::{
    core::{imp, implement, Error, Interface, HRESULT, PCWSTR, PROPVARIANT},
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::E_FAIL,
        Media::{Audio::*, MediaFoundation::*},
        System::Com::*,
    },
};
type W<T> = windows::core::Result<T>;
type Res<T> = Result<T, String>;
fn fail(e: Error) -> String {
    format!("Звук Windows · {e}")
}
fn enumerator() -> W<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}
pub fn endpoints(mic: bool) -> W<Vec<(String, String)>> {
    unsafe {
        let devices = enumerator()?
            .EnumAudioEndpoints(if mic { eCapture } else { eRender }, DEVICE_STATE_ACTIVE)?;
        let mut v = vec![];
        for i in 0..devices.GetCount()? {
            let d = devices.Item(i)?;
            let raw = d.GetId()?;
            let id = raw.to_string();
            CoTaskMemFree(Some(raw.0.cast()));
            let name = d
                .OpenPropertyStore(STGM_READ)?
                .GetValue(&PKEY_Device_FriendlyName)?
                .to_string();
            v.push((format!("id:{}", id?), name));
        }
        Ok(v)
    }
}
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Ready(SyncSender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
    fn ActivateCompleted(&self, _: Option<&IActivateAudioInterfaceAsyncOperation>) -> W<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}
fn process(pid: u32, exclude: bool) -> Res<IAudioClient> {
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if exclude {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        };
        let mut raw: imp::PROPVARIANT = std::mem::zeroed();
        raw.Anonymous.Anonymous.vt = 65; // VT_BLOB
        raw.Anonymous.Anonymous.Anonymous.blob = imp::BLOB {
            cbSize: std::mem::size_of_val(&params) as u32,
            pBlobData: std::ptr::addr_of_mut!(params).cast(),
        };
        // The blob is borrowed stack storage, never free it through PropVariantClear.
        let prop = ManuallyDrop::new(PROPVARIANT::from_raw(raw));
        let (tx, rx) = sync_channel(1);
        let cb: IActivateAudioInterfaceCompletionHandler = Ready(tx).into();
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &cb,
        )
        .map_err(fail)?;
        rx.recv_timeout(Duration::from_secs(6))
            .map_err(|_| "Программа не ответила при подключении звука.".to_owned())?;
        let mut status = HRESULT(0);
        let mut obj = None;
        op.GetActivateResult(&mut status, &mut obj).map_err(fail)?;
        status.ok().map_err(fail)?;
        obj.ok_or("Windows не вернула аудиоклиент.")?
            .cast()
            .map_err(fail)
    }
}
fn endpoint(id: &str, mic: bool) -> W<IAudioClient> {
    unsafe {
        let en = enumerator()?;
        let d = if let Some(k) = id.strip_prefix("id:") {
            en.GetDevice(PCWSTR(wide(k).as_ptr()))?
        } else if id == "default" {
            en.GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole)?
        } else {
            return Err(Error::from_hresult(E_FAIL));
        };
        d.Activate(CLSCTX_ALL, None)
    }
}
struct Source {
    slot: usize,
    client: IAudioClient,
    reader: IAudioCaptureClient,
    queue: VecDeque<[i16; 2]>,
}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
pub fn qpc() -> i64 {
    unsafe {
        use windows_sys::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        let mut count = 0;
        let mut freq = 0;
        QueryPerformanceCounter(&mut count);
        QueryPerformanceFrequency(&mut freq);
        (count as i128 * 10_000_000 / freq.max(1) as i128) as i64
    }
}
// On-demand mic audition waits on the WASAPI capture endpoint.
struct MicEvent(std::os::windows::io::OwnedHandle);
impl MicEvent {
    fn new() -> Res<Self> {
        use std::os::windows::io::FromRawHandle;
        unsafe {
            let h = windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
            );
            if h.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(Self(std::os::windows::io::OwnedHandle::from_raw_handle(h)))
        }
    }
    fn handle(&self) -> windows::Win32::Foundation::HANDLE {
        use std::os::windows::io::AsRawHandle;
        windows::Win32::Foundation::HANDLE(self.0.as_raw_handle())
    }
    fn wait(&self) {
        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(self.handle().0, 50);
        }
    }
}
impl Source {
    fn open(slot: usize, key: &str, wake: Option<&MicEvent>) -> Res<Self> {
        Self::connect(slot, key, wake, None)
    }
    fn connect(
        slot: usize,
        key: &str,
        wake: Option<&MicEvent>,
        process_id: Option<u32>,
    ) -> Res<Self> {
        unsafe {
            let mic = slot == 2;
            let c = if let Some(pid) = process_id {
                process(pid, key.starts_with("except:"))?
            } else {
                endpoint(key, mic).map_err(fail)?
            };
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 192000,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | if wake.is_some() {
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                } else {
                    0
                }
                | if mic { 0 } else { AUDCLNT_STREAMFLAGS_LOOPBACK };
            c.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)
                .map_err(fail)?;
            if let Some(e) = wake {
                c.SetEventHandle(e.handle()).map_err(fail)?;
            }
            let reader = c.GetService().map_err(fail)?;
            Ok(Self {
                slot,
                client: c,
                reader,
                queue: VecDeque::with_capacity(8192),
            })
        }
    }
    fn poll(&mut self, origin: i64, base: u64, now: u64) -> W<()> {
        unsafe {
            for _ in 0..64 {
                if self.reader.GetNextPacketSize()? == 0 {
                    break;
                }
                let (mut data, mut count, mut flags, mut stamp) = (null_mut(), 0, 0, 0);
                self.reader
                    .GetBuffer(&mut data, &mut count, &mut flags, None, Some(&mut stamp))?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                let arrival = now as i64 - count as i64;
                let pos = (((stamp as i128 - origin as i128) * HZ as i128) / 10_000_000) as i64;
                let pos = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0
                    || (pos - arrival).abs() > 24000
                {
                    arrival
                } else {
                    pos
                };
                let tail = base as i64 + self.queue.len() as i64;
                let diff = pos - tail;
                let skip = if diff > 96 {
                    self.queue
                        .resize(self.queue.len() + diff.min(48000) as usize, [0, 0]);
                    0
                } else if diff < -96 {
                    (-diff) as usize
                } else {
                    0
                };
                if self.slot == 2 && !silent && METER.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut peak = 0;
                    for i in 0..count as usize * 2 {
                        peak = peak
                            .max(data.cast::<i16>().add(i).read_unaligned().unsigned_abs() as u32);
                    }
                    PEAK.fetch_max(peak, std::sync::atomic::Ordering::Relaxed);
                }
                let n = (count as usize).saturating_sub(skip);
                if n != 0 {
                    if silent {
                        self.queue.resize(self.queue.len() + n, [0; 2]);
                    } else if data.cast::<[i16; 2]>().is_aligned() {
                        self.queue.extend(
                            std::slice::from_raw_parts(data.cast::<[i16; 2]>().add(skip), n)
                                .iter()
                                .copied(),
                        );
                    } else {
                        for i in skip..count as usize {
                            self.queue
                                .push_back(data.cast::<[i16; 2]>().add(i).read_unaligned());
                        }
                    }
                }
                self.reader.ReleaseBuffer(count)?;
            }
            Ok(())
        }
    }
}

struct Aac {
    m: IMFTransform,
    output: Option<(IMFSample, IMFMediaBuffer)>,
    input_cache: Option<(IMFSample, IMFMediaBuffer)>,
    total: u64,
}
impl Aac {
    fn new(kbps: u32) -> W<Self> {
        unsafe {
            let m: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
            for enc in [false, true] {
                let ty = MFCreateMediaType()?;
                ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                ty.SetGUID(
                    &MF_MT_SUBTYPE,
                    if enc {
                        &MFAudioFormat_AAC
                    } else {
                        &MFAudioFormat_PCM
                    },
                )?;
                ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
                ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                if enc {
                    ty.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, kbps * 125)?;
                    ty.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                    m.SetOutputType(0, &ty, 0)?;
                } else {
                    ty.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
                    ty.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192000)?;
                    m.SetInputType(0, &ty, 0)?;
                }
            }
            let info = m.GetOutputStreamInfo(0)?;
            // Only reuse an input sample when the transform explicitly says
            // it does not retain references after ProcessInput returns.
            let mut input_info = MFT_INPUT_STREAM_INFO::default();
            // Failure to query capabilities is not a failure to encode.
            let reusable = m.GetInputStreamInfo(0, &mut input_info).is_ok();
            let input_cache = if reusable
                && input_info.dwFlags & MFT_INPUT_STREAM_DOES_NOT_ADDREF.0 as u32 != 0
            {
                Some(Self::sample(4096)?)
            } else {
                None
            };
            m.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            m.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                m,
                output: if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                    let sample = MFCreateSample()?;
                    let buffer = MFCreateMemoryBuffer(info.cbSize.max(8192))?;
                    sample.AddBuffer(&buffer)?;
                    Some((sample, buffer))
                } else {
                    None
                },
                input_cache,
                total: 0,
            })
        }
    }
    fn sample(len: u32) -> W<(IMFSample, IMFMediaBuffer)> {
        unsafe {
            let sample = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(len)?;
            sample.AddBuffer(&buffer)?;
            Ok((sample, buffer))
        }
    }
    fn input(&self, pcm: &[i16], tick: u64) -> W<()> {
        unsafe {
            let len = std::mem::size_of_val(pcm) as u32;
            let owned;
            let (sample, mem) =
                if let Some(cached) = self.input_cache.as_ref().filter(|_| len <= 4096) {
                    cached
                } else {
                    owned = Self::sample(len)?;
                    &owned
                };
            let mut p = null_mut();
            mem.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr().cast::<u8>(), p, len as usize);
            mem.Unlock()?;
            mem.SetCurrentLength(len)?;
            let time = |n: u64| (n * 10_000_000 / HZ) as i64;
            sample.SetSampleTime(time(tick))?;
            sample.SetSampleDuration(time(tick + 1024) - time(tick))?;
            self.m.ProcessInput(0, sample, 0)
        }
    }
    fn read(&mut self, track: usize, out: &mut Vec<Sample>) -> W<()> {
        unsafe {
            loop {
                let mut buf = MFT_OUTPUT_DATA_BUFFER::default();
                // A synchronous MFT does not retain caller-owned output samples.
                // Its bytes have already been copied to the compressed queue.
                if let Some((sample, mem)) = &self.output {
                    mem.SetCurrentLength(0)?;
                    sample.DeleteAllItems()?;
                    buf.pSample = ManuallyDrop::new(Some(sample.clone()));
                }
                let result = self
                    .m
                    .ProcessOutput(0, std::slice::from_mut(&mut buf), &mut 0);
                let sample = ManuallyDrop::take(&mut buf.pSample);
                ManuallyDrop::drop(&mut buf.pEvents);
                if let Err(e) = result {
                    if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                        return Ok(());
                    }
                    return Err(e);
                }
                let s = sample.ok_or_else(|| Error::from_hresult(E_FAIL))?;
                let b = s.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut len))?;
                if !p.is_null() && len > 0 {
                    let data = std::sync::Arc::from(std::slice::from_raw_parts(p, len as usize));
                    out.push(Sample {
                        pts: self.total,
                        track,
                        key: false,
                        data,
                    });
                    self.total += 1024;
                }
                b.Unlock()?;
            }
        }
    }
}
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};
#[implement(IMMNotificationClient)]
struct Defaults(Arc<AtomicU8>);
impl IMMNotificationClient_Impl for Defaults_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> W<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> W<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> W<()> {
        Ok(())
    }
    fn OnPropertyValueChanged(
        &self,
        _: &PCWSTR,
        _: &windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY,
    ) -> W<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> W<()> {
        if role == eConsole {
            if flow == eCapture {
                self.0.fetch_or(4, Ordering::Relaxed);
            }
            if flow == eRender {
                self.0.fetch_or(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}
struct Subscription(IMMDeviceEnumerator, IMMNotificationClient, Arc<AtomicU8>);
impl Subscription {
    fn new() -> W<Self> {
        let en = enumerator()?;
        let bits = Arc::new(AtomicU8::new(0));
        let callback: IMMNotificationClient = Defaults(bits.clone()).into();
        unsafe {
            en.RegisterEndpointNotificationCallback(&callback)?;
        }
        Ok(Self(en, callback, bits))
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.UnregisterEndpointNotificationCallback(&self.1);
        }
    }
}
struct Input {
    slot: usize,
    source: Option<Source>,
    key: String,
    next_retry: u64,
    silence: VecDeque<[i16; 2]>,
}
impl Input {
    fn queue(&mut self) -> &mut VecDeque<[i16; 2]> {
        match &mut self.source {
            Some(s) => &mut s.queue,
            None => &mut self.silence,
        }
    }
    fn poll(
        &mut self,
        origin: i64,
        base: u64,
        now: u64,
        notify: &mut impl FnMut(usize, bool),
    ) -> W<()> {
        if let Some(src) = &mut self.source {
            if let Err(e) = src.poll(origin, base, now) {
                if self.key != "default" && !self.key.starts_with("id:") {
                    return Err(e);
                }
                self.source = None;
                self.next_retry = now + HZ;
                notify(self.slot, false);
            }
        } else if now >= self.next_retry {
            self.next_retry = now + 2 * HZ;
            if let Ok(src) = Source::open(self.slot, &self.key, None) {
                if unsafe { src.client.Start() }.is_ok() {
                    self.source = Some(src);
                    notify(self.slot, true);
                }
            }
        }
        Ok(())
    }
}
pub struct Mixer {
    inputs: Vec<Input>,
    defaults: Option<Subscription>,
    packets: Vec<Sample>,
    mix_track: bool,
    mirror_audio: bool,
    aac: Vec<Aac>,
    pcm: Vec<Vec<i16>>,
    pub labels: Vec<String>,
    gain: [u32; 3],
    mute: bool,
    mic: Voice,
    mic_silent_until: u64,
    cursor: u64,
    origin: i64,
}
impl Mixer {
    pub fn open(cfg: &Settings, video_pid: Option<u32>) -> Res<Self> {
        let defaults = if cfg.sound.iter().any(|s| s == "default") {
            Subscription::new().ok()
        } else {
            None
        };
        let mut inputs = vec![];
        let mut labels = vec![];
        let mut first_process = None;
        if cfg.tracks() > 0 && cfg.mix_track() {
            labels.push("Микс".into());
        }
        for (i, s) in cfg.sound.iter().enumerate() {
            if s == "off" {
                continue;
            }
            let label = match i {
                2 => "Микрофон",
                1 => "Программа 2",
                _ => "Звук ПК",
            };
            let pid = if s == "video" {
                Some(video_pid.ok_or(
                    "Для звука игры выберите окно или запустите захват через игровой профиль.",
                )?)
            } else if let Some(exe) = s.strip_prefix("exe:").or_else(|| s.strip_prefix("except:")) {
                Some(app_pid(exe).ok_or_else(|| format!("Откройте {exe} для захвата звука."))?)
            } else {
                None
            };
            if i == 1
                && pid.is_some()
                && first_process == pid
                && !cfg.sound[0].starts_with("except:")
            {
                return Err("Источники звука относятся к одному процессу.".into());
            }
            if i == 0 {
                first_process = pid;
            }
            let source = match Source::connect(i, s, None, pid) {
                Ok(src) => Some(src),
                Err(_) if pid.is_none() => None,
                Err(e) => return Err(format!("{label} · {e}")),
            };
            inputs.push(Input {
                slot: i,
                source,
                key: s.clone(),
                next_retry: 0,
                silence: VecDeque::new(),
            });
            if cfg.separate {
                labels.push(cfg.track_name(i));
            }
        }
        // A single-source mix and its isolated track are bit-identical.
        // Encode once, keep distinct container track IDs and share AAC storage.
        let mirror_audio = inputs.len() == 1 && labels.len() == 2;
        let encoders = labels.len() - usize::from(mirror_audio);
        let mut aac = Vec::with_capacity(encoders);
        for _ in 0..encoders {
            aac.push(Aac::new(cfg.audio_kbps).map_err(fail)?);
        }
        Ok(Self {
            mix_track: cfg.mix_track() && inputs.len() > 1,
            mirror_audio,
            defaults,
            inputs,
            packets: Vec::with_capacity(labels.len() * 2),
            aac,
            pcm: vec![vec![0; 2048]; encoders],
            labels,
            gain: cfg.gain,
            mic: Voice::new(VoiceSettings {
                enabled: cfg.sound[2] != "off" && cfg.mic.enabled,
                ..cfg.mic
            }),
            mic_silent_until: 0,
            mute: false,
            cursor: 0,
            origin: 0,
        })
    }
    pub fn start(&mut self, mut missing: impl FnMut(usize)) -> Res<()> {
        self.origin = qpc();
        for input in &mut self.inputs {
            if let Some(src) = &input.source {
                if let Err(e) = unsafe { src.client.Start() } {
                    if input.key != "default" && !input.key.starts_with("id:") {
                        return Err(fail(e));
                    }
                    input.source = None;
                }
            }
            if input.source.is_none() {
                missing(input.slot);
                input.next_retry = HZ;
            }
        }
        Ok(())
    }
    fn clear_mic(&mut self, now: u64) {
        // Exclude the muted interval even for WASAPI packets that arrive late.
        self.mic_silent_until = now;
        self.mic.reset();
    }
    pub fn toggle_mute(&mut self, now: u64) -> bool {
        self.clear_mic(now);
        self.mute = !self.mute;
        self.mute
    }
    pub fn configure(&mut self, gain: [u32; 3], settings: VoiceSettings, now: u64) {
        if (self.gain[2] == 0) != (gain[2] == 0) {
            self.clear_mic(now);
        }
        self.gain = gain;
        if self.inputs.iter().any(|s| s.slot == 2) {
            self.mic.configure(settings);
        }
    }
    pub fn pump(
        &mut self,
        now: u64,
        finish: bool,
        mut notify: impl FnMut(usize, bool),
    ) -> Res<std::vec::Drain<'_, Sample>> {
        let out = &mut self.packets;
        out.clear();
        if self.inputs.is_empty() {
            return Ok(out.drain(..));
        }
        if now.saturating_sub(self.cursor) > HZ * 4 {
            return Err("Прерван захват звука. Перезапустите буфер.".into());
        }
        let changed = self
            .defaults
            .as_ref()
            .map_or(0, |sub| sub.2.swap(0, Ordering::Relaxed));
        for src in &mut self.inputs {
            if changed & (1 << src.slot) != 0 && src.key == "default" {
                src.source = None;
                src.next_retry = now;
                if src.slot == 2 {
                    self.mic.reset();
                }
                notify(src.slot, false);
            }
            let connected = src.source.is_some();
            src.poll(self.origin, self.cursor, now, &mut notify)
                .map_err(fail)?;
            if src.slot == 2 && connected != src.source.is_some() {
                self.mic.reset();
            }
            if src.slot == 2 && self.cursor < self.mic_silent_until {
                for frame in src
                    .queue()
                    .iter_mut()
                    .take((self.mic_silent_until - self.cursor) as usize)
                {
                    *frame = [0, 0];
                }
            }
        }
        // Small jitter reserve for the independent endpoint clocks and silent loopback periods.
        let through = if finish {
            now
        } else {
            now.saturating_sub(3840)
        };
        while self.cursor + 1024 <= through {
            voice::route(
                self.mix_track,
                self.inputs.iter_mut().map(|s| (s.slot, s.queue())),
                &mut self.pcm,
                self.gain,
                self.mute,
                &mut self.mic,
            );
            for (i, enc) in self.aac.iter_mut().enumerate() {
                enc.input(&self.pcm[i], self.cursor).map_err(fail)?;
                enc.read(i + 1, out).map_err(fail)?;
            }
            self.cursor += 1024;
        }
        if finish {
            for (i, enc) in self.aac.iter_mut().enumerate() {
                unsafe {
                    enc.m
                        .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
                        .map_err(fail)?;
                    enc.m
                        .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                        .map_err(fail)?;
                }
                enc.read(i + 1, out).map_err(fail)?;
            }
            out.retain(|s| s.pts < now);
        }
        if self.mirror_audio {
            crate::ring::mirror_aac(out);
        }
        Ok(out.drain(..))
    }
}

// Explicit, short microphone test. Use the same input and clock as a recording.
// COM and the endpoint live on the worker thread, including all teardown.
pub fn sample_mic(key: &str, cancel: &std::sync::atomic::AtomicBool) -> Res<Vec<voice::Frame>> {
    use std::sync::atomic::Ordering::Relaxed;
    if key != "default" && !key.starts_with("id:") {
        return Err("Выберите микрофон.".into());
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(fail)?;
    }
    let result = (|| {
        let event = MicEvent::new()?;
        let mut src = Source::open(2, key, Some(&event))?;
        src.queue.reserve(4 * HZ as usize);
        if cancel.load(Relaxed) {
            return Err("Проба отменена.".into());
        }
        let origin = qpc();
        unsafe {
            src.client.Start().map_err(fail)?;
        }
        loop {
            if cancel.load(Relaxed) {
                return Err("Проба отменена.".into());
            }
            let now = ((qpc() - origin).max(0) as u64) * HZ / 10_000_000;
            src.poll(origin, 0, now).map_err(fail)?;
            if now >= HZ * 4 {
                break;
            }
            event.wait();
        }
        if src.queue.is_empty() {
            return Err("Нет данных с микрофона. Проверьте устройство и доступ в Windows.".into());
        }
        src.queue.resize((HZ * 4) as usize, [0; 2]);
        Ok(std::mem::take(&mut src.queue).into())
    })();
    unsafe {
        CoUninitialize();
    }
    result
}

// The settings panel alone enables the meter. No sample analysis in the tray.
pub static METER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static PEAK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn monitor(cfg: &Settings, cancel: &std::sync::atomic::AtomicBool) -> Res<()> {
    use std::sync::atomic::Ordering::Relaxed;
    if cfg.gain[2] > 200
        || !cfg.mic.valid()
        || !(cfg.sound[2] == "default" || cfg.sound[2].starts_with("id:"))
    {
        return Err("Проверьте микрофон и громкость.".into());
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(fail)?;
        let result = (|| -> Res<()> {
            let event = MicEvent::new()?;
            let mut src = Source::open(2, &cfg.sound[2], Some(&event))?;
            let output = endpoint("default", false).map_err(fail)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 192000,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            output
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    400000,
                    0,
                    &fmt,
                    None,
                )
                .map_err(fail)?;
            let render: IAudioRenderClient = output.GetService().map_err(fail)?;
            let cap = output.GetBufferSize().map_err(fail)?;
            let mut voice = Voice::new(cfg.mic);
            // Align the symmetric FIR's ten-sample right wing with 10 ms WASAPI
            // packets. This avoids waiting for a whole third period at startup.
            if cfg.mic.enabled && cfg.mic.noise > 0 {
                src.queue.extend([[0, 0]; 10]);
            }
            let mut base = 0u64;
            let mut started = false;
            let origin = qpc();
            src.client.Start().map_err(fail)?;
            while !cancel.load(Relaxed) {
                let now = (qpc() - origin).max(0) as u64 * HZ / 10000000;
                src.poll(origin, base, now).map_err(fail)?;
                if src.queue.len() > 4800 {
                    let n = src.queue.len() - 1440;
                    src.queue.drain(..n);
                    base += n as u64;
                    voice.reset();
                }
                let free = cap.saturating_sub(output.GetCurrentPadding().map_err(fail)?);
                let reserve = if cfg.mic.enabled && cfg.mic.noise > 0 {
                    490
                } else {
                    0
                };
                let n = ((src.queue.len().saturating_sub(reserve) as u32).min(free) / 480) * 480;
                if n > 0 {
                    let ptr = render.GetBuffer(n).map_err(fail)?.cast::<[i16; 2]>();
                    for t in 0..n as usize {
                        let s = voice.next(&mut src.queue, cfg.gain[2]);
                        ptr.add(t)
                            .write_unaligned(s.map(|v| v.clamp(-32768, 32767) as i16));
                    }
                    render.ReleaseBuffer(n, 0).map_err(fail)?;
                    base += n as u64;
                    if !started {
                        output.Start().map_err(fail)?;
                        started = true;
                    }
                }
                event.wait();
            }
            let _ = output.Stop();
            Ok(())
        })();
        CoUninitialize();
        result
    }
}
