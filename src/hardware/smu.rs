use parking_lot::Mutex;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

const PAWNIO_PATH: &str = r"\\?\GLOBALROOT\Device\PawnIO";
const FN_LEN: usize = 32;
const IOCTL_LOAD: u32 = (41394u32 << 16) | (0x821 << 2); // 0xA1B2_2084
const IOCTL_EXECUTE: u32 = (41394u32 << 16) | (0x841 << 2); // 0xA1B2_2104
const MAILBOX_TIMEOUT_MS: u64 = 200;

/// Embedded PawnIO signed RyzenSMU bytecode module.
static RYZEN_SMU_MODULE: &[u8] = include_bytes!("../../assets/RyzenSMU.bin");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PawnStatus {
    Connected,
    NotInstalled,
    AccessDenied,
    LoadFailed,
}

impl PawnStatus {
    pub fn label(self) -> &'static str {
        match self {
            PawnStatus::Connected => "Connected",
            PawnStatus::NotInstalled => "PawnIO Not Installed",
            PawnStatus::AccessDenied => "Needs Administrator",
            PawnStatus::LoadFailed => "Module Load Failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum SmuStatus {
    Ok = 0x01,
    Failed = 0xFF,
    UnknownCmd = 0xFE,
    CmdRejectedPrereq = 0xFD,
    CmdRejectedBusy = 0xFC,
}

impl SmuStatus {
    fn from_u32(v: u32) -> Self {
        match v {
            0x01 => SmuStatus::Ok,
            0xFE => SmuStatus::UnknownCmd,
            0xFD => SmuStatus::CmdRejectedPrereq,
            0xFC => SmuStatus::CmdRejectedBusy,
            _ => SmuStatus::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuFamily {
    Unknown,
    Renoir,
    Mobile,
    Raphael,
    StrixPoint,
    StrixHalo,
}

impl CpuFamily {
    pub fn from_code_name(code: u32) -> (Self, &'static str) {
        match code {
            32 => (CpuFamily::StrixHalo, "Strix Halo (Ryzen AI Max)"),
            31 => (CpuFamily::StrixPoint, "Strix Point"),
            33 | 34 => (CpuFamily::StrixPoint, "Krackan Point"),
            30 => (CpuFamily::Mobile, "Hawk Point"),
            23 | 24 => (CpuFamily::Mobile, "Phoenix"),
            10 => (CpuFamily::Mobile, "Rembrandt"),
            17 => (CpuFamily::Raphael, "Granite Ridge (Ryzen 9000X3D)"),
            16 | 28 => (CpuFamily::Raphael, "Raphael / Dragon Range"),
            1 | 13 | 22 => (CpuFamily::Renoir, "Renoir / Cezanne"),
            _ => (CpuFamily::Unknown, "Unknown Ryzen"),
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PowerLimitsReading {
    pub stapm_w: f32,
    pub fast_w: f32,
    pub slow_w: f32,
    pub apu_slow_w: Option<f32>,
    pub tctl_temp_c: f32,
    pub table_version: u32,
}

struct PawnHandle(HANDLE);
unsafe impl Send for PawnHandle {}

impl Drop for PawnHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[allow(dead_code)]
struct SmuInner {
    handle: PawnHandle,
    code_name: u32,
    family: CpuFamily,
    family_name: &'static str,
    smu_version: u32,
}

pub struct RyzenSmu {
    inner: Mutex<Option<SmuInner>>,
    status: Mutex<PawnStatus>,
}

impl RyzenSmu {
    pub fn new() -> Self {
        let smu = Self {
            inner: Mutex::new(None),
            status: Mutex::new(PawnStatus::NotInstalled),
        };
        smu.try_connect();
        smu
    }

    pub fn status(&self) -> PawnStatus {
        *self.status.lock()
    }

    pub fn info_summary(&self) -> Option<String> {
        let guard = self.inner.lock();
        let inner = guard.as_ref()?;
        let v = inner.smu_version;
        Some(format!(
            "{} | SMU v{}.{}.{}",
            inner.family_name,
            v >> 16,
            (v >> 8) & 0xFF,
            v & 0xFF
        ))
    }

    pub fn try_connect(&self) -> PawnStatus {
        let mut inner_guard = self.inner.lock();
        if inner_guard.is_some() {
            *self.status.lock() = PawnStatus::Connected;
            return PawnStatus::Connected;
        }

        let wide: Vec<u16> = OsStr::new(PAWNIO_PATH)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let h = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                0xC000_0000, // GENERIC_READ | GENERIC_WRITE
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };

        let handle = match h {
            Ok(h) if h != INVALID_HANDLE_VALUE && !h.is_invalid() => PawnHandle(h),
            _ => {
                let err = unsafe { GetLastError().0 };
                let st = match err {
                    2 | 3 => PawnStatus::NotInstalled,
                    5 => PawnStatus::AccessDenied,
                    _ => PawnStatus::NotInstalled,
                };
                *self.status.lock() = st;
                crate::log_info!("PawnIO connect: {:?} (win32 err {err})", st);
                return st;
            }
        };

        // Load embedded RyzenSMU.bin module
        let mut ret = 0u32;
        let load_ok = unsafe {
            DeviceIoControl(
                handle.0,
                IOCTL_LOAD,
                Some(RYZEN_SMU_MODULE.as_ptr().cast()),
                RYZEN_SMU_MODULE.len() as u32,
                None,
                0,
                Some(&mut ret),
                None,
            )
        };

        if load_ok.is_err() {
            *self.status.lock() = PawnStatus::LoadFailed;
            crate::log_info!("PawnIO module load failed");
            return PawnStatus::LoadFailed;
        }

        let mut code_out = [0u64; 1];
        let code_name = if execute_raw(handle.0, "ioctl_get_code_name", &[], &mut code_out) {
            code_out[0] as u32
        } else {
            u32::MAX
        };

        let mut ver_out = [0u64; 1];
        let smu_version = if execute_raw(handle.0, "ioctl_get_smu_version", &[], &mut ver_out) {
            ver_out[0] as u32
        } else {
            0
        };

        let (family, family_name) = CpuFamily::from_code_name(code_name);
        crate::log_info!(
            "PawnIO SMU ready: {family_name} (code {code_name}), SMU v{}.{}.{}",
            smu_version >> 16,
            (smu_version >> 8) & 0xFF,
            smu_version & 0xFF
        );

        *inner_guard = Some(SmuInner {
            handle,
            code_name,
            family,
            family_name,
            smu_version,
        });
        *self.status.lock() = PawnStatus::Connected;
        PawnStatus::Connected
    }

    #[allow(dead_code)]
    pub fn set_all_limits(&self, stapm_w: u32, fast_w: u32, slow_w: u32) -> (SmuStatus, SmuStatus, SmuStatus) {
        let guard = self.inner.lock();
        let Some(inner) = guard.as_ref() else {
            return (SmuStatus::Failed, SmuStatus::Failed, SmuStatus::Failed);
        };
        let stapm = set_stapm_inner(inner, stapm_w);
        let fast = set_fast_inner(inner, fast_w);
        let slow = set_slow_inner(inner, slow_w);
        crate::log_info!(
            "SMU Limits -> STAPM {stapm_w}W ({stapm:?}) | sPPT {slow_w}W ({slow:?}) | fPPT {fast_w}W ({fast:?})"
        );
        (stapm, fast, slow)
    }

    pub fn set_temp_limit(&self, celsius: u32) -> SmuStatus {
        let guard = self.inner.lock();
        let Some(inner) = guard.as_ref() else {
            return SmuStatus::Failed;
        };
        let cmd = match inner.family {
            CpuFamily::Renoir | CpuFamily::Mobile | CpuFamily::StrixPoint | CpuFamily::StrixHalo => {
                0x19
            }
            CpuFamily::Raphael => 0x3F,
            CpuFamily::Unknown => return SmuStatus::Failed,
        };
        let s = send_mp1(inner, cmd, celsius);
        crate::log_info!("SMU Temp Limit -> {celsius}°C : {s:?}");
        s
    }

    /// Curve Optimizer all-core undervolt (`steps` in `-40..=0`).
    pub fn set_co_all(&self, steps: i32) -> SmuStatus {
        let guard = self.inner.lock();
        let Some(inner) = guard.as_ref() else {
            return SmuStatus::Failed;
        };
        let encoded = encode_curve(steps);
        let s = match inner.family {
            CpuFamily::Renoir => send_mp1(inner, 0x55, encoded),
            CpuFamily::Mobile | CpuFamily::StrixPoint => send_mp1(inner, 0x4C, encoded),
            CpuFamily::StrixHalo => {
                let r = send_mp1(inner, 0x4C, encoded);
                if r == SmuStatus::Ok {
                    r
                } else {
                    send_psmu(inner, 0x5D, encoded)
                }
            }
            CpuFamily::Raphael => send_psmu(inner, 0x07, encoded),
            CpuFamily::Unknown => SmuStatus::Failed,
        };
        crate::log_info!("SMU CO All -> {steps} : {s:?}");
        s
    }

    /// Curve Optimizer per-core undervolt (`core` 0..8, `steps` in `-50..=30`).
    pub fn set_co_per_core(&self, core: u8, steps: i32) -> SmuStatus {
        let guard = self.inner.lock();
        let Some(inner) = guard.as_ref() else {
            return SmuStatus::Failed;
        };
        let c = core as u32;
        let sel = if inner.family == CpuFamily::Raphael {
            ((c / 8) << 8) | (c % 8)
        } else {
            c
        };
        let val = (sel << 20) | ((steps as u32) & 0xFFFF);
        let s = match inner.family {
            CpuFamily::Renoir => send_mp1(inner, 0x54, val),
            CpuFamily::Mobile | CpuFamily::StrixPoint | CpuFamily::StrixHalo => {
                send_mp1(inner, 0x4B, val)
            }
            CpuFamily::Raphael => send_psmu(inner, 0x06, val),
            CpuFamily::Unknown => SmuStatus::Failed,
        };
        crate::log_info!("SMU CO Core {core} -> {steps} : {s:?}");
        s
    }

    /// Desktop PBO limits (PPT in Watts, TDC/EDC in Amps for Raphael/Granite Ridge).
    pub fn set_pbo_limits(&self, ppt_w: u32, tdc_a: u32, edc_a: u32) -> (SmuStatus, SmuStatus, SmuStatus) {
        let guard = self.inner.lock();
        let Some(inner) = guard.as_ref() else {
            return (SmuStatus::Failed, SmuStatus::Failed, SmuStatus::Failed);
        };
        let (ppt, tdc, edc) = match inner.family {
            CpuFamily::Raphael => (
                send_mp1(inner, 0x4F, ppt_w * 1000),
                send_mp1(inner, 0x3E, tdc_a * 1000),
                send_mp1(inner, 0x5F, edc_a * 1000),
            ),
            _ => (
                set_stapm_inner(inner, ppt_w),
                set_fast_inner(inner, tdc_a),
                set_slow_inner(inner, edc_a),
            ),
        };
        crate::log_info!(
            "SMU PBO -> PPT {ppt_w}W ({ppt:?}) | TDC {tdc_a}A ({tdc:?}) | EDC {edc_a}A ({edc:?})"
        );
        (ppt, tdc, edc)
    }

    /// Curve Optimizer iGPU undervolt (`steps` in `-30..=0`, supported on Strix Halo via PSMU 0xB7).
    #[allow(dead_code)]
    pub fn set_co_gfx(&self, steps: i32) -> SmuStatus {
        let guard = self.inner.lock();
        let Some(inner) = guard.as_ref() else {
            return SmuStatus::Failed;
        };
        let encoded = encode_curve(steps);
        let s = match inner.family {
            CpuFamily::Renoir => send_mp1(inner, 0x64, encoded),
            CpuFamily::Mobile | CpuFamily::StrixHalo => send_psmu(inner, 0xB7, encoded),
            _ => SmuStatus::Failed,
        };
        crate::log_info!("SMU CO iGPU -> {steps} : {s:?}");
        s
    }

    pub fn read_power_limits(&self) -> Option<PowerLimitsReading> {
        let guard = self.inner.lock();
        let inner = guard.as_ref()?;
        let h = inner.handle.0;

        let mut resolve_out = [0u64; 2];
        if !execute_raw(h, "ioctl_resolve_pm_table", &[], &mut resolve_out) {
            return None;
        }
        let table_version = resolve_out[0] as u32;

        let _ = execute_raw(h, "ioctl_update_pm_table", &[], &mut []);
        std::thread::sleep(Duration::from_millis(100));
        if !execute_raw(h, "ioctl_update_pm_table", &[], &mut []) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));

        let mut words = [0u64; 64];
        if !execute_raw(h, "ioctl_read_pm_table", &[], &mut words) {
            return None;
        }

        let mut floats = [0.0f32; 128];
        for (i, w) in words.iter().enumerate() {
            let bytes = w.to_le_bytes();
            floats[i * 2] = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            floats[i * 2 + 1] = f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        }

        if floats[0] == 0.0 {
            return None;
        }

        let hi = table_version >> 16;
        let tctl_idx = match hi {
            0x1E | 0x64 => 22, // StrixHalo = 0x64xxxx
            0x54 | 0x62 => 10,
            _ => 16,
        };

        let apu_slow = if hi != 0x1E && hi != 0x54 {
            Some(floats[6])
        } else {
            None
        };

        let reading = PowerLimitsReading {
            stapm_w: floats[0],
            fast_w: floats[2],
            slow_w: floats[4],
            apu_slow_w: apu_slow,
            tctl_temp_c: floats[tctl_idx],
            table_version,
        };

        crate::log_info!(
            "PM Table 0x{:06X}: SPL={:.1}W sPPT={:.1}W fPPT={:.1}W Tctl={:.0}°C",
            table_version,
            reading.stapm_w,
            reading.slow_w,
            reading.fast_w,
            reading.tctl_temp_c
        );

        Some(reading)
    }
}

fn encode_curve(steps: i32) -> u32 {
    if steps >= 0 {
        steps as u32
    } else {
        0x10_0000u32.wrapping_sub((-steps) as u32)
    }
}

fn set_stapm_inner(inner: &SmuInner, watts: u32) -> SmuStatus {
    let mw = watts * 1000;
    match inner.family {
        CpuFamily::Mobile | CpuFamily::StrixPoint | CpuFamily::StrixHalo => {
            send_mp1(inner, 0x14, mw)
        }
        CpuFamily::Renoir => {
            let s = send_mp1(inner, 0x14, mw);
            let _ = send_psmu(inner, 0x31, mw);
            s
        }
        CpuFamily::Raphael => send_mp1(inner, 0x4F, mw),
        CpuFamily::Unknown => SmuStatus::Failed,
    }
}

fn set_fast_inner(inner: &SmuInner, watts: u32) -> SmuStatus {
    let mw = watts * 1000;
    match inner.family {
        CpuFamily::Mobile | CpuFamily::StrixPoint | CpuFamily::StrixHalo => {
            send_mp1(inner, 0x15, mw)
        }
        CpuFamily::Renoir => {
            let s = send_mp1(inner, 0x15, mw);
            let _ = send_psmu(inner, 0x32, mw);
            s
        }
        CpuFamily::Raphael => send_mp1(inner, 0x3E, mw),
        CpuFamily::Unknown => SmuStatus::Failed,
    }
}

fn set_slow_inner(inner: &SmuInner, watts: u32) -> SmuStatus {
    let mw = watts * 1000;
    match inner.family {
        CpuFamily::Mobile | CpuFamily::StrixPoint | CpuFamily::StrixHalo => {
            send_mp1(inner, 0x16, mw)
        }
        CpuFamily::Renoir => {
            let s = send_mp1(inner, 0x16, mw);
            let _ = send_psmu(inner, 0x33, mw);
            let _ = send_psmu(inner, 0x34, mw);
            s
        }
        CpuFamily::Raphael => send_mp1(inner, 0x5F, mw),
        CpuFamily::Unknown => SmuStatus::Failed,
    }
}

fn mp1_addrs(family: CpuFamily) -> Option<(u32, u32, u32)> {
    match family {
        CpuFamily::Renoir => Some((0x03B1_0528, 0x03B1_0564, 0x03B1_0998)),
        CpuFamily::Mobile => Some((0x03B1_0528, 0x03B1_0578, 0x03B1_0998)),
        CpuFamily::StrixPoint | CpuFamily::StrixHalo => {
            Some((0x03B1_0928, 0x03B1_0978, 0x03B1_0998))
        }
        CpuFamily::Raphael => Some((0x03B1_0530, 0x03B1_057C, 0x03B1_09C4)),
        CpuFamily::Unknown => None,
    }
}

fn psmu_addrs(family: CpuFamily) -> Option<(u32, u32, u32)> {
    match family {
        CpuFamily::Renoir | CpuFamily::Mobile | CpuFamily::StrixPoint | CpuFamily::StrixHalo => {
            Some((0x03B1_0A20, 0x03B1_0A80, 0x03B1_0A88))
        }
        CpuFamily::Raphael => Some((0x03B1_0524, 0x03B1_0570, 0x03B1_0A40)),
        CpuFamily::Unknown => None,
    }
}

fn send_mp1(inner: &SmuInner, cmd: u32, arg: u32) -> SmuStatus {
    let Some((c, r, a)) = mp1_addrs(inner.family) else {
        return SmuStatus::Failed;
    };
    mailbox_raw(inner.handle.0, c, r, a, cmd, &[arg])
}

fn send_psmu(inner: &SmuInner, cmd: u32, arg: u32) -> SmuStatus {
    let Some((c, r, a)) = psmu_addrs(inner.family) else {
        return SmuStatus::Failed;
    };
    mailbox_raw(inner.handle.0, c, r, a, cmd, &[arg])
}

fn mailbox_raw(h: HANDLE, cmd_addr: u32, rsp_addr: u32, arg_addr: u32, cmd: u32, args: &[u32]) -> SmuStatus {
    if !wait_mailbox_idle(h, rsp_addr) {
        return SmuStatus::CmdRejectedBusy;
    }
    if !write_reg(h, rsp_addr, 0) {
        return SmuStatus::Failed;
    }
    for i in 0..6u32 {
        let val = args.get(i as usize).copied().unwrap_or(0);
        if !write_reg(h, arg_addr + i * 4, val) {
            return SmuStatus::Failed;
        }
    }
    if !write_reg(h, cmd_addr, cmd) {
        return SmuStatus::Failed;
    }

    let start = Instant::now();
    let mut spins = 0u32;
    let mut status = 0u32;
    while start.elapsed() < Duration::from_millis(MAILBOX_TIMEOUT_MS) {
        let Some(v) = read_reg(h, rsp_addr) else {
            return SmuStatus::Failed;
        };
        if v != 0 {
            status = v;
            break;
        }
        spins += 1;
        if spins > 256 {
            std::thread::sleep(Duration::from_millis(1));
        } else if spins > 32 {
            std::thread::yield_now();
        }
    }

    if status == 0 {
        SmuStatus::Failed
    } else {
        SmuStatus::from_u32(status)
    }
}

fn wait_mailbox_idle(h: HANDLE, rsp_addr: u32) -> bool {
    let start = Instant::now();
    let mut spins = 0u32;
    while start.elapsed() < Duration::from_millis(MAILBOX_TIMEOUT_MS) {
        match read_reg(h, rsp_addr) {
            Some(v) if v != 0 => return true,
            None => return false,
            _ => {}
        }
        spins += 1;
        if spins > 256 {
            std::thread::sleep(Duration::from_millis(1));
        } else if spins > 32 {
            std::thread::yield_now();
        }
    }
    false
}

fn read_reg(h: HANDLE, addr: u32) -> Option<u32> {
    let mut out = [0u64; 1];
    if execute_raw(h, "ioctl_read_smu_register", &[addr as u64], &mut out) {
        Some(out[0] as u32)
    } else {
        None
    }
}

fn write_reg(h: HANDLE, addr: u32, val: u32) -> bool {
    execute_raw(
        h,
        "ioctl_write_smu_register",
        &[addr as u64, val as u64],
        &mut [],
    )
}

fn execute_raw(h: HANDLE, fn_name: &str, input: &[u64], output: &mut [u64]) -> bool {
    let mut in_buf = vec![0u8; FN_LEN + input.len() * 8];
    let name_bytes = fn_name.as_bytes();
    let copy_len = name_bytes.len().min(FN_LEN - 1);
    in_buf[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
    for (i, &v) in input.iter().enumerate() {
        let off = FN_LEN + i * 8;
        in_buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    let mut out_buf = vec![0u8; output.len() * 8];
    let mut ret = 0u32;

    let ok = unsafe {
        DeviceIoControl(
            h,
            IOCTL_EXECUTE,
            Some(in_buf.as_ptr().cast()),
            in_buf.len() as u32,
            if out_buf.is_empty() {
                None
            } else {
                Some(out_buf.as_mut_ptr().cast())
            },
            out_buf.len() as u32,
            Some(&mut ret),
            None,
        )
    };

    if ok.is_ok() && !output.is_empty() && ret > 0 {
        let count = ((ret as usize) / 8).min(output.len());
        for i in 0..count {
            let off = i * 8;
            output[i] = u64::from_le_bytes([
                out_buf[off],
                out_buf[off + 1],
                out_buf[off + 2],
                out_buf[off + 3],
                out_buf[off + 4],
                out_buf[off + 5],
                out_buf[off + 6],
                out_buf[off + 7],
            ]);
        }
    }

    ok.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_encoding_matches_ryzenadj() {
        assert_eq!(encode_curve(0), 0);
        assert_eq!(encode_curve(-20), 0x10_0000 - 20);
        assert_eq!(encode_curve(-40), 0x10_0000 - 40);
    }

    #[test]
    fn embedded_smu_module_non_empty() {
        assert!(RYZEN_SMU_MODULE.len() > 1024);
    }
}
