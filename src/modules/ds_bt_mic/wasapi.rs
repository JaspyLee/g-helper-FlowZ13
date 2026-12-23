//! Event-driven shared-mode WASAPI render engine for the DualSense BT Mic Bridge.

use super::drift::DriftResampler;
use super::opus::SpscRing;
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_NOPERSIST, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject,
    THREAD_PRIORITY_TIME_CRITICAL,
};

#[derive(Debug, Clone)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub is_virtual_cable: bool,
}

fn is_preferred_virtual_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("cable input")
        || l.contains("vb-audio")
        || l.contains("virtual")
        || l.contains("steam streaming")
        || l.contains("sonic studio virtual")
}

pub fn list_render_devices() -> Vec<AudioOutputDevice> {
    let mut out = Vec::new();
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_ok.is_ok();

    if let Ok(enumerator) =
        unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }
    {
        if let Ok(col) = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) } {
            let count = unsafe { col.GetCount().unwrap_or(0) };
            for i in 0..count {
                if let Ok(dev) = unsafe { col.Item(i) } {
                    let id = unsafe {
                        dev.GetId()
                            .ok()
                            .map(|p| {
                                let s = p.to_string().unwrap_or_default();
                                CoTaskMemFree(Some(p.0 as *const _));
                                s
                            })
                            .unwrap_or_default()
                    };
                    let name = read_device_friendly_name(&dev).unwrap_or_else(|| id.clone());
                    let is_virtual_cable = is_preferred_virtual_name(&name);
                    if !id.is_empty() {
                        out.push(AudioOutputDevice {
                            id,
                            name,
                            is_virtual_cable,
                        });
                    }
                }
            }
        }
    }

    if should_uninit {
        unsafe { CoUninitialize() };
    }
    out
}

fn read_device_friendly_name(dev: &IMMDevice) -> Option<String> {
    let store = unsafe { dev.OpenPropertyStore(STGM_READ) }.ok()?;
    let prop = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
    let s = prop.to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn pick_render_device<'a>(
    devices: &'a [AudioOutputDevice],
    preferred_id: &str,
) -> Option<&'a AudioOutputDevice> {
    if !preferred_id.trim().is_empty() {
        if let Some(d) = devices.iter().find(|d| d.id == preferred_id) {
            return Some(d);
        }
    }
    devices
        .iter()
        .find(|d| d.name.to_ascii_lowercase().contains("cable input"))
        .or_else(|| devices.iter().find(|d| d.is_virtual_cable))
        .or_else(|| devices.first())
}

pub struct WasapiTelemetry {
    pub output_name: String,
    pub resample_ratio: f32,
    pub ring_ms: f32,
    pub last_error: Option<String>,
}

pub fn run_wasapi_render_loop<const N: usize>(
    preferred_id: String,
    ring: Arc<SpscRing<N>>,
    stop: Arc<AtomicBool>,
    telemetry: Arc<Mutex<WasapiTelemetry>>,
) {
    let com_res = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_res.is_ok();
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }

    let res = render_inner(&preferred_id, &ring, &stop, &telemetry);
    if let Err(e) = res {
        telemetry.lock().last_error = Some(e);
    }

    if should_uninit {
        unsafe { CoUninitialize() };
    }
}

fn render_inner<const N: usize>(
    preferred_id: &str,
    ring: &SpscRing<N>,
    stop: &AtomicBool,
    telemetry: &Mutex<WasapiTelemetry>,
) -> Result<(), String> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("MMDeviceEnumerator failed: {e}"))?;

    let dev: IMMDevice = if !preferred_id.trim().is_empty() {
        let wide: Vec<u16> = OsStr::new(preferred_id)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }
            .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) })
            .map_err(|e| format!("WASAPI GetDevice failed: {e}"))?
    } else {
        let devices = list_render_devices();
        if let Some(best) = pick_render_device(&devices, "") {
            let wide: Vec<u16> = OsStr::new(&best.id)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }
                .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) })
                .map_err(|e| format!("WASAPI GetDevice failed: {e}"))?
        } else {
            unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
                .map_err(|e| format!("No active WASAPI render endpoint: {e}"))?
        }
    };

    let dev_name = read_device_friendly_name(&dev).unwrap_or_else(|| "Default Render".into());
    telemetry.lock().output_name = dev_name;

    let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None) }
        .map_err(|e| format!("IAudioClient Activate failed: {e}"))?;

    let mix_ptr: *mut WAVEFORMATEX =
        unsafe { client.GetMixFormat() }.map_err(|e| format!("GetMixFormat failed: {e}"))?;
    let mix = unsafe { *mix_ptr };
    let sample_rate = mix.nSamplesPerSec.max(8_000);
    let channels = mix.nChannels.max(1) as usize;
    let bits_per_sample = mix.wBitsPerSample;

    let init_res = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
            0,
            0,
            mix_ptr,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(mix_ptr as *const _)) };
    init_res.map_err(|e| format!("IAudioClient Initialize failed: {e}"))?;

    let ev = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
        .map_err(|e| format!("CreateEventW failed: {e}"))?;
    if let Err(e) = unsafe { client.SetEventHandle(ev) } {
        unsafe {
            let _ = CloseHandle(ev);
        }
        return Err(format!("SetEventHandle failed: {e}"));
    }

    let buffer_frames = unsafe { client.GetBufferSize() }.unwrap_or(960);
    let render: IAudioRenderClient = match unsafe { client.GetService() } {
        Ok(r) => r,
        Err(e) => {
            unsafe {
                let _ = CloseHandle(ev);
            }
            return Err(format!("GetService<IAudioRenderClient> failed: {e}"));
        }
    };

    if let Err(e) = unsafe { client.Start() } {
        unsafe {
            let _ = CloseHandle(ev);
        }
        return Err(format!("IAudioClient Start failed: {e}"));
    }

    let mut resampler = DriftResampler::new(sample_rate);
    let mut mono_scratch = vec![0.0f32; buffer_frames as usize];

    while !stop.load(Ordering::Relaxed) {
        let wait = unsafe { WaitForSingleObject(ev, 50) };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if wait != WAIT_OBJECT_0 {
            continue;
        }
        let padding = unsafe { client.GetCurrentPadding() }.unwrap_or(0);
        let avail = buffer_frames.saturating_sub(padding) as usize;
        if avail == 0 {
            continue;
        }
        if mono_scratch.len() < avail {
            mono_scratch.resize(avail, 0.0);
        }
        resampler.render_mono(ring, &mut mono_scratch[..avail]);

        if let Ok(dst) = unsafe { render.GetBuffer(avail as u32) } {
            unsafe {
                if bits_per_sample == 32 {
                    let out = std::slice::from_raw_parts_mut(dst as *mut f32, avail * channels);
                    for (f, &s) in mono_scratch[..avail].iter().enumerate() {
                        let base = f * channels;
                        for ch in 0..channels {
                            out[base + ch] = s;
                        }
                    }
                } else if bits_per_sample == 16 {
                    let out = std::slice::from_raw_parts_mut(dst as *mut i16, avail * channels);
                    for (f, &s) in mono_scratch[..avail].iter().enumerate() {
                        let pcm = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                        let base = f * channels;
                        for ch in 0..channels {
                            out[base + ch] = pcm;
                        }
                    }
                }
                let _ = render.ReleaseBuffer(avail as u32, 0);
            }
        }

        let mut tm = telemetry.lock();
        tm.resample_ratio = resampler.current_ratio();
        tm.ring_ms = resampler.fill_ms();
    }

    unsafe {
        let _ = client.Stop();
        let _ = CloseHandle(ev);
    }
    Ok(())
}
