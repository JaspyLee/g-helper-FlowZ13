//! Native USB HID control for ASUS Motherboard AURA LED Controller (`VID_0B05&PID_19AF`).
//! Uses the ASUS Aura USB `0xEC` 65-byte HID output report protocol (no Armoury Crate / LightingService needed).

use crate::config::{AuraMode, AuraSpeed};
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
    if !ok.as_bool() {
        unsafe {
            let _ = CloseHandle(h);
        }
        return None;
    }

    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    let mut caps = HIDP_CAPS::default();
    if unsafe { HidD_GetPreparsedData(h, &mut preparsed) }.as_bool() {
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
        }
    }

    pub fn is_connected(&self) -> bool {
        self.endpoint.is_some()
    }

    pub fn apply(
        &self,
        mode: AuraMode,
        speed: AuraSpeed,
        color: [u8; 3],
        brightness_pct: u8,
    ) -> Result<(), String> {
        let Some(ref ep) = self.endpoint else {
            return Err("Aura USB HID (0B05:19AF) not connected".into());
        };
        let h = open_hid(&ep.path, true)
            .ok_or_else(|| "Could not open Aura USB HID (close LightingService/Armoury Crate or run Admin)".to_string())?;

        let packets = build_aura_ec_packets(mode, speed, color, brightness_pct, self.argb_channels);
        let mut written = 0u32;
        for pkt in &packets {
            let len = ep.output_len.min(pkt.len() as u16) as u32;
            let ok = unsafe { WriteFile(h, Some(&pkt[..len as usize]), Some(&mut written), None) };
            if ok.is_err() {
                unsafe {
                    let _ = CloseHandle(h);
                }
                return Err("HID WriteFile to Aura 0B05:19AF failed".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        unsafe {
            let _ = CloseHandle(h);
        }
        crate::log_info!(
            "Aura 0B05:19AF -> {} ({}%) RGB({},{},{}) ch=0..={}",
            mode.label(),
            brightness_pct,
            color[0],
            color[1],
            color[2],
            self.argb_channels
        );
        Ok(())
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
}
