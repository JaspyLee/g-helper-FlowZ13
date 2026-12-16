use crate::config::PowerSource;
use crate::hardware::acpi::{dev, AsusAcpi, AsusFan};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::System::Power::{
    CallNtPowerInformation, GetSystemPowerStatus, SystemBatteryState, SYSTEM_BATTERY_STATE,
    SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};

#[derive(Debug, Clone, Default)]
pub struct SensorSnapshot {
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub cpu_fan_rpm: Option<u32>,
    pub gpu_fan_rpm: Option<u32>,
    pub battery_percent: Option<u8>,
    pub battery_rate_w: Option<f32>,
    pub charging: bool,
    pub discharging: bool,
    pub power_source: Option<PowerSource>,
    pub remaining_wh: Option<f32>,
    pub full_wh: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct SystemInfo {
    pub model: String,
    pub bios_version: String,
    pub cpu_name: String,
    pub is_z13: bool,
    pub is_gz302e: bool,
}

impl SystemInfo {
    pub fn detect() -> Self {
        let model = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\BIOS",
            "SystemProductName",
        )
        .unwrap_or_else(|| "Unknown ASUS Device".to_string());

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
        .unwrap_or_else(|| "Unknown CPU".to_string());

        let upper = model.to_uppercase();
        let is_z13 = upper.contains("Z13");
        let is_gz302e = upper.contains("GZ302E");

        Self {
            model,
            bios_version,
            cpu_name,
            is_z13,
            is_gz302e,
        }
    }
}

pub fn read_power_source(acpi: &AsusAcpi) -> PowerSource {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let online = unsafe { GetSystemPowerStatus(&mut sps).is_ok() } && sps.ACLineStatus == 1;
    if !online {
        return PowerSource::Battery;
    }

    let charger_mode = acpi.device_get(dev::CHARGER_MODE);
    if charger_mode > 0 && (charger_mode & dev::CHARGER_BARREL) == 0 {
        PowerSource::UsbC
    } else {
        PowerSource::Barrel
    }
}

pub fn read_sensors(acpi: &AsusAcpi) -> SensorSnapshot {
    let mut snap = SensorSnapshot::default();

    // CPU & GPU temps via ASUS ACPI
    let cpu_t = acpi.device_get(dev::TEMP_CPU);
    if (1..125).contains(&cpu_t) {
        snap.cpu_temp_c = Some(cpu_t as f32);
    }

    let gpu_t = acpi.device_get(dev::TEMP_GPU);
    if (1..125).contains(&gpu_t) {
        snap.gpu_temp_c = Some(gpu_t as f32);
    }

    // Fans (Flow Z13 has dual Arc Flow fans: CPU + GPU)
    snap.cpu_fan_rpm = acpi.get_fan_rpm(AsusFan::Cpu);
    snap.gpu_fan_rpm = acpi.get_fan_rpm(AsusFan::Gpu);

    // Native battery telemetry via CallNtPowerInformation
    let mut bs = SYSTEM_BATTERY_STATE::default();
    let status = unsafe {
        CallNtPowerInformation(
            SystemBatteryState,
            None,
            0,
            Some((&mut bs as *mut SYSTEM_BATTERY_STATE).cast()),
            size_of::<SYSTEM_BATTERY_STATE>() as u32,
        )
    };

    if status.0 == 0 && bool::from(bs.BatteryPresent) {
        snap.charging = bs.Charging.into();
        snap.discharging = bs.Discharging.into();
        if bs.MaxCapacity > 0 {
            let pct = ((bs.RemainingCapacity as f64 / bs.MaxCapacity as f64) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8;
            snap.battery_percent = Some(pct);
            snap.remaining_wh = Some(bs.RemainingCapacity as f32 / 1000.0);
            snap.full_wh = Some(bs.MaxCapacity as f32 / 1000.0);
        }

        // `Rate` is signed mW (positive = charging, negative = discharging)
        let rate_mw = bs.Rate as i32;
        if rate_mw != 0 && rate_mw != i32::MIN && rate_mw.abs() < 250_000 {
            snap.battery_rate_w = Some(rate_mw as f32 / 1000.0);
        }
    }

    // Fallback battery percentage from GetSystemPowerStatus
    if snap.battery_percent.is_none() {
        let mut sps = SYSTEM_POWER_STATUS::default();
        if unsafe { GetSystemPowerStatus(&mut sps).is_ok() } && sps.BatteryLifePercent <= 100 {
            snap.battery_percent = Some(sps.BatteryLifePercent);
        }
    }

    // Fallback discharge rate from ASUS ACPI
    if snap.battery_rate_w.is_none() {
        snap.battery_rate_w = acpi.get_battery_discharge_watts();
    }

    snap.power_source = Some(read_power_source(acpi));
    snap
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
