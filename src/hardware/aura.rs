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
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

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

fn open_hid(path: &str, rw: bool) -> Option<HANDLE> {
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
            FILE_ATTRIBUTE_NORMAL,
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

pub struct AuraControl {
    endpoint: Option<HidEndpoint>,
}

impl AuraControl {
    pub fn detect() -> Self {
        let eps = enumerate_asus_hid(Some(PID_AURA_MB));
        let endpoint = eps
            .into_iter()
            .find(|e| e.usage_page >= 0xFF00 && e.output_len >= 65)
            .or_else(|| enumerate_asus_hid(Some(PID_AURA_MB)).into_iter().find(|e| e.output_len >= 65));

        if let Some(ref ep) = endpoint {
            crate::log_info!(
                "ASUS Aura USB Controller detected (0B05:19AF, out={}B, usage=0x{:04X})",
                ep.output_len,
                ep.usage_page
            );
        } else {
            crate::log_info!("ASUS Aura USB Controller (0B05:19AF) not detected");
        }
        Self { endpoint }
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

        let packets = build_aura_ec_packets(mode, speed, color, brightness_pct);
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
        }
        unsafe {
            let _ = CloseHandle(h);
        }
        crate::log_info!(
            "Aura 0B05:19AF -> {} ({}%) RGB({},{},{})",
            mode.label(),
            brightness_pct,
            color[0],
            color[1],
            color[2]
        );
        Ok(())
    }
}

/// Builds ASUS Aura USB `0xEC` 65-byte HID packets (Effect Setup `0x35`, Color `0x36`, Commit `0x3F`).
pub fn build_aura_ec_packets(
    mode: AuraMode,
    speed: AuraSpeed,
    color: [u8; 3],
    brightness_pct: u8,
) -> [[u8; 65]; 3] {
    let scale = (brightness_pct.min(100) as f32) / 100.0;
    let r = ((color[0] as f32) * scale).round() as u8;
    let g = ((color[1] as f32) * scale).round() as u8;
    let b = ((color[2] as f32) * scale).round() as u8;

    let aura_mode_byte = match mode {
        AuraMode::Off => 0x00,
        AuraMode::Static => 0x01,
        AuraMode::Breathe => 0x02,
        AuraMode::ColorCycle => 0x04,
        AuraMode::Rainbow => 0x05,
        AuraMode::Strobe => 0x03,
    };

    // 1. Effect mode packet (0xEC, 0x35, channel=0x00, 0x00, 0x00, mode)
    let mut p_mode = [0u8; 65];
    p_mode[0] = 0xEC;
    p_mode[1] = 0x35;
    p_mode[2] = 0x00;
    p_mode[5] = aura_mode_byte;
    p_mode[6] = match speed {
        AuraSpeed::Slow => 0x02,
        AuraSpeed::Normal => 0x01,
        AuraSpeed::Fast => 0x00,
    };

    // 2. Color data packet (0xEC, 0x36, zone/mask, ... RGB triplets)
    let mut p_color = [0u8; 65];
    p_color[0] = 0xEC;
    p_color[1] = 0x36;
    p_color[2] = 0x00;
    p_color[3] = 0x00;
    p_color[4] = 0xFF;
    for slot in 0..16 {
        let off = 5 + slot * 3;
        if off + 2 < 65 {
            p_color[off] = r;
            p_color[off + 1] = g;
            p_color[off + 2] = b;
        }
    }

    // 3. Commit packet (0xEC, 0x3F, 0x55)
    let mut p_commit = [0u8; 65];
    p_commit[0] = 0xEC;
    p_commit[1] = 0x3F;
    p_commit[2] = 0x55;

    [p_mode, p_color, p_commit]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aura_ec_packet_encoding() {
        let pkts = build_aura_ec_packets(AuraMode::Static, AuraSpeed::Normal, [200, 100, 50], 50);
        assert_eq!(pkts[0][0], 0xEC);
        assert_eq!(pkts[0][1], 0x35);
        assert_eq!(pkts[0][5], 0x01); // Static
        assert_eq!(pkts[1][0], 0xEC);
        assert_eq!(pkts[1][1], 0x36);
        assert_eq!(pkts[1][5], 100); // 50% of 200
        assert_eq!(pkts[1][6], 50);  // 50% of 100
        assert_eq!(pkts[1][7], 25);  // 50% of 50
        assert_eq!(pkts[2][0], 0xEC);
        assert_eq!(pkts[2][1], 0x3F);
        assert_eq!(pkts[2][2], 0x55);
    }
}
