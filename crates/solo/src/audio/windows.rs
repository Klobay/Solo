//! WASAPI in shared mode.
//!
//! The clean voice is played into VB-CABLE's input, and call apps record from
//! its other end.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};
use windows::core::{w, Interface, HSTRING, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, CreateEventW, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::{carries_desktop, Device, Input, InputKind, Output, Recorder, VirtualMic};

/// In the 100 ns units WASAPI uses. Playback waits in its buffer, so that one is
/// short (20 ms). Recording is handed over at once, so spare room costs nothing.
const PLAY_BUFFER: i64 = 200_000;
const RECORD_BUFFER: i64 = 1_000_000;

pub fn init_thread() {
    // SAFETY: plain calls without pointers to our memory, besides `task`, which outlives the call.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut task = 0;
        // Keeps sound smooth while a game uses the whole CPU.
        let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
    }
}

struct Event(HANDLE);

impl Event {
    fn new() -> Result<Self> {
        // SAFETY: no pointers are passed.
        Ok(Self(unsafe { CreateEventW(None, false, false, None) }?))
    }

    fn wait(&self) -> Result<()> {
        // SAFETY: the handle is valid until `self` is dropped.
        if unsafe { WaitForSingleObject(self.0, 1000) } != WAIT_OBJECT_0 {
            bail!("the device stopped sending sound");
        }
        Ok(())
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: created by us and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn format(channels: u16) -> WAVEFORMATEXTENSIBLE {
    let align = channels * 4;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: solo_dsp::SAMPLE_RATE,
            nAvgBytesPerSec: solo_dsp::SAMPLE_RATE * align as u32,
            nBlockAlign: align,
            wBitsPerSample: 32,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        // Front centre, or front left and right.
        dwChannelMask: if channels == 1 { 4 } else { 3 },
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

fn open_client(device: &IMMDevice, channels: u16, flags: u32, buffer: i64) -> Result<IAudioClient> {
    // Windows converts to and from the format the device really uses.
    let flags = flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    let format = format(channels);
    // SAFETY: `format` outlives the call.
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer, 0, (&raw const format).cast(), None)?;
        Ok(client)
    }
}

struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// Missing for desktop sound: older Windows 10 versions never signal it there.
    event: Option<Event>,
    channels: usize,
    pending: VecDeque<f32>,
    /// Keeps an idle output running, since Windows sends no loopback data
    /// while nothing plays and the timing would jump each time it starts.
    _silence: Option<Silence>,
}

impl Capture {
    fn open(device: &IMMDevice, channels: u16, loopback: bool) -> Result<Self> {
        let _silence = if loopback { Some(Silence::start(device)?) } else { None };
        let flags = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { AUDCLNT_STREAMFLAGS_EVENTCALLBACK };
        let client = open_client(device, channels, flags, RECORD_BUFFER)?;
        let event = if loopback { None } else { Some(Event::new()?) };
        // SAFETY: the event lives as long as the client, both are owned by `Self`.
        let capture = unsafe {
            if let Some(event) = &event {
                client.SetEventHandle(event.0)?;
            }
            let capture = client.GetService()?;
            client.Start()?;
            capture
        };
        Ok(Self { client, capture, event, channels: channels as usize, pending: VecDeque::new(), _silence })
    }

    fn drain(&mut self) -> Result<()> {
        // SAFETY: WASAPI guarantees `frames` readable frames at `data` until ReleaseBuffer.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize * self.channels;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.pending.extend(std::iter::repeat_n(0.0, n));
                } else {
                    self.pending.extend(std::slice::from_raw_parts(data.cast::<f32>(), n));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Input for Capture {
    fn read(&mut self, buf: &mut [f32]) -> Result<()> {
        let started = Instant::now();
        while self.pending.len() < buf.len() {
            match &self.event {
                Some(event) => event.wait()?,
                None => std::thread::sleep(Duration::from_millis(3)),
            }
            self.drain()?;
            if started.elapsed() > Duration::from_secs(1) {
                bail!("the device stopped sending sound");
            }
        }
        let n = buf.len();
        for (b, v) in buf.iter_mut().zip(self.pending.drain(..n)) {
            *b = v;
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: stopping a stopped client is allowed.
        let _ = unsafe { self.client.Stop() };
    }
}

struct Render {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: Event,
    size: u32,
}

impl Render {
    fn open(device: &IMMDevice) -> Result<Self> {
        let client = open_client(device, 1, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, PLAY_BUFFER)?;
        let event = Event::new()?;
        // SAFETY: as in `Capture::open`.
        unsafe {
            client.SetEventHandle(event.0)?;
            let render = client.GetService()?;
            let size = client.GetBufferSize()?;
            client.Start()?;
            Ok(Self { client, render, event, size })
        }
    }
}

impl Output for Render {
    fn write(&mut self, mut buf: &[f32]) -> Result<()> {
        // At most 20 ms wait in the device, whatever buffer size it chose.
        let limit = self.size.min(2 * solo_dsp::BLOCK as u32);
        while !buf.is_empty() {
            // SAFETY: WASAPI guarantees room for `n` frames at the pointer it returns.
            unsafe {
                let free = limit.saturating_sub(self.client.GetCurrentPadding()?) as usize;
                let n = free.min(buf.len());
                if n == 0 {
                    self.event.wait()?;
                    continue;
                }
                let to = self.render.GetBuffer(n as u32)?;
                std::ptr::copy_nonoverlapping(buf.as_ptr(), to.cast::<f32>(), n);
                self.render.ReleaseBuffer(n as u32, 0)?;
                buf = &buf[n..];
            }
        }
        Ok(())
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        // SAFETY: stopping a stopped client is allowed.
        let _ = unsafe { self.client.Stop() };
    }
}

/// Plays nothing on an output, on its own thread.
struct Silence {
    stop: Arc<AtomicBool>,
}

impl Silence {
    fn start(device: &IMMDevice) -> Result<Self> {
        let id = id_of(device)?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::Builder::new().name("solo-silence".into()).spawn(move || {
            init_thread();
            let play = || -> Result<()> {
                let device = Control::new()?.by_id(&id)?;
                let mut out = Render::open(&device)?;
                while !flag.load(Relaxed) {
                    out.write(&[0.0; solo_dsp::BLOCK])?;
                }
                Ok(())
            };
            if let Err(e) = play() {
                log::warn!("keep-alive stream: {e:#}");
            }
        })?;
        Ok(Self { stop })
    }
}

impl Drop for Silence {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

pub struct Control {
    devices: IMMDeviceEnumerator,
}

impl Control {
    /// `init_thread` must have run on this thread.
    pub fn new() -> Result<Self> {
        // SAFETY: COM is initialised, see above.
        Ok(Self { devices: unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }? })
    }

    fn by_id(&self, id: &str) -> Result<IMMDevice> {
        // SAFETY: the string outlives the call.
        Ok(unsafe { self.devices.GetDevice(&HSTRING::from(id)) }?)
    }

    fn list(&self, flow: EDataFlow) -> Result<Vec<Device>> {
        // SAFETY: plain COM calls.
        unsafe {
            let all = self.devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            (0..all.GetCount()?)
                .map(|i| {
                    let d = all.Item(i)?;
                    Ok(Device { id: id_of(&d)?, name: name_of(&d) })
                })
                .collect()
        }
    }

    fn default(&self, flow: EDataFlow, role: ERole) -> Option<String> {
        // SAFETY: plain COM call.
        unsafe { self.devices.GetDefaultAudioEndpoint(flow, role) }.ok().and_then(|d| id_of(&d).ok())
    }

    pub fn microphones(&mut self) -> Result<Vec<Device>> {
        Ok(self.list(eCapture)?.into_iter().filter(|d| !is_cable(&d.name) && !carries_desktop(&d.name)).collect())
    }

    pub fn speakers(&mut self) -> Result<Vec<Device>> {
        Ok(self.list(eRender)?.into_iter().filter(|d| !is_cable(&d.name)).collect())
    }

    pub fn pick_microphone(&mut self, wanted: Option<&str>) -> Result<Device> {
        let defaults = [self.default(eCapture, eCommunications), self.default(eCapture, eConsole)];
        pick(self.microphones()?, wanted, defaults).context("No microphone found")
    }

    pub fn pick_speaker(&mut self, wanted: Option<&str>) -> Result<Device> {
        let defaults = [self.default(eRender, eConsole), self.default(eRender, eCommunications)];
        pick(self.speakers()?, wanted, defaults).context("No speakers or headphones found")
    }

    pub fn prepare_virtual_mic(&mut self) -> Result<VirtualMic> {
        let ready = self.list(eRender)?.iter().any(|d| is_cable(&d.name));
        let name = self.list(eCapture)?.into_iter().find(|d| is_cable(&d.name));
        Ok(match name {
            Some(d) if ready => VirtualMic::Ready(d.name),
            _ => VirtualMic::Missing,
        })
    }

    pub fn remove_virtual_mic(&mut self) -> Result<()> {
        Ok(())
    }

    /// VB-CABLE's installer may make itself the default output, and then calls
    /// would hear the whole desktop.
    pub fn sound_goes_to_solo(&mut self) -> Result<bool> {
        let Some(id) = self.default(eRender, eConsole) else { return Ok(false) };
        Ok(is_cable(&name_of(&self.by_id(&id)?)))
    }

    pub fn recorders(&mut self) -> Result<Vec<Recorder>> {
        let mut found = Vec::new();
        for device in self.list(eCapture)? {
            let kind = if is_cable(&device.name) {
                InputKind::Solo
            } else if carries_desktop(&device.name) {
                InputKind::Desktop
            } else {
                InputKind::Microphone
            };
            for pid in self.recording_from(&device).unwrap_or_default() {
                if pid != 0 && pid != std::process::id() {
                    let app = app_name(pid).unwrap_or_else(|| "An app".into());
                    found.push(Recorder { id: pid, app, input: device.name.clone(), kind });
                }
            }
        }
        Ok(found)
    }

    fn recording_from(&self, device: &Device) -> Result<Vec<u32>> {
        // SAFETY: plain COM calls.
        unsafe {
            let manager: IAudioSessionManager2 = self.by_id(&device.id)?.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            let mut pids = Vec::new();
            for i in 0..sessions.GetCount()? {
                let session = sessions.GetSession(i)?;
                if session.GetState()? == AudioSessionStateActive {
                    pids.push(session.cast::<IAudioSessionControl2>()?.GetProcessId()?);
                }
            }
            Ok(pids)
        }
    }

    /// Windows has no way to move another app to a different input.
    pub fn use_solo(&mut self, _recorder: u32) -> Result<()> {
        bail!("Choose the input in the app's own voice settings")
    }

    pub fn open_microphone(&mut self, device: &Device) -> Result<Box<dyn Input>> {
        let device = self.by_id(&device.id)?;
        Ok(Box::new(Capture::open(&device, 1, false)?))
    }

    pub fn open_playback_tap(&mut self, device: &Device) -> Result<Box<dyn Input>> {
        let device = self.by_id(&device.id)?;
        Ok(Box::new(Capture::open(&device, 2, true)?))
    }

    pub fn open_virtual_mic(&mut self) -> Result<Box<dyn Output>> {
        let mut cables: Vec<Device> = self.list(eRender)?.into_iter().filter(|d| is_cable(&d.name)).collect();
        // Newer versions also offer "CABLE In 16 Ch". The plain one comes first.
        cables.sort_by_key(|d| !d.name.starts_with("CABLE Input"));
        let cable = cables.into_iter().next();
        let cable = cable.ok_or_else(|| anyhow!("VB-CABLE is not installed"))?;
        self.open_speaker(&cable)
    }

    pub fn open_speaker(&mut self, device: &Device) -> Result<Box<dyn Output>> {
        let device = self.by_id(&device.id)?;
        Ok(Box::new(Render::open(&device)?))
    }
}

/// Both ends of the free VB-CABLE: "CABLE Input" and "CABLE Output".
fn is_cable(name: &str) -> bool {
    name.contains("VB-Audio Virtual Cable") || name.starts_with("CABLE ")
}

fn pick(devices: Vec<Device>, wanted: Option<&str>, defaults: [Option<String>; 2]) -> Option<Device> {
    let by = |id: &str| devices.iter().find(|d| d.id == id).cloned();
    let default = || defaults.iter().flatten().find_map(|id| by(id));
    wanted.and_then(by).or_else(default).or_else(|| devices.first().cloned())
}

fn id_of(device: &IMMDevice) -> Result<String> {
    // SAFETY: the returned string is ours to read and free.
    unsafe { take_string(device.GetId()?) }
}

fn name_of(device: &IMMDevice) -> String {
    // SAFETY: the property store and value live until the end of the block.
    let name = unsafe {
        device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
            .and_then(|value| PropVariantToStringAlloc(&value))
            .map_err(anyhow::Error::from)
            .and_then(|s| take_string(s))
    };
    name.unwrap_or_else(|_| "Unknown device".into())
}

/// # Safety
/// `s` must be a string allocated by COM that nobody else frees.
unsafe fn take_string(s: PWSTR) -> Result<String> {
    let text = s.to_string();
    CoTaskMemFree(Some(s.0.cast_const().cast()));
    Ok(text?)
}

fn app_name(pid: u32) -> Option<String> {
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `len` tells the size of `buf`, and the handle is closed once.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        ok.ok()?;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let name = Path::new(&path).file_stem()?.to_string_lossy().into_owned();
    let mut chars = name.chars();
    Some(chars.next()?.to_uppercase().chain(chars).collect())
}
