use std::ffi::OsStr;
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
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
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STARTUP_TASK_NAME: &str = "GHelperX3D";
const RUN_REG_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "GHelperX3D";

pub const ASUS_SERVICES: &[&str] = &[
    "AsusFanControlService",
    "AsSysCtrlService",
    "asComSvc",
    "AsusCertService",
    "AsusROGLSLService",
    "AsusUpdateCheck",
    "asus",
    "asusm",
    "ArmouryCrateControlInterface",
    "ASUSOptimization",
    "AsusAppService",
    "ASUSSoftwareManager",
    "ASUSLiveUpdateAgent",
    "ASUSSystemAnalysis",
    "ASUSSystemDiagnosis",
];

pub const ARMOURY_SERVICES: &[&str] = &[
    "ArmouryCrateService",
    "ArmouryCrateSEService",
    "LightingService",
];

pub const ASUS_SCHEDULED_TASKS: &[&str] = &[
    r"\ASUS\ASUS DIPAwayMode",
    r"\ASUS\ASUS AISuiteIII",
    r"\ASUS\GpuFanHelper",
    r"\ASUS\ArmourySocketServer",
    r"\ASUS\AcPowerNotification",
    r"\ASUS\P508PowerAgent_sdk",
];

const ASUS_HELPER_PROCESSES: &[&str] = &[
    "DipAwayMode.exe",
    "GpuFanHelper.exe",
    "AISuite3.exe",
];

fn set_asus_scheduled_tasks_enabled(enable: bool) -> usize {
    let flag = if enable { "/ENABLE" } else { "/DISABLE" };
    let mut changed = 0usize;
    for task in ASUS_SCHEDULED_TASKS {
        if let Ok(out) = Command::new("schtasks")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/Change", "/TN", task, flag])
            .output()
        {
            if out.status.success() {
                changed += 1;
            }
        }
    }
    if !enable {
        for proc_name in ASUS_HELPER_PROCESSES {
            let _ = Command::new("taskkill")
                .creation_flags(CREATE_NO_WINDOW)
                .args(["/F", "/IM", proc_name])
                .output();
        }
    }
    changed
}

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
    crate::log_info!("Relaunching as Administrator: {}", exe.display());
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
    let disabled_tasks = set_asus_scheduled_tasks_enabled(false);
    crate::log_info!(
        "Stopped/disabled {stopped} ASUS service(s) and {disabled_tasks} scheduled task(s)"
    );
    Ok(stopped + disabled_tasks)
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
    let enabled_tasks = set_asus_scheduled_tasks_enabled(true);
    crate::log_info!(
        "Started/re-enabled {started} ASUS service(s) and {enabled_tasks} scheduled task(s)"
    );
    Ok(started)
}

// ---- Windows "Run at Startup" (Task Scheduler elevated logon task + HKCU\...\Run) ----

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Builds a Windows Task Scheduler 1.2 XML definition for logon startup (no battery cutoff,
/// no 72-hour timeout, single-instance guard, and `HighestAvailable` when registered as Admin).
pub fn build_startup_task_xml(exe_path: &str, elevated: bool) -> String {
    let cmd = xml_escape(exe_path);
    let work_dir = Path::new(exe_path)
        .parent()
        .map(|p| xml_escape(&p.to_string_lossy()))
        .unwrap_or_default();
    let run_level = if elevated {
        "HighestAvailable"
    } else {
        "LeastPrivilege"
    };
    let wd_tag = if work_dir.is_empty() {
        String::new()
    } else {
        format!("\n      <WorkingDirectory>{work_dir}</WorkingDirectory>")
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>G-Helper X3D Auto Start</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <Delay>PT1S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>{run_level}</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{cmd}</Command>{wd_tag}
    </Exec>
  </Actions>
</Task>
"#
    )
}

fn has_reg_run_entry() -> bool {
    let sub_w = to_wide(RUN_REG_PATH);
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey) }
        .is_err()
    {
        return false;
    }
    let val_w = to_wide(RUN_VALUE_NAME);
    let exists = unsafe {
        RegQueryValueExW(hkey, PCWSTR(val_w.as_ptr()), None, None, None, None)
    }
    .is_ok();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    exists
}

fn set_reg_run_entry(exe_path: &str) -> Result<(), String> {
    let sub_w = to_wide(RUN_REG_PATH);
    let mut hkey = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    }
    .ok()
    .map_err(|e| format!("Failed to open HKCU Run registry key: {e}"))?;

    let val_w = to_wide(RUN_VALUE_NAME);
    let data_w = to_wide(&format!("\"{exe_path}\""));
    let data_bytes: Vec<u8> = data_w.iter().flat_map(|w| w.to_le_bytes()).collect();
    let res = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            Some(0),
            REG_SZ,
            Some(&data_bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res.ok()
        .map_err(|e| format!("Failed to write HKCU Run registry value: {e}"))
}

fn remove_reg_run_entry() {
    let sub_w = to_wide(RUN_REG_PATH);
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    }
    .is_ok()
    {
        let val_w = to_wide(RUN_VALUE_NAME);
        let _ = unsafe { RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr())) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
    }
}

fn has_scheduled_startup_task() -> bool {
    Command::new("schtasks.exe")
        .args(["/Query", "/TN", STARTUP_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn create_scheduled_startup_task(exe_path: &str, elevated: bool) -> Result<(), String> {
    let xml = build_startup_task_xml(exe_path, elevated);
    // Task Scheduler XML expects UTF-16LE with BOM
    let mut utf16_bytes = Vec::with_capacity(2 + xml.len() * 2);
    utf16_bytes.extend_from_slice(&[0xFF, 0xFE]);
    for u in xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }

    let tmp_path = std::env::temp_dir().join("ghelper_x3d_startup.xml");
    fs::write(&tmp_path, &utf16_bytes)
        .map_err(|e| format!("Failed to write startup task XML: {e}"))?;

    let out = Command::new("schtasks.exe")
        .args([
            "/Create",
            "/F",
            "/TN",
            STARTUP_TASK_NAME,
            "/XML",
            &tmp_path.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let _ = fs::remove_file(&tmp_path);

    let out = out.map_err(|e| format!("Failed to launch schtasks.exe: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        Err(format!(
            "schtasks /Create failed: {} {}",
            stderr.trim(),
            stdout.trim()
        ))
    }
}

fn delete_scheduled_startup_task() -> Result<(), String> {
    if !has_scheduled_startup_task() {
        return Ok(());
    }
    let out = Command::new("schtasks.exe")
        .args(["/Delete", "/F", "/TN", STARTUP_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to launch schtasks.exe: {e}"))?;
    if out.status.success() {
        return Ok(());
    }

    // If the task was previously created with HighestAvailable while elevated, prompt via UAC
    let verb = to_wide("runas");
    let file = to_wide("schtasks.exe");
    let params = to_wide(&format!("/Delete /F /TN \"{STARTUP_TASK_NAME}\""));
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    if ret.0 as usize > 32 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        Ok(())
    } else {
        Err("Administrator permission required to remove elevated startup task".into())
    }
}

/// Checks whether G-Helper Z13 is registered to launch at Windows logon (either via Task Scheduler
/// or `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`).
pub fn is_run_at_startup_enabled() -> bool {
    has_reg_run_entry() || has_scheduled_startup_task()
}

/// Enables or disables launching G-Helper Z13 automatically at Windows startup.
/// - When elevated: registers a UAC-free `HighestAvailable` logon task in Windows Task Scheduler.
/// - When standard user: registers in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_run_at_startup(enable: bool) -> Result<String, String> {
    if enable {
        let exe = std::env::current_exe()
            .map_err(|e| format!("Could not locate current executable: {e}"))?;
        let exe_str = exe.to_string_lossy().to_string();

        if is_elevated() {
            create_scheduled_startup_task(&exe_str, true)?;
            remove_reg_run_entry();
            crate::log_info!("Run at Startup enabled via Task Scheduler (Admin): {exe_str}");
            Ok("Run at Startup enabled (elevated logon task)".into())
        } else {
            set_reg_run_entry(&exe_str)?;
            crate::log_info!("Run at Startup enabled via HKCU Run: {exe_str}");
            Ok("Run at Startup enabled".into())
        }
    } else {
        remove_reg_run_entry();
        delete_scheduled_startup_task()?;
        crate::log_info!("Run at Startup disabled");
        Ok("Run at Startup disabled".into())
    }
}

/// If Run at Startup is enabled and we are now running elevated, upgrades a standard `HKCU\Run`
/// entry to the UAC-free elevated Task Scheduler logon task and keeps the `.exe` path current.
pub fn sync_startup_if_enabled() -> bool {
    let has_reg = has_reg_run_entry();
    let has_task = has_scheduled_startup_task();
    if !has_reg && !has_task {
        return false;
    }
    if is_elevated() && has_reg {
        if let Ok(exe) = std::env::current_exe() {
            if create_scheduled_startup_task(&exe.to_string_lossy(), true).is_ok() {
                remove_reg_run_entry();
                crate::log_info!("Upgraded Run at Startup to elevated Task Scheduler task");
            }
        }
    }
    true
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_task_xml_escapes_and_sets_run_level() {
        let xml_admin = build_startup_task_xml(r"D:\G-Helper & Tools\g-helper-z13.exe", true);
        assert!(xml_admin.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml_admin.contains("<Command>D:\\G-Helper &amp; Tools\\g-helper-z13.exe</Command>"));
        assert!(xml_admin.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml_admin.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));

        let xml_user = build_startup_task_xml(r"D:\G-Helper\g-helper-z13.exe", false);
        assert!(xml_user.contains("<RunLevel>LeastPrivilege</RunLevel>"));
    }

    #[test]
    fn asus_scheduled_tasks_cover_dipawaymode_and_ai_suite() {
        assert!(ASUS_SCHEDULED_TASKS.contains(&r"\ASUS\ASUS DIPAwayMode"));
        assert!(ASUS_SCHEDULED_TASKS.contains(&r"\ASUS\ASUS AISuiteIII"));
        assert!(ASUS_SCHEDULED_TASKS.contains(&r"\ASUS\GpuFanHelper"));
    }
}
