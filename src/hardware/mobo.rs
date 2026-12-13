//! ASUS ROG STRIX B650E-I GAMING WIFI Motherboard Fan Curves & SuperIO Sensors
//! via `root\wmi::ASUSManagement` and `root\wmi::AsusLedControlWmi`.

use crate::config::{FanCurve, PerformanceMode};
use crate::hardware::wmi::{self, WmiError, WmiParam};
use parking_lot::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MoboFan {
    CpuFan = 0,
    ChassisFan = 1,
    AioPump = 2,
}

impl MoboFan {
    pub const ALL: [MoboFan; 3] = [MoboFan::CpuFan, MoboFan::ChassisFan, MoboFan::AioPump];

    pub fn label(self) -> &'static str {
        match self {
            MoboFan::CpuFan => "CPU Fan",
            MoboFan::ChassisFan => "Chassis Fan",
            MoboFan::AioPump => "AIO Pump",
        }
    }
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct MoboSensors {
    pub cpu_fan_rpm: Option<u32>,
    pub chassis_fan_rpm: Option<u32>,
    pub aio_pump_rpm: Option<u32>,
    pub vrm_fan_rpm: Option<u32>,
    pub mobo_temp_c: Option<f32>,
    pub t_sensor_temp_c: Option<f32>,
    pub vrm_temp_c: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoboWmiStatus {
    Connected,
    NeedsAdmin,
    Unavailable,
}

impl MoboWmiStatus {
    pub fn label(self) -> &'static str {
        match self {
            MoboWmiStatus::Connected => "WMI OK",
            MoboWmiStatus::NeedsAdmin => "WMI Needs Admin",
            MoboWmiStatus::Unavailable => "WMI Offline",
        }
    }
}

pub struct MoboControl {
    status: Mutex<MoboWmiStatus>,
}

impl MoboControl {
    pub fn new() -> Self {
        let ctrl = Self {
            status: Mutex::new(MoboWmiStatus::Unavailable),
        };
        ctrl.probe();
        ctrl
    }

    pub fn probe(&self) -> MoboWmiStatus {
        let st = match wmi::probe_class("ASUSManagement") {
            Ok(()) => {
                crate::log_info!("Connected to root\\wmi::ASUSManagement");
                MoboWmiStatus::Connected
            }
            Err(WmiError::AccessDenied) => {
                crate::log_info!("ASUSManagement WMI requires Administrator privileges");
                MoboWmiStatus::NeedsAdmin
            }
            Err(e) => {
                crate::log_info!("ASUSManagement WMI unavailable: {e}");
                MoboWmiStatus::Unavailable
            }
        };
        *self.status.lock() = st;
        st
    }

    pub fn status(&self) -> MoboWmiStatus {
        *self.status.lock()
    }

    pub fn is_connected(&self) -> bool {
        *self.status.lock() == MoboWmiStatus::Connected
    }

    pub fn get_fan_curve(&self, fan: MoboFan) -> Option<FanCurve> {
        if !self.is_connected() {
            return None;
        }
        let out = wmi::exec_method(
            "ASUSManagement",
            "GetManualFanCurvePro",
            &[
                ("FanType", WmiParam::U8(fan as u8)),
                ("Mode", WmiParam::Str("PWM".into())),
            ],
            &[
                "ErrorCode",
                "Point1Temp",
                "Point1Duty",
                "Point2Temp",
                "Point2Duty",
                "Point3Temp",
                "Point3Duty",
                "Point4Temp",
                "Point4Duty",
                "Point5Temp",
                "Point5Duty",
                "Point6Temp",
                "Point6Duty",
                "Point7Temp",
                "Point7Duty",
                "Point8Temp",
                "Point8Duty",
            ],
        )
        .ok()?;

        if out.get_u32("ErrorCode").unwrap_or(1) == 0 {
            let mut temps = [0u8; 8];
            let mut speeds = [0u8; 8];
            for i in 0..8 {
                let idx = i + 1;
                temps[i] = out.get_u8(&format!("Point{idx}Temp")).unwrap_or(20 + i as u8 * 10);
                speeds[i] = out.get_u8(&format!("Point{idx}Duty")).unwrap_or(50);
            }
            let mut c = FanCurve { temps, speeds };
            c.normalize(false);
            return Some(c);
        }

        // Fallback to 3-point GetManualFanCurve
        let out3 = wmi::exec_method(
            "ASUSManagement",
            "GetManualFanCurve",
            &[
                ("FanType", WmiParam::U8(fan as u8)),
                ("Mode", WmiParam::Str("PWM".into())),
            ],
            &[
                "ErrorCode",
                "LowTemp",
                "LowDuty",
                "MidTemp",
                "MidDuty",
                "HighTemp",
                "HighDuty",
            ],
        )
        .ok()?;

        if out3.get_u32("ErrorCode").unwrap_or(1) != 0 {
            return None;
        }
        let lt = out3.get_u8("LowTemp").unwrap_or(30);
        let ld = out3.get_u8("LowDuty").unwrap_or(25);
        let mt = out3.get_u8("MidTemp").unwrap_or(60);
        let md = out3.get_u8("MidDuty").unwrap_or(55);
        let ht = out3.get_u8("HighTemp").unwrap_or(80);
        let hd = out3.get_u8("HighDuty").unwrap_or(100);
        Some(interpolate_3_to_8(lt, ld, mt, md, ht, hd))
    }

    pub fn set_fan_curve(&self, fan: MoboFan, curve: &FanCurve) -> Result<(), String> {
        if !self.is_connected() {
            return Err("ASUSManagement WMI unavailable (needs Admin)".into());
        }

        // Ensure Manual PWM policy is active first
        let _ = wmi::exec_method(
            "ASUSManagement",
            "SetFanPolicy",
            &[
                ("FanType", WmiParam::U8(fan as u8)),
                ("LowLimit", WmiParam::U32(0)),
                ("Mode", WmiParam::Str("PWM".into())),
                ("Profile", WmiParam::Str("Manual".into())),
                ("Source", WmiParam::Str("CPU".into())),
            ],
            &["ErrorCode"],
        );

        let mut params = vec![
            ("FanType", WmiParam::U8(fan as u8)),
            ("Mode", WmiParam::Str("PWM".into())),
        ];
        let names_t = [
            "Point1Temp",
            "Point2Temp",
            "Point3Temp",
            "Point4Temp",
            "Point5Temp",
            "Point6Temp",
            "Point7Temp",
            "Point8Temp",
        ];
        let names_d = [
            "Point1Duty",
            "Point2Duty",
            "Point3Duty",
            "Point4Duty",
            "Point5Duty",
            "Point6Duty",
            "Point7Duty",
            "Point8Duty",
        ];
        for i in 0..8 {
            params.push((names_t[i], WmiParam::U8(curve.temps[i])));
            params.push((names_d[i], WmiParam::U8(curve.speeds[i].min(100))));
        }

        let res = wmi::exec_method("ASUSManagement", "SetManualFanCurvePro", &params, &["ErrorCode"])
            .map_err(|e| e.to_string())?;
        let ec = res.get_u32("ErrorCode").unwrap_or(1);
        if ec == 0 {
            crate::log_info!("WMI {} 8-pt fan curve applied", fan.label());
            return Ok(());
        }

        // Fallback to 3-point SetManualFanCurve
        let res3 = wmi::exec_method(
            "ASUSManagement",
            "SetManualFanCurve",
            &[
                ("FanType", WmiParam::U8(fan as u8)),
                ("Mode", WmiParam::Str("PWM".into())),
                ("LowTemp", WmiParam::U8(curve.temps[0])),
                ("LowDuty", WmiParam::U8(curve.speeds[0].min(100))),
                ("MidTemp", WmiParam::U8(curve.temps[3])),
                ("MidDuty", WmiParam::U8(curve.speeds[3].min(100))),
                ("HighTemp", WmiParam::U8(curve.temps[7])),
                ("HighDuty", WmiParam::U8(curve.speeds[7].min(100))),
            ],
            &["ErrorCode"],
        )
        .map_err(|e| e.to_string())?;
        let ec3 = res3.get_u32("ErrorCode").unwrap_or(1);
        if ec3 == 0 {
            crate::log_info!("WMI {} 3-pt fan curve applied", fan.label());
            Ok(())
        } else {
            Err(format!("SetManualFanCurve failed (Pro={ec}, Basic={ec3})"))
        }
    }

    pub fn restore_factory_fan(&self, fan: MoboFan, mode: PerformanceMode) -> Result<(), String> {
        if !self.is_connected() {
            return Err("ASUSManagement WMI unavailable".into());
        }
        let profile = match mode {
            PerformanceMode::Silent => "Silent",
            PerformanceMode::Balanced => "Standard",
            PerformanceMode::Turbo => "Turbo",
        };
        let res = wmi::exec_method(
            "ASUSManagement",
            "SetFanPolicy",
            &[
                ("FanType", WmiParam::U8(fan as u8)),
                ("LowLimit", WmiParam::U32(0)),
                ("Mode", WmiParam::Str("PWM".into())),
                ("Profile", WmiParam::Str(profile.into())),
                ("Source", WmiParam::Str("CPU".into())),
            ],
            &["ErrorCode"],
        )
        .map_err(|e| e.to_string())?;
        let ec = res.get_u32("ErrorCode").unwrap_or(1);
        if ec == 0 {
            crate::log_info!("WMI {} policy -> {profile}", fan.label());
            Ok(())
        } else {
            Err(format!("SetFanPolicy({profile}) err {ec}"))
        }
    }

    /// Reads Nuvoton SuperIO fan RPMs and motherboard temperatures via `ASUSManagement::asio_hw_fun21`.
    pub fn read_sensors(&self) -> MoboSensors {
        let mut s = MoboSensors::default();
        if !self.is_connected() {
            return s;
        }

        // Verified from B650E-I FanInfo.data:
        // CPU Fan: Bank 2, Reg 60 (0x3C) / 61 (0x3D)
        s.cpu_fan_rpm = read_sio_rpm(2, 60, 61);
        // Chassis Fan: Bank 1, Reg 58 (0x3A) / 59 (0x3B)
        s.chassis_fan_rpm = read_sio_rpm(1, 58, 59);
        // AIO Pump: Bank 11, Reg 70 (0x46) / 71 (0x47)
        s.aio_pump_rpm = read_sio_rpm(11, 70, 71);
        // Motherboard Temp: Bank 0, Reg 16 (0x10)
        s.mobo_temp_c = read_sio_temp(0, 16);
        // T_Sensor: Bank 0, Reg 21 (0x15)
        s.t_sensor_temp_c = read_sio_temp(0, 21);

        s
    }

    pub fn set_windows_dynamic_lighting(&self, enabled: bool) -> Result<(), String> {
        wmi::exec_method(
            "AsusLedControlWmi",
            "WdlSwitchControl",
            &[("WdlSwitch", WmiParam::U8(if enabled { 1 } else { 0 }))],
            &[],
        )
        .map(|_| {
            crate::log_info!("Windows Dynamic Lighting -> {}", if enabled { "ON" } else { "OFF" });
        })
        .map_err(|e| e.to_string())
    }
}

fn read_sio_byte(bank: u8, index: u8) -> Option<u8> {
    let out = wmi::exec_method(
        "ASUSManagement",
        "asio_hw_fun21",
        &[
            ("Bank", WmiParam::U8(bank)),
            ("Index", WmiParam::U8(index)),
        ],
        &["Data"],
    )
    .ok()?;
    out.get_u8("Data")
}

fn read_sio_rpm(bank: u8, reg_hi: u8, reg_lo: u8) -> Option<u32> {
    let hi = read_sio_byte(bank, reg_hi)? as u32;
    let lo = read_sio_byte(bank, reg_lo)? as u32;
    let rpm = (hi << 8) | lo;
    if (100..=10_000).contains(&rpm) {
        Some(rpm)
    } else {
        None
    }
}

fn read_sio_temp(bank: u8, reg: u8) -> Option<f32> {
    let raw = read_sio_byte(bank, reg)?;
    if (10..=120).contains(&raw) {
        Some(raw as f32)
    } else {
        None
    }
}

fn interpolate_3_to_8(lt: u8, ld: u8, mt: u8, md: u8, ht: u8, hd: u8) -> FanCurve {
    let mut temps = [0u8; 8];
    let mut speeds = [0u8; 8];
    for i in 0..8 {
        if i <= 3 {
            let f = i as f32 / 3.0;
            temps[i] = (lt as f32 + (mt as f32 - lt as f32) * f).round() as u8;
            speeds[i] = (ld as f32 + (md as f32 - ld as f32) * f).round() as u8;
        } else {
            let f = (i - 3) as f32 / 4.0;
            temps[i] = (mt as f32 + (ht as f32 - mt as f32) * f).round() as u8;
            speeds[i] = (md as f32 + (hd as f32 - md as f32) * f).round() as u8;
        }
    }
    let mut c = FanCurve { temps, speeds };
    c.normalize(false);
    c
}
