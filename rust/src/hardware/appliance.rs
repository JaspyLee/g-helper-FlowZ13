use crate::config::PerformanceMode;
use crate::hardware::{display, power};
use crate::logger;
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::mem::size_of;
use std::net::{IpAddr, TcpListener, TcpStream};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE};
use windows::Win32::System::Power::{
    PowerGetActiveScheme, PowerReadACValueIndex, PowerSetActiveScheme, PowerWriteACValueIndex,
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
    StartServiceW, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_CONTROL_STOP,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_PROCESS,
    SERVICE_STOP, SERVICE_STOPPED,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, TerminateProcess, PROCESS_TERMINATE,
};

// Power setting GUIDs for AC sleep/disk/PCIe preservation
const GUID_SUB_SLEEP: GUID = GUID::from_u128(0x238c9fa8_0aad_41ed_83f4_97be242c8f20);
const GUID_STANDBYIDLE: GUID = GUID::from_u128(0x29f6c1db_86da_48c5_9f05_b4e733b0c4d1);
const GUID_HIBERNATEIDLE: GUID = GUID::from_u128(0x9d7815a6_7ee4_497e_8888_515a05f02364);
const GUID_SUB_DISK: GUID = GUID::from_u128(0x0012ee47_9041_4b5d_9b77_535fba8b1442);
const GUID_DISKIDLE: GUID = GUID::from_u128(0x6738e2c4_e8a5_4a42_b16a_e040e769756e);
const GUID_SUB_VIDEO: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
const GUID_VIDEOIDLE: GUID = GUID::from_u128(0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e);
const GUID_SUB_PCIEXPRESS: GUID = GUID::from_u128(0x501a4d13_42af_4429_9fd1_a8218c268e20);
const GUID_PCI_EXPRESS_ASPM: GUID = GUID::from_u128(0xee12f906_d277_404b_b6da_e5fa1a576df5);
const PLAN_HIGH_PERF: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

impl Default for ProcessEntry32W {
    fn default() -> Self {
        Self {
            dw_size: size_of::<Self>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0; 260],
        }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> HANDLE;
    fn Process32FirstW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
}

/// Non-essential Windows background services stopped at runtime ONLY (never disabled in SCM).
pub const TARGET_SERVICES: &[&str] = &[
    "WSearch",
    "SysMain",
    "DiagTrack",
    "XboxGipSvc",
    "XblAuthManager",
    "XblGameSave",
    "XboxNetApiSvc",
    "Spooler",
    "MapsBroker",
    "WerSvc",
];

/// Strictly protected core/network/AI services that AI Appliance Mode must NEVER stop.
#[allow(dead_code)]
pub const PROTECTED_SERVICES: &[&str] = &[
    "Tailscale",
    "WlanSvc",
    "Netman",
    "Dhcp",
    "Dnscache",
    "mpssvc",
    "BFE",
    "TermService",
    "sshd",
    "WinDefend",
];

/// Non-essential desktop RAM/VRAM background processes stopped when AI Appliance Mode activates.
/// Never touches Tailscale, local LLM engines (`gufo`, `python`, `ollama`, `llama-server`),
/// GPU drivers, Windows Defender, or G-Helper itself.
pub const TARGET_PROCESSES: &[&str] = &[
    "WorkloadsSessionHost.exe",
    "PhoneExperienceHost.exe",
    "SearchHost.exe",
    "Widgets.exe",
    "WidgetService.exe",
    "msedgewebview2.exe",
    "GameBar.exe",
    "GameBarFTServer.exe",
    "XboxPcApp.exe",
    "XboxPcTray.exe",
    "OneDrive.exe",
    "ms-teams.exe",
    "Teams.exe",
    "Discord.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "EpicGamesLauncher.exe",
];

static KEEP_AWAKE_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VramProcEntry {
    pub name: String,
    pub pid: u32,
    pub dedicated_mb: f64,
    pub shared_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApplianceSavedState {
    pub active: bool,
    pub headless: bool,
    pub activated_at: String,
    pub prev_scheme_guid: Option<String>,
    pub prev_ac_standby_sec: Option<u32>,
    pub prev_ac_hibernate_sec: Option<u32>,
    pub prev_ac_disk_sec: Option<u32>,
    pub prev_ac_video_sec: Option<u32>,
    pub prev_ac_aspm: Option<u32>,
    pub stopped_services: Vec<String>,
    pub stopped_processes: Vec<String>,
    pub explorer_stopped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApplianceStatus {
    pub active: bool,
    pub headless: bool,
    pub ram_free_gb: f64,
    pub ram_total_gb: f64,
    pub commit_free_gb: f64,
    pub commit_total_gb: f64,
    pub vram_free_gb: Option<f64>,
    pub vram_total_gb: Option<f64>,
    pub tailscale_running: bool,
    pub stopped_services: Vec<String>,
    pub stopped_processes: Vec<String>,
    pub top_vram_procs: Vec<VramProcEntry>,
}

pub fn state_file_path() -> PathBuf {
    logger::app_data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("appliance_state.json")
}

pub fn load_saved_state() -> ApplianceSavedState {
    let path = state_file_path();
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(state: &ApplianceSavedState) {
    let path = state_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = fs::write(&path, json);
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn guid_to_string(g: GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

fn parse_guid(s: &str) -> Option<GUID> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(&hex, 16).ok().map(GUID::from_u128)
}

fn active_power_scheme() -> Option<GUID> {
    let mut ptr: *mut GUID = std::ptr::null_mut();
    let err = unsafe { PowerGetActiveScheme(None, &mut ptr) };
    if err.0 != 0 || ptr.is_null() {
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(ptr.cast())));
    }
    Some(guid)
}

fn read_ac_index(scheme: &GUID, subgroup: &GUID, setting: &GUID) -> Option<u32> {
    let mut val = 0u32;
    let err =
        unsafe { PowerReadACValueIndex(None, Some(scheme), Some(subgroup), Some(setting), &mut val) };
    if err.0 == 0 {
        Some(val)
    } else {
        None
    }
}

fn write_ac_index(scheme: &GUID, subgroup: &GUID, setting: &GUID, val: u32) -> bool {
    unsafe {
        PowerWriteACValueIndex(None, scheme, Some(subgroup), Some(setting), val).0 == 0
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Fast (<0.1ms) pure-Win32 RAM + Commit snapshot via `GlobalMemoryStatusEx`.
pub fn query_memory_gb() -> (f64, f64, f64, f64) {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut mem).is_ok() };
    if !ok {
        return (0.0, 0.0, 0.0, 0.0);
    }
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    (
        round2(mem.ullAvailPhys as f64 / GIB),
        round2(mem.ullTotalPhys as f64 / GIB),
        round2(mem.ullAvailPageFile as f64 / GIB),
        round2(mem.ullTotalPageFile as f64 / GIB),
    )
}

pub fn is_service_running(name: &str) -> bool {
    let wname = to_wide(name);
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let running = if let Ok(svc) = OpenServiceW(scm, PCWSTR(wname.as_ptr()), SERVICE_QUERY_STATUS)
        {
            let mut ssp = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let ok = QueryServiceStatusEx(
                svc,
                SC_STATUS_PROCESS_INFO,
                Some(std::slice::from_raw_parts_mut(
                    (&mut ssp as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )),
                &mut needed,
            )
            .is_ok();
            let _ = CloseServiceHandle(svc);
            ok && ssp.dwCurrentState == SERVICE_RUNNING
        } else {
            false
        };
        let _ = CloseServiceHandle(scm);
        running
    }
}

/// Stops a service at runtime ONLY (never modifies `StartType` so reboot restores defaults).
/// Returns `true` if the service was running and is now stopped (or stopping).
fn stop_service_runtime(name: &str) -> bool {
    let wname = to_wide(name);
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let stopped = if let Ok(svc) = OpenServiceW(
            scm,
            PCWSTR(wname.as_ptr()),
            SERVICE_QUERY_STATUS | SERVICE_STOP,
        ) {
            let mut ssp = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let was_running = QueryServiceStatusEx(
                svc,
                SC_STATUS_PROCESS_INFO,
                Some(std::slice::from_raw_parts_mut(
                    (&mut ssp as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )),
                &mut needed,
            )
            .is_ok()
                && ssp.dwCurrentState == SERVICE_RUNNING;

            let result = if was_running {
                let mut status = SERVICE_STATUS::default();
                let sent = ControlService(svc, SERVICE_CONTROL_STOP, &mut status).is_ok();
                if sent {
                    for _ in 0..12 {
                        let mut cur = SERVICE_STATUS_PROCESS::default();
                        let _ = QueryServiceStatusEx(
                            svc,
                            SC_STATUS_PROCESS_INFO,
                            Some(std::slice::from_raw_parts_mut(
                                (&mut cur as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                                size_of::<SERVICE_STATUS_PROCESS>(),
                            )),
                            &mut needed,
                        );
                        if cur.dwCurrentState == SERVICE_STOPPED {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(120));
                    }
                }
                sent
            } else {
                false
            };
            let _ = CloseServiceHandle(svc);
            result
        } else {
            false
        };
        let _ = CloseServiceHandle(scm);
        stopped
    }
}

fn start_service_runtime(name: &str) -> bool {
    let wname = to_wide(name);
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let started = if let Ok(svc) = OpenServiceW(
            scm,
            PCWSTR(wname.as_ptr()),
            SERVICE_QUERY_STATUS | SERVICE_START,
        ) {
            let mut ssp = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let already_running = QueryServiceStatusEx(
                svc,
                SC_STATUS_PROCESS_INFO,
                Some(std::slice::from_raw_parts_mut(
                    (&mut ssp as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )),
                &mut needed,
            )
            .is_ok()
                && ssp.dwCurrentState == SERVICE_RUNNING;

            let ok = if already_running {
                true
            } else {
                StartServiceW(svc, None).is_ok()
            };
            let _ = CloseServiceHandle(svc);
            ok
        } else {
            false
        };
        let _ = CloseServiceHandle(scm);
        started
    }
}

fn is_process_running(target_exe: &str) -> bool {
    let want = target_exe.to_ascii_lowercase();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_invalid() {
            return false;
        }
        let mut entry = ProcessEntry32W::default();
        let mut found = false;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .sz_exe_file
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.sz_exe_file.len());
                let exe = String::from_utf16_lossy(&entry.sz_exe_file[..len]).to_ascii_lowercase();
                if exe == want {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

fn terminate_matching_processes(targets: &[&str]) -> Vec<String> {
    let target_set: HashSet<String> = targets.iter().map(|s| s.to_ascii_lowercase()).collect();
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut killed_names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_invalid() {
            return killed_names;
        }
        let mut entry = ProcessEntry32W::default();
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let pid = entry.th32_process_id;
                if pid != 0 && pid != self_pid {
                    let len = entry
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.sz_exe_file.len());
                    let exe = String::from_utf16_lossy(&entry.sz_exe_file[..len]);
                    let lower = exe.to_ascii_lowercase();
                    if target_set.contains(&lower) {
                        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                            let ok = TerminateProcess(h, 0).is_ok();
                            let _ = CloseHandle(h);
                            if ok && seen.insert(lower) {
                                killed_names.push(exe);
                            }
                        }
                    }
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }

    killed_names
}

fn start_keep_awake_thread() {
    if KEEP_AWAKE_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::Builder::new()
        .name("appliance-keep-awake".into())
        .spawn(|| {
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
            while KEEP_AWAKE_ACTIVE.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(30));
                if KEEP_AWAKE_ACTIVE.load(Ordering::Relaxed) {
                    unsafe {
                        let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                    }
                }
            }
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS);
            }
        })
        .ok();
}

fn stop_keep_awake_thread() {
    KEEP_AWAKE_ACTIVE.store(false, Ordering::SeqCst);
    unsafe {
        let _ = SetThreadExecutionState(ES_CONTINUOUS);
    }
}

/// Restores keep-awake guard if G-Helper launches while AI Appliance Mode is already active.
pub fn sync_keep_awake_on_startup() {
    if load_saved_state().active {
        start_keep_awake_thread();
    }
}

/// Queries live AI Appliance Mode status (pure Win32 fast path; zero subprocess spam).
pub fn query_status_fast() -> ApplianceStatus {
    let saved = load_saved_state();
    let (ram_free_gb, ram_total_gb, commit_free_gb, commit_total_gb) = query_memory_gb();
    let tailscale_running = is_service_running("Tailscale") || is_process_running("tailscaled.exe");

    ApplianceStatus {
        active: saved.active,
        headless: saved.active && saved.headless,
        ram_free_gb,
        ram_total_gb,
        commit_free_gb,
        commit_total_gb,
        vram_free_gb: None,
        vram_total_gb: None,
        tailscale_running,
        stopped_services: if saved.active {
            saved.stopped_services
        } else {
            Vec::new()
        },
        stopped_processes: if saved.active {
            saved.stopped_processes
        } else {
            Vec::new()
        },
        top_vram_procs: Vec::new(),
    }
}

/// Activates AI Appliance Mode (100% runtime-only and reversible).
pub fn enable_appliance_mode(headless: bool) -> Result<ApplianceStatus, String> {
    let mut saved = load_saved_state();
    let already_active = saved.active;

    if !already_active {
        let prev_scheme = active_power_scheme();
        saved = ApplianceSavedState {
            active: true,
            headless,
            activated_at: Local::now().to_rfc3339(),
            prev_scheme_guid: prev_scheme.map(guid_to_string),
            prev_ac_standby_sec: prev_scheme
                .and_then(|s| read_ac_index(&s, &GUID_SUB_SLEEP, &GUID_STANDBYIDLE)),
            prev_ac_hibernate_sec: prev_scheme
                .and_then(|s| read_ac_index(&s, &GUID_SUB_SLEEP, &GUID_HIBERNATEIDLE)),
            prev_ac_disk_sec: prev_scheme
                .and_then(|s| read_ac_index(&s, &GUID_SUB_DISK, &GUID_DISKIDLE)),
            prev_ac_video_sec: prev_scheme
                .and_then(|s| read_ac_index(&s, &GUID_SUB_VIDEO, &GUID_VIDEOIDLE)),
            prev_ac_aspm: prev_scheme
                .and_then(|s| read_ac_index(&s, &GUID_SUB_PCIEXPRESS, &GUID_PCI_EXPRESS_ASPM)),
            stopped_services: Vec::new(),
            stopped_processes: Vec::new(),
            explorer_stopped: false,
        };

        // 1. Switch to High Performance if present on the PC; always set Best Performance overlay
        //    and disable AC idle sleep / disk spin-down / PCIe ASPM so Tailscale inference never stalls.
        let target_scheme = unsafe {
            if PowerSetActiveScheme(None, Some(&PLAN_HIGH_PERF)).0 == 0 {
                Some(PLAN_HIGH_PERF)
            } else {
                prev_scheme
            }
        };
        if let Some(scheme) = target_scheme {
            let _ = write_ac_index(&scheme, &GUID_SUB_SLEEP, &GUID_STANDBYIDLE, 0);
            let _ = write_ac_index(&scheme, &GUID_SUB_SLEEP, &GUID_HIBERNATEIDLE, 0);
            let _ = write_ac_index(&scheme, &GUID_SUB_DISK, &GUID_DISKIDLE, 0);
            let _ = write_ac_index(&scheme, &GUID_SUB_VIDEO, &GUID_VIDEOIDLE, 0);
            let _ = write_ac_index(&scheme, &GUID_SUB_PCIEXPRESS, &GUID_PCI_EXPRESS_ASPM, 0);
            unsafe {
                let _ = PowerSetActiveScheme(None, Some(&scheme));
            }
        }
        power::set_windows_power_mode(PerformanceMode::Turbo);
        start_keep_awake_thread();

        // 2. Stop non-essential background RAM/VRAM hogs
        let killed = terminate_matching_processes(TARGET_PROCESSES);
        saved.stopped_processes = killed;

        // 3. Stop non-essential background services (runtime-only; StartType untouched!)
        let mut stopped_svcs = Vec::new();
        for svc in TARGET_SERVICES {
            if stop_service_runtime(svc) {
                stopped_svcs.push((*svc).to_string());
            }
        }
        saved.stopped_services = stopped_svcs;
    }

    // 4. Optional Headless mode: stop explorer.exe + physically power off Nebula panel via Parsec VDD
    if headless {
        saved.headless = true;
        if !saved.explorer_stopped && is_process_running("explorer.exe") {
            let killed = terminate_matching_processes(&["explorer.exe"]);
            if !killed.is_empty() {
                saved.explorer_stopped = true;
            }
        }
        let _ = display::set_internal_display_enabled(false);
    }

    save_state(&saved);
    let status = query_status_fast();
    crate::log_info!(
        "AI Appliance Mode ON (headless={}) | stopped {} svc(s), {} proc(s) | RAM {:.2}/{:.2} GB free | Commit {:.2} GB free",
        status.headless,
        status.stopped_services.len(),
        status.stopped_processes.len(),
        status.ram_free_gb,
        status.ram_total_gb,
        status.commit_free_gb
    );
    Ok(status)
}

/// Disables AI Appliance Mode and restores prior power settings, services, explorer, and display.
pub fn disable_appliance_mode() -> Result<ApplianceStatus, String> {
    let saved = load_saved_state();
    stop_keep_awake_thread();

    // 1. Restore display first if Headless panel-off is active
    if saved.headless || display::is_display_powered_off() {
        display::cancel_display_off_guard();
    }

    // 2. Restore prior power scheme & AC sleep/disk/ASPM timeouts
    let restore_scheme = saved
        .prev_scheme_guid
        .as_deref()
        .and_then(parse_guid)
        .or_else(active_power_scheme);
    if let Some(scheme) = restore_scheme {
        if let Some(v) = saved.prev_ac_standby_sec {
            let _ = write_ac_index(&scheme, &GUID_SUB_SLEEP, &GUID_STANDBYIDLE, v);
        }
        if let Some(v) = saved.prev_ac_hibernate_sec {
            let _ = write_ac_index(&scheme, &GUID_SUB_SLEEP, &GUID_HIBERNATEIDLE, v);
        }
        if let Some(v) = saved.prev_ac_disk_sec {
            let _ = write_ac_index(&scheme, &GUID_SUB_DISK, &GUID_DISKIDLE, v);
        }
        if let Some(v) = saved.prev_ac_video_sec {
            let _ = write_ac_index(&scheme, &GUID_SUB_VIDEO, &GUID_VIDEOIDLE, v);
        }
        if let Some(v) = saved.prev_ac_aspm {
            let _ = write_ac_index(&scheme, &GUID_SUB_PCIEXPRESS, &GUID_PCI_EXPRESS_ASPM, v);
        }
        unsafe {
            let _ = PowerSetActiveScheme(None, Some(&scheme));
        }
    }

    // 3. Restart every service we stopped
    let mut restarted = 0usize;
    for svc in &saved.stopped_services {
        if start_service_runtime(svc) {
            restarted += 1;
        }
    }

    // 4. Relaunch explorer.exe if Headless stopped it
    if saved.explorer_stopped && !is_process_running("explorer.exe") {
        let _ = Command::new(r"C:\Windows\explorer.exe").spawn();
    }

    // 5. Mark state inactive
    let cleared = ApplianceSavedState::default();
    save_state(&cleared);

    let status = query_status_fast();
    crate::log_info!(
        "AI Appliance Mode OFF | restarted {restarted}/{} service(s) | explorer_restored={} | RAM {:.2}/{:.2} GB free",
        saved.stopped_services.len(),
        saved.explorer_stopped,
        status.ram_free_gb,
        status.ram_total_gb
    );
    Ok(status)
}

/// Called when the user wakes the built-in panel (touch / key / Volume / Power) while Headless
/// AI Appliance Mode is active: relaunches `explorer.exe` so the taskbar/desktop is immediately
/// usable while keeping AI Appliance Mode services/power optimizations active until disabled.
pub fn on_display_woken_from_headless() {
    let mut saved = load_saved_state();
    if saved.active && saved.headless {
        saved.headless = false;
        if saved.explorer_stopped && !is_process_running("explorer.exe") {
            let _ = Command::new(r"C:\Windows\explorer.exe").spawn();
            saved.explorer_stopped = false;
            crate::log_info!("Woken from Headless AI Appliance Mode — restored explorer.exe");
        }
        save_state(&saved);
    }
}

/// Returns `true` only for loopback (`127.0.0.1`, `::1`) or Tailscale CGNAT/ULA addresses
/// (`100.64.0.0/10` and `fd7a:115c:a1e0::/48`), rejecting all other LAN/WAN peers.
pub fn is_allowed_tailnet_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return true;
            }
            let o = v4.octets();
            // Tailscale IPv4 CGNAT: 100.64.0.0/10 (100.64.0.0 - 100.127.255.255)
            o[0] == 100 && (o[1] & 0xC0) == 0x40
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_allowed_tailnet_ip(IpAddr::V4(mapped));
            }
            let seg = v6.segments();
            // Tailscale IPv6 ULA prefix: fd7a:115c:a1e0::/48
            seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
        }
    }
}

#[derive(Debug, Deserialize)]
struct ApiModeRequest {
    enabled: bool,
    #[serde(default)]
    headless: bool,
}

fn write_http_json(stream: &mut TcpStream, status_line: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn handle_api_client<F>(mut stream: TcpStream, on_change: &F)
where
    F: Fn(&ApplianceStatus),
{
    let peer_ip = match stream.peer_addr() {
        Ok(addr) => addr.ip(),
        Err(_) => return,
    };
    if !is_allowed_tailnet_ip(peer_ip) {
        write_http_json(
            &mut stream,
            "403 Forbidden",
            r#"{"error":"tailnet_only"}"#,
        );
        return;
    }

    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    let mut header_end: Option<usize> = None;
    let mut content_len: usize = 0;

    while raw_buf.len() < 16_384 {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        raw_buf.extend_from_slice(&chunk[..n]);
        if header_end.is_none() {
            if let Some(pos) = raw_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let hdr_str = String::from_utf8_lossy(&raw_buf[..pos]);
                for line in hdr_str.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse::<usize>().unwrap_or(0).min(8192);
                        } else if k.trim().eq_ignore_ascii_case("expect")
                            && v.to_ascii_lowercase().contains("100-continue")
                        {
                            let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                        }
                    }
                }
            }
        }
        if let Some(hend) = header_end {
            if raw_buf.len() >= hend + content_len {
                break;
            }
        }
    }

    let Some(hend) = header_end else {
        return;
    };
    let req_hdr = String::from_utf8_lossy(&raw_buf[..hend]);
    let first = req_hdr.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");

    match (method, path) {
        ("GET", "/sm-api/appliance/status") => {
            let st = query_status_fast();
            let body = serde_json::to_string(&st).unwrap_or_else(|_| "{}".into());
            write_http_json(&mut stream, "200 OK", &body);
        }
        ("POST", "/sm-api/appliance/mode") => {
            let body_end = (hend + content_len).min(raw_buf.len());
            let body_raw = String::from_utf8_lossy(&raw_buf[hend..body_end]);
            match serde_json::from_str::<ApiModeRequest>(body_raw.trim()) {
                Ok(cmd) => {
                    let res = if cmd.enabled {
                        enable_appliance_mode(cmd.headless)
                    } else {
                        disable_appliance_mode()
                    };
                    match res {
                        Ok(st) => {
                            on_change(&st);
                            let body = serde_json::to_string(&st).unwrap_or_else(|_| "{}".into());
                            write_http_json(&mut stream, "200 OK", &body);
                        }
                        Err(e) => {
                            let body = serde_json::json!({ "error": e }).to_string();
                            write_http_json(&mut stream, "500 Internal Server Error", &body);
                        }
                    }
                }
                Err(_) => {
                    write_http_json(
                        &mut stream,
                        "400 Bad Request",
                        r#"{"error":"expected JSON {\"enabled\":bool,\"headless\":bool}"}"#,
                    );
                }
            }
        }
        _ => {
            write_http_json(&mut stream, "404 Not Found", r#"{"error":"not_found"}"#);
        }
    }
}

/// Spawns a lightweight, tailnet-restricted HTTP server exposing:
/// - `GET /sm-api/appliance/status`
/// - `POST /sm-api/appliance/mode` with `{"enabled": true|false, "headless": false}`
pub fn spawn_tailnet_api_server<F>(
    port: u16,
    stop: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    on_change: F,
) where
    F: Fn(&ApplianceStatus) + Send + Sync + 'static,
{
    std::thread::Builder::new()
        .name("appliance-tailnet-api".into())
        .spawn(move || {
            let mut listener: Option<TcpListener> = None;
            while !stop.load(Ordering::Relaxed) {
                if !enabled.load(Ordering::Relaxed) {
                    if listener.take().is_some() {
                        crate::log_info!("AI Appliance Tailnet API stopped");
                    }
                    std::thread::sleep(Duration::from_millis(400));
                    continue;
                }

                if listener.is_none() {
                    match TcpListener::bind(("0.0.0.0", port)) {
                        Ok(l) => {
                            let _ = l.set_nonblocking(true);
                            crate::log_info!(
                                "AI Appliance Tailnet API listening on :{port} (loopback + Tailscale 100.64.0.0/10 only)"
                            );
                            listener = Some(l);
                        }
                        Err(e) => {
                            crate::log_info!("AI Appliance Tailnet API bind :{port} failed: {e}");
                            std::thread::sleep(Duration::from_secs(5));
                            continue;
                        }
                    }
                }

                if let Some(ref l) = listener {
                    match l.accept() {
                        Ok((stream, _)) => handle_api_client(stream, &on_change),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(80));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn target_services_never_overlap_protected_services() {
        for svc in TARGET_SERVICES {
            assert!(
                !PROTECTED_SERVICES
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(svc)),
                "Service {svc} must never be in both TARGET_SERVICES and PROTECTED_SERVICES"
            );
        }
    }

    #[test]
    fn tailnet_ip_filter_allows_loopback_and_tailscale_only() {
        assert!(is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))));
        assert!(is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(100, 101, 42, 7))));
        assert!(is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(100, 127, 255, 254))));
        assert!(is_allowed_tailnet_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_allowed_tailnet_ip(IpAddr::V6(
            "fd7a:115c:a1e0::1".parse().unwrap()
        )));

        // Must reject LAN and public WAN IPs
        assert!(!is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))));
        assert!(!is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))));
        assert!(!is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255))));
        assert!(!is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1))));
        assert!(!is_allowed_tailnet_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    }

    #[test]
    fn appliance_state_json_roundtrip() {
        let st = ApplianceSavedState {
            active: true,
            headless: true,
            activated_at: "2026-12-28T02:30:00-08:00".into(),
            prev_scheme_guid: Some("381b4222-f694-41f0-9685-ff5bb260df2e".into()),
            prev_ac_standby_sec: Some(1800),
            prev_ac_hibernate_sec: Some(0),
            prev_ac_disk_sec: Some(1200),
            prev_ac_video_sec: Some(300),
            prev_ac_aspm: Some(2),
            stopped_services: vec!["WSearch".into(), "SysMain".into()],
            stopped_processes: vec!["WorkloadsSessionHost.exe".into()],
            explorer_stopped: true,
        };
        let json = serde_json::to_string(&st).unwrap();
        let back: ApplianceSavedState = serde_json::from_str(&json).unwrap();
        assert!(back.active && back.headless && back.explorer_stopped);
        assert_eq!(back.stopped_services, vec!["WSearch", "SysMain"]);
        assert!(parse_guid(back.prev_scheme_guid.as_deref().unwrap()).is_some());
    }
}
