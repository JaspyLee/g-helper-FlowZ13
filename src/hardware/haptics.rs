//! Native per-controller haptics & rumble test engine for Windows HID and XInput.
//!
//! Supports direct per-slot haptics testing across all 8 controller slots:
//! - **Sony DualSense / DualSense Edge**: native USB (`0x02`, 48B) & Bluetooth (`0x31`, 78B + CRC-32 `0xA2`)
//!   voice-coil haptic actuators (auto-primes BT full-feature mode via Feature Report `0x05`).
//! - **Sony DualShock 4**: native USB (`0x05`, 32B) & Bluetooth (`0x11`, 78B + CRC-32 `0xA2`) rumble.
//! - **Xbox Series / One / Elite**: direct BLE HID `0x03` (9B, drives main motors + **impulse triggers**)
//!   with automatic `xinput1_4.dll` fallback for USB/dongle (`xboxgip`/`xusb22`).
//! - **Nintendo Switch Pro / Joy-Con**: HD Rumble HID `0x10` (49B).

use crate::hardware::controllers::{ControllerDevice, ControllerKind, ControllerTransport};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetFeature, HidD_GetPreparsedData, HidD_SetOutputReport,
    HidP_GetCaps, HIDP_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

static BT_SEQ_COUNTER: AtomicU8 = AtomicU8::new(1);

/// Returns whether this controller type supports haptic / rumble tests.
pub fn supports_haptics(kind: ControllerKind) -> bool {
    !matches!(kind, ControllerKind::GenericGamepad)
}

/// Human-friendly tooltip explaining what the haptics test fires for a given controller.
pub fn haptics_tooltip(kind: ControllerKind) -> &'static str {
    match kind {
        ControllerKind::DualSense | ControllerKind::DualSenseEdge => {
            "Test DualSense haptic actuators (left low-freq -> right crisp high-freq pulse)."
        }
        ControllerKind::DualShock4 => "Test DualShock 4 dual rumble motors (strong -> weak pulse).",
        ControllerKind::Xbox => "Test Xbox main rumble motors + impulse trigger haptics.",
        ControllerKind::SwitchPro => "Test Nintendo Switch HD Rumble actuators.",
        ControllerKind::GenericGamepad => "No standardized HID haptics protocol for generic pads.",
    }
}

/// Computes standard IEEE 802.3 CRC-32 seeded with an initial prefix byte (e.g., `0xA2` for
/// Sony DualSense / DualShock 4 Bluetooth HID output reports).
pub fn sony_bt_crc32(seed_byte: u8, payload: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    let update = |c: &mut u32, byte: u8| {
        *c ^= byte as u32;
        for _ in 0..8 {
            if (*c & 1) != 0 {
                *c = (*c >> 1) ^ 0xEDB8_8320;
            } else {
                *c >>= 1;
            }
        }
    };
    update(&mut crc, seed_byte);
    for &b in payload {
        update(&mut crc, b);
    }
    !crc
}

/// Builds a 48-byte DualSense / DualSense Edge USB haptic output report (`Report ID 0x02`).
pub fn build_dualsense_usb_report(left_strong: u8, right_weak: u8) -> [u8; 48] {
    let mut buf = [0u8; 48];
    buf[0] = 0x02; // USB output report ID
    buf[1] = 0x03; // valid_flag0: COMPATIBLE_VIBRATION (0x01) | HAPTICS_SELECT (0x02)
    buf[2] = 0x00; // valid_flag1: leave LEDs/triggers untouched
    buf[3] = right_weak;
    buf[4] = left_strong;
    buf
}

/// Builds a 78-byte DualSense / DualSense Edge Bluetooth haptic output report (`Report ID 0x31`)
/// using standard Windows BT HID flag framing (`0x31, 0x02, valid_flag0, valid_flag1, right, left`)
/// with trailing little-endian IEEE CRC-32 (`0xA2` seed).
pub fn build_dualsense_bt_report(left_strong: u8, right_weak: u8) -> [u8; 78] {
    let mut buf = [0u8; 78];
    buf[0] = 0x31; // Bluetooth extended output report ID
    buf[1] = 0x02; // HID data flag (common payload begins immediately at buf[2])
    buf[2] = 0x03; // valid_flag0: COMPATIBLE_VIBRATION (0x01) | HAPTICS_SELECT (0x02)
    buf[3] = 0x00; // valid_flag1: leave LEDs / triggers untouched
    buf[4] = right_weak;
    buf[5] = left_strong;
    let crc = sony_bt_crc32(0xA2, &buf[..74]);
    buf[74..78].copy_from_slice(&crc.to_le_bytes());
    buf
}

/// Builds a 32-byte DualShock 4 USB rumble output report (`Report ID 0x05`).
pub fn build_ds4_usb_report(left_strong: u8, right_weak: u8) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = 0x05;
    buf[1] = 0x01; // rumble flag only (preserves lightbar)
    buf[4] = right_weak;
    buf[5] = left_strong;
    buf
}

/// Builds a 78-byte DualShock 4 Bluetooth rumble output report (`Report ID 0x11`) with CRC-32.
pub fn build_ds4_bt_report(left_strong: u8, right_weak: u8) -> [u8; 78] {
    let mut buf = [0u8; 78];
    buf[0] = 0x11;
    buf[1] = 0xC0;
    buf[3] = 0x01; // rumble flag only
    buf[6] = right_weak;
    buf[7] = left_strong;
    let crc = sony_bt_crc32(0xA2, &buf[..74]);
    buf[74..78].copy_from_slice(&crc.to_le_bytes());
    buf
}

/// Builds a 9-byte Xbox BLE HID rumble output report (`Report ID 0x03`).
/// Values `0..=100`: `left_trig`, `right_trig`, `left_strong`, `right_weak`, duration in 10ms ticks.
pub fn build_xbox_ble_report(
    left_trig: u8,
    right_trig: u8,
    left_strong: u8,
    right_weak: u8,
    duration_10ms: u8,
) -> [u8; 9] {
    [
        0x03,
        0x0F, // enable all 4 motors: weak (0x01) | strong (0x02) | r_trig (0x04) | l_trig (0x08)
        left_trig.min(100),
        right_trig.min(100),
        left_strong.min(100),
        right_weak.min(100),
        duration_10ms,
        0x00,
        0x00,
    ]
}

/// Builds a 49-byte Nintendo Switch Pro / Joy-Con HD Rumble output report (`Report ID 0x10`).
pub fn build_switch_hd_rumble_report(active: bool, seq: u8) -> [u8; 49] {
    let mut buf = [0u8; 49];
    buf[0] = 0x10;
    buf[1] = seq & 0x0F;
    let chunk = if active {
        // Medium 160Hz / 320Hz Nintendo HD Rumble encoded frame
        [0x80u8, 0x80, 0x62, 0x64]
    } else {
        // Standard Switch HD Rumble neutral / stop frame
        [0x00u8, 0x01, 0x40, 0x40]
    };
    buf[2..6].copy_from_slice(&chunk);
    buf[6..10].copy_from_slice(&chunk);
    buf
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn open_hid_rw(device_path: &str) -> Result<HANDLE, String> {
    let path_w = to_wide(device_path);
    let h = unsafe {
        CreateFileW(
            PCWSTR(path_w.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .or_else(|_| unsafe {
        CreateFileW(
            PCWSTR(path_w.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    })
    .map_err(|e| format!("Failed to open HID device for haptics: {e}"))?;

    if h == INVALID_HANDLE_VALUE || h.is_invalid() {
        return Err("Invalid HID handle".into());
    }
    Ok(h)
}

fn hid_output_report_len(h: HANDLE) -> usize {
    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    let mut out_len = 0usize;
    if unsafe { HidD_GetPreparsedData(h, &mut preparsed) }.as_bool() {
        let mut caps = HIDP_CAPS::default();
        if unsafe { HidP_GetCaps(preparsed, &mut caps) }.is_ok() {
            out_len = caps.OutputReportByteLength as usize;
        }
        unsafe {
            let _ = HidD_FreePreparsedData(preparsed);
        }
    }
    out_len
}

fn write_hid_output(h: HANDLE, payload: &[u8]) -> Result<(), String> {
    let cap_len = hid_output_report_len(h);
    let mut padded;
    let slice: &[u8] = if cap_len > payload.len() && cap_len <= 512 {
        padded = vec![0u8; cap_len];
        padded[..payload.len()].copy_from_slice(payload);
        &padded
    } else {
        payload
    };

    let mut written = 0u32;
    let wf_ok = unsafe { WriteFile(h, Some(slice), Some(&mut written), None) }.is_ok();
    if wf_ok {
        return Ok(());
    }

    // Fallback to HID control transfer (`HidD_SetOutputReport`)
    let set_ok =
        unsafe { HidD_SetOutputReport(h, slice.as_ptr().cast(), slice.len() as u32) }.as_bool();
    if set_ok {
        Ok(())
    } else {
        Err("HID output report rejected by driver".into())
    }
}

/// Switches a Bluetooth DualSense / DS4 from basic HID mode into full-feature mode by reading
/// its calibration feature report (`0x05` for DualSense, `0x02` for DS4).
fn prime_sony_bt_full_mode(h: HANDLE, feature_report_id: u8, len: usize) {
    let mut buf = vec![0u8; len];
    buf[0] = feature_report_id;
    let _ = unsafe { HidD_GetFeature(h, buf.as_mut_ptr().cast(), buf.len() as u32) };
}

#[repr(C)]
struct XInputVibration {
    left_motor_speed: u16,
    right_motor_speed: u16,
}

type FnXInputSetState = unsafe extern "system" fn(u32, *const XInputVibration) -> u32;

fn pulse_xinput_slot(xinput_slot_hint: Option<u32>) -> Result<String, String> {
    unsafe {
        let hmod = LoadLibraryW(w!("xinput1_4.dll"))
            .or_else(|_| LoadLibraryW(w!("xinput9_1_0.dll")))
            .map_err(|e| format!("Failed to load XInput DLL: {e}"))?;
        let proc = GetProcAddress(hmod, s!("XInputSetState"))
            .ok_or_else(|| "XInputSetState export not found".to_string())?;
        let set_state: FnXInputSetState = std::mem::transmute(proc);

        let left_only = XInputVibration {
            left_motor_speed: 42_000,
            right_motor_speed: 0,
        };
        let right_only = XInputVibration {
            left_motor_speed: 0,
            right_motor_speed: 46_000,
        };
        let off = XInputVibration {
            left_motor_speed: 0,
            right_motor_speed: 0,
        };

        let slots: Vec<u32> = match xinput_slot_hint {
            Some(idx) if idx < 4 => {
                if set_state(idx, &left_only) == 0 {
                    vec![idx]
                } else {
                    (0..4u32).filter(|&s| set_state(s, &left_only) == 0).collect()
                }
            }
            _ => (0..4u32).filter(|&s| set_state(s, &left_only) == 0).collect(),
        };

        if slots.is_empty() {
            return Err("No active XInput / GameInput slot responded (0–3)".into());
        }

        std::thread::sleep(Duration::from_millis(200));
        for &slot in &slots {
            let _ = set_state(slot, &right_only);
        }
        std::thread::sleep(Duration::from_millis(200));
        for &slot in &slots {
            let _ = set_state(slot, &off);
        }
        Ok(format!("XInput rumble pulse sent to slot(s) {:?}", slots))
    }
}

/// Runs a clean two-stage haptic test (left strong -> right crisp -> stop) directly on the
/// specified controller slot, using its native HID haptics protocol or XInput fallback.
pub fn test_controller_haptics(
    dev: &ControllerDevice,
    xinput_slot_hint: Option<u32>,
) -> Result<String, String> {
    let label = format!("Slot {} ({})", dev.slot_index, dev.name);

    match dev.kind {
        ControllerKind::DualSense | ControllerKind::DualSenseEdge => {
            let h = open_hid_rw(&dev.device_path)?;
            let is_bt = dev.transport == ControllerTransport::Bluetooth;
            if is_bt {
                // Reading Feature Report 0x05 switches a BT DualSense out of basic HID mode
                // into full-feature mode so it accepts 0x31 haptic output reports.
                prime_sony_bt_full_mode(h, 0x05, 41);
                std::thread::sleep(Duration::from_millis(35));
            }

            let send = |left: u8, right: u8| -> Result<(), String> {
                if is_bt {
                    let rep = build_dualsense_bt_report(left, right);
                    write_hid_output(h, &rep)
                } else {
                    let rep = build_dualsense_usb_report(left, right);
                    write_hid_output(h, &rep)
                }
            };

            let res: Result<(), String> = (|| {
                send(190, 0)?;
                std::thread::sleep(Duration::from_millis(220));
                send(0, 210)?;
                std::thread::sleep(Duration::from_millis(220));
                send(0, 0)?;
                Ok(())
            })();

            unsafe {
                let _ = CloseHandle(h);
            }
            res?;
            let mode = if is_bt { "BT 0x31" } else { "USB 0x02" };
            crate::log_info!("Haptics test OK: {label} (DualSense {mode})");
            Ok(format!("{label}: DualSense haptics pulse OK ({mode})"))
        }

        ControllerKind::DualShock4 => {
            let h = open_hid_rw(&dev.device_path)?;
            let is_bt = dev.transport == ControllerTransport::Bluetooth;
            if is_bt {
                prime_sony_bt_full_mode(h, 0x02, 37);
            }

            let send = |left: u8, right: u8| -> Result<(), String> {
                if is_bt {
                    let rep = build_ds4_bt_report(left, right);
                    write_hid_output(h, &rep)
                } else {
                    let rep = build_ds4_usb_report(left, right);
                    write_hid_output(h, &rep)
                }
            };

            let res: Result<(), String> = (|| {
                send(190, 0)?;
                std::thread::sleep(Duration::from_millis(220));
                send(0, 210)?;
                std::thread::sleep(Duration::from_millis(220));
                send(0, 0)?;
                Ok(())
            })();

            unsafe {
                let _ = CloseHandle(h);
            }
            res?;
            let mode = if is_bt { "BT 0x11" } else { "USB 0x05" };
            crate::log_info!("Haptics test OK: {label} (DualShock 4 {mode})");
            Ok(format!("{label}: DualShock 4 rumble pulse OK ({mode})"))
        }

        ControllerKind::Xbox => {
            // Try direct per-device HID 0x03 output report first (works across all 8 slots AND
            // exercises both main motors + impulse triggers).
            let direct_ok = if let Ok(h) = open_hid_rw(&dev.device_path) {
                let res = (|| -> Result<(), String> {
                    let p1 = build_xbox_ble_report(65, 0, 75, 0, 25);
                    write_hid_output(h, &p1)?;
                    std::thread::sleep(Duration::from_millis(220));
                    let p2 = build_xbox_ble_report(0, 65, 0, 80, 25);
                    write_hid_output(h, &p2)?;
                    std::thread::sleep(Duration::from_millis(220));
                    let stop = build_xbox_ble_report(0, 0, 0, 0, 0);
                    let _ = write_hid_output(h, &stop);
                    Ok(())
                })();
                unsafe {
                    let _ = CloseHandle(h);
                }
                res.is_ok()
            } else {
                false
            };

            if direct_ok {
                crate::log_info!("Haptics test OK: {label} (direct HID 0x03)");
                Ok(format!("{label}: Xbox motors + impulse triggers OK"))
            } else {
                // Fallback to XInput (`xinput1_4.dll`) — covers USB Xbox controllers (`xboxgip`/`xusb22`)
                let msg = pulse_xinput_slot(xinput_slot_hint)?;
                crate::log_info!("Haptics test OK: {label} ({msg})");
                Ok(format!("{label}: {msg}"))
            }
        }

        ControllerKind::SwitchPro => {
            let h = open_hid_rw(&dev.device_path)?;
            let res: Result<(), String> = (|| {
                let s1 = BT_SEQ_COUNTER.fetch_add(1, Ordering::Relaxed);
                write_hid_output(h, &build_switch_hd_rumble_report(true, s1))?;
                std::thread::sleep(Duration::from_millis(320));
                let s2 = BT_SEQ_COUNTER.fetch_add(1, Ordering::Relaxed);
                let _ = write_hid_output(h, &build_switch_hd_rumble_report(false, s2));
                Ok(())
            })();
            unsafe {
                let _ = CloseHandle(h);
            }
            res?;
            crate::log_info!("Haptics test OK: {label} (Switch HD Rumble 0x10)");
            Ok(format!("{label}: Switch HD Rumble pulse OK"))
        }

        ControllerKind::GenericGamepad => {
            Err(format!("{label}: generic HID gamepad has no standard rumble protocol"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dualsense_usb_and_bt_report_layouts_and_crc() {
        let usb = build_dualsense_usb_report(180, 90);
        assert_eq!(usb[0], 0x02);
        assert_eq!(usb[1], 0x03);
        assert_eq!(usb[3], 90);
        assert_eq!(usb[4], 180);

        let bt = build_dualsense_bt_report(200, 120);
        assert_eq!(bt[0], 0x31);
        assert_eq!(bt[1], 0x02);
        assert_eq!(bt[2], 0x03);
        assert_eq!(bt[3], 0x00);
        assert_eq!(bt[4], 120);
        assert_eq!(bt[5], 200);
        let expected_crc = sony_bt_crc32(0xA2, &bt[..74]);
        assert_eq!(&bt[74..78], &expected_crc.to_le_bytes());
    }

    #[test]
    fn xbox_and_switch_rumble_reports_match_wire_spec() {
        let xbox = build_xbox_ble_report(60, 50, 80, 70, 30);
        assert_eq!(xbox, [0x03, 0x0F, 60, 50, 80, 70, 30, 0, 0]);

        let sw_on = build_switch_hd_rumble_report(true, 3);
        assert_eq!(sw_on[0], 0x10);
        assert_eq!(sw_on[1], 3);
        assert_eq!(&sw_on[2..6], &[0x80, 0x80, 0x62, 0x64]);
        let sw_off = build_switch_hd_rumble_report(false, 4);
        assert_eq!(&sw_off[2..6], &[0x00, 0x01, 0x40, 0x40]);
    }
}
