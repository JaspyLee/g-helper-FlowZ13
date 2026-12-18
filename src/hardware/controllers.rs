//! Unified Windows game controller roster supporting up to 8 simultaneous slots
//! with a Bluetooth cap of 7 active controllers + any wired USB mix.
//!
//! Discovers:
//! - Sony DualSense / DualSense Edge / DualShock 4 (`054C:*`)
//! - Microsoft Xbox Wireless / Elite / Series controllers (`045E:*`)
//! - Nintendo Switch Pro / Joy-Con (`057E:*`)
//! - Any other HID Generic Desktop Game Pad (`UsagePage 0x01`, `Usage 0x05`)

use crate::hardware::tv_wake::{DUALSENSE_EDGE_PID, DUALSENSE_PID, SONY_VID};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::{s, w, GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Disable_DevNode, CM_Enable_DevNode, CM_Get_Child, CM_Get_DevNode_PropertyW,
    CM_Get_Device_IDW, CM_Get_Device_Interface_PropertyW, CM_Get_Parent, CM_Get_Sibling,
    CM_Locate_DevNodeW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidD_GetProductString, HidD_GetSerialNumberString, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Devices::Properties::DEVPROPTYPE;
use windows::Win32::Foundation::{CloseHandle, GetLastError, DEVPROPKEY, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// Core roster limits: up to 8 total controllers, maximum 7 over Bluetooth + any wired USB mix.
pub const MAX_TOTAL_CONTROLLERS: usize = 8;
pub const MAX_BT_CONTROLLERS: usize = 7;

/// Windows `bthioctl.h`: `CTL_CODE(FILE_DEVICE_BLUETOOTH=0x41, 0x03, METHOD_BUFFERED, FILE_ANY_ACCESS)`
const IOCTL_BTH_DISCONNECT_DEVICE: u32 = 0x0041_000C;

/// `HumanInterfaceDeviceServiceClass_UUID` (`{00001124-0000-1000-8000-00805F9B34FB}`)
const GUID_HID_SERVICE: GUID = GUID::from_u128(0x00001124_0000_1000_8000_00805f9b34fb);
const BLUETOOTH_SERVICE_DISABLE: u32 = 0x00;
const BLUETOOTH_SERVICE_ENABLE: u32 = 0x01;

const DEVPKEY_DEVICE_INSTANCE_ID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x78c34fc8_104a_4aca_9ea4_524d52996e57),
    pid: 256,
};
/// DEVPKEY_Device_LastArrivalDate: {83DA6326-97A6-4088-9453-A1923F573B29}, 102 (DEVPROP_TYPE_FILETIME)
const DEVPKEY_DEVICE_LAST_ARRIVAL_DATE: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29),
    pid: 102,
};
/// PKEY_DeviceInterface_Bluetooth_DeviceAddress: {2BD67D8B-8BEB-48D5-87E0-6CDA3428040A}, 1 (DEVPROP_TYPE_STRING)
const PKEY_BLUETOOTH_DEVICE_ADDRESS: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a),
    pid: 1,
};

#[derive(Default)]
struct ConnectionOrderTracker {
    next_seq: u64,
    active: HashMap<String, u64>,
}

impl ConnectionOrderTracker {
    /// Orders controllers strictly by connection order:
    /// - Existing connected controllers preserve their original arrival sequence number.
    /// - Disconnected controllers are removed so reconnecting appends them at the end.
    /// - Newly discovered controllers are sorted by Windows `LastArrivalDate` ascending
    ///   (oldest connected first) and appended after all already-connected controllers.
    fn order_candidates(
        &mut self,
        mut candidates: Vec<(String, u64, ControllerDevice)>,
    ) -> Vec<ControllerDevice> {
        let present: HashSet<String> = candidates.iter().map(|(k, _, _)| k.clone()).collect();
        self.active.retain(|k, _| present.contains(k));

        let mut newcomers: Vec<(u64, String, String)> = candidates
            .iter()
            .filter(|(k, _, _)| !self.active.contains_key(k))
            .map(|(k, ft, d)| (*ft, d.device_path.clone(), k.clone()))
            .collect();
        newcomers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        for (_, _, key) in newcomers {
            if !self.active.contains_key(&key) {
                self.next_seq += 1;
                self.active.insert(key, self.next_seq);
            }
        }

        candidates.sort_by_key(|(k, _, _)| self.active.get(k).copied().unwrap_or(u64::MAX));
        candidates.into_iter().map(|(_, _, d)| d).collect()
    }
}

fn connection_tracker() -> &'static Mutex<ConnectionOrderTracker> {
    static TRACKER: OnceLock<Mutex<ConnectionOrderTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(ConnectionOrderTracker::default()))
}

/// Strips only the trailing HID interface class GUID (`#{4d1e55b2-...}`) from a Windows
/// device interface path, preserving leading Bluetooth service GUIDs (`{00001812-...}` /
/// `{00001124-...}`) and device MAC / USB instance segments.
fn strip_interface_guid(path_lower: &str) -> &str {
    match path_lower.rsplit_once("#{") {
        Some((prefix, _)) => prefix,
        None => path_lower,
    }
}

fn query_interface_instance_id(hid_device_path: &str) -> Option<String> {
    let path_w = to_wide(hid_device_path);
    let mut prop_type = DEVPROPTYPE::default();
    let mut size = 0u32;

    let _ = unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path_w.as_ptr()),
            &DEVPKEY_DEVICE_INSTANCE_ID,
            &mut prop_type,
            None,
            &mut size,
            0,
        )
    };
    if size < 4 {
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    if unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path_w.as_ptr()),
            &DEVPKEY_DEVICE_INSTANCE_ID,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    } != CR_SUCCESS
    {
        return None;
    }

    let u16s: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    let hid_instance = String::from_utf16_lossy(&u16s);
    if hid_instance.is_empty() {
        None
    } else {
        Some(hid_instance)
    }
}

/// Resolves a stable, unique physical controller key for any HID interface path.
/// Walks 1 level up from the HID collection devnode (`HID\...&COL01`) to its immediate
/// controller parent (`BTHLEDEVICE\...<MAC>`, `BTHENUM\...<MAC>`, or `USB\VID_...`),
/// deduplicating multiple collections of the same controller while keeping distinct
/// identical controllers (e.g. 2+ Xbox or DualSense gamepads) separate.
pub fn hid_parent_device_key(hid_device_path: &str) -> String {
    if let Some(hid_instance) = query_interface_instance_id(hid_device_path) {
        let mut hid_inst_w = to_wide(&hid_instance);
        let mut dev_inst: u32 = 0;
        if unsafe {
            CM_Locate_DevNodeW(
                &mut dev_inst,
                PCWSTR(hid_inst_w.as_mut_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            )
        } == CR_SUCCESS
        {
            let mut parent: u32 = 0;
            if unsafe { CM_Get_Parent(&mut parent, dev_inst, 0) } == CR_SUCCESS {
                let mut id_buf = [0u16; 512];
                if unsafe { CM_Get_Device_IDW(parent, &mut id_buf, 0) } == CR_SUCCESS {
                    let end = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
                    let parent_id = String::from_utf16_lossy(&id_buf[..end]).to_ascii_lowercase();
                    if !parent_id.is_empty() {
                        return parent_id;
                    }
                }
            }
            return hid_instance.to_ascii_lowercase();
        }
    }

    let lower = hid_device_path.to_ascii_lowercase();
    strip_interface_guid(&lower).to_string()
}

fn read_devnode_arrival_filetime(dev_inst: u32) -> Option<u64> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut buf = [0u8; 8];
    let mut size = buf.len() as u32;
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            dev_inst,
            &DEVPKEY_DEVICE_LAST_ARRIVAL_DATE,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    if cr == CR_SUCCESS && size >= 8 {
        let ft = u64::from_le_bytes(buf);
        if ft > 0 {
            return Some(ft);
        }
    }
    None
}

/// Queries Windows' `DEVPKEY_Device_LastArrivalDate` (100ns FILETIME) for a HID device
/// or its immediate PnP transport ancestors so pre-connected controllers sort by actual
/// connection time on app startup.
pub fn device_arrival_filetime(hid_device_path: &str) -> u64 {
    let Some(hid_instance) = query_interface_instance_id(hid_device_path) else {
        return u64::MAX;
    };
    let mut hid_inst_w = to_wide(&hid_instance);
    let mut current: u32 = 0;
    if unsafe {
        CM_Locate_DevNodeW(
            &mut current,
            PCWSTR(hid_inst_w.as_mut_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    } != CR_SUCCESS
    {
        return u64::MAX;
    }

    if let Some(ft) = read_devnode_arrival_filetime(current) {
        return ft;
    }
    for _ in 0..3 {
        let mut parent: u32 = 0;
        if unsafe { CM_Get_Parent(&mut parent, current, 0) } != CR_SUCCESS {
            break;
        }
        current = parent;
        if let Some(ft) = read_devnode_arrival_filetime(current) {
            return ft;
        }
    }
    u64::MAX
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerTransport {
    Bluetooth,
    Usb,
}

impl ControllerTransport {
    pub fn label(self) -> &'static str {
        match self {
            ControllerTransport::Bluetooth => "BT",
            ControllerTransport::Usb => "USB",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerKind {
    DualSense,
    DualSenseEdge,
    DualShock4,
    Xbox,
    SwitchPro,
    GenericGamepad,
}

impl ControllerKind {
    pub fn badge(self) -> &'static str {
        match self {
            ControllerKind::DualSense => "DualSense",
            ControllerKind::DualSenseEdge => "DualSense Edge",
            ControllerKind::DualShock4 => "DualShock 4",
            ControllerKind::Xbox => "Xbox Controller",
            ControllerKind::SwitchPro => "Switch Pro",
            ControllerKind::GenericGamepad => "Gamepad",
        }
    }

    pub fn is_dualsense(self) -> bool {
        matches!(
            self,
            ControllerKind::DualSense | ControllerKind::DualSenseEdge
        )
    }
}

#[derive(Debug, Clone)]
pub struct ControllerDevice {
    pub slot_index: usize, // 1..=8
    pub name: String,
    pub kind: ControllerKind,
    pub transport: ControllerTransport,
    pub vid: u16,
    pub pid: u16,
    pub device_path: String,
}

#[derive(Debug, Clone, Default)]
pub struct ControllerRoster {
    pub devices: Vec<ControllerDevice>,
    pub bt_overflow_dropped: usize,
}

impl ControllerRoster {
    pub fn total_count(&self) -> usize {
        self.devices.len()
    }

    pub fn bt_count(&self) -> usize {
        self.devices
            .iter()
            .filter(|d| d.transport == ControllerTransport::Bluetooth)
            .count()
    }

    pub fn usb_count(&self) -> usize {
        self.devices
            .iter()
            .filter(|d| d.transport == ControllerTransport::Usb)
            .count()
    }

    pub fn has_dualsense(&self) -> bool {
        self.devices.iter().any(|d| d.kind.is_dualsense())
    }
}

fn detect_transport(path_lower: &str, parent_key_lower: &str) -> ControllerTransport {
    let check = |s: &str| {
        s.contains("bthle")
            || s.contains("bthenum")
            || s.contains("00001812")
            || s.contains("00001124")
            || s.contains("dev_vid&02")
            || s.contains("vid&0002")
    };
    if check(path_lower) || check(parent_key_lower) {
        ControllerTransport::Bluetooth
    } else {
        ControllerTransport::Usb
    }
}

fn classify_controller(vid: u16, pid: u16) -> Option<(ControllerKind, &'static str)> {
    if vid == SONY_VID {
        return match pid {
            DUALSENSE_PID => Some((ControllerKind::DualSense, "Sony DualSense")),
            DUALSENSE_EDGE_PID => Some((ControllerKind::DualSenseEdge, "Sony DualSense Edge")),
            0x05C4 | 0x09CC => Some((ControllerKind::DualShock4, "Sony DualShock 4")),
            _ => None,
        };
    }
    if vid == 0x045E {
        // Common Xbox Wireless / One / Series / Elite PIDs
        if matches!(
            pid,
            0x028E | 0x02D1 | 0x02DD | 0x02E3 | 0x02EA | 0x02FD | 0x02FE | 0x02FF | 0x0B00
                | 0x0B05 | 0x0B12 | 0x0B13 | 0x0B20 | 0x0B22
        ) {
            return Some((ControllerKind::Xbox, "Xbox Wireless Controller"));
        }
    }
    if vid == 0x057E && matches!(pid, 0x2009 | 0x2006 | 0x2007) {
        return Some((ControllerKind::SwitchPro, "Nintendo Switch Controller"));
    }
    None
}

/// Applies the core slot limits while strictly preserving the incoming connection order:
/// at most 7 Bluetooth controllers and at most 8 total (any mix of up to 7 BT + wired USB).
pub fn enforce_slot_limits(ordered: Vec<ControllerDevice>) -> (Vec<ControllerDevice>, usize) {
    let mut accepted = Vec::with_capacity(MAX_TOTAL_CONTROLLERS);
    let mut bt_used = 0usize;
    let mut bt_dropped = 0usize;

    for dev in ordered {
        if accepted.len() >= MAX_TOTAL_CONTROLLERS {
            break;
        }
        if dev.transport == ControllerTransport::Bluetooth {
            if bt_used >= MAX_BT_CONTROLLERS {
                bt_dropped += 1;
                continue;
            }
            bt_used += 1;
        }
        accepted.push(dev);
    }

    for (idx, dev) in accepted.iter_mut().enumerate() {
        dev.slot_index = idx + 1;
    }

    (accepted, bt_dropped)
}

/// Scans all connected Windows HID gamepads and returns up to 8 controllers (max 7 BT + USB mix).
pub fn scan_controllers() -> ControllerRoster {
    let mut roster = ControllerRoster::default();

    let hid_guid: GUID = unsafe { HidD_GetHidGuid() };
    let Ok(dev_info) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }) else {
        return roster;
    };

    let mut candidates: Vec<(String, u64, ControllerDevice)> = Vec::new();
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

        let path_str = String::from_utf16_lossy(&path_w[..path_w.len().saturating_sub(1)]);
        let path_lower = path_str.to_ascii_lowercase();

        // Resolve the physical parent controller key so multiple HID collections on one
        // controller deduplicate cleanly without colliding distinct BLE/USB gamepads.
        let dedup_key = hid_parent_device_key(&path_str);
        if candidates.iter().any(|(k, _, _)| k == &dedup_key) {
            continue;
        }

        let Ok(h) = (unsafe {
            CreateFileW(
                PCWSTR(path_w.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }) else {
            continue;
        };
        if h == INVALID_HANDLE_VALUE || h.is_invalid() {
            continue;
        }

        let mut attrs = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let got_attrs = unsafe { HidD_GetAttributes(h, &mut attrs) };

        let mut is_gamepad_usage = false;
        let mut preparsed = PHIDP_PREPARSED_DATA::default();
        if unsafe { HidD_GetPreparsedData(h, &mut preparsed) } {
            let mut caps = HIDP_CAPS::default();
            if unsafe { HidP_GetCaps(preparsed, &mut caps) }.is_ok() {
                // Generic Desktop (0x01) -> Game Pad (0x05) or Joystick (0x04)
                is_gamepad_usage = caps.UsagePage == 0x01 && (caps.Usage == 0x05 || caps.Usage == 0x04);
            }
            unsafe {
                let _ = HidD_FreePreparsedData(preparsed);
            }
        }

        if got_attrs {
            let known = classify_controller(attrs.VendorID, attrs.ProductID);

            if known.is_some() || is_gamepad_usage {
                let (kind, default_name) =
                    known.unwrap_or((ControllerKind::GenericGamepad, "HID Gamepad"));

                let product_str = read_hid_product(h);
                let name = if matches!(
                    kind,
                    ControllerKind::DualSense | ControllerKind::DualSenseEdge
                ) || product_str.is_empty()
                {
                    default_name.to_string()
                } else {
                    product_str
                };

                let transport = detect_transport(&path_lower, &dedup_key);
                let arrival_ft = device_arrival_filetime(&path_str);
                candidates.push((
                    dedup_key,
                    arrival_ft,
                    ControllerDevice {
                        slot_index: 0,
                        name,
                        kind,
                        transport,
                        vid: attrs.VendorID,
                        pid: attrs.ProductID,
                        device_path: path_str,
                    },
                ));
            }
        }

        unsafe {
            let _ = CloseHandle(h);
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    let ordered = connection_tracker().lock().order_candidates(candidates);
    let (devices, bt_dropped) = enforce_slot_limits(ordered);
    roster.devices = devices;
    roster.bt_overflow_dropped = bt_dropped;
    roster
}

fn read_hid_serial(h: windows::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 64];
    if unsafe { HidD_GetSerialNumberString(h, buf.as_mut_ptr().cast(), (buf.len() * 2) as u32) } {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end]).trim().to_string()
    } else {
        String::new()
    }
}

fn read_hid_product(h: windows::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 128];
    if unsafe { HidD_GetProductString(h, buf.as_mut_ptr().cast(), (buf.len() * 2) as u32) } {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end]).trim().to_string()
    } else {
        String::new()
    }
}

// ---- Native Windows Bluetooth Disconnect (`BluetoothAPIs.dll` + `bthport.sys`) ----

#[repr(C)]
struct BluetoothFindRadioParams {
    dw_size: u32,
}

#[repr(C)]
struct BluetoothDeviceInfo {
    dw_size: u32,
    address: u64,
    ul_class_of_device: u32,
    f_connected: i32,
    f_remembered: i32,
    f_authenticated: i32,
    st_last_seen: [u16; 8],
    st_last_used: [u16; 8],
    sz_name: [u16; 248],
}

type FnBluetoothFindFirstRadio =
    unsafe extern "system" fn(*const BluetoothFindRadioParams, *mut HANDLE) -> HANDLE;
type FnBluetoothFindNextRadio = unsafe extern "system" fn(HANDLE, *mut HANDLE) -> i32;
type FnBluetoothFindRadioClose = unsafe extern "system" fn(HANDLE) -> i32;
type FnBluetoothSetServiceState =
    unsafe extern "system" fn(HANDLE, *const BluetoothDeviceInfo, *const GUID, u32) -> u32;

struct BluetoothApis {
    find_first_radio: FnBluetoothFindFirstRadio,
    find_next_radio: FnBluetoothFindNextRadio,
    find_radio_close: FnBluetoothFindRadioClose,
    set_service_state: Option<FnBluetoothSetServiceState>,
}

fn load_bluetooth_apis() -> Result<BluetoothApis, String> {
    unsafe {
        let hmod = LoadLibraryW(w!("BluetoothAPIs.dll"))
            .or_else(|_| LoadLibraryW(w!("bthprops.cpl")))
            .map_err(|e| format!("Failed to load BluetoothAPIs.dll: {e}"))?;

        let p_first = GetProcAddress(hmod, s!("BluetoothFindFirstRadio"))
            .ok_or_else(|| "BluetoothFindFirstRadio not found".to_string())?;
        let p_next = GetProcAddress(hmod, s!("BluetoothFindNextRadio"))
            .ok_or_else(|| "BluetoothFindNextRadio not found".to_string())?;
        let p_close = GetProcAddress(hmod, s!("BluetoothFindRadioClose"))
            .ok_or_else(|| "BluetoothFindRadioClose not found".to_string())?;
        let p_svc = GetProcAddress(hmod, s!("BluetoothSetServiceState"));

        Ok(BluetoothApis {
            find_first_radio: std::mem::transmute(p_first),
            find_next_radio: std::mem::transmute(p_next),
            find_radio_close: std::mem::transmute(p_close),
            set_service_state: p_svc.map(|p| std::mem::transmute(p)),
        })
    }
}

pub fn format_bth_addr(addr: u64) -> String {
    let b = addr.to_be_bytes();
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        b[2], b[3], b[4], b[5], b[6], b[7]
    )
}

/// Parses a 48-bit Bluetooth MAC address string (`"AA:BB:CC:DD:EE:FF"`, `"AA-BB-..."`, or `"AABBCCDDEEFF"`).
pub fn parse_bth_mac_str(s: &str) -> Option<u64> {
    let hex: String = s
        .chars()
        .filter(|c| *c != ':' && *c != '-' && !c.is_whitespace())
        .collect();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let val = u64::from_str_radix(&hex, 16).ok()?;
    if val == 0 {
        None
    } else {
        Some(val)
    }
}

/// Extracts a 12-hex Bluetooth MAC address from Windows PnP instance IDs & HID paths:
/// - `BTHLE\DEV_AABBCCDDEEFF\...`
/// - `BTHENUM\DEV_AABBCCDDEEFF\...`
/// - `BTHLEDEVICE\{00001812-...}_DEV_VID&..._AABBCCDDEEFF\...`
/// - `BTHENUM\{00001124-...}\8&...&AABBCCDDEEFF_C00000000`
pub fn extract_bth_mac_from_pnp_id(id: &str) -> Option<u64> {
    let upper = id.to_ascii_uppercase();
    if !(upper.contains("BTH") || upper.contains("00001812") || upper.contains("00001124")) {
        return None;
    }

    // 1. Explicit `DEV_<12HEX>` token (BTHLE\DEV_... or BTHENUM\DEV_...)
    if let Some(pos) = upper.find(r"\DEV_") {
        let rest = &upper[pos + 5..];
        if rest.len() >= 12 {
            if let Some(mac) = parse_bth_mac_str(&rest[..12]) {
                return Some(mac);
            }
        }
    }

    // 2. Classic BT HID instance suffix `...&<12HEX>_C00000000`
    if let Some(pos) = upper.find("_C00000") {
        if pos >= 12 {
            let candidate = &upper[pos - 12..pos];
            if let Some(mac) = parse_bth_mac_str(candidate) {
                return Some(mac);
            }
        }
    }

    // 3. Scan underscore/ampersand/backslash/hash-delimited tokens for a 12-hex MAC
    //    (skipping 12-hex GUID tails inside `{...-...-...-...-00805F9B34FB}`)
    let mut in_braces = false;
    let mut cleaned = String::with_capacity(upper.len());
    for ch in upper.chars() {
        match ch {
            '{' => {
                in_braces = true;
                cleaned.push(' ');
            }
            '}' => {
                in_braces = false;
                cleaned.push(' ');
            }
            _ if in_braces => {}
            '_' | '&' | '\\' | '#' | '/' => cleaned.push(' '),
            _ => cleaned.push(ch),
        }
    }
    for tok in cleaned.split_whitespace().rev() {
        if tok.len() == 12 {
            if let Some(mac) = parse_bth_mac_str(tok) {
                return Some(mac);
            }
        }
    }
    None
}

fn read_utf16_prop_string(buf: &[u8]) -> Option<String> {
    let u16s: Vec<u16> = buf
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

fn query_devnode_bth_address_prop(dev_inst: u32) -> Option<u64> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut size = 0u32;
    let _ = unsafe {
        CM_Get_DevNode_PropertyW(
            dev_inst,
            &PKEY_BLUETOOTH_DEVICE_ADDRESS,
            &mut prop_type,
            None,
            &mut size,
            0,
        )
    };
    if size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe {
        CM_Get_DevNode_PropertyW(
            dev_inst,
            &PKEY_BLUETOOTH_DEVICE_ADDRESS,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    } == CR_SUCCESS
    {
        if let Some(s) = read_utf16_prop_string(&buf) {
            return parse_bth_mac_str(&s);
        }
    }
    None
}

fn query_interface_bth_address_prop(hid_device_path: &str) -> Option<u64> {
    let path_w = to_wide(hid_device_path);
    let mut prop_type = DEVPROPTYPE::default();
    let mut size = 0u32;
    let _ = unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path_w.as_ptr()),
            &PKEY_BLUETOOTH_DEVICE_ADDRESS,
            &mut prop_type,
            None,
            &mut size,
            0,
        )
    };
    if size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path_w.as_ptr()),
            &PKEY_BLUETOOTH_DEVICE_ADDRESS,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    } == CR_SUCCESS
    {
        if let Some(s) = read_utf16_prop_string(&buf) {
            return parse_bth_mac_str(&s);
        }
    }
    None
}

/// Resolves the 48-bit Bluetooth MAC (`BTH_ADDR`) for a Bluetooth HID controller via:
/// 1. Windows `PKEY_DeviceInterface_Bluetooth_DeviceAddress` on interface & ancestor devnodes
/// 2. PnP instance IDs along the parent chain (`BTHLE\DEV_...`, `BTHENUM\...`, `BTHLEDEVICE\...`)
/// 3. HID device path / HID serial number string (e.g., DualSense / DS4 report MAC as serial)
pub fn resolve_bluetooth_address(hid_device_path: &str) -> Option<u64> {
    if let Some(mac) = query_interface_bth_address_prop(hid_device_path) {
        return Some(mac);
    }

    if let Some(hid_instance) = query_interface_instance_id(hid_device_path) {
        if let Some(mac) = extract_bth_mac_from_pnp_id(&hid_instance) {
            return Some(mac);
        }

        let mut hid_inst_w = to_wide(&hid_instance);
        let mut current: u32 = 0;
        if unsafe {
            CM_Locate_DevNodeW(
                &mut current,
                PCWSTR(hid_inst_w.as_mut_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            )
        } == CR_SUCCESS
        {
            if let Some(mac) = query_devnode_bth_address_prop(current) {
                return Some(mac);
            }
            for _ in 0..6 {
                let mut parent: u32 = 0;
                if unsafe { CM_Get_Parent(&mut parent, current, 0) } != CR_SUCCESS {
                    break;
                }
                current = parent;
                if let Some(mac) = query_devnode_bth_address_prop(current) {
                    return Some(mac);
                }
                let mut id_buf = [0u16; 512];
                if unsafe { CM_Get_Device_IDW(current, &mut id_buf, 0) } == CR_SUCCESS {
                    let end = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
                    let id_str = String::from_utf16_lossy(&id_buf[..end]);
                    if let Some(mac) = extract_bth_mac_from_pnp_id(&id_str) {
                        return Some(mac);
                    }
                }
            }
        }
    }

    if let Some(mac) = extract_bth_mac_from_pnp_id(hid_device_path) {
        return Some(mac);
    }

    // Fallback: Classic BT controllers like DualSense / DS4 expose their BT MAC as HID serial
    let path_w = to_wide(hid_device_path);
    if let Ok(h) = unsafe {
        CreateFileW(
            PCWSTR(path_w.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    } {
        if h != INVALID_HANDLE_VALUE && !h.is_invalid() {
            let serial = read_hid_serial(h);
            unsafe {
                let _ = CloseHandle(h);
            }
            if let Some(mac) = parse_bth_mac_str(&serial) {
                return Some(mac);
            }
        }
    }

    None
}

/// Sends `IOCTL_BTH_DISCONNECT_DEVICE` (`0x0041000C`) directly to every local Windows Bluetooth
/// radio handle (`bthport.sys`) via `BluetoothAPIs.dll` to immediately drop the radio link
/// without unpairing the device.
fn bth_disconnect_via_radio_ioctl(bt_addr: u64) -> Result<usize, String> {
    let apis = load_bluetooth_apis()?;
    let params = BluetoothFindRadioParams {
        dw_size: size_of::<BluetoothFindRadioParams>() as u32,
    };
    let mut h_radio = HANDLE::default();
    let h_find = unsafe { (apis.find_first_radio)(&params, &mut h_radio) };
    if h_find.is_invalid() || h_find.0.is_null() {
        return Err("No active Windows Bluetooth radio found".into());
    }

    let mut radios_checked = 0usize;
    let mut succeeded = 0usize;
    let mut last_err = 0u32;

    loop {
        radios_checked += 1;
        let mut addr = bt_addr;
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h_radio,
                IOCTL_BTH_DISCONNECT_DEVICE,
                Some((&mut addr as *mut u64).cast()),
                size_of::<u64>() as u32,
                None,
                0,
                Some(&mut returned),
                None,
            )
        };
        match ok {
            Ok(()) => {
                succeeded += 1;
                crate::log_info!(
                    "Bluetooth IOCTL_BTH_DISCONNECT_DEVICE succeeded on radio #{radios_checked} for {}",
                    format_bth_addr(bt_addr)
                );
            }
            Err(_) => {
                last_err = unsafe { GetLastError().0 };
                crate::log_info!(
                    "Bluetooth IOCTL_BTH_DISCONNECT_DEVICE radio #{radios_checked} returned Win32 error {last_err} for {}",
                    format_bth_addr(bt_addr)
                );
            }
        }

        unsafe {
            let _ = CloseHandle(h_radio);
        }

        h_radio = HANDLE::default();
        if unsafe { (apis.find_next_radio)(h_find, &mut h_radio) } == 0 {
            break;
        }
    }

    unsafe {
        let _ = (apis.find_radio_close)(h_find);
    }

    if succeeded > 0 {
        Ok(succeeded)
    } else {
        Err(format!(
            "IOCTL_BTH_DISCONNECT_DEVICE failed across {radios_checked} radio(s) (Win32 error {last_err})"
        ))
    }
}

/// Classic Bluetooth fallback via `BluetoothSetServiceState` (`BluetoothAPIs.dll`):
/// toggles the HID service off then back on so Windows drops the active connection while
/// keeping pairing intact.
fn bth_toggle_classic_hid_service(bt_addr: u64) -> Result<(), String> {
    let apis = load_bluetooth_apis()?;
    let Some(set_svc) = apis.set_service_state else {
        return Err("BluetoothSetServiceState unavailable".into());
    };
    let dev_info = BluetoothDeviceInfo {
        dw_size: size_of::<BluetoothDeviceInfo>() as u32,
        address: bt_addr,
        ul_class_of_device: 0,
        f_connected: 0,
        f_remembered: 0,
        f_authenticated: 0,
        st_last_seen: [0; 8],
        st_last_used: [0; 8],
        sz_name: [0; 248],
    };

    let err_off = unsafe {
        set_svc(
            HANDLE::default(),
            &dev_info,
            &GUID_HID_SERVICE,
            BLUETOOTH_SERVICE_DISABLE,
        )
    };
    if err_off != 0 {
        return Err(format!("BluetoothSetServiceState(DISABLE) failed: error {err_off}"));
    }

    std::thread::sleep(Duration::from_millis(1400));
    let _ = unsafe {
        set_svc(
            HANDLE::default(),
            &dev_info,
            &GUID_HID_SERVICE,
            BLUETOOTH_SERVICE_ENABLE,
        )
    };
    Ok(())
}

fn is_hid_interface_present(hid_device_path: &str) -> bool {
    let path_w = to_wide(hid_device_path);
    match unsafe {
        CreateFileW(
            PCWSTR(path_w.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    } {
        Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => {
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        _ => false,
    }
}

fn wait_until_hid_gone(hid_device_path: &str, max_wait_ms: u64) -> bool {
    let steps = (max_wait_ms / 150).max(1);
    for _ in 0..steps {
        std::thread::sleep(Duration::from_millis(150));
        if !is_hid_interface_present(hid_device_path) {
            return true;
        }
    }
    !is_hid_interface_present(hid_device_path)
}

/// Xbox Series BLE firmware aggressively searches & auto-reconnects for ~60s after link loss
/// before powering itself down; holding its GATT nodes off for 65s lets it power off cleanly.
const XBOX_BLE_POWEROFF_HOLD_SECS: u64 = 65;

fn pending_reenable_nodes() -> &'static Mutex<Vec<String>> {
    static PENDING: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(Vec::new()))
}

/// Immediately re-enables any BLE GATT nodes that are still waiting on an Xbox power-off cooldown
/// (called on app shutdown so no controller is ever left disabled).
pub fn reenable_pending_ble_nodes() {
    let nodes: Vec<String> = {
        let mut guard = pending_reenable_nodes().lock();
        std::mem::take(&mut *guard)
    };
    if nodes.is_empty() {
        return;
    }
    crate::log_info!(
        "Shutdown: re-enabling {} pending BLE controller node(s)",
        nodes.len()
    );
    for id in &nodes {
        let _ = enable_devnode_by_id(id);
    }
}

fn enable_devnode_by_id(instance_id: &str) -> bool {
    let mut id_w = to_wide(instance_id);
    let mut dev_inst: u32 = 0;
    if unsafe {
        CM_Locate_DevNodeW(
            &mut dev_inst,
            PCWSTR(id_w.as_mut_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    } == CR_SUCCESS
    {
        unsafe { CM_Enable_DevNode(dev_inst, 0) == CR_SUCCESS }
    } else {
        false
    }
}

const CM_DISABLE_POLITE: u32 = 0x0000_0000;
const CM_DISABLE_ABSOLUTE: u32 = 0x0000_0001;
const CM_DISABLE_UI_NOT_OK: u32 = 0x0000_0004;
const CR_REMOVE_VETOED_CODE: u32 = 0x17;

fn is_root_usb_pnp_id(upper: &str) -> bool {
    upper.starts_with(r"USB\VID_") && !upper.contains("&MI_") && !upper.contains("&IG_")
}

fn disable_devnode_by_id(instance_id: &str) -> Result<(), u32> {
    let mut id_w = to_wide(instance_id);
    let mut dev_inst: u32 = 0;
    let loc = unsafe {
        CM_Locate_DevNodeW(
            &mut dev_inst,
            PCWSTR(id_w.as_mut_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    if loc != CR_SUCCESS {
        return Err(loc.0);
    }
    let dis = unsafe { CM_Disable_DevNode(dev_inst, CM_DISABLE_POLITE | CM_DISABLE_UI_NOT_OK) };
    if dis == CR_SUCCESS {
        return Ok(());
    }
    if dis.0 == CR_REMOVE_VETOED_CODE {
        crate::log_info!(
            "CM_Disable_DevNode polite disable vetoed on {instance_id} (CR=0x17); retrying with CM_DISABLE_ABSOLUTE"
        );
        let forced =
            unsafe { CM_Disable_DevNode(dev_inst, CM_DISABLE_ABSOLUTE | CM_DISABLE_UI_NOT_OK) };
        if forced == CR_SUCCESS {
            return Ok(());
        }
        return Err(forced.0);
    }
    Err(dis.0)
}

/// Collects ALL disableable `BTHLEDEVICE\*` GATT service children under the controller's
/// `BTHLE\DEV_<MAC>` parent (HID-over-GATT `00001812`, Battery `0000180F`, Device Info `0000180A`,
/// and Xbox vendor GATT services) so no sibling service keeps the BLE ACL link alive.
fn resolve_all_ble_service_nodes(hid_device_path: &str) -> Vec<String> {
    let mut result = Vec::new();
    let Some(hid_instance) = query_interface_instance_id(hid_device_path) else {
        return result;
    };
    let mut hid_inst_w = to_wide(&hid_instance);
    let mut current: u32 = 0;
    if unsafe {
        CM_Locate_DevNodeW(
            &mut current,
            PCWSTR(hid_inst_w.as_mut_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    } != CR_SUCCESS
    {
        return result;
    }

    // Walk up to the root `BTHLE\DEV_<MAC>` node
    let mut bthle_dev: Option<u32> = None;
    let mut first_bthle_service: Option<String> = None;
    for _ in 0..6 {
        let mut parent: u32 = 0;
        if unsafe { CM_Get_Parent(&mut parent, current, 0) } != CR_SUCCESS {
            break;
        }
        current = parent;

        let mut id_buf = [0u16; 512];
        if unsafe { CM_Get_Device_IDW(current, &mut id_buf, 0) } != CR_SUCCESS {
            break;
        }
        let end = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
        let id_str = String::from_utf16_lossy(&id_buf[..end]);
        let upper = id_str.to_ascii_uppercase();

        if upper.starts_with(r"BTHLEDEVICE\") && first_bthle_service.is_none() {
            first_bthle_service = Some(id_str);
        } else if upper.starts_with(r"BTHLE\DEV_") {
            bthle_dev = Some(current);
            break;
        }
    }

    if let Some(root_dev) = bthle_dev {
        let mut child: u32 = 0;
        if unsafe { CM_Get_Child(&mut child, root_dev, 0) } == CR_SUCCESS {
            loop {
                let mut id_buf = [0u16; 512];
                if unsafe { CM_Get_Device_IDW(child, &mut id_buf, 0) } == CR_SUCCESS {
                    let end = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
                    let id_str = String::from_utf16_lossy(&id_buf[..end]);
                    if id_str.to_ascii_uppercase().starts_with(r"BTHLEDEVICE\") {
                        result.push(id_str);
                    }
                }
                let mut next: u32 = 0;
                if unsafe { CM_Get_Sibling(&mut next, child, 0) } != CR_SUCCESS {
                    break;
                }
                child = next;
            }
        }
    }

    if result.is_empty() {
        if let Some(svc) = first_bthle_service.or_else(|| resolve_disableable_pnp_id(hid_device_path))
        {
            result.push(svc);
        }
    }
    result
}

/// Resolves the best disableable PnP node for fallback cycling:
/// - For BLE HOGP (e.g., Xbox BLE): prefers `BTHLEDEVICE\{00001812-...}` (the `HidOverGatt`
///   service node that actually unloads GATT sessions) rather than the non-disableable `BTHLE\DEV_`
///   parent container.
/// - For USB wired: prefers the root `USB\VID_...` device node.
pub fn resolve_disableable_pnp_id(hid_device_path: &str) -> Option<String> {
    let hid_instance = query_interface_instance_id(hid_device_path)?;
    let mut hid_inst_w = to_wide(&hid_instance);
    let mut current: u32 = 0;
    if unsafe {
        CM_Locate_DevNodeW(
            &mut current,
            PCWSTR(hid_inst_w.as_mut_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    } != CR_SUCCESS
    {
        return Some(hid_instance);
    }

    let mut fallback = hid_instance;
    for _ in 0..6 {
        let mut parent: u32 = 0;
        if unsafe { CM_Get_Parent(&mut parent, current, 0) } != CR_SUCCESS {
            break;
        }
        current = parent;

        let mut id_buf = [0u16; 512];
        if unsafe { CM_Get_Device_IDW(current, &mut id_buf, 0) } != CR_SUCCESS {
            break;
        }
        let end = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
        let id_str = String::from_utf16_lossy(&id_buf[..end]);
        let upper = id_str.to_ascii_uppercase();

        if upper.starts_with(r"BTHLEDEVICE\") {
            return Some(id_str);
        }
        if is_root_usb_pnp_id(&upper) {
            return Some(id_str);
        }
        if upper.starts_with(r"BTHENUM\{") || upper.starts_with(r"USB\VID_") {
            fallback = id_str;
        }
    }

    Some(fallback)
}

/// Cycles one or more PnP device nodes (disable all -> optional BT radio IOCTL -> hold -> re-enable).
/// When `hold_secs > 5` (e.g. Xbox Series BLE 65s power-off window), returns immediately after
/// dropping the link while a background timer (or PowerShell) re-enables the nodes once the
/// controller has powered down.
fn cycle_pnp_nodes(
    instance_ids: &[String],
    bt_addr: Option<u64>,
    hold_secs: u64,
) -> Result<(), String> {
    if instance_ids.is_empty() {
        return Err("No disableable PnP nodes found".into());
    }

    if crate::hardware::services::is_elevated() {
        let mut disabled = Vec::new();
        let mut last_err = 0u32;
        for id in instance_ids {
            match disable_devnode_by_id(id) {
                Ok(()) => disabled.push(id.clone()),
                Err(cr) => {
                    last_err = cr;
                    crate::log_info!("CM_Disable_DevNode skipped {id} (CR={cr:#X})");
                }
            }
        }
        if disabled.is_empty() {
            if last_err == CR_REMOVE_VETOED_CODE {
                return Err(
                    "USB/PnP reset vetoed by Windows (XboxService / GameInput holds device open) — unplug USB cable or close active game (CR=0x17)"
                        .into(),
                );
            }
            return Err(format!("CM_Disable_DevNode failed (CR={last_err:#X})"));
        }

        // Now that all GATT services are unloaded, immediately drop the BLE radio link
        if let Some(mac) = bt_addr {
            std::thread::sleep(Duration::from_millis(120));
            let _ = bth_disconnect_via_radio_ioctl(mac);
        }

        if hold_secs > 5 {
            // Non-blocking background re-enable so UI updates immediately while Xbox BLE powers off
            {
                let mut guard = pending_reenable_nodes().lock();
                for id in &disabled {
                    if !guard.contains(id) {
                        guard.push(id.clone());
                    }
                }
            }
            let bg_nodes = disabled;
            std::thread::Builder::new()
                .name("ble-reenable-timer".into())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs(hold_secs));
                    let mut guard = pending_reenable_nodes().lock();
                    for id in &bg_nodes {
                        if let Some(pos) = guard.iter().position(|x| x == id) {
                            guard.remove(pos);
                            let _ = enable_devnode_by_id(id);
                        }
                    }
                    crate::log_info!(
                        "Re-enabled {} BLE controller node(s) after {hold_secs}s cooldown",
                        bg_nodes.len()
                    );
                })
                .ok();
            Ok(())
        } else {
            std::thread::sleep(Duration::from_millis((hold_secs * 1000).max(1800)));
            for id in &disabled {
                let _ = enable_devnode_by_id(id);
            }
            Ok(())
        }
    } else {
        // Single-quoted PowerShell array avoids `&` / `{}` escaping issues and Start-Sleep works
        // cleanly without console stdin.
        let id_list = instance_ids
            .iter()
            .map(|id| format!("'{}'", id.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(",");
        let sleep_ms = if hold_secs > 5 {
            hold_secs * 1000
        } else {
            1800
        };
        let cmd = format!(
            "-NoProfile -WindowStyle Hidden -Command \"$ids=@({id_list}); foreach($i in $ids){{ Disable-PnpDevice -InstanceId $i -Confirm:$false -ErrorAction SilentlyContinue }}; Start-Sleep -Milliseconds {sleep_ms}; foreach($i in $ids){{ Enable-PnpDevice -InstanceId $i -Confirm:$false -ErrorAction SilentlyContinue }}\""
        );
        let verb = to_wide("runas");
        let file = to_wide("powershell.exe");
        let params = to_wide(&cmd);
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
            if let Some(mac) = bt_addr {
                std::thread::sleep(Duration::from_millis(900));
                let _ = bth_disconnect_via_radio_ioctl(mac);
            }
            if hold_secs <= 5 {
                std::thread::sleep(Duration::from_millis(1600));
            } else {
                // PowerShell keeps running the 65s hold + re-enable silently in the background
                std::thread::sleep(Duration::from_millis(700));
            }
            Ok(())
        } else {
            Err("UAC prompt cancelled — administrator rights required for BLE/USB fallback disconnect".into())
        }
    }
}

/// Disconnects any controller slot cleanly without unpairing:
/// - **Bluetooth (Classic & BLE)**: wires directly into Windows' Bluetooth radio stack
///   (`BluetoothAPIs.dll` -> `bthport.sys` `IOCTL_BTH_DISCONNECT_DEVICE`), with automatic
///   Classic HID service toggle or multi-service BLE GATT unload fallback.
/// - **Xbox Series BLE**: unloads ALL sibling `BTHLEDEVICE\*` services (HID, Battery, Device Info,
///   vendor GATT) and holds them off for 65s so the controller powers itself down instead of
///   immediately auto-reconnecting.
/// - **USB Wired**: cleanly cycles the USB PnP node.
pub fn disconnect_device(
    hid_device_path: &str,
    kind: ControllerKind,
    label: &str,
) -> Result<String, String> {
    let parent_key = hid_parent_device_key(hid_device_path);
    let path_lower = hid_device_path.to_ascii_lowercase();
    let is_bt = detect_transport(&path_lower, &parent_key) == ControllerTransport::Bluetooth;
    let is_ble = path_lower.contains("bthle")
        || parent_key.contains("bthle")
        || path_lower.contains("00001812")
        || parent_key.contains("00001812");

    if is_bt {
        let bt_addr = resolve_bluetooth_address(hid_device_path);
        match bt_addr {
            Some(mac) => {
                let mac_str = format_bth_addr(mac);
                crate::log_info!(
                    "Controller {label}: disconnecting via Windows Bluetooth stack (MAC {mac_str}, BLE={is_ble}, kind={kind:?})"
                );

                // Xbox Series BLE exposes sibling GATT services (Battery/DeviceInfo/Vendor) AND
                // aggressively auto-reconnects for ~60s after link loss. Unload ALL its BTHLEDEVICE\*
                // services + fire IOCTL + hold 65s so it actually powers off cleanly.
                if is_ble && kind == ControllerKind::Xbox {
                    let ble_nodes = resolve_all_ble_service_nodes(hid_device_path);
                    crate::log_info!(
                        "Xbox BLE {label}: unloading {} GATT service node(s) + dropping radio link ({mac_str}) for {XBOX_BLE_POWEROFF_HOLD_SECS}s power-off window",
                        ble_nodes.len()
                    );
                    if !ble_nodes.is_empty() {
                        cycle_pnp_nodes(&ble_nodes, Some(mac), XBOX_BLE_POWEROFF_HOLD_SECS).map(
                            |()| {
                                format!(
                                    "{label} disconnected ({mac_str}) — holding BLE {XBOX_BLE_POWEROFF_HOLD_SECS}s so it powers off"
                                )
                            },
                        )
                    } else {
                        bth_disconnect_via_radio_ioctl(mac).map(|_| {
                            format!("{label} disconnect sent via Windows Bluetooth ({mac_str})")
                        })
                    }
                } else {
                    // 1. Primary path: Native Windows bthport.sys IOCTL_BTH_DISCONNECT_DEVICE (no UAC needed)
                    let ioctl_res = bth_disconnect_via_radio_ioctl(mac);
                    if ioctl_res.is_ok() && wait_until_hid_gone(hid_device_path, 900) {
                        crate::log_info!(
                            "Controller {label}: disconnected via Windows Bluetooth ({mac_str})"
                        );
                        Ok(format!("{label} disconnected via Windows Bluetooth ({mac_str})"))
                    } else if !is_ble {
                        // 2A. Classic Bluetooth fallback: toggle HID service via BluetoothAPIs.dll
                        crate::log_info!(
                            "Controller {label}: Classic BT still present after IOCTL; toggling Windows BT HID service ({mac_str})"
                        );
                        match bth_toggle_classic_hid_service(mac) {
                            Ok(()) => {
                                Ok(format!("{label} disconnected via Windows Bluetooth ({mac_str})"))
                            }
                            Err(svc_err) => {
                                if let Some(node) = resolve_disableable_pnp_id(hid_device_path) {
                                    cycle_pnp_nodes(&[node], Some(mac), 2)
                                        .map(|()| format!("{label} disconnected ({mac_str})"))
                                        .map_err(|e| format!("{svc_err}; fallback: {e}"))
                                } else {
                                    Err(svc_err)
                                }
                            }
                        }
                    } else {
                        // 2B. BLE HOGP fallback: unload all BTHLEDEVICE\* services + IOCTL
                        let ble_nodes = resolve_all_ble_service_nodes(hid_device_path);
                        crate::log_info!(
                            "Controller {label}: BLE link held by HidOverGatt; unloading {} BLE service(s) + dropping radio link ({mac_str})",
                            ble_nodes.len()
                        );
                        if !ble_nodes.is_empty() {
                            cycle_pnp_nodes(&ble_nodes, Some(mac), 2).map(|()| {
                                format!("{label} disconnected via Windows Bluetooth ({mac_str})")
                            })
                        } else if let Err(e) = ioctl_res {
                            Err(e)
                        } else {
                            Ok(format!(
                                "{label} disconnect sent to Windows Bluetooth ({mac_str})"
                            ))
                        }
                    }
                }
            }
            None => {
                crate::log_info!(
                    "Controller {label}: could not extract Bluetooth MAC from {parent_key}; falling back to PnP cycle"
                );
                let nodes = if is_ble {
                    resolve_all_ble_service_nodes(hid_device_path)
                } else {
                    resolve_disableable_pnp_id(hid_device_path).into_iter().collect()
                };
                if nodes.is_empty() {
                    Err(format!(
                        "Could not resolve Bluetooth MAC or PnP ID for {label}"
                    ))
                } else {
                    let hold = if is_ble && kind == ControllerKind::Xbox {
                        XBOX_BLE_POWEROFF_HOLD_SECS
                    } else {
                        2
                    };
                    cycle_pnp_nodes(&nodes, None, hold).map(|()| format!("{label} disconnected"))
                }
            }
        }
    } else {
        // Wired USB controller
        let node = resolve_disableable_pnp_id(hid_device_path)
            .ok_or_else(|| format!("Could not resolve USB PnP ID for {label}"))?;
        crate::log_info!("Controller {label}: cycling wired USB PnP node {node}");
        cycle_pnp_nodes(&[node], None, 2).map(|()| format!("{label} USB reset sent"))
    }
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

    fn fake_dev(idx: usize, transport: ControllerTransport, kind: ControllerKind) -> ControllerDevice {
        ControllerDevice {
            slot_index: 0,
            name: format!("Pad {idx}"),
            kind,
            transport,
            vid: 0x054C,
            pid: 0x0CE6,
            device_path: format!("path_{idx:02}"),
        }
    }

    #[test]
    fn enforces_max_7_bt_plus_usb_up_to_8_total() {
        // 8 Bluetooth + 2 USB -> should keep 7 BT + 1 USB = 8 total, dropping 1 BT overflow
        let mut raw = Vec::new();
        for i in 0..8 {
            raw.push(fake_dev(i, ControllerTransport::Bluetooth, ControllerKind::DualSense));
        }
        raw.push(fake_dev(8, ControllerTransport::Usb, ControllerKind::DualSense));
        raw.push(fake_dev(9, ControllerTransport::Usb, ControllerKind::Xbox));

        let (kept, bt_dropped) = enforce_slot_limits(raw);
        assert_eq!(kept.len(), 8);
        assert_eq!(bt_dropped, 1);
        assert_eq!(
            kept.iter().filter(|d| d.transport == ControllerTransport::Bluetooth).count(),
            7
        );
        assert_eq!(
            kept.iter().filter(|d| d.transport == ControllerTransport::Usb).count(),
            1
        );
        assert_eq!(kept[0].slot_index, 1);
        assert_eq!(kept[7].slot_index, 8);
    }

    #[test]
    fn allows_8_usb_wired_controllers() {
        let raw: Vec<_> = (0..10)
            .map(|i| fake_dev(i, ControllerTransport::Usb, ControllerKind::Xbox))
            .collect();
        let (kept, bt_dropped) = enforce_slot_limits(raw);
        assert_eq!(kept.len(), 8);
        assert_eq!(bt_dropped, 0);
    }

    #[test]
    fn preserves_connection_order_instead_of_shunting_to_slot_1() {
        let mut tracker = ConnectionOrderTracker::default();

        // Connect controller Z first (alphabetically higher path)
        let dev_z = fake_dev(9, ControllerTransport::Bluetooth, ControllerKind::DualSense);
        let s1 = tracker.order_candidates(vec![("key_z".into(), 1000, dev_z.clone())]);
        assert_eq!(s1[0].name, "Pad 9");

        // Connect controller A second (alphabetically LOWER path, returned first by OS!)
        let dev_a = fake_dev(1, ControllerTransport::Bluetooth, ControllerKind::Xbox);
        let s2 = tracker.order_candidates(vec![
            ("key_a".into(), 2000, dev_a.clone()),
            ("key_z".into(), 1000, dev_z.clone()),
        ]);
        let (slots2, _) = enforce_slot_limits(s2);
        assert_eq!(slots2[0].name, "Pad 9");
        assert_eq!(slots2[0].slot_index, 1);
        assert_eq!(slots2[1].name, "Pad 1");
        assert_eq!(slots2[1].slot_index, 2);

        // Disconnect Pad 9, then reconnect it -> should move behind Pad 1
        let s3 = tracker.order_candidates(vec![("key_a".into(), 2000, dev_a.clone())]);
        assert_eq!(s3.len(), 1);
        assert_eq!(s3[0].name, "Pad 1");

        let s4 = tracker.order_candidates(vec![
            ("key_z".into(), 3000, dev_z),
            ("key_a".into(), 2000, dev_a),
        ]);
        let (slots4, _) = enforce_slot_limits(s4);
        assert_eq!(slots4[0].name, "Pad 1");
        assert_eq!(slots4[1].name, "Pad 9");
    }

    #[test]
    fn classifies_wired_xbox_02ff_and_skips_ig_bridge_for_root_usb() {
        assert_eq!(
            classify_controller(0x045E, 0x02FF).map(|(k, _)| k),
            Some(ControllerKind::Xbox)
        );
        assert_eq!(
            classify_controller(0x045E, 0x02FE).map(|(k, _)| k),
            Some(ControllerKind::Xbox)
        );
        assert!(!is_root_usb_pnp_id(
            r"USB\VID_045E&PID_02FF&IG_00\00&00&00004EC7138AED7E"
        ));
        assert!(!is_root_usb_pnp_id(
            r"USB\VID_054C&PID_0CE6&MI_03\8&1DC14B6F&0&0003"
        ));
        assert!(is_root_usb_pnp_id(
            r"USB\VID_045E&PID_0B12\3039564C30323136373632333434"
        ));
    }

    #[test]
    fn startup_orders_simultaneous_devices_by_arrival_filetime() {
        let mut tracker = ConnectionOrderTracker::default();
        let older = fake_dev(5, ControllerTransport::Bluetooth, ControllerKind::DualSense);
        let newer = fake_dev(1, ControllerTransport::Usb, ControllerKind::Xbox);
        // Newer appears first in Windows enumeration, but older has earlier LastArrivalDate
        let ordered = tracker.order_candidates(vec![
            ("key_newer".into(), 200_000, newer),
            ("key_older".into(), 100_000, older),
        ]);
        assert_eq!(ordered[0].name, "Pad 5");
        assert_eq!(ordered[1].name, "Pad 1");
    }

    #[test]
    fn strip_interface_guid_preserves_distinct_ble_paths() {
        let p1 = r"\\?\hid#{00001812-0000-1000-8000-00805f9b34fb}_dev_vid&02045e_aabbcc#8&1#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let p2 = r"\\?\hid#{00001812-0000-1000-8000-00805f9b34fb}_dev_vid&02045e_112233#8&2#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_ne!(strip_interface_guid(p1), strip_interface_guid(p2));
        assert!(strip_interface_guid(p1).contains("aabbcc"));
        assert!(strip_interface_guid(p2).contains("112233"));
    }

    #[test]
    fn bluetooth_device_info_matches_win32_abi_size() {
        assert_eq!(size_of::<BluetoothDeviceInfo>(), 560);
    }

    #[test]
    fn extracts_bluetooth_mac_from_windows_pnp_ids() {
        assert_eq!(
            extract_bth_mac_from_pnp_id(r"BTHLE\DEV_AABBCCDDEEFF\8&1234&0&AABBCCDDEEFF"),
            Some(0xAABB_CCDD_EEFF)
        );
        assert_eq!(
            extract_bth_mac_from_pnp_id(
                r"BTHLEDEVICE\{00001812-0000-1000-8000-00805f9b34fb}_DEV_VID&02045E_PID&0B13_REV&0517_112233445566\9&12345&0"
            ),
            Some(0x1122_3344_5566)
        );
        assert_eq!(
            extract_bth_mac_from_pnp_id(
                r"BTHENUM\{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054C_PID&0CE6\8&123456&0&843095AABBCC_C00000000"
            ),
            Some(0x8430_95AA_BBCC)
        );
        assert_eq!(
            extract_bth_mac_from_pnp_id(r"USB\VID_054C&PID_0CE6\6&12345&0&2"),
            None
        );
        assert_eq!(parse_bth_mac_str("NotAMac"), None);
        assert_eq!(format_bth_addr(0x8430_95AA_BBCC), "84:30:95:AA:BB:CC");
    }
}
