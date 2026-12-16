//! Native ASUS BIOS, Firmware & Driver Updates checker modeled on G-Helper's `UpdatesController`.
//!
//! - Queries ASUS's official support JSON endpoints (`GetPDBIOS` & `GetPDDrivers`) over HTTPS via
//!   native Windows `WinHTTP` (no external HTTP crates needed).
//! - Inventories installed PnP device drivers (`cfgmgr32` `CM_Get_Device_ID_ListW` +
//!   `DEVPKEY_Device_HardwareIds`, `DriverVersion`, `ExtendedConfigurationIds`), UEFI firmware
//!   (`UEFI\RES*`), ASUS MCU/Registry versions, Microsoft Store packages, and staged `oem*.inf`
//!   driver-store versions.
//! - Hides absent adapter variants (e.g. Intel vs MediaTek Wi-Fi/BT cards not present on this Z13)
//!   and compares versions accurately (`UpdateAvailable`, `UpToDate`, `NotInstalled`).

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW,
    CM_Locate_DevNodeW, CM_GETIDLIST_FILTER_PRESENT, CM_LOCATE_DEVNODE_NORMAL, CR_BUFFER_SMALL,
    CR_SUCCESS,
};
use windows::Win32::Devices::Properties::DEVPROPTYPE;
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DECOMPRESSION,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const WINHTTP_DECOMPRESSION_FLAG_ALL: u32 = 0x0000_0003; // GZIP (1) | DEFLATE (2)

const DEVPKEY_DEVICE_DESC: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 2,
};
const DEVPKEY_DEVICE_HARDWARE_IDS: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 3,
};
const DEVPKEY_DEVICE_DRIVER_VERSION: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa8b865dd_2e3d_4094_ad97_e593a70c75d6),
    pid: 3,
};
const DEVPKEY_DEVICE_DRIVER_PROVIDER: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa8b865dd_2e3d_4094_ad97_e593a70c75d6),
    pid: 9,
};
const DEVPKEY_DEVICE_EXTENDED_CONFIG_IDS: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x540b947e_8b40_45bc_a8a2_6a0b894cbda2),
    pid: 15,
};

const SKIP_TITLES: &[&str] = &[
    "Armoury Crate & Aura Creator Installer",
    "MyASUS",
    "ASUS Smart Display Control",
    "Aura Wallpaper",
    "Virtual Pet",
    "Virtual Pet- Ultimate Edition",
    "Armoury Crate Control Interface",
    "Virtual Assistant",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    UpdateAvailable,
    UpToDate,
    NotInstalled,
    Hidden,
}

#[derive(Debug, Clone)]
pub struct HardwareUpdateItem {
    pub category: String,
    pub title: String,
    pub version: String,
    pub installed_version: Option<String>,
    pub download_url: String,
    pub date: String,
    pub hardwares: Vec<String>,
    pub status: UpdateStatus,
    pub tip: String,
}

#[derive(Debug, Clone, Default)]
pub struct UpdatesSnapshot {
    pub model_short: String,
    pub bios_current: String,
    pub bios_items: Vec<HardwareUpdateItem>,
    pub driver_items: Vec<HardwareUpdateItem>,
    pub last_error: Option<String>,
    pub loaded: bool,
}

impl UpdatesSnapshot {
    pub fn new_updates_count(&self) -> usize {
        self.bios_items
            .iter()
            .chain(self.driver_items.iter())
            .filter(|u| u.status == UpdateStatus::UpdateAvailable)
            .count()
    }
}

/// Parses `(model_short, bios_num)` from the BIOS version string or desktop BaseBoardProduct
/// (e.g. `"GZ302EA.314"` -> `("GZ302EA", "314")`, or desktop `"3854"` + `"ROG STRIX B650E-I GAMING WIFI"`).
pub fn parse_bios_and_model(bios_version: &str, model_fallback: &str) -> (String, String) {
    let trimmed = bios_version.trim();
    if let Some((m, b)) = trimmed.split_once('.') {
        let model = m.trim().to_string();
        let bios = b.trim().to_string();
        if !model.is_empty() {
            return (model, bios);
        }
    }
    let short = model_fallback
        .rsplit_once('_')
        .map(|(a, _)| a)
        .unwrap_or(model_fallback)
        .trim()
        .to_string();
    let bios = if trimmed.chars().all(|c| c.is_ascii_digit()) {
        trimmed.to_string()
    } else {
        String::new()
    };
    (short, bios)
}

/// Parses a dotted numeric version (`"1.2.3.4"`, `"314"`, `"32.0.12011.7001"`) into up to 4 u32 components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DottedVersion(pub u32, pub u32, pub u32, pub u32);

impl DottedVersion {
    pub fn parse(s: &str) -> Option<Self> {
        let clean = s.trim().trim_start_matches(['V', 'v']);
        if clean.is_empty() {
            return None;
        }
        let mut parts = [0u32; 4];
        let mut count = 0usize;
        for seg in clean.split('.') {
            if count >= 4 {
                break;
            }
            let num: u32 = seg.trim().parse().ok()?;
            parts[count] = num;
            count += 1;
        }
        if count < 2 {
            // Match .NET Version.TryParse behavior for driver versions (requires at least Major.Minor)
            return None;
        }
        Some(Self(parts[0], parts[1], parts[2], parts[3]))
    }

    pub fn major(self) -> u32 {
        self.0
    }
}

fn major_of(s: &str) -> Option<u32> {
    DottedVersion::parse(s).map(|v| v.major())
}

fn cleanup_device_id(input: &str) -> String {
    let upper = input.to_ascii_uppercase();
    if let Some(idx) = upper.find("&REV_") {
        input[..idx].to_string()
    } else {
        input.to_string()
    }
}

/// Opens a download URL safely in the user's default web browser.
pub fn open_download_url(url: &str) {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return;
    }
    let verb = to_wide("open");
    let target = to_wide(trimmed);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Performs an HTTPS GET request to `host` + `path_and_query` via native Windows `WinHTTP`.
fn https_get_string(host: &str, path_and_query: &str) -> Result<String, String> {
    unsafe {
        let session = WinHttpOpen(
            w!("G-Helper/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen failed".into());
        }

        let decomp = WINHTTP_DECOMPRESSION_FLAG_ALL.to_le_bytes();
        let _ = WinHttpSetOption(Some(session), WINHTTP_OPTION_DECOMPRESSION, Some(&decomp));

        let host_w = to_wide(host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(format!("WinHttpConnect({host}) failed"));
        }

        let path_w = to_wide(path_and_query);
        let req = WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpOpenRequest failed".into());
        }

        let send_res = WinHttpSendRequest(req, None, None, 0, 0, 0)
            .and_then(|_| WinHttpReceiveResponse(req, std::ptr::null_mut()));

        let mut body = Vec::new();
        let read_res = match send_res {
            Ok(()) => {
                loop {
                    let mut avail = 0u32;
                    if WinHttpQueryDataAvailable(req, &mut avail).is_err() || avail == 0 {
                        break;
                    }
                    let mut chunk = vec![0u8; avail as usize];
                    let mut read = 0u32;
                    if WinHttpReadData(req, chunk.as_mut_ptr().cast(), avail, &mut read).is_err()
                        || read == 0
                    {
                        break;
                    }
                    body.extend_from_slice(&chunk[..read as usize]);
                }
                Ok(())
            }
            Err(e) => Err(format!("HTTPS request to {host} failed: {e}")),
        };

        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);

        read_res?;
        String::from_utf8(body).map_err(|e| format!("Invalid UTF-8 response from ASUS API: {e}"))
    }
}

/// Normalizes a driver title to its family name by stripping embedded versions and OS suffixes,
/// so historical releases of the same driver (e.g. 15 older AMD Chipset Driver entries) deduplicate.
pub fn normalize_driver_family(title: &str) -> String {
    let mut s = title.to_ascii_lowercase();
    for marker in [
        " for windows",
        " (whql)",
        " (package version)",
        " windows 10",
        " windows 11",
    ] {
        if let Some(idx) = s.find(marker) {
            s.truncate(idx);
        }
    }
    let words: Vec<&str> = s
        .split_whitespace()
        .filter(|w| {
            let clean = w.trim_start_matches(['v', 'V']);
            !(clean.contains('.')
                && clean.chars().next().is_some_and(|c| c.is_ascii_digit())
                && clean.chars().all(|c| c.is_ascii_digit() || c == '.'))
        })
        .collect();
    words.join(" ")
}

/// Parses the JSON payload returned by ASUS's `GetPDBIOS` or `GetPDDrivers` endpoints.
pub fn parse_asus_updates_json(json: &str) -> Result<Vec<HardwareUpdateItem>, String> {
    let root: Value =
        serde_json::from_str(json).map_err(|e| format!("ASUS JSON parse error: {e}"))?;
    let Some(groups) = root
        .get("Result")
        .and_then(|r| r.get("Obj"))
        .and_then(|o| o.as_array())
    else {
        return Ok(Vec::new());
    };

    let mut updates = Vec::new();
    let mut seen_families: HashSet<(String, String)> = HashSet::new();

    for group in groups {
        let category = group
            .get("Name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let is_bios_cat = category.eq_ignore_ascii_case("BIOS");
        let Some(files) = group.get("Files").and_then(|v| v.as_array()) else {
            continue;
        };

        let mut prev_title = String::new();
        for file in files {
            let mut title = file
                .get("Title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_ver = file
                .get("Version")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .replace('V', "")
                .replace("latest version at the ", "")
                .trim()
                .to_string();

            if title.is_empty() && is_bios_cat && !raw_ver.is_empty() {
                title = format!("BIOS {raw_ver}");
            }

            if title.contains("Realtek LAN") {
                if let Some(maj) = major_of(&raw_ver) {
                    title = format!("{title} {maj}");
                }
            }

            let skip = title.is_empty()
                || prev_title == title
                || SKIP_TITLES.iter().any(|&s| s == title)
                || title.contains("Armoury Crate");

            if !skip {
                let dedup_ok = if is_bios_cat {
                    true
                } else {
                    let fam = normalize_driver_family(&title);
                    fam.is_empty() || seen_families.insert((category.clone(), fam))
                };

                if dedup_ok {
                    let download_url = file
                        .get("DownloadUrl")
                        .and_then(|d| d.get("Global"))
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let date = file
                        .get("ReleaseDate")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();

                    let mut hardwares = Vec::new();
                    if let Some(hw_arr) = file.get("HardwareInfoList").and_then(|v| v.as_array()) {
                        for hw in hw_arr {
                            if let Some(hwid) = hw.get("hardwareid").and_then(|v| v.as_str()) {
                                let clean = cleanup_device_id(hwid.trim());
                                if !clean.is_empty() {
                                    hardwares.push(clean);
                                }
                            }
                        }
                    }

                    updates.push(HardwareUpdateItem {
                        category: category.clone(),
                        title: title.clone(),
                        version: raw_ver.clone(),
                        installed_version: None,
                        download_url,
                        date,
                        hardwares,
                        status: UpdateStatus::NotInstalled,
                        tip: format!("Download: {raw_ver}"),
                    });
                }
            }
            prev_title = title;
        }
    }

    Ok(updates)
}

fn fetch_asus_endpoint(host: &str, path_and_query: &str) -> Result<Vec<HardwareUpdateItem>, String> {
    crate::log_info!("ASUS Updates: GET https://{host}{path_and_query}");
    let body = https_get_string(host, path_and_query)?;
    let items = parse_asus_updates_json(&body)?;
    if !items.is_empty() {
        return Ok(items);
    }

    // Fallback cache-buster matching G-Helper's `UpdatesController` for ASUS's occasional empty cache
    let tag = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_millis() % 89 + 10)
        .unwrap_or(42)) as u32;
    let fallback_path = format!("{path_and_query}&tag={tag}");
    crate::log_info!("ASUS Updates fallback: GET https://{host}{fallback_path}");
    let body2 = https_get_string(host, &fallback_path)?;
    parse_asus_updates_json(&body2)
}

// ---- Local Hardware Driver & Firmware Inventory (cfgmgr32 + Registry + Driver Store) ----

#[derive(Debug, Clone)]
struct LocalDriver {
    match_id: String,
    version: String,
    is_extension: bool,
    entry: String,
    provider: String,
    source: String,
}

fn get_present_device_ids() -> Vec<String> {
    let mut len = 0u32;
    if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR::null(), CM_GETIDLIST_FILTER_PRESENT) }
        != CR_SUCCESS
        || len == 0
    {
        return Vec::new();
    }
    let mut buf = vec![0u16; len as usize];
    if unsafe {
        CM_Get_Device_ID_ListW(PCWSTR::null(), &mut buf, CM_GETIDLIST_FILTER_PRESENT)
    } != CR_SUCCESS
    {
        return Vec::new();
    }
    parse_multi_sz(&buf)
}

fn parse_multi_sz(u16s: &[u16]) -> Vec<String> {
    u16s.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn get_devnode_prop_bytes(dev_inst: u32, key: &DEVPROPKEY) -> Option<Vec<u8>> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut buf = vec![0u8; 2048];
    let mut size = buf.len() as u32;
    let mut cr = unsafe {
        CM_Get_DevNode_PropertyW(
            dev_inst,
            key,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    if cr == CR_BUFFER_SMALL && size > 0 {
        buf.resize(size as usize, 0);
        cr = unsafe {
            CM_Get_DevNode_PropertyW(
                dev_inst,
                key,
                &mut prop_type,
                Some(buf.as_mut_ptr()),
                &mut size,
                0,
            )
        };
    }
    if cr == CR_SUCCESS && size >= 2 {
        buf.truncate(size as usize);
        Some(buf)
    } else {
        None
    }
}

fn prop_string(bytes: Option<Vec<u8>>) -> Option<String> {
    let b = bytes?;
    let u16s: Vec<u16> = b
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    let s = String::from_utf16_lossy(&u16s).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn prop_list(bytes: Option<Vec<u8>>) -> Vec<String> {
    let Some(b) = bytes else {
        return Vec::new();
    };
    let u16s: Vec<u16> = b
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    parse_multi_sz(&u16s)
}

fn read_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let sub_w = to_wide(subkey);
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey) }.is_err() {
        return None;
    }
    let val_w = to_wide(value_name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    }
    .is_ok();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if ok && ty == REG_SZ && len >= 2 {
        prop_string(Some(buf[..len as usize].to_vec()))
    } else {
        None
    }
}

fn enum_reg_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let sub_w = to_wide(subkey);
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey) }.is_err() {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let res = unsafe {
            RegEnumKeyExW(
                hkey,
                idx,
                Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(windows::core::PWSTR::null()),
                None,
                None,
            )
        };
        if res.is_err() {
            break;
        }
        names.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
        idx += 1;
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    names
}

fn mcu_firmware_version() -> Option<String> {
    let raw = read_reg_sz(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\ASUS\FWVersion\ROGMCUFW",
        "Main FW version",
    )
    .or_else(|| {
        read_reg_sz(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\ASUS\FWVersion\ROGMCUFW",
            "FW version",
        )
    })?;
    raw.rsplit('.').next().map(|s| s.trim().to_string())
}

fn uefi_firmware_version(device_ids: &[String], title: &str) -> Option<String> {
    let key = title.split(['_', ' ']).next().unwrap_or("");
    if key.len() < 2 {
        return None;
    }
    let key_lower = key.to_ascii_lowercase();
    for id in device_ids {
        if !id.to_ascii_uppercase().starts_with(r"UEFI\RES") {
            continue;
        }
        let mut id_w = to_wide(id);
        let mut dev_inst = 0u32;
        if unsafe {
            CM_Locate_DevNodeW(
                &mut dev_inst,
                PCWSTR(id_w.as_mut_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            )
        } != CR_SUCCESS
        {
            continue;
        }
        let Some(name) = prop_string(get_devnode_prop_bytes(dev_inst, &DEVPKEY_DEVICE_DESC)) else {
            continue;
        };
        if !name.to_ascii_lowercase().contains(&key_lower) {
            continue;
        }
        if prop_string(get_devnode_prop_bytes(
            dev_inst,
            &DEVPKEY_DEVICE_DRIVER_PROVIDER,
        ))
        .as_deref()
            == Some("Microsoft")
        {
            continue;
        }
        if let Some(ver) =
            prop_string(get_devnode_prop_bytes(dev_inst, &DEVPKEY_DEVICE_DRIVER_VERSION))
        {
            return ver.rsplit('.').next().map(|s| s.trim().to_string());
        }
    }
    None
}

fn build_local_inventory(device_ids: &[String]) -> Vec<LocalDriver> {
    let mut list = Vec::new();
    for id in device_ids {
        let mut id_w = to_wide(id);
        let mut dev_inst = 0u32;
        if unsafe {
            CM_Locate_DevNodeW(
                &mut dev_inst,
                PCWSTR(id_w.as_mut_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            )
        } != CR_SUCCESS
        {
            continue;
        }

        if let Some(ver) =
            prop_string(get_devnode_prop_bytes(dev_inst, &DEVPKEY_DEVICE_DRIVER_VERSION))
        {
            let desc =
                prop_string(get_devnode_prop_bytes(dev_inst, &DEVPKEY_DEVICE_DESC)).unwrap_or_default();
            let provider = prop_string(get_devnode_prop_bytes(
                dev_inst,
                &DEVPKEY_DEVICE_DRIVER_PROVIDER,
            ))
            .unwrap_or_default();
            for hwid in prop_list(get_devnode_prop_bytes(
                dev_inst,
                &DEVPKEY_DEVICE_HARDWARE_IDS,
            )) {
                list.push(LocalDriver {
                    match_id: hwid,
                    version: ver.clone(),
                    is_extension: false,
                    entry: desc.clone(),
                    provider: provider.clone(),
                    source: "PnP".to_string(),
                });
            }
        }

        for entry in prop_list(get_devnode_prop_bytes(
            dev_inst,
            &DEVPKEY_DEVICE_EXTENDED_CONFIG_IDS,
        )) {
            if let Some((_, rest)) = entry.split_once(':') {
                let parts: Vec<&str> = rest.split(',').collect();
                if parts.len() >= 2 {
                    let ver = parts[parts.len() - 1].trim();
                    if DottedVersion::parse(ver).is_some() {
                        list.push(LocalDriver {
                            match_id: parts[0].to_string(),
                            version: ver.to_string(),
                            is_extension: true,
                            entry: entry.clone(),
                            provider: String::new(),
                            source: "PnP Ext".to_string(),
                        });
                    }
                }
            }
        }
    }

    // Add installed ASUS software from HKLM\SOFTWARE\ASUS\*
    for sub in enum_reg_subkeys(HKEY_LOCAL_MACHINE, r"SOFTWARE\ASUS") {
        let full = format!(r"SOFTWARE\ASUS\{sub}");
        if let Some(ver) = read_reg_sz(HKEY_LOCAL_MACHINE, &full, "DisplayVersion") {
            if DottedVersion::parse(&ver).is_some() {
                list.push(LocalDriver {
                    match_id: String::new(),
                    version: ver,
                    is_extension: true,
                    entry: sub,
                    provider: "ASUS".to_string(),
                    source: "Registry".to_string(),
                });
            }
        }
    }

    // Add installed software/drivers from Windows Uninstall registry & common-sense vendor dirs
    let mut dir_hints: HashSet<PathBuf> = HashSet::new();
    for (root, base) in [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
    ] {
        for sub in enum_reg_subkeys(root, base) {
            let full = format!(r"{base}\{sub}");
            let Some(name) = read_reg_sz(root, &full, "DisplayName") else {
                continue;
            };
            let ver = read_reg_sz(root, &full, "DisplayVersion").unwrap_or_default();
            let loc = read_reg_sz(root, &full, "InstallLocation").unwrap_or_default();
            if DottedVersion::parse(&ver).is_some() {
                let src = if loc.is_empty() {
                    "Registry".to_string()
                } else {
                    format!("Registry ({loc})")
                };
                list.push(LocalDriver {
                    match_id: String::new(),
                    version: ver,
                    is_extension: true,
                    entry: name,
                    provider: String::new(),
                    source: src,
                });
            }
            if !loc.is_empty() {
                let p = PathBuf::from(&loc);
                if p.exists() {
                    dir_hints.insert(p);
                }
            }
        }
    }

    for fixed in [
        r"C:\Program Files\AMD",
        r"C:\Program Files (x86)\AMD\Chipset_Software",
        r"C:\AMD\Chipset_Software",
        r"C:\Chipset_Software",
        r"C:\Program Files\Realtek",
        r"C:\Program Files (x86)\Realtek\Audio",
        r"C:\Program Files\Intel",
        r"C:\Program Files\MediaTek",
        r"C:\Program Files\ASUS",
        r"C:\Program Files (x86)\ASUS",
        r"C:\Program Files\WinRAR",
        r"C:\Program Files\NVIDIA Corporation",
    ] {
        let p = PathBuf::from(fixed);
        if p.exists() {
            dir_hints.insert(p);
        }
    }

    scan_common_sense_dirs(&dir_hints, &mut list);
    list
}

fn read_pe_file_version(path: &std::path::Path) -> Option<String> {
    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(lptstrFilename: *const u16, lpdwHandle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstrFilename: *const u16,
            dwHandle: u32,
            dwLen: u32,
            lpData: *mut core::ffi::c_void,
        ) -> i32;
        fn VerQueryValueW(
            pBlock: *const core::ffi::c_void,
            lpSubBlock: *const u16,
            lplpBuffer: *mut *mut core::ffi::c_void,
            puLen: *mut u32,
        ) -> i32;
    }

    #[repr(C)]
    struct VsFixedFileInfo {
        dw_signature: u32,
        dw_struc_version: u32,
        dw_file_version_ms: u32,
        dw_file_version_ls: u32,
    }

    let path_w = to_wide(&path.to_string_lossy());
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(path_w.as_ptr(), &mut handle) };
    if size == 0 || size > 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(path_w.as_ptr(), 0, size, buf.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let root_w = to_wide(r"\");
    let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut len = 0u32;
    if unsafe { VerQueryValueW(buf.as_ptr().cast(), root_w.as_ptr(), &mut ptr, &mut len) } == 0
        || ptr.is_null()
        || (len as usize) < std::mem::size_of::<VsFixedFileInfo>()
    {
        return None;
    }
    let info = unsafe { &*(ptr as *const VsFixedFileInfo) };
    if info.dw_signature != 0xFEEF_04BD {
        return None;
    }
    let maj = info.dw_file_version_ms >> 16;
    let min = info.dw_file_version_ms & 0xFFFF;
    let pat = info.dw_file_version_ls >> 16;
    let bld = info.dw_file_version_ls & 0xFFFF;
    if maj == 0 && min == 0 {
        return None;
    }
    Some(format!("{maj}.{min}.{pat}.{bld}"))
}

fn scan_common_sense_dirs(dirs: &HashSet<PathBuf>, out: &mut Vec<LocalDriver>) {
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = dirs.iter().cloned().map(|p| (p, 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        if visited >= 250 {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if visited >= 250 {
                break;
            }
            let path = entry.path();
            if path.is_dir() {
                if depth < 1 {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            visited += 1;
            let fname = entry.file_name().to_string_lossy().to_string();
            let lower = fname.to_ascii_lowercase();
            if lower.ends_with(".exe") {
                if let Some(ver) = read_pe_file_version(&path) {
                    let stem = fname.strip_suffix(".exe").unwrap_or(&fname).to_string();
                    out.push(LocalDriver {
                        match_id: String::new(),
                        version: ver,
                        is_extension: true,
                        entry: format!("{stem} {}", dir.display()),
                        provider: String::new(),
                        source: format!("Dir: {}", path.display()),
                    });
                }
            } else if lower == "version.ini" || lower == "setup.ini" {
                if let Ok(text) = fs::read_to_string(&path) {
                    for line in text.lines() {
                        if let Some((k, v)) = line.split_once('=') {
                            if k.trim().eq_ignore_ascii_case("Version") {
                                let v_clean = v.trim().to_string();
                                if DottedVersion::parse(&v_clean).is_some() {
                                    out.push(LocalDriver {
                                        match_id: String::new(),
                                        version: v_clean,
                                        is_extension: true,
                                        entry: dir.display().to_string(),
                                        provider: String::new(),
                                        source: format!("Dir: {}", path.display()),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Extracts `DriverVer = <date>, <version>` from a Windows `.inf` file without regex crates.
pub fn extract_inf_driver_ver(inf_text: &str) -> Option<String> {
    for line in inf_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("driverver") {
            let after_key = rest.trim_start();
            if !after_key.starts_with('=') {
                continue;
            }
            let raw_val = &trimmed[trimmed.len() - after_key.len() + 1..];
            if let Some((_, after_comma)) = raw_val.split_once(',') {
                let ver_token: String = after_comma
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                if DottedVersion::parse(&ver_token).is_some() {
                    return Some(ver_token);
                }
            }
        }
    }
    None
}

fn build_staged_driver_versions(need_hwids: &HashSet<String>) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    if need_hwids.is_empty() {
        return map;
    }

    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let Ok(entries) = fs::read_dir(windir.join("INF")) else {
        return map;
    };

    let hwids_lower: Vec<(String, String)> = need_hwids
        .iter()
        .map(|h| (h.clone(), h.to_ascii_lowercase()))
        .collect();

    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !(fname.starts_with("oem") && fname.ends_with(".inf")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > 2 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = fs::read(entry.path()) else {
            continue;
        };
        let text = if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
            let u16s: Vec<u16> = bytes[2..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&u16s)
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };

        let text_lower = text.to_ascii_lowercase();
        if !hwids_lower.iter().any(|(_, hl)| text_lower.contains(hl)) {
            continue;
        }

        let Some(ver_str) = extract_inf_driver_ver(&text) else {
            continue;
        };
        let Some(parsed) = DottedVersion::parse(&ver_str) else {
            continue;
        };

        for (orig, hl) in &hwids_lower {
            if text_lower.contains(hl) {
                let replace = match map.get(orig).and_then(|cur| DottedVersion::parse(cur)) {
                    Some(cur_v) => parsed > cur_v,
                    None => true,
                };
                if replace {
                    map.insert(orig.clone(), ver_str.clone());
                }
            }
        }
    }

    map
}

fn max_version_entry<'a>(
    items: impl Iterator<Item = (&'a str, &'a str)>,
) -> Option<(String, String)> {
    let mut best: Option<(DottedVersion, &'a str, &'a str)> = None;
    for (v, src) in items {
        if let Some(parsed) = DottedVersion::parse(v) {
            if best.map(|(b, _, _)| parsed > b).unwrap_or(true) {
                best = Some((parsed, v, src));
            }
        }
    }
    best.map(|(_, v, s)| (v.to_string(), s.to_string()))
}

fn resolve_installed_version(
    inventory: &[LocalDriver],
    item: &HardwareUpdateItem,
) -> Option<(String, String)> {
    if !item.hardwares.is_empty() {
        let matched: Vec<&LocalDriver> = inventory
            .iter()
            .filter(|d| {
                let ml = d.match_id.to_ascii_lowercase();
                item.hardwares
                    .iter()
                    .any(|id| ml.contains(&id.to_ascii_lowercase()))
            })
            .collect();
        if matched.is_empty() {
            return None;
        }

        let target_major = major_of(&item.version);
        let pool_same: Vec<&LocalDriver> = matched
            .iter()
            .copied()
            .filter(|d| major_of(&d.version) == target_major)
            .collect();
        let pool = if !pool_same.is_empty() {
            pool_same
        } else {
            let non_ext: Vec<&LocalDriver> = matched
                .iter()
                .copied()
                .filter(|d| {
                    !d.is_extension
                        || match (major_of(&d.version), target_major) {
                            (Some(dm), Some(tm)) => dm > tm,
                            _ => false,
                        }
                })
                .collect();
            if !non_ext.is_empty() {
                non_ext
            } else {
                matched
            }
        };

        return max_version_entry(pool.iter().map(|d| (d.version.as_str(), d.source.as_str())));
    }

    // Desktop & no-HWID fallback matching by category, vendor, and common-sense dirs/registry
    let title_l = item.title.to_ascii_lowercase();
    let cat_l = item.category.to_ascii_lowercase();

    if cat_l == "lan" && (title_l.contains("intel") || title_l.contains("i225") || title_l.contains("i226")) {
        return max_version_entry(
            inventory
                .iter()
                .filter(|d| {
                    !d.is_extension
                        && (d.entry.to_ascii_lowercase().contains("i225")
                            || d.entry.to_ascii_lowercase().contains("i226")
                            || (d.provider.to_ascii_lowercase().contains("intel")
                                && d.entry.to_ascii_lowercase().contains("ethernet")))
                })
                .map(|d| (d.version.as_str(), d.source.as_str())),
        );
    }

    if cat_l == "wireless" {
        let vendor = if title_l.contains("mediatek") || title_l.contains("mt7922") {
            "mediatek"
        } else if title_l.contains("intel") {
            "intel"
        } else if title_l.contains("realtek") {
            "realtek"
        } else {
            ""
        };
        if !vendor.is_empty() {
            return max_version_entry(
                inventory
                    .iter()
                    .filter(|d| {
                        !d.is_extension
                            && (d.provider.to_ascii_lowercase().contains(vendor)
                                || d.entry.to_ascii_lowercase().contains(vendor))
                            && (d.entry.to_ascii_lowercase().contains("wi-fi")
                                || d.entry.to_ascii_lowercase().contains("wifi")
                                || d.entry.to_ascii_lowercase().contains("wireless")
                                || d.entry.to_ascii_lowercase().contains("wlan"))
                    })
                    .map(|d| (d.version.as_str(), d.source.as_str())),
            );
        }
    }

    if cat_l == "bluetooth" {
        let vendor = if title_l.contains("mediatek") || title_l.contains("mt7922") {
            "mediatek"
        } else if title_l.contains("intel") {
            "intel"
        } else if title_l.contains("realtek") {
            "realtek"
        } else {
            ""
        };
        if !vendor.is_empty() {
            return max_version_entry(
                inventory
                    .iter()
                    .filter(|d| {
                        let e = d.entry.to_ascii_lowercase();
                        !d.is_extension
                            && (d.provider.to_ascii_lowercase().contains(vendor) || e.contains(vendor))
                            && e.contains("bluetooth")
                            && !e.contains("audio")
                    })
                    .map(|d| (d.version.as_str(), d.source.as_str())),
            );
        }
    }

    if cat_l == "audio" && title_l.contains("realtek") {
        return max_version_entry(
            inventory
                .iter()
                .filter(|d| {
                    let e = d.entry.to_ascii_lowercase();
                    e.contains("realtek")
                        && e.contains("audio")
                        && !e.contains("effects")
                        && !e.contains("universal")
                        && !e.contains("asio")
                        && !e.contains("hardware support")
                })
                .map(|d| (d.version.as_str(), d.source.as_str())),
        );
    }

    if cat_l == "chipset" && title_l.contains("amd") && title_l.contains("chipset") {
        return max_version_entry(
            inventory
                .iter()
                .filter(|d| {
                    let e = d.entry.to_ascii_lowercase();
                    e.contains("amd chipset") || e.contains("amd_chipset")
                })
                .map(|d| (d.version.as_str(), d.source.as_str())),
        );
    }

    if cat_l.contains("vga") && title_l.contains("amd") {
        let has_amd_gpu = inventory
            .iter()
            .any(|d| !d.is_extension && d.match_id.to_ascii_uppercase().contains("PCI\\VEN_1002"));
        if has_amd_gpu {
            return max_version_entry(
                inventory
                    .iter()
                    .filter(|d| {
                        let e = d.entry.to_ascii_lowercase();
                        e.contains("amd software") || (!d.is_extension && e.contains("radeon"))
                    })
                    .map(|d| (d.version.as_str(), d.source.as_str())),
            );
        }
        return None;
    }

    if cat_l == "sata" && title_l.contains("raid") {
        return max_version_entry(
            inventory
                .iter()
                .filter(|d| {
                    let e = d.entry.to_ascii_lowercase();
                    e.contains("raidxpert") || e.contains("amd raid")
                })
                .map(|d| (d.version.as_str(), d.source.as_str())),
        );
    }

    if title_l.contains("ai suite") {
        return max_version_entry(
            inventory
                .iter()
                .filter(|d| d.entry.to_ascii_lowercase().contains("ai suite"))
                .map(|d| (d.version.as_str(), d.source.as_str())),
        );
    }

    if title_l.contains("winrar") {
        return max_version_entry(
            inventory
                .iter()
                .filter(|d| d.entry.to_ascii_lowercase().contains("winrar"))
                .map(|d| (d.version.as_str(), d.source.as_str())),
        );
    }

    // Generic fallback: match by first word against extensions/registry
    let key = item.title.split_whitespace().next().unwrap_or("");
    if key.len() < 3 {
        return None;
    }
    let key_lower = key.to_ascii_lowercase();
    let target_major = major_of(&item.version);
    max_version_entry(
        inventory
            .iter()
            .filter(|d| {
                d.is_extension
                    && major_of(&d.version) == target_major
                    && d.entry.to_ascii_lowercase().contains(&key_lower)
            })
            .map(|d| (d.version.as_str(), d.source.as_str())),
    )
}

fn hide_absent_adapters(
    updates: &mut [HardwareUpdateItem],
    inventory: &[LocalDriver],
    installed: &[Option<String>],
    need_staged: &mut HashSet<String>,
) {
    let groups: &[&[&str]] = &[
        &["bluetooth"],
        &["wlan", "wireless lan", "wi-fi", "wifi"],
        &["realtek lan"],
        &["card reader", "cardreader"],
    ];

    for keys in groups {
        let members: Vec<usize> = (0..updates.len())
            .filter(|&n| {
                !updates[n].hardwares.is_empty()
                    && keys
                        .iter()
                        .any(|k| updates[n].title.to_ascii_lowercase().contains(k))
            })
            .collect();
        if members.is_empty() {
            continue;
        }

        let has_radio_in_inv = inventory.iter().any(|d| {
            !d.is_extension
                && keys
                    .iter()
                    .any(|k| d.entry.to_ascii_lowercase().contains(k))
        });
        let any_installed = members.iter().any(|&n| installed[n].is_some());
        if !any_installed && !has_radio_in_inv {
            continue;
        }

        let same_major = members.iter().any(|&n| {
            installed[n]
                .as_deref()
                .map(|iv| major_of(&updates[n].version) == major_of(iv))
                .unwrap_or(false)
        });

        for &n in &members {
            let hide = match installed[n].as_deref() {
                None => true,
                Some(iv) => same_major && major_of(&updates[n].version) != major_of(iv),
            };
            if hide {
                updates[n].status = UpdateStatus::Hidden;
                for h in &updates[n].hardwares {
                    need_staged.remove(h);
                }
            }
        }
    }
}

fn resolve_bios_statuses(
    items: &mut [HardwareUpdateItem],
    bios_current: &str,
    device_ids: &[String],
) {
    let mcu_ver = mcu_firmware_version();
    let max_bios = items
        .iter()
        .filter(|i| !i.title.contains("MCU") && !i.title.contains("Firmware"))
        .filter_map(|i| i.version.parse::<u32>().ok())
        .max();

    for item in items {
        let is_plain_bios = !item.title.contains("MCU") && !item.title.contains("Firmware");
        let local = if item.title.contains("MCU") {
            mcu_ver.clone()
        } else if item.title.contains("Firmware") {
            uefi_firmware_version(device_ids, &item.title)
        } else if !bios_current.is_empty() {
            Some(bios_current.to_string())
        } else {
            None
        };

        if let Some(ref iv_str) = local {
            if let (Ok(sv), Ok(iv)) = (item.version.parse::<u32>(), iv_str.parse::<u32>()) {
                if sv > iv {
                    if is_plain_bios && max_bios.is_some_and(|m| sv < m) {
                        item.status = UpdateStatus::NotInstalled;
                        item.installed_version = Some(iv_str.clone());
                        item.tip = format!("Superseded by BIOS {}\nInstalled: {iv_str}", max_bios.unwrap_or(sv));
                    } else {
                        item.status = UpdateStatus::UpdateAvailable;
                        item.installed_version = Some(iv_str.clone());
                        item.tip = format!("Download: {}\nInstalled: {iv_str}", item.version);
                    }
                } else {
                    item.status = UpdateStatus::UpToDate;
                    item.installed_version = Some(iv_str.clone());
                    item.tip = format!("Download: {}\nInstalled: {iv_str}", item.version);
                }
            }
        }
    }
}

fn resolve_driver_statuses(items: &mut [HardwareUpdateItem], device_ids: &[String]) {
    let inventory = build_local_inventory(device_ids);
    let mut installed: Vec<Option<(String, String)>> = Vec::with_capacity(items.len());
    let mut need_staged: HashSet<String> = HashSet::new();

    for item in items.iter() {
        let inst = resolve_installed_version(&inventory, item);
        let needs_store = match inst.as_ref().map(|(v, _)| v.as_str()) {
            None => true,
            Some(iv) => major_of(iv) != major_of(&item.version),
        };
        if needs_store && !item.hardwares.is_empty() {
            for h in &item.hardwares {
                need_staged.insert(h.clone());
            }
        }
        installed.push(inst);
    }

    let installed_vers: Vec<Option<String>> = installed
        .iter()
        .map(|o| o.as_ref().map(|(v, _)| v.clone()))
        .collect();
    hide_absent_adapters(items, &inventory, &installed_vers, &mut need_staged);
    let staged = build_staged_driver_versions(&need_staged);
    let mut store_packages: Option<Vec<String>> = None;

    for (n, item) in items.iter_mut().enumerate() {
        if item.status == UpdateStatus::Hidden {
            continue;
        }

        let mut ver = installed[n].clone();
        let needs_store = match ver.as_ref().map(|(v, _)| v.as_str()) {
            None => true,
            Some(iv) => major_of(iv) != major_of(&item.version),
        };
        if needs_store && !item.hardwares.is_empty() {
            let target_major = major_of(&item.version);
            if let Some(staged_ver) = item
                .hardwares
                .iter()
                .filter_map(|h| staged.get(h).map(|s| s.as_str()))
                .filter(|v| major_of(v) == target_major)
                .filter_map(|v| DottedVersion::parse(v).map(|p| (p, v)))
                .max_by_key(|(p, _)| *p)
                .map(|(_, v)| v.to_string())
            {
                ver = Some((staged_ver, "DriverStore".to_string()));
            }
        }

        if let (Some((iv_str, src)), Some(sv), Some(iv)) = (
            ver.as_ref(),
            DottedVersion::parse(&item.version),
            ver.as_ref().and_then(|(v, _)| DottedVersion::parse(v)),
        ) {
            item.status = if sv > iv {
                UpdateStatus::UpdateAvailable
            } else {
                UpdateStatus::UpToDate
            };
            item.installed_version = Some(iv_str.clone());
            item.tip = format!("Download: {}\nInstalled: {iv_str} ({src})", item.version);
        } else if item.version.to_ascii_lowercase().contains("store") {
            let pkgs = store_packages.get_or_insert_with(|| {
                enum_reg_subkeys(
                    HKEY_CURRENT_USER,
                    r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
                )
            });
            let key = item
                .title
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if key.len() >= 3
                && pkgs
                    .iter()
                    .any(|p| p.to_ascii_lowercase().contains(&key))
            {
                item.status = UpdateStatus::UpToDate;
                item.installed_version = Some("Installed".into());
                item.tip = "Installed via Microsoft Store".into();
            }
        }
    }
}

/// Fetches BIOS & Driver updates for this ASUS model and compares them against local hardware.
pub fn check_all_updates(bios_version: &str, model_full: &str) -> UpdatesSnapshot {
    let (model_short, bios_current) = parse_bios_and_model(bios_version, model_full);
    let mut snap = UpdatesSnapshot {
        model_short: model_short.clone(),
        bios_current: bios_current.clone(),
        ..Default::default()
    };

    if model_short.is_empty() {
        snap.last_error = Some("Could not determine ASUS model name from BIOS.".into());
        snap.loaded = true;
        return snap;
    }

    let encoded_model = model_short.replace(' ', "%20");
    let is_desktop_mb = model_short.contains(' ');

    let (host, bios_path, drivers_path) = if is_desktop_mb {
        (
            "www.asus.com",
            format!(
                "/support/api/product.asmx/GetPDBIOS?website=global&model={encoded_model}&cpu=&pdhashedid="
            ),
            format!(
                "/support/api/product.asmx/GetPDDrivers?website=global&model={encoded_model}&cpu=&osid=52&pdhashedid="
            ),
        )
    } else {
        let rog_param = if model_full.to_ascii_uppercase().contains("ROG")
            || model_short.to_ascii_uppercase().starts_with("GZ")
        {
            "&systemCode=rog"
        } else {
            ""
        };
        (
            "rog.asus.com",
            format!(
                "/support/webapi/product/GetPDBIOS?website=global&model={encoded_model}&cpu={encoded_model}{rog_param}"
            ),
            format!(
                "/support/webapi/product/GetPDDrivers?website=global&model={encoded_model}&cpu={encoded_model}&osid=52{rog_param}"
            ),
        )
    };

    let device_ids = get_present_device_ids();
    let mut errors = Vec::new();

    match fetch_asus_endpoint(host, &bios_path) {
        Ok(mut bios_items) => {
            resolve_bios_statuses(&mut bios_items, &bios_current, &device_ids);
            snap.bios_items = bios_items;
        }
        Err(e) => errors.push(format!("BIOS check: {e}")),
    }

    match fetch_asus_endpoint(host, &drivers_path) {
        Ok(mut driver_items) => {
            resolve_driver_statuses(&mut driver_items, &device_ids);
            snap.driver_items = driver_items;
        }
        Err(e) => errors.push(format!("Driver check: {e}")),
    }

    if !errors.is_empty() {
        snap.last_error = Some(errors.join(" | "));
    }
    snap.loaded = true;
    crate::log_info!(
        "ASUS Updates ({model_short} BIOS {bios_current}): {} BIOS item(s), {} driver item(s), {} new update(s)",
        snap.bios_items.len(),
        snap.driver_items.len(),
        snap.new_updates_count()
    );
    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_b650ei_bios_and_model() {
        let (m, b) = parse_bios_and_model("3854", "ROG STRIX B650E-I GAMING WIFI");
        assert_eq!(m, "ROG STRIX B650E-I GAMING WIFI");
        assert_eq!(b, "3854");
    }

    #[test]
    fn parses_z13_bios_and_model() {
        let (m, b) = parse_bios_and_model("GZ302EA.314", "ROG Flow Z13 GZ302EA_GZ302EA");
        assert_eq!(m, "GZ302EA");
        assert_eq!(b, "314");
    }

    #[test]
    fn compares_dotted_versions_accurately() {
        let old = DottedVersion::parse("32.0.12011.7001").unwrap();
        let new = DottedVersion::parse("32.0.13001.1000").unwrap();
        assert!(new > old);
        assert_eq!(DottedVersion::parse("314"), None); // single integer BIOS version uses u32
    }

    #[test]
    fn parses_asus_json_and_filters_bloatware() {
        let sample = r#"{
            "Result": {
                "Obj": [
                    {
                        "Name": "Graphics",
                        "Files": [
                            {
                                "Title": "AMD Graphics Driver",
                                "Version": "V32.0.13001.2001",
                                "ReleaseDate": "2026/05/10",
                                "DownloadUrl": { "Global": "https://dlcdnets.asus.com/amd.exe" },
                                "HardwareInfoList": [
                                    { "hardwareid": "PCI\\VEN_1002&DEV_1586&REV_C0" }
                                ]
                            },
                            {
                                "Title": "Armoury Crate & Aura Creator Installer",
                                "Version": "V3.2.11.2",
                                "ReleaseDate": "2026/05/01",
                                "DownloadUrl": { "Global": "https://dlcdnets.asus.com/ac.zip" },
                                "HardwareInfoList": []
                            }
                        ]
                    }
                ]
            }
        }"#;
        let items = parse_asus_updates_json(sample).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "AMD Graphics Driver");
        assert_eq!(items[0].version, "32.0.13001.2001");
        assert_eq!(items[0].hardwares, vec![r"PCI\VEN_1002&DEV_1586"]);
    }

    #[test]
    fn extracts_inf_driver_ver() {
        let inf = "; Comment\n[Version]\nDriverVer = 04/18/2026, 32.0.13001.2001 ; trailing\n";
        assert_eq!(
            extract_inf_driver_ver(inf).as_deref(),
            Some("32.0.13001.2001")
        );
    }

    #[test]
    fn parses_desktop_bios_with_empty_title_and_marks_latest_only() {
        let sample = r#"{
            "Result": {
                "Obj": [{
                    "Name": "BIOS",
                    "Files": [
                        { "Title": "", "Version": "4017", "ReleaseDate": "2026/12/10", "DownloadUrl": { "Global": "https://dl.asus.com/4017.zip" }, "HardwareInfoList": [] },
                        { "Title": "", "Version": "4005", "ReleaseDate": "2026/10/27", "DownloadUrl": { "Global": "https://dl.asus.com/4005.zip" }, "HardwareInfoList": [] },
                        { "Title": "", "Version": "3854", "ReleaseDate": "2026/05/01", "DownloadUrl": { "Global": "https://dl.asus.com/3854.zip" }, "HardwareInfoList": [] }
                    ]
                }]
            }
        }"#;
        let mut items = parse_asus_updates_json(sample).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "BIOS 4017");
        resolve_bios_statuses(&mut items, "3854", &[]);
        assert_eq!(items[0].status, UpdateStatus::UpdateAvailable);
        assert_eq!(items[1].status, UpdateStatus::NotInstalled); // superseded 4005
        assert_eq!(items[2].status, UpdateStatus::UpToDate);
    }

    #[test]
    fn deduplicates_desktop_driver_families_and_matches_by_category() {
        assert_eq!(
            normalize_driver_family("AMD Chipset Driver V8.09.10.2141 for Windows 10 64-bit, Windows 11 64-bit.(WHQL)"),
            "amd chipset driver"
        );
        assert_eq!(
            normalize_driver_family("AMD Chipset driver v8.03.25.247 for Windows 10/11 64-bit."),
            "amd chipset driver"
        );

        let inv = vec![
            LocalDriver {
                match_id: "PCI\\VEN_8086&DEV_15F3".into(),
                version: "2.1.5.7".into(),
                is_extension: false,
                entry: "Intel(R) Ethernet Controller (3) I225-V".into(),
                provider: "Intel".into(),
                source: "PnP".into(),
            },
            LocalDriver {
                match_id: String::new(),
                version: "8.11.26.148".into(),
                is_extension: true,
                entry: "AMD Chipset Software".into(),
                provider: String::new(),
                source: r"Registry (C:\Chipset_Software\)".into(),
            },
        ];

        let lan_item = HardwareUpdateItem {
            category: "LAN".into(),
            title: "Intel I225/I226 LAN driver v2.1.5.7".into(),
            version: "2.1.5.7".into(),
            installed_version: None,
            download_url: String::new(),
            date: String::new(),
            hardwares: Vec::new(),
            status: UpdateStatus::NotInstalled,
            tip: String::new(),
        };
        assert_eq!(
            resolve_installed_version(&inv, &lan_item).map(|(v, _)| v).as_deref(),
            Some("2.1.5.7")
        );

        let chipset_item = HardwareUpdateItem {
            category: "Chipset".into(),
            title: "AMD Chipset Driver V8.09.10.2141".into(),
            version: "8.09.10.2141".into(),
            installed_version: None,
            download_url: String::new(),
            date: String::new(),
            hardwares: Vec::new(),
            status: UpdateStatus::NotInstalled,
            tip: String::new(),
        };
        assert_eq!(
            resolve_installed_version(&inv, &chipset_item).map(|(v, _)| v).as_deref(),
            Some("8.11.26.148")
        );
    }
}
