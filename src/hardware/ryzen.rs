//! AMD Ryzen 7 9800X3D CPU control & telemetry:
//! Primary: Ryzen Master SDK (`Platform.dll` + `AMD_ACPI` WMI)
//! Fallback: PawnIO `RyzenSMU` (`smu.rs`)

use crate::hardware::smu::{PawnStatus, RyzenSmu};
use crate::hardware::wmi::{self, WmiError, WmiParam};
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::os::raw::{c_int, c_uint, c_ushort};
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{s, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
};

const PLATFORM_DLL_PATHS: &[&str] = &[
    r"C:\Program Files\AMD\RyzenMaster\bin\Platform.dll",
    r"C:\Program Files\ASUS\Armoury Crate Service\SystemDevicePlugin\AMDCPU\2.0\Platform.dll",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RyzenBackendStatus {
    RyzenMasterSdk,
    AmdAcpiWmi,
    PawnIoSmu,
    NeedsAdmin,
    Unavailable,
}

impl RyzenBackendStatus {
    pub fn label(self) -> &'static str {
        match self {
            RyzenBackendStatus::RyzenMasterSdk => "Ryzen Master SDK",
            RyzenBackendStatus::AmdAcpiWmi => "AMD_ACPI WMI",
            RyzenBackendStatus::PawnIoSmu => "PawnIO SMU",
            RyzenBackendStatus::NeedsAdmin => "Needs Administrator",
            RyzenBackendStatus::Unavailable => "Unavailable",
        }
    }

    pub fn is_ready(self) -> bool {
        matches!(
            self,
            RyzenBackendStatus::RyzenMasterSdk
                | RyzenBackendStatus::AmdAcpiWmi
                | RyzenBackendStatus::PawnIoSmu
        )
    }
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct CpuTelemetry {
    pub temp_c: Option<f32>,
    pub ppt_w: Option<f32>,
    pub tdc_a: Option<f32>,
    pub edc_a: Option<f32>,
    pub fmax_mhz: Option<u32>,
    pub vcore_v: Option<f32>,
}

type FnIsSupported = unsafe extern "C" fn(*mut c_uint, *mut c_uint) -> c_int;
type FnSetLimit = unsafe extern "C" fn(c_uint, c_ushort) -> c_int;
type FnSetAutoOc = unsafe extern "C" fn(c_ushort) -> c_int;
type FnSetScalar = unsafe extern "C" fn(c_uint, c_ushort) -> c_int;
type FnGetFMax = unsafe extern "C" fn(*mut c_uint) -> c_int;
type FnDisableOc = unsafe extern "C" fn() -> c_int;
type FnGetRmCpuParams = unsafe extern "C" fn(*mut [u8; 128]) -> c_int;

#[allow(dead_code)]
struct PlatformDll {
    module: HMODULE,
    path: String,
    is_supported: Option<FnIsSupported>,
    set_ppt: Option<FnSetLimit>,
    set_tdc_vdd: Option<FnSetLimit>,
    set_edc_vdd: Option<FnSetLimit>,
    set_auto_oc_cpu: Option<FnSetAutoOc>,
    set_pbo_scalar: Option<FnSetScalar>,
    get_fmax_cpu: Option<FnGetFMax>,
    disable_oc: Option<FnDisableOc>,
    get_rm_params: Option<FnGetRmCpuParams>,
}

unsafe impl Send for PlatformDll {}

impl Drop for PlatformDll {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

pub struct RyzenControl {
    pub smu: Arc<RyzenSmu>,
    platform: Mutex<Option<PlatformDll>>,
    amd_acpi_available: Mutex<Option<bool>>,
    amd_acpi_needs_admin: Mutex<bool>,
    last_telemetry_read: Mutex<Option<Instant>>,
    cached_telemetry: Mutex<CpuTelemetry>,
}

impl RyzenControl {
    pub fn new() -> Self {
        let smu = Arc::new(RyzenSmu::new());
        let platform = load_platform_dll();
        if let Some(ref p) = platform {
            crate::log_info!("Loaded Ryzen Master Platform.dll from {}", p.path);
        } else {
            crate::log_info!("Ryzen Master Platform.dll not loaded");
        }

        let ctrl = Self {
            smu,
            platform: Mutex::new(platform),
            amd_acpi_available: Mutex::new(None),
            amd_acpi_needs_admin: Mutex::new(false),
            last_telemetry_read: Mutex::new(None),
            cached_telemetry: Mutex::new(CpuTelemetry::default()),
        };
        ctrl.probe_amd_acpi();
        ctrl
    }

    pub fn probe_amd_acpi(&self) -> bool {
        match wmi::probe_class("AMD_ACPI") {
            Ok(()) => {
                *self.amd_acpi_available.lock() = Some(true);
                *self.amd_acpi_needs_admin.lock() = false;
                crate::log_info!("AMD_ACPI WMI connected");
                true
            }
            Err(WmiError::AccessDenied) => {
                *self.amd_acpi_available.lock() = Some(false);
                *self.amd_acpi_needs_admin.lock() = true;
                crate::log_info!("AMD_ACPI WMI requires Administrator privileges");
                false
            }
            Err(e) => {
                *self.amd_acpi_available.lock() = Some(false);
                crate::log_info!("AMD_ACPI WMI unavailable: {e}");
                false
            }
        }
    }

    pub fn retry_backends(&self) {
        if self.platform.lock().is_none() {
            *self.platform.lock() = load_platform_dll();
        }
        self.probe_amd_acpi();
        self.smu.try_connect();
    }

    pub fn backend_status(&self) -> RyzenBackendStatus {
        let has_rm = self.platform.lock().is_some();
        let acpi_ok = self.amd_acpi_available.lock().unwrap_or(false);
        let needs_admin = *self.amd_acpi_needs_admin.lock()
            || self.smu.status() == PawnStatus::AccessDenied;

        if has_rm && (acpi_ok || crate::hardware::services::is_elevated()) {
            RyzenBackendStatus::RyzenMasterSdk
        } else if acpi_ok {
            RyzenBackendStatus::AmdAcpiWmi
        } else if self.smu.status() == PawnStatus::Connected {
            RyzenBackendStatus::PawnIoSmu
        } else if needs_admin {
            RyzenBackendStatus::NeedsAdmin
        } else if has_rm {
            RyzenBackendStatus::RyzenMasterSdk
        } else {
            RyzenBackendStatus::Unavailable
        }
    }

    pub fn info_summary(&self) -> String {
        let rm = if self.platform.lock().is_some() {
            "Platform.dll OK"
        } else {
            "Platform.dll N/A"
        };
        let acpi = if self.amd_acpi_available.lock().unwrap_or(false) {
            "AMD_ACPI OK"
        } else if *self.amd_acpi_needs_admin.lock() {
            "AMD_ACPI Admin"
        } else {
            "AMD_ACPI N/A"
        };
        let pawn = self
            .smu
            .info_summary()
            .unwrap_or_else(|| self.smu.status().label().to_string());
        format!("{rm} | {acpi} | PawnIO: {pawn}")
    }

    /// Reads CPU telemetry throttled to >= 1.5s per AMD Ryzen Master SDK guidelines.
    pub fn read_telemetry(&self) -> CpuTelemetry {
        let now = Instant::now();
        {
            let last = self.last_telemetry_read.lock();
            if let Some(t) = *last {
                if now.duration_since(t) < Duration::from_millis(1450) {
                    return self.cached_telemetry.lock().clone();
                }
            }
        }

        let mut tel = self.cached_telemetry.lock().clone();
        *self.last_telemetry_read.lock() = Some(now);

        if let Some(ref p) = *self.platform.lock() {
            if let Some(get_fmax) = p.get_fmax_cpu {
                let mut fmax = 0u32;
                if unsafe { get_fmax(&mut fmax) } == 0 && (1000..=7500).contains(&fmax) {
                    tel.fmax_mhz = Some(fmax);
                }
            }
        }

        if self.smu.status() == PawnStatus::Connected {
            if let Some(pm) = self.smu.read_power_limits() {
                if (1.0..=115.0).contains(&pm.tctl_temp_c) {
                    tel.temp_c = Some(pm.tctl_temp_c);
                }
                if (1.0..=400.0).contains(&pm.stapm_w) {
                    tel.ppt_w = Some(pm.stapm_w);
                }
            }
        }

        *self.cached_telemetry.lock() = tel.clone();
        tel
    }

    pub fn set_pbo_limits(&self, ppt_w: u32, tdc_a: u32, edc_a: u32) -> String {
        let ppt_w = ppt_w.clamp(30, 250);
        let tdc_a = tdc_a.clamp(20, 200);
        let edc_a = edc_a.clamp(30, 250);

        // 1. Try Ryzen Master Platform.dll (SetPPTLimit takes Watts; TDC/EDC take Amps)
        if let Some(ref p) = *self.platform.lock() {
            let mut ok_parts = Vec::new();
            let mut err_codes = Vec::new();

            if let Some(f) = p.set_ppt {
                let rc = unsafe { f(ppt_w, 1) };
                if rc == 0 {
                    ok_parts.push(format!("PPT {ppt_w}W"));
                } else {
                    err_codes.push(format!("PPT={rc}"));
                }
            }
            if let Some(f) = p.set_tdc_vdd {
                let rc = unsafe { f(tdc_a, 1) };
                if rc == 0 {
                    ok_parts.push(format!("TDC {tdc_a}A"));
                } else {
                    err_codes.push(format!("TDC={rc}"));
                }
            }
            if let Some(f) = p.set_edc_vdd {
                let rc = unsafe { f(edc_a, 1) };
                if rc == 0 {
                    ok_parts.push(format!("EDC {edc_a}A"));
                } else {
                    err_codes.push(format!("EDC={rc}"));
                }
            }

            if !ok_parts.is_empty() && err_codes.is_empty() {
                let msg = format!("Platform.dll: {}", ok_parts.join(" | "));
                crate::log_info!("{msg}");
                return msg;
            }
            crate::log_info!("Platform.dll PBO partial/err: {err_codes:?}");
        }

        // 2. Fallback to PawnIO SMU if connected
        if self.smu.status() == PawnStatus::Connected {
            let (s1, s2, s3) = self.smu.set_pbo_limits(ppt_w, tdc_a, edc_a);
            return format!("PawnIO SMU: PPT {s1:?} | TDC {s2:?} | EDC {s3:?}");
        }

        if !crate::hardware::services::is_elevated() {
            "PBO Limits require Administrator privileges".into()
        } else {
            "No active PBO backend (check Ryzen Master or PawnIO)".into()
        }
    }

    pub fn set_pbo_boost_and_scalar(&self, boost_mhz: u16, scalar: u32) -> String {
        let boost = boost_mhz.min(200);
        let scalar = scalar.clamp(1, 10);
        if let Some(ref p) = *self.platform.lock() {
            let mut msgs = Vec::new();
            if let Some(f) = p.set_auto_oc_cpu {
                let rc = unsafe { f(boost) };
                msgs.push(if rc == 0 {
                    format!("Boost +{boost}MHz OK")
                } else {
                    format!("Boost err {rc}")
                });
            }
            if let Some(f) = p.set_pbo_scalar {
                let rc = unsafe { f(scalar, 1) };
                msgs.push(if rc == 0 {
                    format!("Scalar {scalar}x OK")
                } else {
                    format!("Scalar err {rc}")
                });
            }
            let out = msgs.join(" | ");
            crate::log_info!("Platform.dll PBO Boost/Scalar -> {out}");
            return out;
        }
        "Platform.dll unavailable for PBO Boost/Scalar".into()
    }

    pub fn set_temp_limit(&self, celsius: u32) -> String {
        let c = celsius.clamp(65, 95);
        if self.smu.status() == PawnStatus::Connected {
            let st = self.smu.set_temp_limit(c);
            return format!("TjMax {c}°C -> {st:?}");
        }
        // AMD_ACPI RunCommand probe fallback
        if self.amd_acpi_available.lock().unwrap_or(false) {
            if let Ok(out) = amd_acpi_run_command(0x0001_0001, c) {
                return format!("AMD_ACPI TjMax {c}°C (resp {} bytes)", out.len());
            }
        }
        "TjMax live limit requires PawnIO SMU (or BIOS PBO setting)".into()
    }

    pub fn set_co_all(&self, steps: i32) -> String {
        let clamped = steps.clamp(-50, 30);
        if self.smu.status() == PawnStatus::Connected {
            let st = self.smu.set_co_all(clamped);
            return format!("CO All {clamped} -> {st:?}");
        }
        if !crate::hardware::services::is_elevated() {
            "Curve Optimizer requires Administrator + PawnIO (or Ryzen Master GUI)".into()
        } else {
            "Curve Optimizer live apply requires PawnIO driver".into()
        }
    }

    pub fn set_co_per_core(&self, core: u8, steps: i32) -> String {
        let clamped = steps.clamp(-50, 30);
        if self.smu.status() == PawnStatus::Connected {
            let st = self.smu.set_co_per_core(core, clamped);
            return format!("CO Core {core} ({clamped}) -> {st:?}");
        }
        "Per-Core CO requires PawnIO driver".into()
    }

    pub fn reset_oc(&self) -> String {
        if let Some(ref p) = *self.platform.lock() {
            if let Some(f) = p.disable_oc {
                let rc = unsafe { f() };
                crate::log_info!("Platform.dll DisableOverclocking -> {rc}");
                return if rc == 0 {
                    "Reset OC via Platform.dll OK".into()
                } else {
                    format!("DisableOverclocking returned {rc}")
                };
            }
        }
        "Platform.dll unavailable".into()
    }
}

fn amd_acpi_run_command(cmd_id: u32, arg: u32) -> Result<Vec<u8>, WmiError> {
    let mut buf = [0u8; 8];
    buf[0..4].copy_from_slice(&cmd_id.to_le_bytes());
    buf[4..8].copy_from_slice(&arg.to_le_bytes());
    let out = wmi::exec_method(
        "AMD_ACPI",
        "RunCommand",
        &[("Inbuf", WmiParam::U8Array(buf.to_vec()))],
        &["Outbuf"],
    )?;
    Ok(out.get_bytes("Outbuf").unwrap_or(&[]).to_vec())
}

unsafe fn proc<T>(h: HMODULE, name: windows::core::PCSTR) -> Option<T> {
    let p = unsafe { GetProcAddress(h, name) }?;
    Some(unsafe { std::mem::transmute_copy::<_, T>(&p) })
}

fn load_platform_dll() -> Option<PlatformDll> {
    for &path in PLATFORM_DLL_PATHS {
        if !std::path::Path::new(path).exists() {
            continue;
        }
        let w: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
        if let Ok(h) = unsafe { LoadLibraryExW(PCWSTR(w.as_ptr()), None, flags) } {
            if !h.is_invalid() {
                let is_supported: Option<FnIsSupported> =
                    unsafe { proc(h, s!("IsSupportedProcessor")) };
                if let Some(chk) = is_supported {
                    let mut supported = 0u32;
                    let mut cpu_type = 0u32;
                    let _ = unsafe { chk(&mut supported, &mut cpu_type) };
                    crate::log_info!(
                        "Platform.dll IsSupportedProcessor -> supported={supported}, type={cpu_type}"
                    );
                }
                return Some(PlatformDll {
                    module: h,
                    path: path.to_string(),
                    is_supported,
                    set_ppt: unsafe { proc(h, s!("SetPPTLimit")) },
                    set_tdc_vdd: unsafe { proc(h, s!("SetTDCVDDLimit")) },
                    set_edc_vdd: unsafe { proc(h, s!("SetEDCVDDLimit")) },
                    set_auto_oc_cpu: unsafe { proc(h, s!("SetAutoOverClockCPU")) },
                    set_pbo_scalar: unsafe { proc(h, s!("EnableDisablePBOScalar")) },
                    get_fmax_cpu: unsafe { proc(h, s!("GetCurrentFMaxCPU")) },
                    disable_oc: unsafe { proc(h, s!("DisableOverclocking")) },
                    get_rm_params: unsafe { proc(h, s!("GetRmCpuParameters")) },
                });
            }
        }
    }
    None
}
