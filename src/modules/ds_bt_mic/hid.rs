//! Win32 Overlapped HID reader/writer for Bluetooth DualSense (`054C:0CE6` / `054C:0DF2`).

use super::opus::{OpusDecoderLib, SpscRing};
use super::protocol::{
    build_audio_config_report, build_mic_stream_toggle_report, parse_bt_input, ParsedBtInput,
    BT_INPUT_REPORT_LEN, OPUS_FRAME_SAMPLES, PID_DUALSENSE, PID_DUALSENSE_EDGE, SONY_VID,
};
use crate::config::DsBtMicConfig;
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidD_SetNumInputBuffers, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct BtDualSenseDevice {
    pub path: String,
    pub pid: u16,
    pub input_len: u16,
    pub output_len: u16,
}

impl BtDualSenseDevice {
    pub fn label(&self) -> &'static str {
        if self.pid == PID_DUALSENSE_EDGE {
            "DualSense Edge (BT)"
        } else {
            "DualSense (BT)"
        }
    }
}

pub fn enumerate_bt_dualsense() -> Vec<BtDualSenseDevice> {
    let mut results = Vec::new();
    let hid_guid = unsafe { HidD_GetHidGuid() };
    let Ok(dev_info) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }) else {
        return results;
    };

    let mut idx = 0u32;
    loop {
        let mut if_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut if_data) }
            .is_err()
        {
            break;
        }
        idx += 1;

        let mut req_size = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(dev_info, &if_data, None, 0, Some(&mut req_size), None)
        };
        if req_size == 0 || req_size > 4096 {
            continue;
        }
        let mut buf = vec![0u8; req_size as usize];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe {
            (*detail).cbSize = if size_of::<usize>() == 8 { 8 } else { 6 };
        }
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(dev_info, &if_data, Some(detail), req_size, None, None)
        }
        .is_err()
        {
            continue;
        }
        let path_ptr = unsafe { (*detail).DevicePath.as_ptr() };
        let path_len = unsafe {
            let mut l = 0usize;
            while *path_ptr.add(l) != 0 && l < 1024 {
                l += 1;
            }
            l
        };
        let path =
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path_ptr, path_len) });

        if let Some(dev) = probe_bt_ds(&path) {
            results.push(dev);
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    results
}

fn probe_bt_ds(path: &str) -> Option<BtDualSenseDevice> {
    let h = open_hid_overlapped(path, false)?;
    let mut attrs = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    let ok = unsafe { HidD_GetAttributes(h, &mut attrs) };
    if !ok
        || attrs.VendorID != SONY_VID
        || (attrs.ProductID != PID_DUALSENSE && attrs.ProductID != PID_DUALSENSE_EDGE)
    {
        unsafe {
            let _ = CloseHandle(h);
        }
        return None;
    }

    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    let mut caps = HIDP_CAPS::default();
    if unsafe { HidD_GetPreparsedData(h, &mut preparsed) } {
        let _ = unsafe { HidP_GetCaps(preparsed, &mut caps) };
        unsafe {
            let _ = HidD_FreePreparsedData(preparsed);
        }
    }
    unsafe {
        let _ = CloseHandle(h);
    }

    if caps.InputReportByteLength == BT_INPUT_REPORT_LEN {
        Some(BtDualSenseDevice {
            path: path.to_string(),
            pid: attrs.ProductID,
            input_len: caps.InputReportByteLength,
            output_len: caps.OutputReportByteLength,
        })
    } else {
        None
    }
}

fn open_hid_overlapped(path: &str, rw: bool) -> Option<HANDLE> {
    let w: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let access = if rw {
        (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0
    } else {
        0
    };
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .ok()?;
    if h == INVALID_HANDLE_VALUE || h.is_invalid() {
        None
    } else {
        Some(h)
    }
}

fn write_overlapped(h: HANDLE, ev: HANDLE, pkt: &[u8]) -> Result<(), String> {
    unsafe {
        let _ = ResetEvent(ev);
    }
    let mut ov = OVERLAPPED {
        hEvent: ev,
        ..Default::default()
    };
    let mut written = 0u32;
    let res = unsafe { WriteFile(h, Some(pkt), None, Some(&mut ov)) };
    if res.is_err() {
        if unsafe { GetLastError() } != ERROR_IO_PENDING
            || unsafe { WaitForSingleObject(ev, 250) } != WAIT_OBJECT_0
        {
            unsafe {
                let _ = CancelIoEx(h, Some(&ov));
            }
            return Err("HID WriteFile timeout or rejected".into());
        }
        unsafe { GetOverlappedResult(h, &ov, &mut written, false) }
            .map_err(|e| format!("HID WriteFile GetOverlappedResult: {e}"))?;
    }
    Ok(())
}

fn read_overlapped(h: HANDLE, ev: HANDLE, buf: &mut [u8], timeout_ms: u32) -> Result<usize, String> {
    unsafe {
        let _ = ResetEvent(ev);
    }
    let mut ov = OVERLAPPED {
        hEvent: ev,
        ..Default::default()
    };
    let mut read = 0u32;
    let res = unsafe { ReadFile(h, Some(buf), None, Some(&mut ov)) };
    if res.is_err() {
        if unsafe { GetLastError() } != ERROR_IO_PENDING {
            return Err("HID ReadFile failed".into());
        }
        let wait = unsafe { WaitForSingleObject(ev, timeout_ms) };
        if wait != WAIT_OBJECT_0 {
            unsafe {
                let _ = CancelIoEx(h, Some(&ov));
            }
            return Ok(0);
        }
        unsafe { GetOverlappedResult(h, &ov, &mut read, false) }
            .map_err(|e| format!("HID ReadFile GetOverlappedResult: {e}"))?;
        Ok(read as usize)
    } else {
        Ok(read as usize)
    }
}

pub fn register_hidhide_exe() -> Result<String, String> {
    let cli_candidates = [
        r"C:\Program Files\Nefarius Software Solutions\HidHide\x64\HidHideCLI.exe",
        r"C:\Program Files\Nefarius Software Solutions\HidHide\HidHideCLI.exe",
        "HidHideCLI.exe",
    ];
    let cli = cli_candidates
        .iter()
        .find(|p| p.contains('\\') && Path::new(p).exists())
        .copied()
        .unwrap_or("HidHideCLI.exe");

    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let exe_str = exe.to_string_lossy().to_string();
    let out = Command::new(cli)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["--app-reg", &exe_str])
        .output()
        .map_err(|e| format!("Failed to run HidHideCLI ({cli}): {e}"))?;

    if out.status.success() {
        Ok(format!("Registered {} in HidHide allowlist", exe_str))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Err(format!(
            "HidHideCLI failed ({}): {} {}",
            out.status, stdout, stderr
        ))
    }
}

#[derive(Debug, Clone, Default)]
pub struct HidMicTelemetry {
    pub connected: bool,
    pub device_name: String,
    pub pid: u16,
    pub mic_muted: bool,
    pub headset_mic: bool,
    pub headphones: bool,
    pub packets_per_sec: u32,
    pub plc_frames: u64,
    pub rms_level: f32,
    pub dsx_preempted: bool,
    pub last_error: Option<String>,
}

pub fn run_hid_mic_loop<const N: usize>(
    cfg: Arc<Mutex<DsBtMicConfig>>,
    ring: Arc<SpscRing<N>>,
    stop: Arc<AtomicBool>,
    telemetry: Arc<Mutex<HidMicTelemetry>>,
    opus_path_out: Arc<Mutex<Option<String>>>,
) {
    let mut seq = 0u8;
    let mut opus_opt: Option<OpusDecoderLib> = None;

    while !stop.load(Ordering::Relaxed) {
        let cur_cfg = cfg.lock().clone();
        if opus_opt.is_none() {
            match OpusDecoderLib::load(&cur_cfg.opus_dll_path) {
                Ok(lib) => {
                    *opus_path_out.lock() = Some(lib.loaded_path.clone());
                    opus_opt = Some(lib);
                }
                Err(e) => {
                    telemetry.lock().last_error = Some(e);
                    std::thread::sleep(Duration::from_millis(1200));
                    continue;
                }
            }
        }

        let devs = enumerate_bt_dualsense();
        let Some(dev) = devs.into_iter().next() else {
            {
                let mut tm = telemetry.lock();
                tm.connected = false;
                tm.device_name.clear();
                tm.packets_per_sec = 0;
                tm.rms_level = 0.0;
                tm.dsx_preempted = false;
            }
            std::thread::sleep(Duration::from_millis(800));
            continue;
        };

        let Some(h) = open_hid_overlapped(&dev.path, true) else {
            telemetry.lock().last_error = Some(
                "Could not open DualSense BT HID (check HidHide allowlist)".into(),
            );
            std::thread::sleep(Duration::from_millis(1000));
            continue;
        };
        unsafe {
            let _ = HidD_SetNumInputBuffers(h, 64);
        }

        let Ok(ev_read) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            unsafe {
                let _ = CloseHandle(h);
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let Ok(ev_write) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            unsafe {
                let _ = CloseHandle(ev_read);
                let _ = CloseHandle(h);
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };

        {
            let mut tm = telemetry.lock();
            tm.connected = true;
            tm.device_name = dev.label().to_string();
            tm.pid = dev.pid;
            tm.last_error = None;
        }

        let out_len = dev.output_len as usize;
        let cfg_pkt = build_audio_config_report(
            seq,
            cur_cfg.mic_volume_pct,
            cur_cfg.mic_select,
            cur_cfg.noise_cancellation,
            out_len,
        );
        seq = (seq + 1) & 0x0F;
        let _ = write_overlapped(h, ev_write, &cfg_pkt);

        let en_pkt = build_mic_stream_toggle_report(seq, true, out_len);
        seq = (seq + 1) & 0x0F;
        let _ = write_overlapped(h, ev_write, &en_pkt);

        let mut buf = vec![0u8; dev.input_len.max(BT_INPUT_REPORT_LEN) as usize];
        let mut pcm = [0.0f32; OPUS_FRAME_SAMPLES];
        let mut last_mic_pkt = Instant::now();
        let mut last_keepalive = Instant::now();
        let mut last_rate_tick = Instant::now();
        let mut pkt_counter = 0u32;
        let mut plc_streak = 0u8;
        let mut had_mic_stream = false;
        let mut last_audio_cfg = (
            cur_cfg.mic_volume_pct,
            cur_cfg.mic_select,
            cur_cfg.noise_cancellation,
        );

        while !stop.load(Ordering::Relaxed) {
            let live_cfg = cfg.lock().clone();
            let cur_audio_cfg = (
                live_cfg.mic_volume_pct,
                live_cfg.mic_select,
                live_cfg.noise_cancellation,
            );
            if cur_audio_cfg != last_audio_cfg {
                let p = build_audio_config_report(
                    seq,
                    cur_audio_cfg.0,
                    cur_audio_cfg.1,
                    cur_audio_cfg.2,
                    out_len,
                );
                seq = (seq + 1) & 0x0F;
                if write_overlapped(h, ev_write, &p).is_err() {
                    break;
                }
                last_audio_cfg = cur_audio_cfg;
            }

            if live_cfg.keepalive_ms > 0
                && last_keepalive.elapsed() >= Duration::from_millis(live_cfg.keepalive_ms)
            {
                let p = build_mic_stream_toggle_report(seq, true, out_len);
                seq = (seq + 1) & 0x0F;
                if write_overlapped(h, ev_write, &p).is_err() {
                    break;
                }
                last_keepalive = Instant::now();
            }

            match read_overlapped(h, ev_read, &mut buf, 16) {
                Ok(0) => {
                    // Timeout with no packet — run PLC on >15 ms gap up to 2 frames
                    if had_mic_stream && last_mic_pkt.elapsed() > Duration::from_millis(15) {
                        if plc_streak < 2 {
                            if let Some(ref mut dec) = opus_opt {
                                if dec.decode_plc(&mut pcm).is_ok() {
                                    if telemetry.lock().mic_muted {
                                        pcm.fill(0.0);
                                    }
                                    ring.push_slice(&pcm);
                                    telemetry.lock().plc_frames += 1;
                                }
                            }
                            plc_streak += 1;
                        } else if last_mic_pkt.elapsed() > Duration::from_millis(350) {
                            let mut tm = telemetry.lock();
                            tm.dsx_preempted = true;
                            tm.rms_level *= 0.5;
                        }
                    }
                }
                Ok(n) => {
                    let slice = &buf[..n];
                    match parse_bt_input(slice) {
                        ParsedBtInput::MicOpus(opus_pkt) => {
                            had_mic_stream = true;
                            plc_streak = 0;
                            last_mic_pkt = Instant::now();
                            pkt_counter += 1;
                            if let Some(ref mut dec) = opus_opt {
                                if dec.decode_packet(opus_pkt, &mut pcm).is_ok() {
                                    let muted = telemetry.lock().mic_muted;
                                    if muted {
                                        pcm.fill(0.0);
                                    }
                                    let sum_sq: f32 = pcm.iter().map(|&s| s * s).sum();
                                    let rms = (sum_sq / OPUS_FRAME_SAMPLES as f32).sqrt();
                                    ring.push_slice(&pcm);
                                    let mut tm = telemetry.lock();
                                    tm.rms_level = tm.rms_level * 0.65 + rms * 0.35;
                                    tm.dsx_preempted = false;
                                }
                            }
                        }
                        ParsedBtInput::Status {
                            headphones,
                            headset_mic,
                            mic_muted,
                        } => {
                            let mut tm = telemetry.lock();
                            tm.headphones = headphones;
                            tm.headset_mic = headset_mic;
                            tm.mic_muted = mic_muted;
                            if mic_muted {
                                tm.rms_level = 0.0;
                            }
                        }
                        ParsedBtInput::Other => {}
                    }
                }
                Err(e) => {
                    telemetry.lock().last_error = Some(e);
                    break;
                }
            }

            if last_rate_tick.elapsed() >= Duration::from_secs(1) {
                telemetry.lock().packets_per_sec = pkt_counter;
                pkt_counter = 0;
                last_rate_tick = Instant::now();
            }
        }

        // Clean exit: disable BT mic stream (0x02)
        let dis_pkt = build_mic_stream_toggle_report(seq, false, out_len);
        seq = (seq + 1) & 0x0F;
        let _ = write_overlapped(h, ev_write, &dis_pkt);

        unsafe {
            let _ = CloseHandle(ev_read);
            let _ = CloseHandle(ev_write);
            let _ = CloseHandle(h);
        }
        ring.clear();
    }
}
