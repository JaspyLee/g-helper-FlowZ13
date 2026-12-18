//! Native USB HID control for ASUS Motherboard AURA LED Controller (`VID_0B05&PID_19AF`).
//! Uses the ASUS Aura USB `0xEC` 65-byte HID output report protocol (no Armoury Crate / LightingService needed).

use crate::config::{AuraMode, AuraRyuoStyle, AuraSpeed, MatrixMode};
use crate::hardware::matrix::{
    physical_led_norm, rotate_to_upright, LED_MAP, MATRIX_COLS, MATRIX_ROWS,
};
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, PHIDP_PREPARSED_DATA,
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

pub const ASUS_VID: u16 = 0x0B05;
pub const PID_AURA_MB: u16 = 0x19AF;
pub const AURA_DIRECT_LEDS_PER_CH: usize = 40;

struct AuraSession {
    handle: HANDLE,
    direct_active: bool,
}

unsafe impl Send for AuraSession {}

impl AuraSession {
    fn close(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = INVALID_HANDLE_VALUE;
        }
        self.direct_active = false;
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct HidEndpoint {
    pub path: String,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: u16,
    pub output_len: u16,
    pub feature_len: u16,
}

pub fn enumerate_asus_hid(pid_filter: Option<u16>) -> Vec<HidEndpoint> {
    let mut results = Vec::new();
    let hid_guid = unsafe { HidD_GetHidGuid() };

    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    let Ok(dev_info) = dev_info else {
        return results;
    };

    let mut idx = 0u32;
    loop {
        let mut if_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        let ok = unsafe {
            SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut if_data)
        };
        if ok.is_err() {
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
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &if_data,
                Some(detail),
                req_size,
                None,
                None,
            )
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
        let path = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path_ptr, path_len) });

        if let Some(ep) = probe_hid_endpoint(&path) {
            if ep.vid == ASUS_VID && pid_filter.map_or(true, |p| p == ep.pid) {
                results.push(ep);
            }
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    results
}

fn probe_hid_endpoint(path: &str) -> Option<HidEndpoint> {
    let h = open_hid(path, false)?;
    let mut attrs = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    let ok = unsafe { HidD_GetAttributes(h, &mut attrs) };
    if !ok {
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

    Some(HidEndpoint {
        path: path.to_string(),
        vid: attrs.VendorID,
        pid: attrs.ProductID,
        usage_page: caps.UsagePage,
        usage: caps.Usage,
        input_len: caps.InputReportByteLength,
        output_len: caps.OutputReportByteLength,
        feature_len: caps.FeatureReportByteLength,
    })
}

fn open_hid_flags(path: &str, rw: bool, overlapped: bool) -> Option<HANDLE> {
    let w: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let access = if rw {
        (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0
    } else {
        0
    };
    let flags = if overlapped {
        FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            flags,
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

fn open_hid(path: &str, rw: bool) -> Option<HANDLE> {
    open_hid_flags(path, rw, false)
}

fn query_aura_hid(path: &str, cmd: &[u8; 65]) -> Option<[u8; 65]> {
    let h = open_hid_flags(path, true, true)?;
    let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;

    let mut out_ov = OVERLAPPED {
        hEvent: ev,
        ..Default::default()
    };
    let mut written = 0u32;
    let w_ok = unsafe { WriteFile(h, Some(cmd), None, Some(&mut out_ov)) };
    if w_ok.is_err() {
        if unsafe { GetLastError() } != ERROR_IO_PENDING
            || unsafe { WaitForSingleObject(ev, 200) } != WAIT_OBJECT_0
        {
            unsafe {
                let _ = CancelIoEx(h, Some(&out_ov));
                let _ = CloseHandle(ev);
                let _ = CloseHandle(h);
            }
            return None;
        }
        if unsafe { GetOverlappedResult(h, &out_ov, &mut written, false) }.is_err() {
            unsafe {
                let _ = CloseHandle(ev);
                let _ = CloseHandle(h);
            }
            return None;
        }
    }

    let mut reply = [0u8; 65];
    unsafe {
        let _ = ResetEvent(ev);
    }
    let mut in_ov = OVERLAPPED {
        hEvent: ev,
        ..Default::default()
    };
    let mut read = 0u32;
    let r_ok = unsafe { ReadFile(h, Some(&mut reply), None, Some(&mut in_ov)) };
    if r_ok.is_err() {
        if unsafe { GetLastError() } != ERROR_IO_PENDING
            || unsafe { WaitForSingleObject(ev, 200) } != WAIT_OBJECT_0
        {
            unsafe {
                let _ = CancelIoEx(h, Some(&in_ov));
                let _ = CloseHandle(ev);
                let _ = CloseHandle(h);
            }
            return None;
        }
        if unsafe { GetOverlappedResult(h, &in_ov, &mut read, false) }.is_err() {
            unsafe {
                let _ = CloseHandle(ev);
                let _ = CloseHandle(h);
            }
            return None;
        }
    }

    unsafe {
        let _ = CloseHandle(ev);
        let _ = CloseHandle(h);
    }
    Some(reply)
}

pub struct AuraControl {
    endpoint: Option<HidEndpoint>,
    pub fw_version: String,
    pub argb_channels: u8,
    session: Mutex<Option<AuraSession>>,
}

impl AuraControl {
    pub fn detect() -> Self {
        let eps = enumerate_asus_hid(Some(PID_AURA_MB));
        let endpoint = eps
            .into_iter()
            .find(|e| e.usage_page >= 0xFF00 && e.output_len >= 65)
            .or_else(|| enumerate_asus_hid(Some(PID_AURA_MB)).into_iter().find(|e| e.output_len >= 65));

        let mut fw_version = String::new();
        let mut argb_channels = 3u8;

        if let Some(ref ep) = endpoint {
            let mut pkt_fw = [0u8; 65];
            pkt_fw[0] = 0xEC;
            pkt_fw[1] = 0x82;
            if let Some(r) = query_aura_hid(&ep.path, &pkt_fw) {
                let end = r[2..18].iter().position(|&b| b == 0).unwrap_or(16);
                fw_version = String::from_utf8_lossy(&r[2..2 + end]).trim().to_string();
            }

            let mut pkt_cfg = [0u8; 65];
            pkt_cfg[0] = 0xEC;
            pkt_cfg[1] = 0xB0;
            if let Some(r) = query_aura_hid(&ep.path, &pkt_cfg) {
                // Config table byte 0x1F (offset 33) or byte 0x1E (offset 32) often holds ARGB header count;
                // clamp safely to 1..=4 with default 3 so all B650E-I ADD_GEN2 channels are covered.
                let raw_cnt = r[5].max(r[7]);
                if (1..=4).contains(&raw_cnt) {
                    argb_channels = raw_cnt.max(3);
                }
                crate::log_info!(
                    "Aura 0B05:19AF fw='{}' cfg={:02X} {:02X} {:02X} {:02X} {:02X} {:02X} (channels=0..={})",
                    fw_version,
                    r[2],
                    r[3],
                    r[4],
                    r[5],
                    r[6],
                    r[7],
                    argb_channels
                );
            } else {
                crate::log_info!(
                    "ASUS Aura USB Controller detected (0B05:19AF, out={}B, usage=0x{:04X}, fw='{}', channels=0..={})",
                    ep.output_len,
                    ep.usage_page,
                    fw_version,
                    argb_channels
                );
            }
        } else {
            crate::log_info!("ASUS Aura USB Controller (0B05:19AF) not detected");
        }
        Self {
            endpoint,
            fw_version,
            argb_channels,
            session: Mutex::new(None),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.endpoint.is_some()
    }

    pub fn close_session(&self) {
        if let Some(mut sess) = self.session.lock().take() {
            sess.close();
        }
    }

    fn write_packets(h: HANDLE, output_len: u16, packets: &[[u8; 65]], delay_ms: u64) -> Result<(), String> {
        let mut written = 0u32;
        for pkt in packets {
            let len = output_len.min(pkt.len() as u16) as u32;
            let ok = unsafe { WriteFile(h, Some(&pkt[..len as usize]), Some(&mut written), None) };
            if ok.is_err() {
                return Err("HID WriteFile to Aura 0B05:19AF failed".into());
            }
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
        }
        Ok(())
    }

    pub fn send_direct_frame(&self, leds: &[[u8; 3]]) -> Result<(), String> {
        let Some(ref ep) = self.endpoint else {
            return Err("Aura USB HID (0B05:19AF) not connected".into());
        };
        let mut guard = self.session.lock();
        if guard.is_none() {
            let h = open_hid(&ep.path, true).ok_or_else(|| {
                "Could not open Aura USB HID (close LightingService/Armoury Crate or run Admin)"
                    .to_string()
            })?;
            *guard = Some(AuraSession {
                handle: h,
                direct_active: false,
            });
        }
        let sess = guard.as_mut().unwrap();
        if !sess.direct_active {
            let init_pkts = build_aura_direct_init_packets(self.argb_channels);
            if let Err(e) = Self::write_packets(sess.handle, ep.output_len, &init_pkts, 1) {
                sess.close();
                *guard = None;
                return Err(e);
            }
            sess.direct_active = true;
        }
        let frame_pkts = build_aura_direct_frame_packets(self.argb_channels, leds);
        if let Err(e) = Self::write_packets(sess.handle, ep.output_len, &frame_pkts, 0) {
            sess.close();
            *guard = None;
            return Err(e);
        }
        Ok(())
    }

    pub fn apply(
        &self,
        mode: AuraMode,
        speed: AuraSpeed,
        color: [u8; 3],
        brightness_pct: u8,
        saturation_pct: u8,
        hyper_sat: bool,
    ) -> Result<(), String> {
        let Some(ref ep) = self.endpoint else {
            return Err("Aura USB HID (0B05:19AF) not connected".into());
        };

        if mode == AuraMode::Off || brightness_pct == 0 {
            let zeros = vec![[0u8; 3]; AURA_DIRECT_LEDS_PER_CH];
            let _ = self.send_direct_frame(&zeros);
            self.close_session();

            let h = open_hid(&ep.path, true).ok_or_else(|| {
                "Could not open Aura USB HID (close LightingService/Armoury Crate or run Admin)"
                    .to_string()
            })?;
            let packets = build_aura_ec_packets(AuraMode::Off, speed, color, 0, self.argb_channels);
            let res = Self::write_packets(h, ep.output_len, &packets, 2);
            unsafe {
                let _ = CloseHandle(h);
            }
            res?;
        } else {
            let leds = render_aura_frame(
                mode,
                speed,
                color,
                brightness_pct,
                saturation_pct,
                hyper_sat,
                0.0,
                AURA_DIRECT_LEDS_PER_CH,
            );
            self.send_direct_frame(&leds)?;
        }

        crate::log_info!(
            "Aura 0B05:19AF -> {} ({}% sat={}% hyper={}) RGB({},{},{}) ch=0..={}",
            mode.label(),
            brightness_pct,
            saturation_pct,
            hyper_sat,
            color[0],
            color[1],
            color[2],
            self.argb_channels
        );
        Ok(())
    }
}

impl Drop for AuraControl {
    fn drop(&mut self) {
        self.close_session();
    }
}

/// Builds ASUS Aura USB `0xEC` 65-byte HID packets:
/// - Effect Setup (`0x35`) for fixed channel `0` + Addressable Gen 2 channels `1..=argb_channels`
/// - Color (`0x36`, `mask_lo=0xFF`, `mask_hi=0xFF`, `state=0x00`, 16 RGB triplets)
/// - Commit (`0x3F 0x55`)
pub fn build_aura_ec_packets(
    mode: AuraMode,
    speed: AuraSpeed,
    color: [u8; 3],
    brightness_pct: u8,
    argb_channels: u8,
) -> Vec<[u8; 65]> {
    let is_off = mode == AuraMode::Off || brightness_pct == 0;
    let scale = if is_off {
        0.0
    } else {
        (brightness_pct.min(100) as f32) / 100.0
    };
    let r = ((color[0] as f32) * scale).round() as u8;
    let g = ((color[1] as f32) * scale).round() as u8;
    let b = ((color[2] as f32) * scale).round() as u8;

    let aura_mode_byte = if is_off {
        0x00
    } else {
        match mode {
            AuraMode::Off => 0x00,
            AuraMode::Static => 0x01,
            AuraMode::Breathe => 0x02,
            AuraMode::ColorCycle => 0x04,
            AuraMode::Rainbow => 0x05,
            AuraMode::Strobe => 0x03,
            AuraMode::RyuoSync => 0x01,
        }
    };
    let speed_byte = if is_off {
        0x00
    } else {
        match speed {
            AuraSpeed::Slow => 0x02,
            AuraSpeed::Normal => 0x01,
            AuraSpeed::Fast => 0x00,
        }
    };

    let ch_max = argb_channels.clamp(1, 4);
    let mut out = Vec::with_capacity(ch_max as usize + 3);

    // 1. Effect mode packets (0xEC, 0x35, channel, 0x00, 0x00, mode, speed)
    for ch in 0..=ch_max {
        let mut p_mode = [0u8; 65];
        p_mode[0] = 0xEC;
        p_mode[1] = 0x35;
        p_mode[2] = ch;
        p_mode[5] = aura_mode_byte;
        p_mode[6] = speed_byte;
        out.push(p_mode);
    }

    // 2. Color data packet (0xEC, 0x36, mask_lo=0xFF, mask_hi=0xFF, state=0x00, 16x RGB)
    let mut p_color = [0u8; 65];
    p_color[0] = 0xEC;
    p_color[1] = 0x36;
    p_color[2] = 0xFF;
    p_color[3] = 0xFF;
    p_color[4] = 0x00;
    for slot in 0..16 {
        let off = 5 + slot * 3;
        if off + 2 < 65 {
            p_color[off] = r;
            p_color[off + 1] = g;
            p_color[off + 2] = b;
        }
    }
    out.push(p_color);

    // 3. Commit packet (0xEC, 0x3F, 0x55)
    let mut p_commit = [0u8; 65];
    p_commit[0] = 0xEC;
    p_commit[1] = 0x3F;
    p_commit[2] = 0x55;
    out.push(p_commit);

    out
}

/// Switches all Aura channels (`0..=argb_channels`) into ASUS Direct Mode (`0xEC 0x35 ch 00 00 0xFF`).
pub fn build_aura_direct_init_packets(argb_channels: u8) -> Vec<[u8; 65]> {
    let ch_max = argb_channels.clamp(1, 4);
    let mut out = Vec::with_capacity(ch_max as usize + 1);
    for ch in 0..=ch_max {
        let mut pkt = [0u8; 65];
        pkt[0] = 0xEC;
        pkt[1] = 0x35;
        pkt[2] = ch;
        pkt[5] = 0xFF; // Direct mode
        out.push(pkt);
    }
    out
}

/// Encodes per-LED `[R, G, B]` frames into ASUS Aura Direct Mode `0xEC 0x40` HID packets
/// (max 20 LEDs per packet, setting bit `0x80` on the final packet of each channel) plus
/// a fixed/mainboard direct packet (`direct_ch = 0x04`).
pub fn build_aura_direct_frame_packets(argb_channels: u8, leds: &[[u8; 3]]) -> Vec<[u8; 65]> {
    let ch_count = argb_channels.clamp(1, 4);
    let chunks_per_ch = leds.len().max(1).div_ceil(20);
    let mut out = Vec::with_capacity((ch_count as usize) * chunks_per_ch + 1);

    for direct_ch in 0..ch_count {
        if leds.is_empty() {
            let mut pkt = [0u8; 65];
            pkt[0] = 0xEC;
            pkt[1] = 0x40;
            pkt[2] = direct_ch | 0x80;
            pkt[3] = 0;
            pkt[4] = 0;
            out.push(pkt);
            continue;
        }
        let total_chunks = leds.chunks(20).len();
        for (chunk_idx, chunk) in leds.chunks(20).enumerate() {
            let start_led = chunk_idx * 20;
            let is_last = chunk_idx + 1 == total_chunks;
            let mut pkt = [0u8; 65];
            pkt[0] = 0xEC;
            pkt[1] = 0x40;
            pkt[2] = direct_ch | if is_last { 0x80 } else { 0x00 };
            pkt[3] = start_led as u8;
            pkt[4] = chunk.len() as u8;
            for (i, &rgb) in chunk.iter().enumerate() {
                let off = 5 + i * 3;
                pkt[off] = rgb[0];
                pkt[off + 1] = rgb[1];
                pkt[off + 2] = rgb[2];
            }
            out.push(pkt);
        }
    }

    // Fixed / onboard 12V RGB direct channel (0x04) with apply flag (0x84)
    let fixed_count = leds.len().min(16);
    let mut p_fixed = [0u8; 65];
    p_fixed[0] = 0xEC;
    p_fixed[1] = 0x40;
    p_fixed[2] = 0x04 | 0x80;
    p_fixed[3] = 0;
    p_fixed[4] = fixed_count as u8;
    for (i, &rgb) in leds.iter().take(fixed_count).enumerate() {
        let off = 5 + i * 3;
        p_fixed[off] = rgb[0];
        p_fixed[off + 1] = rgb[1];
        p_fixed[off + 2] = rgb[2];
    }
    out.push(p_fixed);

    out
}

/// Scales (`0..=50%` attenuates toward gray, `50%` neutral, `51..=100%` intensifies)
/// LED color saturation, with optional `hyper_sat` pure-die boost, while preserving pure white.
pub fn boost_aura_saturation(rgb: [f32; 3], saturation_pct: u8, hyper_sat: bool) -> [f32; 3] {
    let (h, s, v) = rgb_to_hsv(rgb[0], rgb[1], rgb[2]);
    if v <= 1e-4 {
        return [0.0, 0.0, 0.0];
    }
    if saturation_pct <= 50 {
        let t = saturation_pct as f32 / 50.0;
        let new_s = if hyper_sat && s > 0.08 {
            (s + (1.0 - s) * t).clamp(0.0, 1.0) * t
        } else {
            (s * t).clamp(0.0, 1.0)
        };
        let c = hsv_to_rgb_f32(h, new_s, v);
        if hyper_sat && s > 0.08 && t > 0.1 {
            let gamma = 1.0 + 0.8 * t;
            return [
                ((c[0] / v).powf(gamma) * v).clamp(0.0, 1.0),
                ((c[1] / v).powf(gamma) * v).clamp(0.0, 1.0),
                ((c[2] / v).powf(gamma) * v).clamp(0.0, 1.0),
            ];
        }
        return c;
    }
    let over = (saturation_pct.min(100) - 50) as f32 / 50.0;
    let new_s = if s <= 1e-3 {
        0.0
    } else if hyper_sat && s > 0.08 {
        1.0
    } else {
        (1.0 - (1.0 - s).powf(1.0 + over * 4.5)).clamp(0.0, 1.0)
    };
    let c = hsv_to_rgb_f32(h, new_s, v);
    let gamma = if hyper_sat {
        1.8 + over * 3.4
    } else {
        1.0 + over * 2.4
    };
    [
        ((c[0] / v).powf(gamma) * v).clamp(0.0, 1.0),
        ((c[1] / v).powf(gamma) * v).clamp(0.0, 1.0),
        ((c[2] / v).powf(gamma) * v).clamp(0.0, 1.0),
    ]
}

fn lerp_hsv_vibrant(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    let (ha, sa, va) = rgb_to_hsv(a[0], a[1], a[2]);
    let (hb, sb, vb) = rgb_to_hsv(b[0], b[1], b[2]);
    let mut dh = hb - ha;
    if dh > 0.5 {
        dh -= 1.0;
    } else if dh < -0.5 {
        dh += 1.0;
    }
    let h = if sa < 0.05 {
        hb
    } else if sb < 0.05 {
        ha
    } else {
        (ha + dh * t).rem_euclid(1.0)
    };
    let s = (sa.max(sb) * 0.65 + (sa + (sb - sa) * t) * 0.35).clamp(0.0, 1.0);
    let v = (va + (vb - va) * t).clamp(0.0, 1.0);
    hsv_to_rgb_f32(h, s, v)
}

#[inline]
fn quantize_led(rgb: [f32; 3], bright: f32, saturation_pct: u8, hyper_sat: bool) -> [u8; 3] {
    let sat = boost_aura_saturation(rgb, saturation_pct, hyper_sat);
    [
        (sat[0] * bright * 255.0).clamp(0.0, 255.0).round() as u8,
        (sat[1] * bright * 255.0).clamp(0.0, 255.0).round() as u8,
        (sat[2] * bright * 255.0).clamp(0.0, 255.0).round() as u8,
    ]
}

/// Renders a brightness- and saturation-scaled `[R, G, B]` LED frame for Aura Direct Mode.
#[allow(clippy::too_many_arguments)]
pub fn render_aura_frame(
    mode: AuraMode,
    speed: AuraSpeed,
    color: [u8; 3],
    brightness_pct: u8,
    saturation_pct: u8,
    hyper_sat: bool,
    t_secs: f32,
    led_count: usize,
) -> Vec<[u8; 3]> {
    if mode == AuraMode::Off || brightness_pct == 0 {
        return vec![[0, 0, 0]; led_count];
    }
    let bright = (brightness_pct.min(100) as f32 / 100.0).powf(1.35);
    let spd = match speed {
        AuraSpeed::Slow => 0.45,
        AuraSpeed::Normal => 1.0,
        AuraSpeed::Fast => 2.1,
    };
    let base_rgb = [
        color[0] as f32 / 255.0,
        color[1] as f32 / 255.0,
        color[2] as f32 / 255.0,
    ];

    match mode {
        AuraMode::Off => vec![[0, 0, 0]; led_count],
        AuraMode::Static | AuraMode::RyuoSync => {
            vec![quantize_led(base_rgb, bright, saturation_pct, hyper_sat); led_count]
        }
        AuraMode::Breathe => {
            let k = 0.06 + 0.94 * (0.5 - 0.5 * (t_secs * spd * 1.4).cos());
            vec![quantize_led(base_rgb, bright * k, saturation_pct, hyper_sat); led_count]
        }
        AuraMode::Strobe => {
            let c = if (t_secs * spd * 3.5).fract() < 0.35 {
                quantize_led(base_rgb, bright, saturation_pct, hyper_sat)
            } else {
                [0, 0, 0]
            };
            vec![c; led_count]
        }
        AuraMode::ColorCycle => {
            let hue = (t_secs * spd * 0.14).rem_euclid(1.0);
            let c = hsv_to_rgb_f32(hue, 1.0, 1.0);
            vec![quantize_led(c, bright, saturation_pct, hyper_sat); led_count]
        }
        AuraMode::Rainbow => (0..led_count)
            .map(|i| {
                let hue = (i as f32 / 16.0 - t_secs * spd * 0.45).rem_euclid(1.0);
                let c = hsv_to_rgb_f32(hue, 1.0, 1.0);
                quantize_led(c, bright, saturation_pct, hyper_sat)
            })
            .collect(),
    }
}

fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    let h = if delta <= 1e-5 {
        0.0
    } else if (max_c - r).abs() <= 1e-5 {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if (max_c - g).abs() <= 1e-5 {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    let s = if max_c <= 1e-5 { 0.0 } else { delta / max_c };
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), max_c.clamp(0.0, 1.0))
}

fn hsv_to_rgb_f32(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Stateful sampler that tracks the live upright ROG RYUO III 22×16 matrix frame
/// and synthesizes smoothed, dynamically complemented per-LED Aura ARGB frames.
pub struct RyuoAuraSyncState {
    sectors: [[f32; 3]; 12],
    slow_sector_luma: [f32; 12],
    dom_rgb: [f32; 3],
    energy: f32,
    mean_luma: f32,
    slow_mean_luma: f32,
    initialized: bool,
}

impl Default for RyuoAuraSyncState {
    fn default() -> Self {
        Self::new()
    }
}

impl RyuoAuraSyncState {
    pub fn new() -> Self {
        Self {
            sectors: [[0.0; 3]; 12],
            slow_sector_luma: [0.0; 12],
            dom_rgb: [0.0; 3],
            energy: 0.0,
            mean_luma: 0.0,
            slow_mean_luma: 0.0,
            initialized: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_frame(
        &mut self,
        grid: &[[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS],
        rotation_deg: i32,
        flip_h: bool,
        matrix_active: bool,
        matrix_mode: MatrixMode,
        style: AuraRyuoStyle,
        speed: AuraSpeed,
        brightness_pct: u8,
        saturation_pct: u8,
        hyper_sat: bool,
        t_secs: f32,
        led_count: usize,
    ) -> Vec<[u8; 3]> {
        if brightness_pct == 0 || led_count == 0 {
            return vec![[0, 0, 0]; led_count];
        }

        let bright = (brightness_pct.min(100) as f32 / 100.0).powf(1.35);
        let base_alpha: f32 = match speed {
            AuraSpeed::Slow => 0.16,
            AuraSpeed::Normal => 0.34,
            AuraSpeed::Fast => 0.65,
        };

        let mut target_sectors = [[0.0f32; 3]; 12];
        let mut target_sec_luma = [0.0f32; 12];
        let mut target_dom = [0.0f32; 3];
        let mut target_mean_luma = 0.0f32;
        let mut target_energy = 0.0f32;
        let is_fire = matrix_active && matrix_mode == MatrixMode::Fire;

        if matrix_active {
            let mut sec_sum = [[0.0f32; 3]; 12];
            let mut sec_w = [0.0f32; 12];
            let mut sec_luma_sum = [0.0f32; 12];
            let mut sec_peak_rgb = [[0.0f32; 3]; 12];
            let mut sec_peak_luma = [0.0f32; 12];
            let mut sec_lit = [0usize; 12];
            let mut sec_total = [0usize; 12];

            let mut dom_sum = [0.0f32; 3];
            let mut dom_w = 0.0f32;
            let mut luma_sum = 0.0f32;
            let mut pixel_count = 0usize;
            let mut peak_luma = 0.0f32;

            for (r, row) in grid.iter().enumerate() {
                for (c, &px) in row.iter().enumerate() {
                    if LED_MAP[r][c] == 0 {
                        continue;
                    }
                    let (nx, ny) = physical_led_norm(c, r);
                    let (ux, uy) = rotate_to_upright(nx, ny, rotation_deg, flip_h);
                    let ang = uy.atan2(ux).rem_euclid(std::f32::consts::TAU);
                    let sec = ((ang / std::f32::consts::TAU) * 12.0).floor() as usize % 12;

                    let rf = px[0] as f32 / 255.0;
                    let gf = px[1] as f32 / 255.0;
                    let bf = px[2] as f32 / 255.0;
                    let max_c = rf.max(gf).max(bf);
                    let min_c = rf.min(gf).min(bf);
                    let sat = (max_c - min_c) / max_c.max(1e-4);
                    let luma = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;

                    let w = 0.01 + luma * (0.45 + 2.4 * sat);
                    sec_sum[sec][0] += rf * w;
                    sec_sum[sec][1] += gf * w;
                    sec_sum[sec][2] += bf * w;
                    sec_w[sec] += w;
                    sec_luma_sum[sec] += luma;
                    sec_total[sec] += 1;
                    if luma > 0.08 {
                        sec_lit[sec] += 1;
                    }
                    if luma > sec_peak_luma[sec] {
                        sec_peak_luma[sec] = luma;
                        sec_peak_rgb[sec] = [rf, gf, bf];
                    }

                    let dw = luma * (0.15 + 3.5 * sat * sat);
                    dom_sum[0] += rf * dw;
                    dom_sum[1] += gf * dw;
                    dom_sum[2] += bf * dw;
                    dom_w += dw;

                    luma_sum += luma;
                    pixel_count += 1;
                    if luma > peak_luma {
                        peak_luma = luma;
                    }
                }
            }

            let (dens_mul, peak_blend) = if is_fire { (2.8, 0.22) } else { (3.2, 0.36) };
            for s in 0..12 {
                if sec_total[s] > 0 {
                    target_sec_luma[s] = (sec_luma_sum[s] / sec_total[s] as f32).clamp(0.0, 1.0);
                }
                if sec_lit[s] == 0 {
                    target_sectors[s] = [0.0; 3];
                } else {
                    let inv = 1.0 / sec_w[s].max(1e-4);
                    let avg = [sec_sum[s][0] * inv, sec_sum[s][1] * inv, sec_sum[s][2] * inv];
                    let density =
                        ((sec_lit[s] as f32 / sec_total[s].max(1) as f32) * dens_mul).clamp(0.0, 1.0);
                    let peak_scaled = [
                        sec_peak_rgb[s][0] * density,
                        sec_peak_rgb[s][1] * density,
                        sec_peak_rgb[s][2] * density,
                    ];
                    target_sectors[s] = lerp_rgb(avg, peak_scaled, peak_blend);
                }
            }

            if dom_w > 1e-4 {
                let raw = [dom_sum[0] / dom_w, dom_sum[1] / dom_w, dom_sum[2] / dom_w];
                let raw_peak = raw[0].max(raw[1]).max(raw[2]).max(1e-4);
                let scale = peak_luma.min(1.0) / raw_peak;
                target_dom = [
                    (raw[0] * scale).clamp(0.0, 1.0),
                    (raw[1] * scale).clamp(0.0, 1.0),
                    (raw[2] * scale).clamp(0.0, 1.0),
                ];
            }
            if pixel_count > 0 {
                target_mean_luma = (luma_sum / pixel_count as f32).clamp(0.0, 1.0);
            }
            target_energy = (target_mean_luma * 1.45 + peak_luma * 0.55).clamp(0.0, 1.0);
        }

        let env_step = |cur: f32, tgt: f32| -> f32 {
            if !self.initialized {
                tgt
            } else {
                let (att, rel) = if is_fire {
                    ((base_alpha * 1.9).min(0.96), (base_alpha * 1.65).min(0.92))
                } else {
                    ((base_alpha * 1.55).min(0.95), (base_alpha * 1.25).min(0.88))
                };
                let a = if tgt > cur { att } else { rel };
                cur + (tgt - cur) * a
            }
        };

        for s in 0..12 {
            for ch in 0..3 {
                self.sectors[s][ch] = env_step(self.sectors[s][ch], target_sectors[s][ch]);
            }
            self.slow_sector_luma[s] = if !self.initialized {
                target_sec_luma[s]
            } else {
                self.slow_sector_luma[s] + (target_sec_luma[s] - self.slow_sector_luma[s]) * 0.09
            };
        }
        for ch in 0..3 {
            self.dom_rgb[ch] = env_step(self.dom_rgb[ch], target_dom[ch]);
        }
        self.mean_luma = env_step(self.mean_luma, target_mean_luma);
        self.slow_mean_luma = if !self.initialized {
            target_mean_luma
        } else {
            self.slow_mean_luma + (target_mean_luma - self.slow_mean_luma) * 0.08
        };
        self.energy = env_step(self.energy, target_energy);
        self.initialized = true;

        let (dh, ds, dv) = rgb_to_hsv(self.dom_rgb[0], self.dom_rgb[1], self.dom_rgb[2]);
        let (comp_h, comp_s) = if ds < 0.16 {
            (0.57, 0.85)
        } else {
            let shift = if style == AuraRyuoStyle::Complementary {
                0.50
            } else {
                0.44
            };
            ((dh + shift).rem_euclid(1.0), ds.max(0.88).min(1.0))
        };
        let comp_v = dv.max(self.energy * 0.85).clamp(0.0, 1.0);
        let comp_rgb = hsv_to_rgb_f32(comp_h, comp_s, comp_v);

        let flash_boost = if matrix_mode == MatrixMode::Lightning {
            ((target_mean_luma - 0.38) / 0.42).clamp(0.0, 1.0)
        } else {
            ((target_mean_luma - self.slow_mean_luma - 0.18) / 0.28).clamp(0.0, 1.0)
        };
        let glob_delta = target_mean_luma - self.slow_mean_luma;
        let drift = match speed {
            AuraSpeed::Slow => 0.45,
            AuraSpeed::Normal => 0.95,
            AuraSpeed::Fast => 1.85,
        };
        let floor_k = if is_fire { 0.06 } else { 0.18 };

        (0..led_count)
            .map(|i| {
                let pos = (i as f32 / 12.0) * 12.0;
                let s0 = (pos.floor() as usize) % 12;
                let s1 = (s0 + 1) % 12;
                let frac = pos.fract();
                let raw_sec = lerp_rgb(self.sectors[s0], self.sectors[s1], frac);
                let sec_delta = (target_sec_luma[s0] - self.slow_sector_luma[s0]) * (1.0 - frac)
                    + (target_sec_luma[s1] - self.slow_sector_luma[s1]) * frac;
                let (sh, ss, sv) = rgb_to_hsv(raw_sec[0], raw_sec[1], raw_sec[2]);
                let live_v = if is_fire {
                    sv
                } else {
                    (sv * (1.0 + sec_delta * 2.0)).clamp(0.0, 1.0)
                };
                let sec_rgb = if live_v > 0.02 {
                    hsv_to_rgb_f32(sh, (ss * 1.15).min(1.0), live_v)
                } else {
                    raw_sec
                };
                let phase = (i as f32 / 12.0) * std::f32::consts::TAU;

                let mut rgb = match style {
                    AuraRyuoStyle::Harmony => {
                        let wave = 0.5 + 0.5 * (phase - t_secs * drift).sin();
                        let accent_w = ((wave - 0.56) / 0.20).clamp(0.0, 1.0)
                            * (1.0 - flash_boost * 0.80);
                        let floor = [
                            sec_rgb[0].max(self.dom_rgb[0] * floor_k),
                            sec_rgb[1].max(self.dom_rgb[1] * floor_k),
                            sec_rgb[2].max(self.dom_rgb[2] * floor_k),
                        ];
                        let mixed = lerp_hsv_vibrant(floor, comp_rgb, accent_w);
                        let flash_col = [
                            self.dom_rgb[0].max(0.85),
                            self.dom_rgb[1].max(0.85),
                            self.dom_rgb[2].max(0.95),
                        ];
                        lerp_rgb(mixed, flash_col, flash_boost * 0.55)
                    }
                    AuraRyuoStyle::SpatialRing => {
                        let sat_sec = if live_v > 0.02 {
                            hsv_to_rgb_f32(sh, (ss * 1.25).min(1.0), live_v)
                        } else {
                            sec_rgb
                        };
                        let base = if self.energy > 0.05 {
                            [
                                sat_sec[0].max(self.dom_rgb[0] * floor_k),
                                sat_sec[1].max(self.dom_rgb[1] * floor_k),
                                sat_sec[2].max(self.dom_rgb[2] * floor_k),
                            ]
                        } else {
                            sat_sec
                        };
                        let flash_col = [
                            self.dom_rgb[0].max(0.85),
                            self.dom_rgb[1].max(0.85),
                            self.dom_rgb[2].max(0.95),
                        ];
                        lerp_rgb(base, flash_col, flash_boost * 0.45)
                    }
                    AuraRyuoStyle::Complementary => {
                        let (ch, cs) = if ss < 0.16 {
                            (comp_h, comp_s)
                        } else {
                            ((sh + 0.50).rem_euclid(1.0), ss.max(0.88).min(1.0))
                        };
                        let cv = live_v.max(self.energy * if is_fire { 0.35 } else { 0.68 }).clamp(0.0, 1.0);
                        let local_comp = hsv_to_rgb_f32(ch, cs, cv);
                        let wave = 0.15 + 0.14 * (phase - t_secs * drift).sin();
                        let mixed = lerp_hsv_vibrant(local_comp, comp_rgb, wave.clamp(0.05, 0.32));
                        let flash_col = [
                            self.dom_rgb[0].max(0.85),
                            self.dom_rgb[1].max(0.85),
                            self.dom_rgb[2].max(0.95),
                        ];
                        lerp_rgb(mixed, flash_col, flash_boost * 0.55)
                    }
                };

                if is_fire && self.energy > 0.05 {
                    let f_idx = i as f32;
                    let crackle_a = (t_secs * (3.8 * drift) + f_idx * 1.93).sin();
                    let crackle_b = (t_secs * (7.3 * drift) - f_idx * 2.71).sin();
                    let crackle_c = (t_secs * (12.9 * drift) + f_idx * 4.17).sin();
                    let spark_flare = if crackle_c > 0.72 && crackle_b > 0.25 {
                        0.25
                    } else {
                        0.0
                    };
                    let fire_flicker = (0.58
                        + 0.24 * crackle_a
                        + 0.19 * crackle_b
                        + 0.16 * crackle_c
                        + sec_delta * 3.2
                        + glob_delta * 2.4
                        + spark_flare)
                        .clamp(0.16, 1.38);

                    let (fh, fs, fv) = rgb_to_hsv(rgb[0], rgb[1], rgb[2]);
                    let h_shift = ((fire_flicker - 0.62) * 0.045).clamp(-0.025, 0.035);
                    let new_h = (fh + h_shift).rem_euclid(1.0);
                    let new_v = (fv * fire_flicker).clamp(0.0, 1.0);
                    rgb = hsv_to_rgb_f32(new_h, fs, new_v);
                }

                quantize_led(rgb, bright, saturation_pct, hyper_sat)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aura_ec_packet_encoding() {
        let pkts = build_aura_ec_packets(AuraMode::Static, AuraSpeed::Normal, [200, 100, 50], 50, 3);
        // 4 channel mode packets (ch 0..=3) + 1 color packet + 1 commit packet = 6
        assert_eq!(pkts.len(), 6);
        for ch in 0..=3 {
            assert_eq!(pkts[ch][0], 0xEC);
            assert_eq!(pkts[ch][1], 0x35);
            assert_eq!(pkts[ch][2], ch as u8);
            assert_eq!(pkts[ch][5], 0x01); // Static
        }
        assert_eq!(pkts[4][0], 0xEC);
        assert_eq!(pkts[4][1], 0x36);
        assert_eq!(pkts[4][2], 0xFF); // mask_lo
        assert_eq!(pkts[4][3], 0xFF); // mask_hi
        assert_eq!(pkts[4][4], 0x00); // S0 active
        assert_eq!(pkts[4][5], 100);  // 50% of 200
        assert_eq!(pkts[4][6], 50);   // 50% of 100
        assert_eq!(pkts[4][7], 25);   // 50% of 50
        assert_eq!(pkts[5][0], 0xEC);
        assert_eq!(pkts[5][1], 0x3F);
        assert_eq!(pkts[5][2], 0x55);
    }

    #[test]
    fn aura_off_and_zero_brightness_zero_all_channels() {
        for (mode, br) in [(AuraMode::Off, 80), (AuraMode::Rainbow, 0)] {
            let pkts = build_aura_ec_packets(mode, AuraSpeed::Fast, [255, 128, 64], br, 3);
            assert_eq!(pkts.len(), 6);
            for ch in 0..=3 {
                assert_eq!(pkts[ch][5], 0x00);
                assert_eq!(pkts[ch][6], 0x00);
            }
            assert_eq!(&pkts[4][5..11], &[0, 0, 0, 0, 0, 0]);
        }
    }

    #[test]
    fn aura_direct_packets_encode_init_and_20led_chunks() {
        let init = build_aura_direct_init_packets(3);
        assert_eq!(init.len(), 4);
        for (ch, pkt) in init.iter().enumerate() {
            assert_eq!(pkt[0], 0xEC);
            assert_eq!(pkt[1], 0x35);
            assert_eq!(pkt[2], ch as u8);
            assert_eq!(pkt[5], 0xFF);
        }

        let leds: Vec<[u8; 3]> = (0..40).map(|i| [i as u8, 128, 255]).collect();
        let pkts = build_aura_direct_frame_packets(3, &leds);
        // 3 ARGB channels * 2 chunks (20 LEDs each) + 1 fixed/mainboard packet = 7
        assert_eq!(pkts.len(), 7);
        assert_eq!(pkts[0][0], 0xEC);
        assert_eq!(pkts[0][1], 0x40);
        assert_eq!(pkts[0][2], 0x00); // ch 0, first chunk (no 0x80)
        assert_eq!(pkts[0][3], 0);
        assert_eq!(pkts[0][4], 20);
        assert_eq!(pkts[1][2], 0x80); // ch 0, last chunk (0x80 apply flag)
        assert_eq!(pkts[1][3], 20);
        assert_eq!(pkts[1][4], 20);
        assert_eq!(pkts[5][2], 0x82); // ch 2, last chunk
        assert_eq!(pkts[6][2], 0x84); // fixed/mainboard channel 4 with 0x80
        assert_eq!(pkts[6][4], 16);
    }

    #[test]
    fn aura_render_frame_respects_brightness_across_all_modes() {
        for mode in AuraMode::ALL {
            let off = render_aura_frame(mode, AuraSpeed::Normal, [255, 180, 90], 0, 100, false, 1.0, 16);
            assert!(off.iter().all(|&p| p == [0, 0, 0]));
        }

        for mode in [
            AuraMode::Static,
            AuraMode::Breathe,
            AuraMode::ColorCycle,
            AuraMode::Rainbow,
            AuraMode::Strobe,
        ] {
            let t = if mode == AuraMode::Strobe { 0.05 } else { 0.75 };
            let dim = render_aura_frame(mode, AuraSpeed::Normal, [255, 180, 90], 50, 50, false, t, 16);
            let full = render_aura_frame(mode, AuraSpeed::Normal, [255, 180, 90], 100, 50, false, t, 16);
            let peak_dim = dim.iter().flatten().copied().max().unwrap_or(0);
            let peak_full = full.iter().flatten().copied().max().unwrap_or(0);
            assert!(
                peak_dim < peak_full,
                "{mode:?}: 50% ({peak_dim}) should be strictly dimmer than 100% ({peak_full})"
            );
        }

        let rb = render_aura_frame(AuraMode::Rainbow, AuraSpeed::Normal, [255, 255, 255], 100, 50, false, 0.5, 16);
        assert_ne!(rb[0], rb[8], "Rainbow mode should vary hue across LEDs");
    }

    #[test]
    fn aura_saturation_slider_intensifies_chroma_and_preserves_white() {
        let boosted = boost_aura_saturation([1.0, 0.55, 0.35], 90, false);
        assert!((boosted[0] - 1.0).abs() < 1e-4);
        assert!(boosted[1] < 0.38 && boosted[2] < 0.15, "boosted={boosted:?}");

        let hyper = boost_aura_saturation([1.0, 0.55, 0.35], 90, true);
        assert!((hyper[0] - 1.0).abs() < 1e-4);
        assert!(
            hyper[1] < boosted[1] && hyper[2] <= boosted[2],
            "hyper_sat should push secondary channels lower than normal: hyper={hyper:?}, norm={boosted:?}"
        );

        let gray = boost_aura_saturation([1.0, 0.55, 0.35], 0, false);
        assert!((gray[0] - gray[1]).abs() < 1e-4 && (gray[1] - gray[2]).abs() < 1e-4);

        let white = boost_aura_saturation([1.0, 1.0, 1.0], 100, true);
        assert!((white[0] - 1.0).abs() < 1e-4 && (white[1] - 1.0).abs() < 1e-4 && (white[2] - 1.0).abs() < 1e-4);

        let base = render_aura_frame(AuraMode::Static, AuraSpeed::Normal, [255, 140, 100], 100, 50, false, 0.0, 16);
        let vivid = render_aura_frame(AuraMode::Static, AuraSpeed::Normal, [255, 140, 100], 100, 90, false, 0.0, 16);
        assert!(
            vivid[0][0].saturating_sub(vivid[0][2]) > base[0][0].saturating_sub(base[0][2]),
            "90% saturation should widen R-B chroma vs 50%: base={:?}, vivid={:?}",
            base[0],
            vivid[0]
        );
    }

    #[test]
    fn ryuo_sync_matches_spatial_colors_and_complements_dynamically() {
        let mut warm_grid = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
        for r in 0..MATRIX_ROWS {
            for c in 0..MATRIX_COLS {
                if LED_MAP[r][c] > 0 {
                    warm_grid[r][c] = [255, 80, 10];
                }
            }
        }

        let mut spatial = RyuoAuraSyncState::new();
        let sp = spatial.render_frame(
            &warm_grid,
            225,
            false,
            true,
            MatrixMode::StaticColor,
            AuraRyuoStyle::SpatialRing,
            AuraSpeed::Normal,
            100,
            75,
            false,
            0.5,
            16,
        );
        assert!(
            sp.iter().all(|p| p[0] > p[2].saturating_add(60)),
            "SpatialRing should mirror warm orange-red RYUO colors: {:?}",
            &sp[..4]
        );

        let mut comp = RyuoAuraSyncState::new();
        let cp = comp.render_frame(
            &warm_grid,
            225,
            false,
            true,
            MatrixMode::StaticColor,
            AuraRyuoStyle::Complementary,
            AuraSpeed::Normal,
            100,
            75,
            false,
            0.5,
            16,
        );
        assert!(
            cp.iter().all(|p| p[2] > p[0].saturating_add(40)),
            "Complementary should shift warm orange-red to cool cyan-blue: {:?}",
            &cp[..4]
        );

        let mut harmony = RyuoAuraSyncState::new();
        let hm_full = harmony.render_frame(
            &warm_grid,
            225,
            false,
            true,
            MatrixMode::StaticColor,
            AuraRyuoStyle::Harmony,
            AuraSpeed::Normal,
            100,
            75,
            false,
            0.4,
            16,
        );
        let hm_dim = harmony.render_frame(
            &warm_grid,
            225,
            false,
            true,
            MatrixMode::StaticColor,
            AuraRyuoStyle::Harmony,
            AuraSpeed::Normal,
            50,
            75,
            false,
            0.4,
            16,
        );
        let hm_zero = harmony.render_frame(
            &warm_grid,
            225,
            false,
            true,
            MatrixMode::StaticColor,
            AuraRyuoStyle::Harmony,
            AuraSpeed::Normal,
            0,
            75,
            false,
            0.4,
            16,
        );
        assert!(hm_zero.iter().all(|&p| p == [0, 0, 0]));
        let peak_full = hm_full.iter().flatten().copied().max().unwrap_or(0);
        let peak_dim = hm_dim.iter().flatten().copied().max().unwrap_or(0);
        assert!(peak_dim < peak_full && peak_full > 150);

        // Full-screen white lightning flash should drive bright synchronized fan flash
        let mut flash_grid = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
        for r in 0..MATRIX_ROWS {
            for c in 0..MATRIX_COLS {
                if LED_MAP[r][c] > 0 {
                    flash_grid[r][c] = [255, 255, 255];
                }
            }
        }
        let fl = harmony.render_frame(
            &flash_grid,
            225,
            false,
            true,
            MatrixMode::Lightning,
            AuraRyuoStyle::Harmony,
            AuraSpeed::Fast,
            100,
            75,
            false,
            1.0,
            16,
        );
        assert!(
            fl.iter().all(|p| p[0].max(p[1]).max(p[2]) > 140),
            "Full-screen lightning flash should illuminate all fan LEDs: {:?}",
            &fl[..4]
        );

        // Turning matrix off should decay brightness cleanly
        for step in 0..10 {
            let _ = harmony.render_frame(
                &flash_grid,
                225,
                false,
                false,
                MatrixMode::Lightning,
                AuraRyuoStyle::Harmony,
                AuraSpeed::Fast,
                100,
                75,
                false,
                1.2 + step as f32 * 0.05,
                16,
            );
        }
        let decayed = harmony.render_frame(
            &flash_grid,
            225,
            false,
            false,
            MatrixMode::Lightning,
            AuraRyuoStyle::Harmony,
            AuraSpeed::Fast,
            100,
            75,
            false,
            2.0,
            16,
        );
        let peak_decayed = decayed.iter().flatten().copied().max().unwrap_or(255);
        assert!(
            peak_decayed < 30,
            "Turning RYUO matrix off should fade synced LEDs dark: peak={peak_decayed}"
        );
    }

    #[test]
    fn ryuo_sync_fire_mode_produces_pronounced_flicker_variation() {
        let mut fire_grid = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
        for r in 0..MATRIX_ROWS {
            for c in 0..MATRIX_COLS {
                if LED_MAP[r][c] > 0 {
                    fire_grid[r][c] = [255, 110, 15];
                }
            }
        }

        let mut fire_sync = RyuoAuraSyncState::new();
        let mut led0_series = Vec::new();
        let mut max_spatial_spread = 0u8;
        for step in 0..24 {
            let t = step as f32 * 0.04;
            let frame = fire_sync.render_frame(
                &fire_grid,
                225,
                false,
                true,
                MatrixMode::Fire,
                AuraRyuoStyle::SpatialRing,
                AuraSpeed::Normal,
                100,
                75,
                false,
                t,
                16,
            );
            let luma: Vec<u8> = frame
                .iter()
                .map(|p| p[0].max(p[1]).max(p[2]))
                .collect();
            let lo = *luma.iter().min().unwrap_or(&0);
            let hi = *luma.iter().max().unwrap_or(&0);
            max_spatial_spread = max_spatial_spread.max(hi.saturating_sub(lo));
            led0_series.push(luma[0]);
        }
        let temp_lo = *led0_series.iter().min().unwrap_or(&0);
        let temp_hi = *led0_series.iter().max().unwrap_or(&0);
        let temporal_spread = temp_hi.saturating_sub(temp_lo);
        assert!(
            max_spatial_spread >= 70,
            "Fire mode should show strong spatial flame contrast across LEDs: {max_spatial_spread}"
        );
        assert!(
            temporal_spread >= 65,
            "Fire mode should flicker strongly over time: {temporal_spread} ({led0_series:?})"
        );

        let mut static_sync = RyuoAuraSyncState::new();
        let mut static_led0 = Vec::new();
        for step in 0..10 {
            let frame = static_sync.render_frame(
                &fire_grid,
                225,
                false,
                true,
                MatrixMode::StaticColor,
                AuraRyuoStyle::SpatialRing,
                AuraSpeed::Normal,
                100,
                75,
                false,
                step as f32 * 0.04,
                16,
            );
            static_led0.push(frame[0][0].max(frame[0][1]).max(frame[0][2]));
        }
        let st_spread = static_led0
            .iter()
            .max()
            .unwrap()
            .saturating_sub(*static_led0.iter().min().unwrap());
        assert!(
            st_spread <= 5,
            "StaticColor in SpatialRing should remain steady: spread={st_spread} ({static_led0:?})"
        );
    }
}
