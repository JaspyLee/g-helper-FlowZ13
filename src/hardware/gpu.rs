//! Native NVIDIA NVML loader (`nvml.dll`) for RTX 5070 Ti telemetry & power limits.

use parking_lot::Mutex;
use std::ffi::{CStr, OsStr};
use std::os::raw::{c_char, c_int, c_uint};
use std::os::windows::ffi::OsStrExt;
use windows::core::{s, PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const NVML_SUCCESS: c_int = 0;
const NVML_TEMPERATURE_GPU: c_uint = 0;
const NVML_CLOCK_GRAPHICS: c_uint = 0;
const NVML_CLOCK_MEM: c_uint = 2;

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

type FnNvmlInit = unsafe extern "C" fn() -> c_int;
type FnNvmlShutdown = unsafe extern "C" fn() -> c_int;
type FnGetHandle = unsafe extern "C" fn(c_uint, *mut usize) -> c_int;
type FnGetName = unsafe extern "C" fn(usize, *mut c_char, c_uint) -> c_int;
type FnGetTemp = unsafe extern "C" fn(usize, c_uint, *mut c_uint) -> c_int;
type FnGetFan = unsafe extern "C" fn(usize, *mut c_uint) -> c_int;
type FnGetPower = unsafe extern "C" fn(usize, *mut c_uint) -> c_int;
type FnGetLimit = unsafe extern "C" fn(usize, *mut c_uint) -> c_int;
type FnGetConstraints = unsafe extern "C" fn(usize, *mut c_uint, *mut c_uint) -> c_int;
type FnSetLimit = unsafe extern "C" fn(usize, c_uint) -> c_int;
type FnGetClock = unsafe extern "C" fn(usize, c_uint, *mut c_uint) -> c_int;
type FnGetMem = unsafe extern "C" fn(usize, *mut NvmlMemory) -> c_int;
type FnGetUtil = unsafe extern "C" fn(usize, *mut NvmlUtilization) -> c_int;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct GpuTelemetry {
    pub name: String,
    pub temp_c: Option<f32>,
    pub fan_percent: Option<u32>,
    pub power_w: Option<f32>,
    pub power_limit_w: u32,
    pub min_power_w: u32,
    pub max_power_w: u32,
    pub core_clock_mhz: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    pub vram_used_mb: Option<u32>,
    pub vram_total_mb: Option<u32>,
    pub utilization_pct: Option<u32>,
}

struct NvmlApi {
    module: HMODULE,
    device: usize,
    name: String,
    min_w: u32,
    max_w: u32,
    shutdown: Option<FnNvmlShutdown>,
    get_temp: Option<FnGetTemp>,
    get_fan: Option<FnGetFan>,
    get_power: Option<FnGetPower>,
    get_limit: Option<FnGetLimit>,
    set_limit: Option<FnSetLimit>,
    get_clock: Option<FnGetClock>,
    get_mem: Option<FnGetMem>,
    get_util: Option<FnGetUtil>,
}

unsafe impl Send for NvmlApi {}

impl Drop for NvmlApi {
    fn drop(&mut self) {
        if let Some(f) = self.shutdown {
            unsafe {
                let _ = f();
            }
        }
        if !self.module.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

pub struct GpuControl {
    api: Mutex<Option<NvmlApi>>,
}

impl GpuControl {
    pub fn new() -> Self {
        let api = load_nvml();
        if let Some(ref a) = api {
            crate::log_info!(
                "NVML connected: {} (Power Limit {}..={}W)",
                a.name,
                a.min_w,
                a.max_w
            );
        } else {
            crate::log_info!("NVML unavailable (nvml.dll not found or init failed)");
        }
        Self {
            api: Mutex::new(api),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.api.lock().is_some()
    }

    #[allow(dead_code)]
    pub fn info_summary(&self) -> Option<(String, u32, u32)> {
        let g = self.api.lock();
        let a = g.as_ref()?;
        Some((a.name.clone(), a.min_w, a.max_w))
    }

    pub fn read_telemetry(&self) -> Option<GpuTelemetry> {
        let g = self.api.lock();
        let a = g.as_ref()?;

        let mut temp_c = None;
        if let Some(f) = a.get_temp {
            let mut v = 0u32;
            if unsafe { f(a.device, NVML_TEMPERATURE_GPU, &mut v) } == NVML_SUCCESS {
                temp_c = Some(v as f32);
            }
        }

        let mut fan_percent = None;
        if let Some(f) = a.get_fan {
            let mut v = 0u32;
            if unsafe { f(a.device, &mut v) } == NVML_SUCCESS {
                fan_percent = Some(v);
            }
        }

        let mut power_w = None;
        if let Some(f) = a.get_power {
            let mut mw = 0u32;
            if unsafe { f(a.device, &mut mw) } == NVML_SUCCESS {
                power_w = Some(mw as f32 / 1000.0);
            }
        }

        let mut power_limit_w = a.max_w;
        if let Some(f) = a.get_limit {
            let mut mw = 0u32;
            if unsafe { f(a.device, &mut mw) } == NVML_SUCCESS {
                power_limit_w = (mw + 500) / 1000;
            }
        }

        let mut core_clock_mhz = None;
        let mut mem_clock_mhz = None;
        if let Some(f) = a.get_clock {
            let mut c = 0u32;
            if unsafe { f(a.device, NVML_CLOCK_GRAPHICS, &mut c) } == NVML_SUCCESS {
                core_clock_mhz = Some(c);
            }
            let mut m = 0u32;
            if unsafe { f(a.device, NVML_CLOCK_MEM, &mut m) } == NVML_SUCCESS {
                mem_clock_mhz = Some(m);
            }
        }

        let mut vram_used_mb = None;
        let mut vram_total_mb = None;
        if let Some(f) = a.get_mem {
            let mut mem = NvmlMemory::default();
            if unsafe { f(a.device, &mut mem) } == NVML_SUCCESS {
                vram_used_mb = Some((mem.used / (1024 * 1024)) as u32);
                vram_total_mb = Some((mem.total / (1024 * 1024)) as u32);
            }
        }

        let mut utilization_pct = None;
        if let Some(f) = a.get_util {
            let mut util = NvmlUtilization::default();
            if unsafe { f(a.device, &mut util) } == NVML_SUCCESS {
                utilization_pct = Some(util.gpu);
            }
        }

        Some(GpuTelemetry {
            name: a.name.clone(),
            temp_c,
            fan_percent,
            power_w,
            power_limit_w,
            min_power_w: a.min_w,
            max_power_w: a.max_w,
            core_clock_mhz,
            mem_clock_mhz,
            vram_used_mb,
            vram_total_mb,
            utilization_pct,
        })
    }

    pub fn set_power_limit_watts(&self, watts: u32) -> Result<u32, String> {
        let g = self.api.lock();
        let a = g
            .as_ref()
            .ok_or_else(|| "NVML unavailable".to_string())?;
        let set_fn = a
            .set_limit
            .ok_or_else(|| "nvmlDeviceSetPowerManagementLimit missing".to_string())?;

        let clamped = watts.clamp(a.min_w, a.max_w);
        let rc = unsafe { set_fn(a.device, clamped * 1000) };
        if rc == NVML_SUCCESS {
            crate::log_info!("GPU Power Limit -> {clamped}W : OK");
            Ok(clamped)
        } else {
            let msg = format!("NVML SetPowerLimit({clamped}W) failed (err {rc}; may require Admin)");
            crate::log_info!("{msg}");
            Err(msg)
        }
    }
}

unsafe fn proc<T>(h: HMODULE, name: PCSTR) -> Option<T> {
    let p = unsafe { GetProcAddress(h, name) }?;
    Some(unsafe { std::mem::transmute_copy::<_, T>(&p) })
}

fn load_nvml() -> Option<NvmlApi> {
    let candidates = [
        r"C:\Windows\System32\nvml.dll",
        r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        "nvml.dll",
    ];
    let mut hmod = HMODULE::default();
    for path in candidates {
        let w: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        if let Ok(h) = unsafe { LoadLibraryW(PCWSTR(w.as_ptr())) } {
            if !h.is_invalid() {
                hmod = h;
                break;
            }
        }
    }
    if hmod.is_invalid() {
        return None;
    }

    unsafe {
        let init: FnNvmlInit = proc(hmod, s!("nvmlInit_v2"))
            .or_else(|| proc(hmod, s!("nvmlInit")))?;
        if init() != NVML_SUCCESS {
            let _ = FreeLibrary(hmod);
            return None;
        }
        let shutdown: Option<FnNvmlShutdown> = proc(hmod, s!("nvmlShutdown"));
        let get_handle: Option<FnGetHandle> = proc(hmod, s!("nvmlDeviceGetHandleByIndex_v2"))
            .or_else(|| proc(hmod, s!("nvmlDeviceGetHandleByIndex")));

        let Some(get_h) = get_handle else {
            if let Some(s) = shutdown {
                let _ = s();
            }
            let _ = FreeLibrary(hmod);
            return None;
        };

        let mut device = 0usize;
        if get_h(0, &mut device) != NVML_SUCCESS || device == 0 {
            if let Some(s) = shutdown {
                let _ = s();
            }
            let _ = FreeLibrary(hmod);
            return None;
        }

        let mut name = "NVIDIA GPU".to_string();
        if let Some(get_name) = proc::<FnGetName>(hmod, s!("nvmlDeviceGetName")) {
            let mut buf = [0i8; 96];
            if get_name(device, buf.as_mut_ptr(), buf.len() as c_uint) == NVML_SUCCESS {
                if let Ok(s) = CStr::from_ptr(buf.as_ptr()).to_str() {
                    if !s.trim().is_empty() {
                        name = s.trim().to_string();
                    }
                }
            }
        }

        let mut min_w = 150u32;
        let mut max_w = 300u32;
        if let Some(get_c) = proc::<FnGetConstraints>(hmod, s!("nvmlDeviceGetPowerManagementLimitConstraints")) {
            let (mut lo, mut hi) = (0u32, 0u32);
            if get_c(device, &mut lo, &mut hi) == NVML_SUCCESS && hi >= lo && hi > 0 {
                min_w = lo / 1000;
                max_w = hi / 1000;
            }
        }

        Some(NvmlApi {
            module: hmod,
            device,
            name,
            min_w,
            max_w,
            shutdown,
            get_temp: proc(hmod, s!("nvmlDeviceGetTemperature")),
            get_fan: proc(hmod, s!("nvmlDeviceGetFanSpeed")),
            get_power: proc(hmod, s!("nvmlDeviceGetPowerUsage")),
            get_limit: proc(hmod, s!("nvmlDeviceGetEnforcedPowerLimit"))
                .or_else(|| proc(hmod, s!("nvmlDeviceGetPowerManagementLimit"))),
            set_limit: proc(hmod, s!("nvmlDeviceSetPowerManagementLimit")),
            get_clock: proc(hmod, s!("nvmlDeviceGetClockInfo")),
            get_mem: proc(hmod, s!("nvmlDeviceGetMemoryInfo")),
            get_util: proc(hmod, s!("nvmlDeviceGetUtilizationRates")),
        })
    }
}
