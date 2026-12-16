use crate::config::PerformanceMode;
use std::sync::OnceLock;
use windows::core::{s, w, GUID};
use windows::Win32::Foundation::LocalFree;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerSetActiveScheme,
    PowerWriteACValueIndex, PowerWriteDCValueIndex, SYSTEM_POWER_STATUS,
};

type FnGetOverlay = unsafe extern "system" fn(*mut GUID) -> u32;
type FnSetOverlay = unsafe extern "system" fn(GUID) -> u32;

struct OverlayFns {
    get: Option<FnGetOverlay>,
    set: Option<FnSetOverlay>,
}

static OVERLAY_FNS: OnceLock<OverlayFns> = OnceLock::new();

fn overlay_fns() -> &'static OverlayFns {
    OVERLAY_FNS.get_or_init(|| unsafe {
        let Ok(hmod) = LoadLibraryW(w!("powrprof.dll")) else {
            return OverlayFns { get: None, set: None };
        };
        let get = GetProcAddress(hmod, s!("PowerGetEffectiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, FnGetOverlay>(p));
        let set = GetProcAddress(hmod, s!("PowerSetActiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, FnSetOverlay>(p));
        OverlayFns { get, set }
    })
}

const GUID_CPU: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const GUID_BOOST: GUID = GUID::from_u128(0xbe337238_0d82_4146_a960_4f3749d470c7);

const GUID_SUB_PCIEXPRESS: GUID = GUID::from_u128(0x501a4d13_42af_4429_9fd1_a8218c268e20);
const GUID_PCI_EXPRESS_ASPM: GUID = GUID::from_u128(0xee12f906_d277_404b_b6da_e5fa1a576df5);

const GUID_SUB_NONE: GUID = GUID::from_u128(0xfea3413e_7e05_4911_9a71_700331f1c294);
const GUID_CONNECTIVITY_IN_STANDBY: GUID = GUID::from_u128(0xf15576e8_98b7_4186_b944_eafa664402d9);

const OVERLAY_SILENT: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const OVERLAY_BALANCED: GUID = GUID::from_u128(0x00000000_0000_0000_0000_000000000000);
const OVERLAY_TURBO: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

const PLAN_BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);

pub const CPU_BOOST_MODES: &[(i32, &str, &str)] = &[
    (
        0,
        "Disabled",
        "Caps CPU at base clock with turbo boost off. Coolest, quietest, and longest battery life — ideal for Silent mode or light tasks.",
    ),
    (
        1,
        "Enabled",
        "Standard boost: allows turbo clocks above base frequency when the OS scheduler requests extra performance.",
    ),
    (
        2,
        "Aggressive",
        "Windows default: ramps straight to peak turbo clocks on load. Maximum burst responsiveness, with higher temps and power draw.",
    ),
    (
        3,
        "Efficient Enabled",
        "Hardware-guided boost: only enters turbo when the CPU reports it can boost efficiently, reducing heat and power spikes.",
    ),
    (
        4,
        "Efficient Aggressive",
        "Balanced sweet spot: boosts aggressively when workload truly demands it while staying cooler and more efficient at light/medium load.",
    ),
    (
        5,
        "Aggressive At Guaranteed",
        "Boosts aggressively up to the processor's guaranteed sustainable performance level rather than short peak-turbo spikes.",
    ),
    (
        6,
        "Efficient Aggressive At Guaranteed",
        "Combines efficiency-gated boosting with the guaranteed sustainable ceiling for steady, predictable thermals.",
    ),
];

fn get_active_scheme() -> Option<GUID> {
    let mut ptr: *mut GUID = std::ptr::null_mut();
    let err = unsafe { PowerGetActiveScheme(None, &mut ptr) };
    if err.0 != 0 || ptr.is_null() {
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(ptr.cast())));
    }
    Some(guid)
}

fn is_battery_saver_active() -> bool {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut sps).is_ok() };
    ok && sps.SystemStatusFlag == 1
}

pub fn set_windows_power_mode(mode: PerformanceMode) {
    // Ensure Balanced base plan so Windows 11 Power Mode overlays work properly
    if let Some(active) = get_active_scheme() {
        if active != PLAN_BALANCED {
            unsafe {
                let _ = PowerSetActiveScheme(None, Some(&PLAN_BALANCED));
            }
        }
    }

    if is_battery_saver_active() {
        crate::log_info!("Battery Saver active — skipping Windows power overlay switch");
        return;
    }

    let target = match mode {
        PerformanceMode::Silent => OVERLAY_SILENT,
        PerformanceMode::Balanced => OVERLAY_BALANCED,
        PerformanceMode::Turbo => OVERLAY_TURBO,
    };

    let fns = overlay_fns();
    let Some(set_fn) = fns.set else {
        return;
    };

    let mut current = GUID::zeroed();
    let get_status = match fns.get {
        Some(get_fn) => unsafe { get_fn(&mut current) },
        None => 1,
    };
    if get_status != 0 || current != target {
        let status = unsafe { set_fn(target) };
        crate::log_info!(
            "Windows Power Overlay -> {} : {}",
            mode.label(),
            if status == 0 {
                "OK".to_string()
            } else {
                format!("err {status}")
            }
        );
    }
}

#[allow(dead_code)]
pub fn get_cpu_boost() -> i32 {
    let Some(scheme) = get_active_scheme() else {
        return 2;
    };
    let mut val = 0u32;
    let err = unsafe {
        PowerReadACValueIndex(None, Some(&scheme), Some(&GUID_CPU), Some(&GUID_BOOST), &mut val)
    };
    if err.0 == 0 { val as i32 } else { 2 }
}

pub fn set_cpu_boost(boost: i32) {
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    if boost < 0 || boost > 6 {
        return;
    }
    unsafe {
        let _ = PowerWriteACValueIndex(
            None,
            &scheme,
            Some(&GUID_CPU),
            Some(&GUID_BOOST),
            boost as u32,
        );
        let _ = PowerWriteDCValueIndex(
            None,
            &scheme,
            Some(&GUID_CPU),
            Some(&GUID_BOOST),
            boost as u32,
        );
        let _ = PowerSetActiveScheme(None, Some(&scheme));
    }
    crate::log_info!("CPU Boost -> {boost}");
}

pub fn set_pcie_aspm(disable: bool) {
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    // 0 = Off (disabled), 1 = Moderate, 2 = Maximum power savings
    let val = if disable { 0u32 } else { 2u32 };
    unsafe {
        let _ = PowerWriteACValueIndex(
            None,
            &scheme,
            Some(&GUID_SUB_PCIEXPRESS),
            Some(&GUID_PCI_EXPRESS_ASPM),
            val,
        );
        let _ = PowerWriteDCValueIndex(
            None,
            &scheme,
            Some(&GUID_SUB_PCIEXPRESS),
            Some(&GUID_PCI_EXPRESS_ASPM),
            val,
        );
        let _ = PowerSetActiveScheme(None, Some(&scheme));
    }
    crate::log_info!("PCIe ASPM -> {}", if disable { "Off" } else { "Max Power Savings" });
}

pub fn set_standby_networking(disable: bool) {
    let Some(scheme) = get_active_scheme() else {
        return;
    };
    // 0 = Disabled, 2 = Managed by Windows
    let val = if disable { 0u32 } else { 2u32 };
    unsafe {
        let _ = PowerWriteACValueIndex(
            None,
            &scheme,
            Some(&GUID_SUB_NONE),
            Some(&GUID_CONNECTIVITY_IN_STANDBY),
            val,
        );
        let _ = PowerWriteDCValueIndex(
            None,
            &scheme,
            Some(&GUID_SUB_NONE),
            Some(&GUID_CONNECTIVITY_IN_STANDBY),
            val,
        );
        let _ = PowerSetActiveScheme(None, Some(&scheme));
    }
    crate::log_info!(
        "Standby Networking -> {}",
        if disable { "Disabled" } else { "Windows Managed" }
    );
}
