use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Services::{
    ChangeServiceConfigW, CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW,
    QueryServiceStatus, StartServiceW, SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT,
    SERVICE_AUTO_START, SERVICE_CHANGE_CONFIG, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START,
    SERVICE_DISABLED, SERVICE_NO_CHANGE, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
    SERVICE_STATUS, SERVICE_STOP, SERVICE_STOPPED,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub const ASUS_SERVICES: &[&str] = &[
    "ArmouryCrateControlInterface",
    "ArmouryCrateProArtService",
    "AsHidService",
    "ASUSOptimization",
    "AsusAppService",
    "ASUSLinkNear",
    "ASUSLinkRemote",
    "ASUSSoftwareManager",
    "ASUSLiveUpdateAgent",
    "ASUSSwitch",
    "ASUSSystemAnalysis",
    "ASUSSystemDiagnosis",
    "ASUSXGMobileService",
    "AsusCertService",
];

pub const ARMOURY_SERVICES: &[&str] = &[
    "ArmouryCrateSEService",
    "ArmouryCrateService",
    "LightingService",
];

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ServiceInfo {
    pub name: &'static str,
    pub installed: bool,
    pub running: bool,
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

pub fn relaunch_as_admin() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let verb = to_wide("runas");
    let file = to_wide(&exe.to_string_lossy());
    let params = to_wide("--relaunch");
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    ret.0 as usize > 32
}

pub fn query_asus_services(include_armoury: bool) -> Vec<ServiceInfo> {
    let mut results = Vec::new();
    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) };
    let Ok(scm) = scm else {
        return results;
    };

    let mut list: Vec<&'static str> = ASUS_SERVICES.to_vec();
    if include_armoury {
        list.extend_from_slice(ARMOURY_SERVICES);
    }

    for name in list {
        let wname = to_wide(name);
        let svc = unsafe { OpenServiceW(scm, PCWSTR(wname.as_ptr()), SERVICE_QUERY_STATUS) };
        match svc {
            Ok(h) => {
                let mut status = SERVICE_STATUS::default();
                let running = unsafe { QueryServiceStatus(h, &mut status).is_ok() }
                    && status.dwCurrentState == SERVICE_RUNNING;
                unsafe {
                    let _ = CloseServiceHandle(h);
                }
                results.push(ServiceInfo {
                    name,
                    installed: true,
                    running,
                });
            }
            Err(_) => {
                results.push(ServiceInfo {
                    name,
                    installed: false,
                    running: false,
                });
            }
        }
    }

    unsafe {
        let _ = CloseServiceHandle(scm);
    }
    results
}

pub fn stop_all_asus_services(include_armoury: bool) -> Result<usize, String> {
    if !is_elevated() {
        return Err("Administrator privileges required to stop/disable ASUS services.".into());
    }

    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
        .map_err(|e| format!("OpenSCManager failed: {e}"))?;

    let mut list: Vec<(&'static str, bool)> = ASUS_SERVICES.iter().map(|&s| (s, false)).collect();
    if include_armoury {
        list.extend(ARMOURY_SERVICES.iter().map(|&s| (s, true)));
    }

    let mut stopped = 0usize;
    for (name, manual_only) in list {
        let wname = to_wide(name);
        let svc = unsafe {
            OpenServiceW(
                scm,
                PCWSTR(wname.as_ptr()),
                SERVICE_STOP | SERVICE_CHANGE_CONFIG | SERVICE_QUERY_STATUS,
            )
        };
        if let Ok(h) = svc {
            let mut status = SERVICE_STATUS::default();
            if unsafe { QueryServiceStatus(h, &mut status).is_ok() }
                && status.dwCurrentState != SERVICE_STOPPED
            {
                let mut out = SERVICE_STATUS::default();
                let _ = unsafe { ControlService(h, SERVICE_CONTROL_STOP, &mut out) };
                stopped += 1;
            }
            let start_type = if manual_only {
                SERVICE_DEMAND_START
            } else {
                SERVICE_DISABLED
            };
            let _ = unsafe {
                ChangeServiceConfigW(
                    h,
                    windows::Win32::System::Services::ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                    start_type,
                    windows::Win32::System::Services::SERVICE_ERROR(SERVICE_NO_CHANGE),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
            };
            unsafe {
                let _ = CloseServiceHandle(h);
            }
        }
    }

    unsafe {
        let _ = CloseServiceHandle(scm);
    }
    crate::log_info!("Stopped/disabled {stopped} ASUS service(s)");
    Ok(stopped)
}

pub fn start_all_asus_services(include_armoury: bool) -> Result<usize, String> {
    if !is_elevated() {
        return Err("Administrator privileges required to start ASUS services.".into());
    }

    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
        .map_err(|e| format!("OpenSCManager failed: {e}"))?;

    let mut list: Vec<&'static str> = ASUS_SERVICES.to_vec();
    if include_armoury {
        list.extend_from_slice(ARMOURY_SERVICES);
    }

    let mut started = 0usize;
    for name in list {
        let wname = to_wide(name);
        let svc = unsafe {
            OpenServiceW(
                scm,
                PCWSTR(wname.as_ptr()),
                SERVICE_START | SERVICE_CHANGE_CONFIG,
            )
        };
        if let Ok(h) = svc {
            let _ = unsafe {
                ChangeServiceConfigW(
                    h,
                    windows::Win32::System::Services::ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                    SERVICE_AUTO_START,
                    windows::Win32::System::Services::SERVICE_ERROR(SERVICE_NO_CHANGE),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
            };
            if unsafe { StartServiceW(h, None).is_ok() } {
                started += 1;
            }
            unsafe {
                let _ = CloseServiceHandle(h);
            }
        }
    }

    unsafe {
        let _ = CloseServiceHandle(scm);
    }
    crate::log_info!("Started/re-enabled {started} ASUS service(s)");
    Ok(started)
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
