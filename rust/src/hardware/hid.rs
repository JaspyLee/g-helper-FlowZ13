use crate::config::{AuraMode, AuraPowerConfig, AuraSpeed};
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidD_SetFeature, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

pub const ASUS_VID: u16 = 0x0B05;
pub const Z13_KEYBOARD_PID: u16 = 0x1A30;
pub const Z13_REAR_LIGHT_PID: u16 = 0x18C6;

pub const MAIN_AURA_PIDS: &[u16] = &[
    0x1A30, 0x1854, 0x1869, 0x1866, 0x19B6, 0x1822, 0x1837, 0x184A, 0x183D, 0x8502, 0x1807,
    0x17E0, 0x1ABE, 0x1B4C, 0x1B6E, 0x1B2C, 0x8854, 0x1CE7, 0x1CE6, 0x1BF2, 0x1BF3, 0x1CD7,
    0x1CD8, 0x4B42,
];

pub const INPUT_REPORT_ID: u8 = 0x5A;
pub const AURA_REPORT_ID: u8 = 0x5D;

const MESSAGE_APPLY: &[u8] = &[AURA_REPORT_ID, 0xB4];
const MESSAGE_SET: &[u8] = &[AURA_REPORT_ID, 0xB5, 0x00, 0x00, 0x00];

static HID_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct HidEndpoint {
    pub path: Vec<u16>,
    pub path_str: String,
    pub pid: u16,
    pub usage_page: u16,
    pub feature_len: usize,
    pub output_len: usize,
    pub input_len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidEvent {
    Z13SideButton,       // EventID 95
    CyclePerformance,    // EventID 174 / 153 (Fn+F5)
    CycleBacklight,      // EventID 199 (Z13 Fn+F11)
    BacklightDown,       // EventID 197 (Fn+F2)
    BacklightUp,         // EventID 196 (Fn+F3)
    CycleAuraMode,       // EventID 179 / 178 (Fn+F4)
    ToggleFnLock,        // EventID 158 (Fn+C)
    TabletModeChanged,   // EventID 189
    RawKey(u8),
}

pub fn enumerate_asus_hid(pids: Option<&[u16]>) -> Vec<HidEndpoint> {
    let mut found = Vec::new();
    let hid_guid: GUID = unsafe { HidD_GetHidGuid() };

    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    let Ok(dev_info) = dev_info else {
        return found;
    };

    let mut idx = 0u32;
    loop {
        let mut iface_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };

        let ok = unsafe {
            SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut iface_data)
        };
        if ok.is_err() {
            break;
        }
        idx += 1;

        let mut req_size = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut req_size),
                None,
            )
        };
        if req_size < 8 {
            continue;
        }

        let mut detail_buf = vec![0u8; req_size as usize];
        let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe {
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }

        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                req_size,
                None,
                None,
            )
        }
        .is_err()
        {
            continue;
        }

        // Extract null-terminated UTF-16 device path starting at offset 4
        let path_bytes = &detail_buf[4..];
        let mut path_w: Vec<u16> = path_bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        path_w.push(0);

        // Open with 0 access first to query HID attributes & caps without conflicting with exclusive devices
        let h = unsafe {
            CreateFileW(
                PCWSTR(path_w.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        let Ok(h) = h else {
            continue;
        };
        if h == INVALID_HANDLE_VALUE || h.is_invalid() {
            continue;
        }

        let mut attrs = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let attr_ok = unsafe { HidD_GetAttributes(h, &mut attrs) }.as_bool();

        let mut endpoint = None;
        if attr_ok && attrs.VendorID == ASUS_VID {
            let pid_matches = match pids {
                Some(filter) => filter.contains(&attrs.ProductID),
                None => {
                    MAIN_AURA_PIDS.contains(&attrs.ProductID)
                        || attrs.ProductID == Z13_REAR_LIGHT_PID
                }
            };

            if pid_matches {
                let mut preparsed = PHIDP_PREPARSED_DATA::default();
                if unsafe { HidD_GetPreparsedData(h, &mut preparsed) }.as_bool() {
                    let mut caps = HIDP_CAPS::default();
                    let caps_ok = unsafe { HidP_GetCaps(preparsed, &mut caps) };
                    unsafe {
                        let _ = HidD_FreePreparsedData(preparsed);
                    }
                    // Vendor-defined usage pages (>= 0xFF00) are ASUS control/Aura interfaces
                    if caps_ok.is_ok() && caps.UsagePage >= 0xFF00 && caps.FeatureReportByteLength > 0 {
                        let path_str =
                            String::from_utf16_lossy(&path_w[..path_w.len().saturating_sub(1)]);
                        endpoint = Some(HidEndpoint {
                            path: path_w,
                            path_str,
                            pid: attrs.ProductID,
                            usage_page: caps.UsagePage,
                            feature_len: caps.FeatureReportByteLength as usize,
                            output_len: caps.OutputReportByteLength as usize,
                            input_len: caps.InputReportByteLength as usize,
                        });
                    }
                }
            }
        }

        unsafe {
            let _ = CloseHandle(h);
        }

        if let Some(ep) = endpoint {
            found.push(ep);
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    found
}

fn open_rw(path: &[u16]) -> Option<HANDLE> {
    let h = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    match h {
        Ok(h) if h != INVALID_HANDLE_VALUE && !h.is_invalid() => Some(h),
        _ => None,
    }
}

fn set_feature_on(ep: &HidEndpoint, data: &[u8]) -> bool {
    let Some(h) = open_rw(&ep.path) else {
        return false;
    };
    let len = ep.feature_len.max(data.len());
    let mut buf = vec![0u8; len];
    let copy_n = data.len().min(len);
    buf[..copy_n].copy_from_slice(&data[..copy_n]);
    let ok = unsafe { HidD_SetFeature(h, buf.as_ptr().cast(), buf.len() as u32) }.as_bool();
    unsafe {
        let _ = CloseHandle(h);
    }
    ok
}

fn write_reports_on(ep: &HidEndpoint, packets: &[Vec<u8>]) -> bool {
    let Some(h) = open_rw(&ep.path) else {
        return false;
    };
    let mut any_ok = false;
    for pkt in packets {
        // ASUS HID endpoints accept either SetFeature or WriteFile depending on output_len
        let ok = if ep.output_len > 0 {
            let len = ep.output_len.max(pkt.len());
            let mut buf = vec![0u8; len];
            let n = pkt.len().min(len);
            buf[..n].copy_from_slice(&pkt[..n]);
            let mut written = 0u32;
            unsafe { WriteFile(h, Some(&buf), Some(&mut written), None).is_ok() }
        } else {
            let len = ep.feature_len.max(pkt.len());
            let mut buf = vec![0u8; len];
            let n = pkt.len().min(len);
            buf[..n].copy_from_slice(&pkt[..n]);
            unsafe { HidD_SetFeature(h, buf.as_ptr().cast(), buf.len() as u32) }.as_bool()
        };

        if !ok && ep.feature_len > 0 {
            let len = ep.feature_len.max(pkt.len());
            let mut buf = vec![0u8; len];
            let n = pkt.len().min(len);
            buf[..n].copy_from_slice(&pkt[..n]);
            any_ok |=
                unsafe { HidD_SetFeature(h, buf.as_ptr().cast(), buf.len() as u32) }.as_bool();
        } else {
            any_ok |= ok;
        }
    }
    unsafe {
        let _ = CloseHandle(h);
    }
    any_ok
}

pub fn init_z13_hid() {
    let _g = HID_LOCK.lock();
    let endpoints = enumerate_asus_hid(None);
    crate::log_info!("HID scan: found {} ASUS vendor endpoint(s)", endpoints.len());

    let mut input_init = vec![INPUT_REPORT_ID];
    input_init.extend_from_slice(b"ASUS Tech.Inc.");

    let mut aura_init = vec![AURA_REPORT_ID];
    aura_init.extend_from_slice(b"ASUS Tech.Inc.");

    let dyn_light_init = vec![AURA_REPORT_ID, 0xC0, 0x03, 0x01];

    for ep in &endpoints {
        crate::log_info!(
            "  HID PID=0x{:04X} usage=0x{:04X} feat={} out={} in={}",
            ep.pid,
            ep.usage_page,
            ep.feature_len,
            ep.output_len,
            ep.input_len
        );
        let _ = set_feature_on(ep, &input_init);
        let _ = write_reports_on(ep, &[aura_init.clone(), dyn_light_init.clone()]);
    }
}

pub fn set_keyboard_brightness(level: u8) {
    let _g = HID_LOCK.lock();
    let clamped = level.min(3);
    let pkt = [INPUT_REPORT_ID, 0xBA, 0xC5, 0xC4, clamped];
    let endpoints = enumerate_asus_hid(None);
    let mut sent = 0usize;
    for ep in &endpoints {
        if set_feature_on(ep, &pkt) {
            sent += 1;
        }
    }
    crate::log_info!("Keyboard backlight -> level {clamped} ({sent} endpoint(s))");
}

pub fn build_aura_message(
    mode: AuraMode,
    color1: [u8; 3],
    color2: [u8; 3],
    speed: AuraSpeed,
) -> Vec<u8> {
    let mut msg = vec![0u8; 17];
    msg[0] = AURA_REPORT_ID;
    msg[1] = 0xB3;
    msg[2] = 0x00; // Zone
    msg[3] = mode as u8;
    msg[4] = color1[0];
    msg[5] = color1[1];
    msg[6] = color1[2];
    msg[7] = speed.wire_byte();
    msg[8] = 0x00; // direction
    msg[9] = if color1 == [0, 0, 0] {
        0xFF
    } else if mode == AuraMode::Breathe {
        0x01
    } else {
        0x00
    };
    msg[10] = color2[0];
    msg[11] = color2[1];
    msg[12] = color2[2];
    msg
}

pub fn apply_keyboard_aura(
    mode: AuraMode,
    speed: AuraSpeed,
    color1: [u8; 3],
    color2: [u8; 3],
) {
    let _g = HID_LOCK.lock();
    let packets = vec![
        build_aura_message(mode, color1, color2, speed),
        MESSAGE_SET.to_vec(),
        MESSAGE_APPLY.to_vec(),
    ];
    let endpoints = enumerate_asus_hid(Some(MAIN_AURA_PIDS));
    let mut ok = 0usize;
    for ep in &endpoints {
        if write_reports_on(ep, &packets) {
            ok += 1;
        }
    }
    crate::log_info!(
        "Aura Keyboard -> {} {:?} RGB({},{},{}) [{ok} ep]",
        mode.label(),
        speed,
        color1[0],
        color1[1],
        color1[2]
    );
}

pub fn apply_rear_window_aura(mode: AuraMode, speed: AuraSpeed, color: [u8; 3]) {
    let _g = HID_LOCK.lock();
    let packets = vec![
        build_aura_message(mode, color, color, speed),
        MESSAGE_SET.to_vec(),
        MESSAGE_APPLY.to_vec(),
    ];
    let endpoints = enumerate_asus_hid(Some(&[Z13_REAR_LIGHT_PID]));
    let mut ok = 0usize;
    for ep in &endpoints {
        if write_reports_on(ep, &packets) {
            ok += 1;
        }
    }
    crate::log_info!(
        "Aura Rear Window (0x18C6) -> {} RGB({},{},{}) [{ok} ep]",
        mode.label(),
        color[0],
        color[1],
        color[2]
    );
}

/// Applies Z13 Aura power-state bitmask (merging logo/bar/lid flags for the Z13 rear window).
pub fn apply_aura_power(cfg: &AuraPowerConfig) {
    let _g = HID_LOCK.lock();

    let mut keyb = 0u8;
    if cfg.rear_boot {
        keyb |= 1 << 0;
    }
    if cfg.keyboard_boot {
        keyb |= 1 << 1;
    }
    if cfg.rear_awake {
        keyb |= 1 << 2;
    }
    if cfg.keyboard_awake {
        keyb |= 1 << 3;
    }
    if cfg.rear_sleep {
        keyb |= 1 << 4;
    }
    if cfg.keyboard_sleep {
        keyb |= 1 << 5;
    }
    if cfg.rear_shutdown {
        keyb |= 1 << 6;
    }
    if cfg.keyboard_shutdown {
        keyb |= 1 << 7;
    }

    // Z13 merges rear window across bar + lid + rear bits
    let mut bar = 0u8;
    if cfg.rear_awake {
        bar |= (1 << 0) | (1 << 2);
    }
    if cfg.rear_boot {
        bar |= 1 << 1;
    }
    if cfg.rear_sleep {
        bar |= 1 << 3;
    }
    if cfg.rear_shutdown {
        bar |= 1 << 4;
    }

    let mut lid = 0u8;
    if cfg.rear_boot {
        lid |= (1 << 0) | (1 << 4);
    }
    if cfg.rear_awake {
        lid |= (1 << 1) | (1 << 5);
    }
    if cfg.rear_sleep {
        lid |= (1 << 2) | (1 << 6);
    }
    if cfg.rear_shutdown {
        lid |= (1 << 3) | (1 << 7);
    }

    let rear = lid;
    let pkt = vec![AURA_REPORT_ID, 0xBD, 0x01, keyb, bar, lid, rear, 0xFF];

    for ep in &enumerate_asus_hid(None) {
        let _ = write_reports_on(ep, &[pkt.clone()]);
    }
    crate::log_info!("Aura Power flags applied (keyb=0x{keyb:02X} rear=0x{rear:02X})");
}

/// Spawns a background listener thread reading ASUS `0x5A` HID hotkey events
/// (Z13 Side Command Center button, Fn+F5, Fn+F11 backlight cycle, etc.).
pub fn spawn_input_listener(tx: Sender<HidEvent>, stop: Arc<AtomicBool>) {
    std::thread::Builder::new()
        .name("asus-hid-listener".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let endpoints = enumerate_asus_hid(None);
                // Prefer Z13 keyboard (0x1A30) with input reports, otherwise first vendor HID with input reports
                let target = endpoints
                    .iter()
                    .find(|ep| ep.pid == Z13_KEYBOARD_PID && ep.input_len > 1)
                    .or_else(|| endpoints.iter().find(|ep| ep.input_len > 1))
                    .cloned();

                let Some(ep) = target else {
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                };

                let Some(h) = open_rw(&ep.path) else {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                };

                crate::log_info!(
                    "HID input listener attached to PID=0x{:04X} (in={})",
                    ep.pid,
                    ep.input_len
                );

                let mut buf = vec![0u8; ep.input_len.max(16)];
                while !stop.load(Ordering::Relaxed) {
                    let mut read = 0u32;
                    let ok = unsafe { ReadFile(h, Some(&mut buf), Some(&mut read), None) };
                    if ok.is_err() || read < 2 {
                        break;
                    }
                    if buf[0] == INPUT_REPORT_ID && buf[1] > 0 && buf[1] != 236 {
                        let code = buf[1];
                        let ev = match code {
                            95 => HidEvent::Z13SideButton,
                            174 | 153 | 93 => HidEvent::CyclePerformance,
                            199 => HidEvent::CycleBacklight,
                            197 => HidEvent::BacklightDown,
                            196 => HidEvent::BacklightUp,
                            179 | 178 => HidEvent::CycleAuraMode,
                            158 => HidEvent::ToggleFnLock,
                            189 => HidEvent::TabletModeChanged,
                            other => HidEvent::RawKey(other),
                        };
                        crate::log_info!("HID Key Event: code={code} -> {ev:?}");
                        let _ = tx.send(ev);
                    }
                }

                unsafe {
                    let _ = CloseHandle(h);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aura_message_wire_format() {
        let msg = build_aura_message(
            AuraMode::Static,
            [0xFF, 0x20, 0x10],
            [0x00, 0x80, 0xFF],
            AuraSpeed::Normal,
        );
        assert_eq!(msg.len(), 17);
        assert_eq!(msg[0], 0x5D);
        assert_eq!(msg[1], 0xB3);
        assert_eq!(msg[3], 0x00);
        assert_eq!(&msg[4..7], &[0xFF, 0x20, 0x10]);
        assert_eq!(msg[7], 0xEB);
    }
}
