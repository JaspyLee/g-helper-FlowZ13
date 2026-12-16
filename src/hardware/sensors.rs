use crate::hardware::gpu::{GpuControl, GpuTelemetry};
use crate::hardware::mobo::{MoboControl, MoboSensors};
use crate::hardware::ryzen::{CpuTelemetry, RyzenControl};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};

#[derive(Debug, Clone, Default)]
pub struct SensorSnapshot {
    pub cpu: CpuTelemetry,
    pub gpu: Option<GpuTelemetry>,
    pub mobo: MoboSensors,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SystemInfo {
    pub manufacturer: String,
    pub model: String,
    pub bios_version: String,
    pub cpu_name: String,
    pub is_rog_board: bool,
}

impl SystemInfo {
    pub fn detect() -> Self {
        let manufacturer = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "BaseBoardManufacturer",
        )
        .unwrap_or_else(|| "ASUS".to_string());

        let board = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "BaseBoardProduct",
        );
        let sys_prod = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "SystemProductName",
        );

        let model = board
            .filter(|s| !s.eq_ignore_ascii_case("System Product Name"))
            .or(sys_prod)
            .unwrap_or_else(|| "ASUS ROG Motherboard".to_string());

        let bios_version = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "BIOSVersion",
        )
        .unwrap_or_default();

        let cpu_name = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "ProcessorNameString",
        )
        .unwrap_or_else(|| "AMD Ryzen Processor".to_string());

        let upper = model.to_uppercase();
        let is_rog_board = upper.contains("ROG") || upper.contains("STRIX") || upper.contains("CROSSHAIR");

        Self {
            manufacturer,
            model,
            bios_version,
            cpu_name,
            is_rog_board,
        }
    }
}

pub fn read_sensors(ryzen: &RyzenControl, mobo: &MoboControl, gpu: &GpuControl) -> SensorSnapshot {
    SensorSnapshot {
        cpu: ryzen.read_telemetry(),
        gpu: gpu.read_telemetry(),
        mobo: mobo.read_sensors(),
    }
}

fn read_reg_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let sub_w: Vec<u16> = OsStr::new(subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let val_w: Vec<u16> = OsStr::new(value_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey = HKEY::default();
    let open = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open.is_err() {
        return None;
    }

    let mut reg_type = REG_SZ;
    let mut size = 0u32;
    let q1 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            None,
            Some(&mut size),
        )
    };
    if q1.is_err() || size < 2 {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    let q2 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if q2.is_err() {
        return None;
    }

    let u16s: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    let s = String::from_utf16_lossy(&u16s).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}
