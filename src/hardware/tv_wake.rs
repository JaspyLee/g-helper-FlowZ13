use crate::config::{TvWakeConfig, TvWakeMethod};
use crate::hardware::controllers::{self, ControllerRoster};
use crate::hardware::webos;
use chrono::{Local, Timelike};
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use std::io::Write;
use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_GetAttributes, HidD_GetHidGuid, HIDD_ATTRIBUTES,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT,
    WPARAM,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GetIpAddrTable, GetIpNetTable, MIB_IPADDRROW_XP, MIB_IPADDRTABLE, MIB_IPNETROW_LH,
    MIB_IPNETTABLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, POWERBROADCAST_SETTING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    RegisterClassW, TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, HWND_MESSAGE, MSG,
    PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_POWERSETTINGCHANGE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_POWERBROADCAST, WM_QUIT, WNDCLASSW,
};

/// Sony DualSense / DualSense Edge USB & Bluetooth HID IDs.
pub const SONY_VID: u16 = 0x054C;
pub const DUALSENSE_PID: u16 = 0x0CE6;
pub const DUALSENSE_EDGE_PID: u16 = 0x0DF2;

/// GUID_CONSOLE_DISPLAY_STATE: 6fe69556-704a-47a0-8f24-c28d936fda47
/// Value: 0 = Display Off, 1 = Display On, 2 = Display Dimmed.
const GUID_CONSOLE_DISPLAY_STATE: GUID =
    GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TvWakeTrigger {
    ScreenWake,
    SystemResume,
    DualSenseConnected,
    Manual,
}

impl TvWakeTrigger {
    pub fn label(self) -> &'static str {
        match self {
            TvWakeTrigger::ScreenWake => "Screen Wake",
            TvWakeTrigger::SystemResume => "System Resume",
            TvWakeTrigger::DualSenseConnected => "DualSense Connected",
            TvWakeTrigger::Manual => "Manual Test",
        }
    }
}

/// Checks if `(hour, minute)` falls inside the `[start, end)` quiet window.
/// Supports both same-day windows (e.g. 09:00–17:00) and overnight wrap-around windows (e.g. 23:00–08:00).
pub fn is_time_in_quiet_window(
    hour: u8,
    minute: u8,
    start_hour: u8,
    start_minute: u8,
    end_hour: u8,
    end_minute: u8,
) -> bool {
    let now_m = (hour.min(23) as u16) * 60 + (minute.min(59) as u16);
    let start_m = (start_hour.min(23) as u16) * 60 + (start_minute.min(59) as u16);
    let end_m = (end_hour.min(23) as u16) * 60 + (end_minute.min(59) as u16);

    if start_m == end_m {
        return false;
    }
    if start_m < end_m {
        now_m >= start_m && now_m < end_m
    } else {
        // Overnight window wrapping past midnight
        now_m >= start_m || now_m < end_m
    }
}

/// Returns `true` if local system time is currently inside the configured Wake Silencer window.
pub fn is_quiet_hours_active_now(cfg: &TvWakeConfig) -> bool {
    if !cfg.quiet_hours_enabled {
        return false;
    }
    let now = Local::now();
    is_time_in_quiet_window(
        now.hour() as u8,
        now.minute() as u8,
        cfg.quiet_start_hour,
        cfg.quiet_start_minute,
        cfg.quiet_end_hour,
        cfg.quiet_end_minute,
    )
}

/// Returns `true` if the given trigger should be suppressed by the Wake Silencer.
/// `TvWakeTrigger::Manual` is never silenced.
pub fn is_silenced(cfg: &TvWakeConfig, trigger: TvWakeTrigger) -> bool {
    if trigger == TvWakeTrigger::Manual {
        return false;
    }
    if trigger == TvWakeTrigger::DualSenseConnected && cfg.quiet_allow_dualsense {
        return false;
    }
    is_quiet_hours_active_now(cfg)
}

pub fn format_12h(hour: u8, minute: u8) -> String {
    let h = hour.min(23);
    let m = minute.min(59);
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{h12}:{m:02} {ampm}")
}

/// Parses a MAC address in `AA:BB:CC:DD:EE:FF`, `AA-BB-CC-DD-EE-FF`, or `AABBCCDDEEFF` format.
pub fn parse_mac(input: &str) -> Option<[u8; 6]> {
    let hex: String = input
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    if hex.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    for i in 0..6 {
        mac[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(mac)
}

/// Builds a standard 102-byte Wake-on-LAN magic packet (`6x 0xFF` + `16x MAC`).
pub fn build_wol_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0u8; 102];
    pkt[0..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&mac);
    }
    pkt
}

/// Enumerates active local IPv4 LAN interfaces as `(local_ip, subnet_broadcast)` pairs,
/// skipping loopback (`127.0.0.0/8`), link-local (`169.254.0.0/16`), and `/32` VPN tunnels
/// (such as Tailscale) so WoL packets always go out real LAN/Wi-Fi adapters.
pub fn local_lan_broadcasts() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let mut size = 0u32;
    let first = unsafe { GetIpAddrTable(None, &mut size, false) };
    if first != ERROR_INSUFFICIENT_BUFFER.0 && first != 0 {
        return Vec::new();
    }
    if size < size_of::<MIB_IPADDRTABLE>() as u32 {
        return Vec::new();
    }

    let mut buf = vec![0u8; size as usize];
    let table_ptr = buf.as_mut_ptr() as *mut MIB_IPADDRTABLE;
    let res = unsafe { GetIpAddrTable(Some(table_ptr), &mut size, false) };
    if res != 0 {
        return Vec::new();
    }

    let count = unsafe { (*table_ptr).dwNumEntries as usize };
    let rows_ptr = unsafe { std::ptr::addr_of!((*table_ptr).table) as *const MIB_IPADDRROW_XP };

    let mut out = Vec::new();
    for i in 0..count {
        let row = unsafe { *rows_ptr.add(i) };
        // Win32 MIB_IPADDRROW stores IPv4 addresses in network byte order (big-endian in u32 memory)
        let ip = Ipv4Addr::from(u32::from_be(row.dwAddr));
        let mask = Ipv4Addr::from(u32::from_be(row.dwMask));

        if ip.is_unspecified() || ip.is_loopback() || ip.is_link_local() {
            continue;
        }
        let mask_u32 = u32::from(mask);
        // Skip /32 point-to-point VPN interfaces (e.g. Tailscale 255.255.255.255) and /0
        if mask_u32 == 0 || mask_u32 == u32::MAX {
            continue;
        }

        let bcast = Ipv4Addr::from((u32::from(ip) & mask_u32) | !mask_u32);
        out.push((ip, bcast));
    }
    out
}

/// Looks up the IPv4 address matching `mac_str` in Windows' ARP table (`GetIpNetTable`).
pub fn find_ip_by_mac(mac_str: &str) -> Option<String> {
    let target_mac = parse_mac(mac_str)?;
    let mut size = 0u32;
    let first = unsafe { GetIpNetTable(None, &mut size, false) };
    if first != ERROR_INSUFFICIENT_BUFFER.0 && first != 0 {
        return None;
    }
    if size < size_of::<MIB_IPNETTABLE>() as u32 {
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    let table_ptr = buf.as_mut_ptr() as *mut MIB_IPNETTABLE;
    if unsafe { GetIpNetTable(Some(table_ptr), &mut size, false) } != 0 {
        return None;
    }

    let count = unsafe { (*table_ptr).dwNumEntries as usize };
    let rows_ptr = unsafe { std::ptr::addr_of!((*table_ptr).table) as *const MIB_IPNETROW_LH };

    for i in 0..count {
        let row = unsafe { *rows_ptr.add(i) };
        if row.dwPhysAddrLen == 6 && row.bPhysAddr[0..6] == target_mac {
            let ip = Ipv4Addr::from(u32::from_be(row.dwAddr));
            if !ip.is_unspecified() && !ip.is_loopback() {
                return Some(ip.to_string());
            }
        }
    }
    None
}

/// Sends a burst of Wake-on-LAN magic packets bound directly to every active physical LAN
/// interface (both exact subnet broadcast and `255.255.255.255` on ports 9 & 7), plus any
/// explicitly configured custom broadcast/TV IP.
pub fn send_wol(mac_str: &str, custom_target: &str) -> Result<String, String> {
    let mac = parse_mac(mac_str)
        .ok_or_else(|| "Invalid MAC address (expected AA:BB:CC:DD:EE:FF)".to_string())?;
    let pkt = build_wol_packet(mac);

    let interfaces = local_lan_broadcasts();
    let custom = custom_target.trim();
    let custom_addr: Option<String> =
        if !custom.is_empty() && custom != "255.255.255.255" && !custom.eq_ignore_ascii_case("auto")
        {
            Some(if custom.contains(':') {
                custom.to_string()
            } else {
                format!("{custom}:9")
            })
        } else {
            None
        };

    let mut sent_targets: Vec<String> = Vec::new();
    let mut last_err: Option<String> = None;

    for attempt in 0..4 {
        if interfaces.is_empty() {
            match UdpSocket::bind("0.0.0.0:0") {
                Ok(sock) => {
                    let _ = sock.set_broadcast(true);
                    let dest = custom_addr.as_deref().unwrap_or("255.255.255.255:9");
                    match sock.send_to(&pkt, dest) {
                        Ok(_) => {
                            if attempt == 0 {
                                sent_targets.push(dest.to_string());
                            }
                        }
                        Err(e) => last_err = Some(format!("WoL send failed ({dest}): {e}")),
                    }
                }
                Err(e) => last_err = Some(format!("UDP bind failed: {e}")),
            }
        } else {
            for &(local_ip, subnet_bcast) in &interfaces {
                let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(local_ip, 0)) else {
                    continue;
                };
                let _ = sock.set_broadcast(true);

                // Send to exact subnet broadcast on port 9 & port 7, plus 255.255.255.255:9
                let mut dests = vec![
                    SocketAddrV4::new(subnet_bcast, 9),
                    SocketAddrV4::new(subnet_bcast, 7),
                    SocketAddrV4::new(Ipv4Addr::BROADCAST, 9),
                ];
                if let Some(ref c) = custom_addr {
                    if let Ok(parsed) = c.parse::<SocketAddrV4>() {
                        if !dests.contains(&parsed) {
                            dests.push(parsed);
                        }
                    }
                }

                for dest in dests {
                    match sock.send_to(&pkt, dest) {
                        Ok(_) => {
                            if attempt == 0 && dest.port() == 9 && dest.ip() == &subnet_bcast {
                                sent_targets.push(format!("{local_ip} -> {subnet_bcast}"));
                            }
                        }
                        Err(e) => last_err = Some(format!("WoL send failed ({dest}): {e}")),
                    }
                }
            }
        }

        if attempt < 3 {
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    if sent_targets.is_empty() {
        return Err(last_err.unwrap_or_else(|| "No active LAN interfaces found".into()));
    }

    let mac_fmt = format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );
    let route_summary = sent_targets.join(", ");
    crate::log_info!("TV Wake (WoL): sent 4x magic packet to {mac_fmt} via [{route_summary}]");
    Ok(format!("WoL -> {mac_fmt} ({route_summary})"))
}

/// Resolves `cec-client.exe` from custom path, PATH, or standard Pulse-Eight install folders.
pub fn resolve_cec_client(custom_path: &str) -> Option<PathBuf> {
    let trimmed = custom_path.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.exists() {
            return Some(p);
        }
    }

    let candidates = [
        r"C:\Program Files (x86)\Pulse-Eight\USB-CEC Adapter\cec-client.exe",
        r"C:\Program Files\Pulse-Eight\USB-CEC Adapter\cec-client.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }

    // Check PATH
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join("cec-client.exe");
            if p.exists() {
                return Some(p);
            }
        }
    }

    None
}

/// Builds the stdin command script for Pulse-Eight `cec-client -s -d 1`.
/// - `on 0` powers on the TV (logical address 0).
/// - When `set_active_source` is true and `hdmi_port` is `1..=4`, sends HDMI-CEC Active Source
///   (`0x82`) with physical address `<port>.0.0.0` (e.g. HDMI 4 -> `tx 4F:82:40:00`).
/// - When `hdmi_port == 0`, sends `as` (Active Source for the adapter's detected port).
pub fn build_cec_commands(set_active_source: bool, hdmi_port: u8) -> String {
    let mut script = String::from("on 0\n");
    if set_active_source {
        if (1..=4).contains(&hdmi_port) {
            script.push_str(&format!("tx 4F:82:{hdmi_port}0:00\n"));
        } else {
            script.push_str("as\n");
        }
    }
    script
}

/// Sends HDMI-CEC `on 0` and optional input switch (e.g. HDMI 4 -> `tx 4F:82:40:00`)
/// via Pulse-Eight `cec-client.exe`.
pub fn send_cec_wake(
    custom_path: &str,
    set_active_source: bool,
    hdmi_port: u8,
) -> Result<String, String> {
    let exe = resolve_cec_client(custom_path).ok_or_else(|| {
        "cec-client.exe not found (install Pulse-Eight libCEC or set path)".to_string()
    })?;

    let script = build_cec_commands(set_active_source, hdmi_port);

    let mut child = Command::new(&exe)
        .args(["-s", "-d", "1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed to launch cec-client: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script.as_bytes());
    }

    let status = child
        .wait()
        .map_err(|e| format!("cec-client wait failed: {e}"))?;

    if status.success() {
        let desc = if set_active_source && (1..=4).contains(&hdmi_port) {
            format!("HDMI-CEC wake + HDMI {hdmi_port}")
        } else if set_active_source {
            "HDMI-CEC wake + Active Source".to_string()
        } else {
            "HDMI-CEC wake".to_string()
        };
        crate::log_info!(
            "TV Wake (CEC): sent [{}] via {}",
            script.trim().replace('\n', "; "),
            exe.display()
        );
        Ok(desc)
    } else {
        Err(format!("cec-client exited with status {status}"))
    }
}

/// Executes the configured wake method(s) (WoL, HDMI-CEC, or Both) and returns a summary.
pub fn execute_tv_wake(cfg: &TvWakeConfig, trigger: TvWakeTrigger) -> Result<String, String> {
    crate::log_info!(
        "LG C1 Wake triggered by {} (method={:?})",
        trigger.label(),
        cfg.method
    );

    let mut successes = Vec::new();
    let mut errors = Vec::new();

    match cfg.method {
        TvWakeMethod::WakeOnLan => match send_wol(&cfg.mac_address, &cfg.broadcast_ip) {
            Ok(s) => successes.push(s),
            Err(e) => errors.push(e),
        },
        TvWakeMethod::HdmiCec => {
            match send_cec_wake(&cfg.cec_client_path, cfg.cec_active_source, cfg.cec_hdmi_port) {
                Ok(s) => successes.push(s),
                Err(e) => errors.push(e),
            }
        }
        TvWakeMethod::Both => {
            if !cfg.mac_address.trim().is_empty() {
                match send_wol(&cfg.mac_address, &cfg.broadcast_ip) {
                    Ok(s) => successes.push(s),
                    Err(e) => errors.push(e),
                }
            }
            if resolve_cec_client(&cfg.cec_client_path).is_some() {
                match send_cec_wake(&cfg.cec_client_path, cfg.cec_active_source, cfg.cec_hdmi_port)
                {
                    Ok(s) => successes.push(s),
                    Err(e) => errors.push(e),
                }
            }
            if successes.is_empty() && errors.is_empty() {
                errors.push(
                    "Set LG C1 MAC address (WoL) or install Pulse-Eight cec-client (CEC)".into(),
                );
            }
        }
    }

    if !successes.is_empty() {
        // After waking via WoL/CEC, optionally switch input over LAN via LG webOS SSAP (HDMI 1–4)
        if cfg.webos_enabled && cfg.cec_active_source {
            let port = if (1..=4).contains(&cfg.cec_hdmi_port) {
                cfg.cec_hdmi_port
            } else {
                4
            };
            let tv_ip = if !cfg.tv_ip.trim().is_empty() {
                Some(cfg.tv_ip.trim().to_string())
            } else {
                find_ip_by_mac(&cfg.mac_address)
            };

            match (tv_ip, cfg.webos_client_key.trim().is_empty()) {
                (Some(ip), false) => {
                    match webos::switch_to_hdmi(&ip, &cfg.webos_client_key, port, true) {
                        Ok(s) => successes.push(s),
                        Err(e) => {
                            crate::log_info!("TV Wake (webOS HDMI {port}): {e}");
                            successes.push(format!("webOS pending ({e})"));
                        }
                    }
                }
                (Some(_), true) => {
                    crate::log_info!(
                        "TV Wake (webOS): skipped HDMI {port} switch (not paired yet)"
                    );
                }
                (None, _) => {
                    crate::log_info!(
                        "TV Wake (webOS): skipped HDMI {port} switch (LG C1 IP not set/found in ARP)"
                    );
                }
            }
        }
        Ok(successes.join(" + "))
    } else {
        let msg = errors.join(" | ");
        crate::log_info!("TV Wake failed: {msg}");
        Err(msg)
    }
}

/// Returns `true` if a Sony DualSense (`0x0CE6`) or DualSense Edge (`0x0DF2`) is currently
/// connected over USB or Bluetooth.
pub fn is_dualsense_connected() -> bool {
    let hid_guid: GUID = unsafe { HidD_GetHidGuid() };
    let Ok(dev_info) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }) else {
        return false;
    };

    let mut found = false;
    let mut idx = 0u32;

    loop {
        let mut iface_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut iface_data) }
            .is_err()
        {
            break;
        }
        idx += 1;

        let mut req_size = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut req_size),
                None,
            )
        };
        if req_size < 8 {
            continue;
        }

        let mut detail_buf = vec![0u8; req_size as usize];
        let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe {
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }

        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                req_size,
                None,
                None,
            )
        }
        .is_err()
        {
            continue;
        }

        let path_bytes = &detail_buf[4..];
        let mut path_w: Vec<u16> = path_bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        path_w.push(0);

        // Fast path: check USB ("vid_054c") or Bluetooth ("0002054c") substring before opening handle
        let path_lower = String::from_utf16_lossy(&path_w).to_ascii_lowercase();
        if !path_lower.contains("054c") {
            continue;
        }

        // Verify exact VID/PID via HidD_GetAttributes with 0 access (zero exclusive-lock conflict)
        let h = unsafe {
            CreateFileW(
                PCWSTR(path_w.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        if let Ok(h) = h {
            if h != INVALID_HANDLE_VALUE && !h.is_invalid() {
                let mut attrs = HIDD_ATTRIBUTES {
                    Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                    ..Default::default()
                };
                if unsafe { HidD_GetAttributes(h, &mut attrs) }
                    && attrs.VendorID == SONY_VID
                    && (attrs.ProductID == DUALSENSE_PID || attrs.ProductID == DUALSENSE_EDGE_PID)
                {
                    found = true;
                }
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        } else if path_lower.contains("0ce6") || path_lower.contains("0df2") {
            found = true;
        }

        if found {
            break;
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    found
}

// ---- Win32 Screen Wake & Resume Listener (Message-Only Window Thread) ----

static POWER_EVENT_TX: OnceLock<Sender<TvWakeTrigger>> = OnceLock::new();
/// Last observed console display state: 0=Off, 1=On, 2=Dimmed, u32::MAX=Unknown
static LAST_DISPLAY_STATE: AtomicU32 = AtomicU32::new(u32::MAX);

unsafe extern "system" fn power_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_POWERBROADCAST {
        let event = wparam.0 as u32;
        if event == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
            let setting = unsafe { &*(lparam.0 as *const POWERBROADCAST_SETTING) };
            if setting.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && setting.DataLength >= 4 {
                let data_ptr = setting.Data.as_ptr() as *const u32;
                let new_state = unsafe { data_ptr.read_unaligned() };
                let prev = LAST_DISPLAY_STATE.swap(new_state, Ordering::SeqCst);
                crate::log_info!("Display power state: {prev} -> {new_state}");
                // Fire ScreenWake when transitioning from Off (0) -> On (1)
                if prev == 0 && new_state == 1 {
                    if let Some(tx) = POWER_EVENT_TX.get() {
                        let _ = tx.send(TvWakeTrigger::ScreenWake);
                    }
                }
            }
        } else if event == PBT_APMRESUMEAUTOMATIC || event == PBT_APMRESUMESUSPEND {
            crate::log_info!("System resumed from standby");
            if let Some(tx) = POWER_EVENT_TX.get() {
                let _ = tx.send(TvWakeTrigger::SystemResume);
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Spawns the screen-wake/resume Win32 power listener AND unified 8-slot controller watcher
/// (tracking DualSense, Xbox, Switch, and generic gamepads; max 7 BT + any wired USB).
pub fn spawn_tv_watchers(
    tx: Sender<TvWakeTrigger>,
    dualsense_state: Arc<AtomicBool>,
    controller_roster: Arc<Mutex<ControllerRoster>>,
    stop: Arc<AtomicBool>,
) {
    let _ = POWER_EVENT_TX.set(tx.clone());

    // 1. Win32 Power Broadcast Watcher Thread (Screen Wake + Resume)
    let stop_pwr = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("tv-screen-wake-watcher".into())
        .spawn(move || unsafe {
            let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let class_name = w!("GHelperZ13PowerWatcher");

            let wc = WNDCLASSW {
                lpfnWndProc: Some(power_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("GHelperZ13PowerWatcher"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst.into()),
                None,
            ) else {
                crate::log_info!("Failed to create power watcher message window");
                return;
            };

            let reg = RegisterPowerSettingNotification(
                HANDLE(hwnd.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            );
            crate::log_info!(
                "Screen-wake watcher active (GUID_CONSOLE_DISPLAY_STATE={})",
                reg.is_ok()
            );

            // Spawn tiny stopper to post WM_QUIT if app shuts down
            let hwnd_raw = hwnd.0 as isize;
            let stop_check = Arc::clone(&stop_pwr);
            std::thread::spawn(move || {
                while !stop_check.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(500));
                }
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut core::ffi::c_void)),
                    WM_QUIT,
                    WPARAM(0),
                    LPARAM(0),
                );
            });

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, Some(hwnd), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }

            if let Ok(hnotify) = reg {
                let _ = UnregisterPowerSettingNotification(hnotify);
            }
            let _ = DestroyWindow(hwnd);
        })
        .ok();

    // 2. Unified 8-Slot Controller Connection Watcher Thread (max 7 BT + any wired USB)
    std::thread::Builder::new()
        .name("tv-controller-watcher".into())
        .spawn(move || {
            let initial = controllers::scan_controllers();
            let mut prev_ds = initial.has_dualsense() || is_dualsense_connected();
            dualsense_state.store(prev_ds, Ordering::Relaxed);
            crate::log_info!(
                "Controller watcher active ({}/8 slots: BT {}/7, USB {}, DualSense={})",
                initial.total_count(),
                initial.bt_count(),
                initial.usb_count(),
                prev_ds
            );
            *controller_roster.lock() = initial;

            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1200));

                let roster = controllers::scan_controllers();
                let ds = roster.has_dualsense() || is_dualsense_connected();
                dualsense_state.store(ds, Ordering::Relaxed);
                *controller_roster.lock() = roster;

                if ds && !prev_ds {
                    crate::log_info!("DualSense controller connected (VID 054C)");
                    let _ = tx.send(TvWakeTrigger::DualSenseConnected);
                } else if !ds && prev_ds {
                    crate::log_info!("DualSense controller disconnected");
                }
                prev_ds = ds;
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mac_formats() {
        assert_eq!(
            parse_mac("aa:bb:cc:dd:ee:ff"),
            Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF])
        );
        assert_eq!(
            parse_mac("11-22-33-44-55-66"),
            Some([0x11, 0x22, 0x33, 0x44, 0x55, 0x66])
        );
        assert_eq!(parse_mac("not-a-mac"), None);
    }

    #[test]
    fn wol_magic_packet_layout() {
        let mac = [0xDE, 0xAD, 0xBE, 0xEF, 0x12, 0x34];
        let pkt = build_wol_packet(mac);
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[0..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..6 + (i + 1) * 6], &mac);
        }
    }

    #[test]
    fn quiet_window_overnight_and_same_day() {
        // Overnight: 23:00 -> 08:00
        assert!(is_time_in_quiet_window(23, 0, 23, 0, 8, 0));
        assert!(is_time_in_quiet_window(2, 30, 23, 0, 8, 0));
        assert!(is_time_in_quiet_window(7, 59, 23, 0, 8, 0));
        assert!(!is_time_in_quiet_window(8, 0, 23, 0, 8, 0));
        assert!(!is_time_in_quiet_window(22, 59, 23, 0, 8, 0));

        // Same-day: 09:30 -> 17:15
        assert!(is_time_in_quiet_window(9, 30, 9, 30, 17, 15));
        assert!(is_time_in_quiet_window(12, 0, 9, 30, 17, 15));
        assert!(!is_time_in_quiet_window(9, 29, 9, 30, 17, 15));
        assert!(!is_time_in_quiet_window(17, 15, 9, 30, 17, 15));

        // Equal bounds: inactive
        assert!(!is_time_in_quiet_window(10, 0, 10, 0, 10, 0));
    }

    #[test]
    fn cec_hdmi4_command_format() {
        assert_eq!(build_cec_commands(true, 4), "on 0\ntx 4F:82:40:00\n");
        assert_eq!(build_cec_commands(true, 1), "on 0\ntx 4F:82:10:00\n");
        assert_eq!(build_cec_commands(true, 0), "on 0\nas\n");
        assert_eq!(build_cec_commands(false, 4), "on 0\n");
    }
}
