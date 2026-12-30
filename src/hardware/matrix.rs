//! Native USB HID + WinUSB driver and 22×16 (255-LED) animation engine
//! for the ASUS ROG RYUO III (`VID_0B05&PID_1A51`) front-panel LED pixel display.
//!
//! Wire protocol verified against `AacAIOFanHal_x64.dll` (`S452Mx`):
//! - Control (`MI_01`, HID `0xFF72`, 65-byte reports):
//!   - `[0xEC, 0x42, 0x01, 0x00, 0x00, ...]` (`setMatrixLEDSwitchMode`)
//!   - `[0xEC, 0x7F, 0x04, 0x00, 0x03, 0x00, 0x00, ...]` (`setEnableFileTransfer`, 768B)
//! - Pixel stream (`MI_00`, WinUSB `{1B98008E-2E40-4B17-8196-A5E64624CE06}`):
//!   - 768-byte Bulk OUT write: 16 blocks × 48 bytes (16 R, 16 G, 16 B) for LEDs `1..=255` + 1 pad.
//!   - Followed by 65-byte HID input ACK (`[0xEE, 0x40, 0x00, ...]`).

use crate::config::{
    CalibrationPattern, FirePalette, MatrixConfig, MatrixMode, MatrixTelemetrySource,
};
use crate::hardware::aura::{enumerate_asus_hid, HidEndpoint};
use crate::hardware::sensors::SensorSnapshot;
use chrono::Local;
use image::AnimationDecoder;
use parking_lot::Mutex;
use std::ffi::{c_void, OsStr};
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::{GUID, PCSTR, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, ERROR_ACCESS_DENIED, ERROR_IO_PENDING,
    ERROR_SHARING_VIOLATION, HANDLE, HMODULE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush,
    GetDC, GetDIBits, ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

pub const PID_ROG_RYUO_III: u16 = 0x1A51;
pub const MATRIX_COLS: usize = 22;
pub const MATRIX_ROWS: usize = 16;
pub const MATRIX_LEDS: usize = 255;
pub const MATRIX_PAYLOAD_BYTES: usize = 768;

/// WinUSB device interface GUID for ROG RYUO III (`MI_00`).
const GUID_S452_WINUSB: GUID = GUID::from_values(
    0x1B98_008E,
    0x2E40,
    0x4B17,
    [0x81, 0x96, 0xA5, 0xE6, 0x46, 0x24, 0xCE, 0x06],
);

/// Physical 22×16 circular LED index map (`1..=255` active LEDs, `0` = empty).
pub const LED_MAP: [[u8; MATRIX_COLS]; MATRIX_ROWS] = [
    [  0,  0,  0,  0,  0,  0,  0, 26,  0,  7,  4, 20, 49,  2,  0,  0,  0,  0,  0,  0,  0,  0],
    [  0,  0,  0,  0,  0, 66, 14, 30, 42, 58, 23, 39, 36, 52, 18, 34,  1, 17,  0,  0,  0,  0],
    [  0,  0,  0,  0, 86,102, 82, 98, 46, 62, 11, 27, 55,  8,  5, 21, 50,  3, 33,  0,  0,  0],
    [  0,  0,  0,126,106,122,118, 71,114, 67, 15, 31, 43, 59, 24, 40, 37, 53, 19, 35,  0,  0],
    [  0,  0,131,147, 79, 95, 75, 91, 87,103, 83, 99, 47, 63, 12, 28, 56,  9,  6, 22, 51,  0],
    [  0,171,151,167,163,179,111,127,107,123,119, 72,115, 68, 16, 32, 44, 60, 25, 41, 38, 54],
    [  0,191,187,140,183,136,132,148, 80, 96, 76, 92, 88,104, 84,100, 48, 64, 13, 29, 57, 10],
    [  0,243,144,160,156,172,152,168,164,180,112,128,108,124,120, 73,116, 69, 65, 81, 45, 61],
    [  0,231,196,212,176,192,188,141,184,137,133,149,129,145, 77, 93, 89,105, 85,101, 97,113],
    [  0,250,247,200,228,244,193,209,157,173,153,169,165,181,161,177,109,125,121, 74,117, 70],
    [  0,  0,203,219,216,232,197,213,225,241,189,142,185,138,134,150,130,146, 78, 94, 90,  0],
    [  0,  0,253,206,235,251,248,201,229,245,194,210,158,174,154,170,166,182,162,178,110,  0],
    [  0,  0,  0,  0,222,238,204,220,217,233,198,214,226,242,190,143,186,139,135,  0,  0,  0],
    [  0,  0,  0,  0,208,224,254,207,236,252,249,202,230,246,195,211,159,175,155,  0,  0,  0],
    [  0,  0,  0,  0,  0,  0,240,  0,223,239,205,221,218,234,199,215,227,  0,  0,  0,  0,  0],
    [  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,255,  0,237,  0,  0,  0,  0,  0,  0,  0,  0,  0],
];

/// Packs 255 `[R, G, B]` LED values into the 768-byte planar 16-LED-block format expected by `S452Mx`.
pub fn encode_matrix_payload(leds_rgb: &[[u8; 3]; MATRIX_LEDS]) -> [u8; MATRIX_PAYLOAD_BYTES] {
    let mut padded = [[0u8; 3]; 256];
    padded[..MATRIX_LEDS].copy_from_slice(leds_rgb);
    let mut out = [0u8; MATRIX_PAYLOAD_BYTES];
    for block in 0..16 {
        let base_led = block * 16;
        let base_off = block * 48;
        for i in 0..16 {
            let rgb = padded[base_led + i];
            out[base_off + i] = rgb[0];
            out[base_off + 16 + i] = rgb[1];
            out[base_off + 32 + i] = rgb[2];
        }
    }
    out
}

/// Converts a 22×16 `[R, G, B]` grid into the 255-LED indexed array using `LED_MAP`.
pub fn grid_to_leds(grid: &[[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS]) -> [[u8; 3]; MATRIX_LEDS] {
    let mut leds = [[0u8; 3]; MATRIX_LEDS];
    for r in 0..MATRIX_ROWS {
        for c in 0..MATRIX_COLS {
            let id = LED_MAP[r][c];
            if id > 0 {
                leds[(id - 1) as usize] = grid[r][c];
            }
        }
    }
    leds
}

/// Normalized physical coordinates `(nx, ny)` in `[-1.0, 1.0]` (aspect-corrected circle).
#[inline]
pub fn physical_led_norm(col: usize, row: usize) -> (f32, f32) {
    let nx = (col as f32 - 11.0) / 10.0;
    let ny = (row as f32 - 7.5) / 7.5;
    (nx, ny)
}

/// Rotates physical `(nx, ny)` by `angle_deg` into logical upright coordinates `(ux, uy)`,
/// where `uy = -1.0` is straight UP in the user's PC case and `ux = +1.0` is straight RIGHT.
#[inline]
pub fn rotate_to_upright(nx: f32, ny: f32, angle_deg: i32, flip_h: bool) -> (f32, f32) {
    let rad = (angle_deg.rem_euclid(360) as f32).to_radians();
    let (s, c) = rad.sin_cos();
    let mut ux = nx * c - ny * s;
    let uy = nx * s + ny * c;
    if flip_h {
        ux = -ux;
    }
    (ux, uy)
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct MatrixInfo {
    pub hid_detected: bool,
    pub winusb_detected: bool,
    pub hid_path: Option<String>,
    pub winusb_path: Option<String>,
    pub last_error: Option<String>,
    pub frames_sent: u64,
    pub access_denied: bool,
}

impl MatrixInfo {
    pub fn is_ready(&self) -> bool {
        self.hid_detected && self.winusb_detected
    }

    pub fn is_detected(&self) -> bool {
        self.hid_detected || self.winusb_detected
    }
}

#[derive(Debug, Clone)]
pub struct MatrixPreviewFrame {
    pub grid: [[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS],
}

impl Default for MatrixPreviewFrame {
    fn default() -> Self {
        Self {
            grid: [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS],
        }
    }
}

// ============================================================================
// Dynamic winusb.dll FFI
// ============================================================================

#[repr(C)]
#[derive(Default)]
struct UsbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
}

#[repr(C)]
#[derive(Default)]
struct WinUsbPipeInfo {
    pipe_type: i32,
    pipe_id: u8,
    maximum_packet_size: u16,
    interval: u8,
}

type FnWinUsbInitialize = unsafe extern "system" fn(HANDLE, *mut *mut c_void) -> i32;
type FnWinUsbFree = unsafe extern "system" fn(*mut c_void) -> i32;
type FnWinUsbQueryInterfaceSettings =
    unsafe extern "system" fn(*mut c_void, u8, *mut UsbInterfaceDescriptor) -> i32;
type FnWinUsbQueryPipe =
    unsafe extern "system" fn(*mut c_void, u8, u8, *mut WinUsbPipeInfo) -> i32;
type FnWinUsbWritePipe =
    unsafe extern "system" fn(*mut c_void, u8, *const u8, u32, *mut u32, *mut OVERLAPPED) -> i32;

struct WinUsbApi {
    module: HMODULE,
    initialize: FnWinUsbInitialize,
    free: FnWinUsbFree,
    query_iface: FnWinUsbQueryInterfaceSettings,
    query_pipe: FnWinUsbQueryPipe,
    write_pipe: FnWinUsbWritePipe,
}

unsafe impl Send for WinUsbApi {}
unsafe impl Sync for WinUsbApi {}

impl WinUsbApi {
    fn load() -> Option<Self> {
        let w: Vec<u16> = OsStr::new("winusb.dll")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let module = unsafe { LoadLibraryW(PCWSTR(w.as_ptr())) }.ok()?;
        unsafe {
            let init = GetProcAddress(module, PCSTR(b"WinUsb_Initialize\0".as_ptr()))?;
            let free = GetProcAddress(module, PCSTR(b"WinUsb_Free\0".as_ptr()))?;
            let qi = GetProcAddress(module, PCSTR(b"WinUsb_QueryInterfaceSettings\0".as_ptr()))?;
            let qp = GetProcAddress(module, PCSTR(b"WinUsb_QueryPipe\0".as_ptr()))?;
            let wp = GetProcAddress(module, PCSTR(b"WinUsb_WritePipe\0".as_ptr()))?;
            Some(Self {
                module,
                initialize: std::mem::transmute(init),
                free: std::mem::transmute(free),
                query_iface: std::mem::transmute(qi),
                query_pipe: std::mem::transmute(qp),
                write_pipe: std::mem::transmute(wp),
            })
        }
    }
}

impl Drop for WinUsbApi {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

fn enumerate_winusb_path() -> Option<String> {
    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_S452_WINUSB),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }
    .ok()?;

    let mut found = None;
    let mut idx = 0u32;
    loop {
        let mut if_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(dev_info, None, &GUID_S452_WINUSB, idx, &mut if_data)
        }
        .is_err()
        {
            break;
        }
        idx += 1;

        let mut req_size = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(dev_info, &if_data, None, 0, Some(&mut req_size), None)
        };
        if req_size == 0 || req_size > 4096 {
            continue;
        }

        let mut buf = vec![0u8; req_size as usize];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe {
            (*detail).cbSize = if size_of::<usize>() == 8 { 8 } else { 6 };
        }
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(dev_info, &if_data, Some(detail), req_size, None, None)
        }
        .is_err()
        {
            continue;
        }

        let path_ptr = unsafe { (*detail).DevicePath.as_ptr() };
        let path_len = unsafe {
            let mut l = 0usize;
            while *path_ptr.add(l) != 0 && l < 1024 {
                l += 1;
            }
            l
        };
        let path = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path_ptr, path_len) });
        let lower = path.to_ascii_lowercase();
        if lower.contains("vid_0b05") && lower.contains("pid_1a51") {
            found = Some(path);
            break;
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    found
}

fn open_overlapped_device(path: &str) -> Result<HANDLE, u32> {
    let w: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
            None,
        )
    };
    match h {
        Ok(handle) if handle != INVALID_HANDLE_VALUE => Ok(handle),
        Ok(_) => Err(unsafe { GetLastError().0 }),
        Err(e) => Err(e.code().0 as u32),
    }
}

struct MatrixSession {
    hid_handle: HANDLE,
    hid_write_event: HANDLE,
    hid_read_event: HANDLE,
    usb_handle: HANDLE,
    winusb_handle: *mut c_void,
    bulk_out_pipe: u8,
    initialized: bool,
}

unsafe impl Send for MatrixSession {}

impl MatrixSession {
    fn close(&mut self, api: &WinUsbApi) {
        if !self.winusb_handle.is_null() {
            unsafe {
                let _ = (api.free)(self.winusb_handle);
            }
            self.winusb_handle = std::ptr::null_mut();
        }
        if !self.usb_handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.usb_handle);
            }
            self.usb_handle = INVALID_HANDLE_VALUE;
        }
        if !self.hid_handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.hid_handle);
            }
            self.hid_handle = INVALID_HANDLE_VALUE;
        }
        if !self.hid_write_event.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.hid_write_event);
            }
            self.hid_write_event = INVALID_HANDLE_VALUE;
        }
        if !self.hid_read_event.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.hid_read_event);
            }
            self.hid_read_event = INVALID_HANDLE_VALUE;
        }
        self.initialized = false;
    }

    fn write_hid_65(&self, pkt: &[u8; 65]) -> Result<(), String> {
        unsafe {
            let _ = ResetEvent(self.hid_write_event);
        }
        let mut ov = OVERLAPPED {
            hEvent: self.hid_write_event,
            ..Default::default()
        };
        let mut written = 0u32;
        let ok = unsafe { WriteFile(self.hid_handle, Some(pkt), None, Some(&mut ov)) };
        if ok.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(format!("HID write error (0x{:08X})", err.0));
            }
            let wait = unsafe { WaitForSingleObject(self.hid_write_event, 250) };
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    let _ = CancelIoEx(self.hid_handle, Some(&ov));
                }
                return Err("HID write timeout".to_string());
            }
            unsafe { GetOverlappedResult(self.hid_handle, &ov, &mut written, false) }
                .map_err(|e| format!("HID write overlapped failed: {e}"))?;
        }
        Ok(())
    }

    fn read_hid_65_timeout(&self, timeout_ms: u32) -> Result<[u8; 65], String> {
        unsafe {
            let _ = ResetEvent(self.hid_read_event);
        }
        let mut buf = [0u8; 65];
        let mut ov = OVERLAPPED {
            hEvent: self.hid_read_event,
            ..Default::default()
        };
        let mut read = 0u32;
        let ok = unsafe { ReadFile(self.hid_handle, Some(&mut buf), None, Some(&mut ov)) };
        if ok.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(format!("HID read error (0x{:08X})", err.0));
            }
            let wait = unsafe { WaitForSingleObject(self.hid_read_event, timeout_ms) };
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    let _ = CancelIoEx(self.hid_handle, Some(&ov));
                }
                return Err("HID ACK timeout".to_string());
            }
            unsafe { GetOverlappedResult(self.hid_handle, &ov, &mut read, false) }
                .map_err(|e| format!("HID read overlapped failed: {e}"))?;
        }
        Ok(buf)
    }

    fn do_hid_command(&self, pkt: &[u8; 65], timeout_ms: u32) -> Result<[u8; 65], String> {
        self.write_hid_65(pkt)?;
        let cmd = pkt[1];
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let mut last_seen: Option<[u8; 65]> = None;

        for _ in 0..5 {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if rem == 0 {
                break;
            }
            match self.read_hid_65_timeout(rem.min(150)) {
                Ok(reply) => {
                    if reply[1] == cmd || (reply[1] | 0x80) == cmd {
                        return Ok(reply);
                    }
                    last_seen = Some(reply);
                }
                Err(_) => break,
            }
        }
        if let Some(r) = last_seen {
            Err(format!(
                "HID cmd 0x{cmd:02X} ACK mismatch (got {:02X} {:02X} {:02X})",
                r[0], r[1], r[2]
            ))
        } else {
            Err(format!("HID cmd 0x{cmd:02X} ACK timeout"))
        }
    }
}

pub struct MatrixControl {
    winusb: Option<WinUsbApi>,
    hid_endpoint: Option<HidEndpoint>,
    winusb_path: Option<String>,
    session: Mutex<Option<MatrixSession>>,
    state: Mutex<MatrixInfo>,
}

impl MatrixControl {
    pub fn detect() -> Self {
        let eps = enumerate_asus_hid(Some(PID_ROG_RYUO_III));
        let hid_endpoint = eps
            .iter()
            .find(|e| e.usage_page >= 0xFF00)
            .cloned()
            .or_else(|| eps.into_iter().next());
        let winusb_path = enumerate_winusb_path();
        let winusb = WinUsbApi::load();

        let info = MatrixInfo {
            hid_detected: hid_endpoint.is_some(),
            winusb_detected: winusb_path.is_some() && winusb.is_some(),
            hid_path: hid_endpoint.as_ref().map(|e| e.path.clone()),
            winusb_path: winusb_path.clone(),
            last_error: None,
            frames_sent: 0,
            access_denied: false,
        };

        if info.is_ready() {
            crate::log_info!("ROG RYUO III 22x16 Pixel Matrix detected (HID + WinUSB 0B05:1A51)");
        } else if info.is_detected() {
            crate::log_info!(
                "ROG RYUO III partially detected (HID={}, WinUSB={})",
                info.hid_detected,
                info.winusb_detected
            );
        } else {
            crate::log_info!("ROG RYUO III (0B05:1A51) not detected");
        }

        Self {
            winusb,
            hid_endpoint,
            winusb_path,
            session: Mutex::new(None),
            state: Mutex::new(info),
        }
    }

    pub fn info(&self) -> MatrixInfo {
        self.state.lock().clone()
    }

    #[allow(dead_code)]
    pub fn is_detected(&self) -> bool {
        self.state.lock().is_detected()
    }

    pub fn is_ready(&self) -> bool {
        self.state.lock().is_ready()
    }

    fn format_open_error(code: u32, label: &str) -> (String, bool) {
        let win32 = code & 0xFFFF;
        if win32 == ERROR_ACCESS_DENIED.0 || win32 == ERROR_SHARING_VIOLATION.0 {
            (
                format!("{label} busy (stop LightingService in Extra -> Services)"),
                true,
            )
        } else {
            (format!("{label} open failed (err 0x{code:08X})"), false)
        }
    }

    fn ensure_session(&self, api: &WinUsbApi) -> Result<(), String> {
        let mut guard = self.session.lock();
        if let Some(ref sess) = *guard {
            if sess.initialized {
                return Ok(());
            }
        }
        if let Some(mut old) = guard.take() {
            old.close(api);
        }

        let hid_path = self
            .hid_endpoint
            .as_ref()
            .map(|e| e.path.as_str())
            .ok_or_else(|| "RYUO III HID endpoint not found".to_string())?;
        let usb_path = self
            .winusb_path
            .as_deref()
            .ok_or_else(|| "RYUO III WinUSB endpoint not found".to_string())?;

        let hid_handle = open_overlapped_device(hid_path).map_err(|code| {
            let (msg, denied) = Self::format_open_error(code, "HID");
            let mut st = self.state.lock();
            st.last_error = Some(msg.clone());
            st.access_denied = denied;
            msg
        })?;

        let hid_write_event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(ev) => ev,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(hid_handle);
                }
                return Err(format!("CreateEventW(write) failed: {e}"));
            }
        };

        let hid_read_event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(ev) => ev,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(hid_write_event);
                    let _ = CloseHandle(hid_handle);
                }
                return Err(format!("CreateEventW(read) failed: {e}"));
            }
        };

        let usb_handle = match open_overlapped_device(usb_path) {
            Ok(h) => h,
            Err(code) => {
                unsafe {
                    let _ = CloseHandle(hid_read_event);
                    let _ = CloseHandle(hid_write_event);
                    let _ = CloseHandle(hid_handle);
                }
                let (msg, denied) = Self::format_open_error(code, "WinUSB");
                let mut st = self.state.lock();
                st.last_error = Some(msg.clone());
                st.access_denied = denied;
                return Err(msg);
            }
        };

        let mut winusb_handle: *mut c_void = std::ptr::null_mut();
        if unsafe { (api.initialize)(usb_handle, &mut winusb_handle) } == 0 || winusb_handle.is_null() {
            let code = unsafe { GetLastError().0 };
            unsafe {
                let _ = CloseHandle(usb_handle);
                let _ = CloseHandle(hid_read_event);
                let _ = CloseHandle(hid_write_event);
                let _ = CloseHandle(hid_handle);
            }
            let msg = format!("WinUsb_Initialize failed (err 0x{code:08X})");
            self.state.lock().last_error = Some(msg.clone());
            return Err(msg);
        }

        let mut iface = UsbInterfaceDescriptor::default();
        let mut bulk_out_pipe = None;
        if unsafe { (api.query_iface)(winusb_handle, 0, &mut iface) } != 0 {
            for i in 0..iface.b_num_endpoints {
                let mut pipe = WinUsbPipeInfo::default();
                if unsafe { (api.query_pipe)(winusb_handle, 0, i, &mut pipe) } != 0
                    && (pipe.pipe_id & 0x80) == 0
                {
                    bulk_out_pipe = Some(pipe.pipe_id);
                    break;
                }
            }
        }

        let Some(bulk_out_pipe) = bulk_out_pipe else {
            unsafe {
                let _ = (api.free)(winusb_handle);
                let _ = CloseHandle(usb_handle);
                let _ = CloseHandle(hid_read_event);
                let _ = CloseHandle(hid_write_event);
                let _ = CloseHandle(hid_handle);
            }
            let msg = "WinUSB Bulk OUT pipe not found".to_string();
            self.state.lock().last_error = Some(msg.clone());
            return Err(msg);
        };

        let mut sess = MatrixSession {
            hid_handle,
            hid_write_event,
            hid_read_event,
            usb_handle,
            winusb_handle,
            bulk_out_pipe,
            initialized: false,
        };

        // 1. Optional info query (0xEC 0xC1) matching S452Mx::getMatrixLEDInfo
        let mut pkt_info = [0u8; 65];
        pkt_info[0] = 0xEC;
        pkt_info[1] = 0xC1;
        if let Ok(info_ack) = sess.do_hid_command(&pkt_info, 200) {
            crate::log_info!(
                "RYUO III 0xC1 info: {:02X} {:02X} {:02X} {:02X} {:02X}",
                info_ack[0], info_ack[1], info_ack[2], info_ack[3], info_ack[4]
            );
        }

        // 2. Switch Matrix LED mode (0xEC 0x42 0x01 0x00 0x00)
        let mut pkt_mode = [0u8; 65];
        pkt_mode[0] = 0xEC;
        pkt_mode[1] = 0x42;
        pkt_mode[2] = 0x01;
        if let Err(e) = sess.do_hid_command(&pkt_mode, 250) {
            crate::log_info!("RYUO III 0x42 mode switch: {e}");
            sess.close(api);
            self.state.lock().last_error = Some(e.clone());
            return Err(e);
        }

        sess.initialized = true;
        *guard = Some(sess);
        {
            let mut st = self.state.lock();
            st.last_error = None;
            st.access_denied = false;
        }
        Ok(())
    }

    pub fn send_frame(&self, leds_rgb: &[[u8; 3]; MATRIX_LEDS]) -> Result<(), String> {
        let api = self
            .winusb
            .as_ref()
            .ok_or_else(|| "winusb.dll not available".to_string())?;
        self.ensure_session(api)?;

        let payload = encode_matrix_payload(leds_rgb);
        let mut guard = self.session.lock();
        let Some(ref mut sess) = *guard else {
            return Err("Matrix session closed".to_string());
        };

        // Arm MCU WinUSB receiver before EVERY frame (setEnableFileTransfer: 0xEC 0x7F 0x04, 768 LE)
        let mut pkt_xfer = [0u8; 65];
        pkt_xfer[0] = 0xEC;
        pkt_xfer[1] = 0x7F;
        pkt_xfer[2] = 0x04;
        pkt_xfer[3..7].copy_from_slice(&(MATRIX_PAYLOAD_BYTES as u32).to_le_bytes());
        if let Err(e) = sess.do_hid_command(&pkt_xfer, 250) {
            crate::log_info!("RYUO III 0x7F arm failed: {e}");
            sess.close(api);
            *guard = None;
            self.state.lock().last_error = Some(e.clone());
            return Err(e);
        }

        let mut transferred = 0u32;
        let ok = unsafe {
            (api.write_pipe)(
                sess.winusb_handle,
                sess.bulk_out_pipe,
                payload.as_ptr(),
                payload.len() as u32,
                &mut transferred,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || transferred != payload.len() as u32 {
            let code = unsafe { GetLastError().0 };
            sess.close(api);
            *guard = None;
            let msg = format!("WinUsb_WritePipe failed (err 0x{code:08X}, sent {transferred})");
            crate::log_info!("{msg}");
            self.state.lock().last_error = Some(msg.clone());
            return Err(msg);
        }

        let deadline = Instant::now() + Duration::from_millis(500);
        let mut last_seen: Option<[u8; 65]> = None;
        for _ in 0..4 {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if rem == 0 {
                break;
            }
            match sess.read_hid_65_timeout(rem.min(200)) {
                Ok(ack) if ack[0] == 0xEE && ack[1] == 0x40 && ack[2] == 0x00 => {
                    let mut st = self.state.lock();
                    st.frames_sent = st.frames_sent.saturating_add(1);
                    st.last_error = None;
                    st.access_denied = false;
                    return Ok(());
                }
                Ok(ack) => {
                    last_seen = Some(ack);
                }
                Err(_) => break,
            }
        }

        let msg = if let Some(ack) = last_seen {
            format!(
                "Unexpected bulk ACK {:02X} {:02X} {:02X}",
                ack[0], ack[1], ack[2]
            )
        } else {
            "HID bulk ACK timeout".to_string()
        };
        crate::log_info!("RYUO III send_frame: {msg}");
        sess.close(api);
        *guard = None;
        self.state.lock().last_error = Some(msg.clone());
        Err(msg)
    }

    pub fn send_blackout(&self) {
        if self.is_ready() {
            let zeros = [[0u8; 3]; MATRIX_LEDS];
            let _ = self.send_frame(&zeros);
        }
        self.close_session();
    }

    pub fn close_session(&self) {
        if let Some(ref api) = self.winusb {
            if let Some(mut sess) = self.session.lock().take() {
                sess.close(api);
            }
        }
    }
}

impl Drop for MatrixControl {
    fn drop(&mut self) {
        self.close_session();
    }
}

// ============================================================================
// Media (GIF / PNG / JPG / BMP) Loader + Armoury Crate Auto-Discovery
// ============================================================================

#[derive(Debug, Clone)]
pub struct MediaFrame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

#[derive(Debug, Clone)]
pub struct LoadedMedia {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub frames: Vec<MediaFrame>,
}

pub fn load_media(path: &str) -> Result<LoadedMedia, String> {
    let p = Path::new(path.trim());
    if !p.exists() {
        return Err("File not found".to_string());
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "gif" {
        let file = fs::File::open(p).map_err(|e| format!("Open GIF: {e}"))?;
        let decoder =
            image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file))
                .map_err(|e| format!("GIF decode: {e}"))?;
        let raw_frames = decoder
            .into_frames()
            .collect_frames()
            .map_err(|e| format!("GIF frames: {e}"))?;
        if raw_frames.is_empty() {
            return Err("GIF contains 0 frames".to_string());
        }
        let (w, h) = raw_frames[0].buffer().dimensions();
        let frames = raw_frames
            .into_iter()
            .map(|f| {
                let (num, den) = f.delay().numer_denom_ms();
                let delay_ms = if den == 0 { 50 } else { (num / den).max(20) };
                MediaFrame {
                    rgba: f.into_buffer().into_raw(),
                    delay_ms,
                }
            })
            .collect();
        Ok(LoadedMedia {
            path: path.to_string(),
            width: w,
            height: h,
            frames,
        })
    } else {
        let img = image::open(p).map_err(|e| format!("Image open: {e}"))?.to_rgba8();
        let (w, h) = img.dimensions();
        Ok(LoadedMedia {
            path: path.to_string(),
            width: w,
            height: h,
            frames: vec![MediaFrame {
                rgba: img.into_raw(),
                delay_ms: 1000,
            }],
        })
    }
}

pub fn discover_armoury_crate_gifs() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(local_app) = std::env::var("LOCALAPPDATA") else {
        return found;
    };
    let pkgs = PathBuf::from(local_app).join("Packages");
    let Ok(entries) = fs::read_dir(&pkgs) else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("B9ECED6F.ArmouryCrate_") {
            continue;
        }
        let dir = entry
            .path()
            .join("LocalState")
            .join("MatrixDeviceData")
            .join("ROG RYUO III_0")
            .join("ApplyImageData");
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            if p.is_file() {
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if matches!(ext.as_str(), "gif" | "png" | "jpg" | "jpeg" | "bmp") {
                    found.push(p);
                }
            }
        }
    }
    found.sort();
    found
}

pub fn pick_media_file_dialog() -> Option<String> {
    let filter: Vec<u16> = "GIF & Images (*.gif;*.png;*.jpg;*.bmp)\0*.gif;*.png;*.jpg;*.bmp\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut file_buf = vec![0u16; 1024];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if !ok.as_bool() {
        return None;
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
    let s = String::from_utf16_lossy(&file_buf[..len]);
    if s.is_empty() { None } else { Some(s) }
}

// ============================================================================
// 22×16 Animation Engine + Supersampled 3×5 Pixel Font + Arbitrary Rotation
// ============================================================================

const TEXT_CANVAS_SIZE: usize = 64;

struct TextCanvas {
    px: [[[f32; 3]; TEXT_CANVAS_SIZE]; TEXT_CANVAS_SIZE],
}

impl TextCanvas {
    fn new() -> Self {
        Self {
            px: [[[0.0; 3]; TEXT_CANVAS_SIZE]; TEXT_CANVAS_SIZE],
        }
    }

    fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: [f32; 3]) {
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(TEXT_CANVAS_SIZE as i32);
        let iy1 = (y1.ceil() as i32).min(TEXT_CANVAS_SIZE as i32);
        for y in iy0..iy1 {
            for x in ix0..ix1 {
                self.px[y as usize][x as usize] = rgb;
            }
        }
    }

    fn measure_5x7(text: &str, spacing: f32) -> f32 {
        let mut w = 0.0f32;
        let mut first = true;
        for ch in text.chars() {
            let (gw, _) = glyph_5x7(ch);
            if !first {
                w += spacing;
            }
            w += gw as f32;
            first = false;
        }
        w
    }

    fn draw_text_5x7_scaled(
        &mut self,
        text: &str,
        x0: f32,
        y0: f32,
        scale: f32,
        spacing: f32,
        rgb: [f32; 3],
    ) {
        let mut x = x0;
        for ch in text.chars() {
            let (gw, rows) = glyph_5x7(ch);
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..gw {
                    if (bits >> (gw - 1 - rx)) & 1 == 1 {
                        let px0 = x + (rx as f32) * scale;
                        let py0 = y0 + (ry as f32) * scale;
                        self.fill_rect(px0, py0, px0 + scale, py0 + scale, rgb);
                    }
                }
            }
            x += (gw as f32 + spacing) * scale;
        }
    }

    fn measure_3x5(text: &str, spacing: f32) -> f32 {
        let mut w = 0.0f32;
        let mut first = true;
        for ch in text.chars() {
            let (gw, _) = glyph_3x5(ch);
            if !first {
                w += spacing;
            }
            w += gw as f32;
            first = false;
        }
        w
    }

    fn draw_text_3x5_scaled(
        &mut self,
        text: &str,
        x0: f32,
        y0: f32,
        scale: f32,
        spacing: f32,
        rgb: [f32; 3],
    ) {
        let mut x = x0;
        for ch in text.chars() {
            let (gw, rows) = glyph_3x5(ch);
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..gw {
                    if (bits >> (gw - 1 - rx)) & 1 == 1 {
                        let px0 = x + (rx as f32) * scale;
                        let py0 = y0 + (ry as f32) * scale;
                        self.fill_rect(px0, py0, px0 + scale, py0 + scale, rgb);
                    }
                }
            }
            x += (gw as f32 + spacing) * scale;
        }
    }

    fn sample_bilinear(&self, fx: f32, fy: f32) -> [f32; 3] {
        let max_c = (TEXT_CANVAS_SIZE - 1) as f32;
        if fx < -0.5 || fy < -0.5 || fx > (max_c + 0.5) || fy > (max_c + 0.5) {
            return [0.0, 0.0, 0.0];
        }
        let x0 = (fx.floor() as i32).clamp(0, TEXT_CANVAS_SIZE as i32 - 1) as usize;
        let y0 = (fy.floor() as i32).clamp(0, TEXT_CANVAS_SIZE as i32 - 1) as usize;
        let x1 = (x0 + 1).min(TEXT_CANVAS_SIZE - 1);
        let y1 = (y0 + 1).min(TEXT_CANVAS_SIZE - 1);
        let tx = (fx - x0 as f32).clamp(0.0, 1.0);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);

        let mut out = [0.0f32; 3];
        for ch in 0..3 {
            let a = self.px[y0][x0][ch] * (1.0 - tx) + self.px[y0][x1][ch] * tx;
            let b = self.px[y1][x0][ch] * (1.0 - tx) + self.px[y1][x1][ch] * tx;
            out[ch] = a * (1.0 - ty) + b * ty;
        }
        out
    }

    fn sample_crisp(&self, ux: f32, uy: f32) -> [f32; 3] {
        let max_c = (TEXT_CANVAS_SIZE - 1) as f32;
        let fx = (ux * 0.5 + 0.5) * max_c;
        let fy = (uy * 0.5 + 0.5) * max_c;
        if fx < -1.5 || fy < -1.5 || fx > (max_c + 1.5) || fy > (max_c + 1.5) {
            return [0.0, 0.0, 0.0];
        }

        // 3x3 weighted supersampling preserves rotated 1-LED strokes while keeping holes open
        const TAPS: [(f32, f32, f32); 9] = [
            (0.0, 0.0, 2.0),
            (-1.25, 0.0, 1.0),
            (1.25, 0.0, 1.0),
            (0.0, -1.25, 1.0),
            (0.0, 1.25, 1.0),
            (-1.1, -1.1, 0.5),
            (1.1, -1.1, 0.5),
            (-1.1, 1.1, 0.5),
            (1.1, 1.1, 0.5),
        ];
        let mut out = [0.0f32; 3];
        for &(dx, dy, w) in &TAPS {
            let s = self.sample_bilinear(fx + dx, fy + dy);
            out[0] += s[0] * w;
            out[1] += s[1] * w;
            out[2] += s[2] * w;
        }
        out[0] /= 8.0;
        out[1] /= 8.0;
        out[2] /= 8.0;

        // High-contrast shaping for dark fabric mesh: unbroken bright strokes, pure black gaps
        let luma = out[0].max(out[1]).max(out[2]);
        if luma > 1e-4 {
            let edge0 = 0.26f32;
            let edge1 = 0.62f32;
            let s = ((luma - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
            let shaped = s * s * (3.0 - 2.0 * s);
            let gain = shaped / luma;
            out[0] = (out[0] * gain).clamp(0.0, 1.0);
            out[1] = (out[1] * gain).clamp(0.0, 1.0);
            out[2] = (out[2] * gain).clamp(0.0, 1.0);
        }
        out
    }
}

/// Crisp open-counter single-stroke 5×7 proportional dot-matrix font.
/// Wide interior holes prevent `0/6/8/9/A/B/D/O/P/Q/R` from filling shut behind the mesh.
fn glyph_5x7(ch: char) -> (u8, [u8; 7]) {
    match ch.to_ascii_uppercase() {
        '0' => (5, [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110]),
        '1' => (3, [0b010, 0b110, 0b010, 0b010, 0b010, 0b010, 0b111]),
        '2' => (5, [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111]),
        '3' => (5, [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110]),
        '4' => (5, [0b10001, 0b10001, 0b10001, 0b11111, 0b00001, 0b00001, 0b00001]),
        '5' => (5, [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110]),
        '6' => (5, [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110]),
        '7' => (5, [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000]),
        '8' => (5, [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110]),
        '9' => (5, [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110]),
        'A' => (5, [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
        'B' => (5, [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110]),
        'C' => (5, [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111]),
        'D' => (5, [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110]),
        'E' => (5, [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111]),
        'F' => (5, [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000]),
        'G' => (5, [0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01110]),
        'H' => (5, [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
        'I' => (3, [0b111, 0b010, 0b010, 0b010, 0b010, 0b010, 0b111]),
        'J' => (5, [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100]),
        'K' => (5, [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001]),
        'L' => (5, [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111]),
        'M' => (5, [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001]),
        'N' => (5, [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001]),
        'O' => (5, [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
        'P' => (5, [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000]),
        'Q' => (5, [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101]),
        'R' => (5, [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001]),
        'S' => (5, [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110]),
        'T' => (5, [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100]),
        'U' => (5, [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
        'V' => (5, [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100]),
        'W' => (5, [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001]),
        'X' => (5, [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001]),
        'Y' => (5, [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100]),
        'Z' => (5, [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111]),
        '°' => (3, [0b111, 0b101, 0b111, 0b000, 0b000, 0b000, 0b000]),
        '%' => (5, [0b11001, 0b11010, 0b00100, 0b00100, 0b01011, 0b10011, 0b00000]),
        ':' => (2, [0b00, 0b11, 0b11, 0b00, 0b11, 0b11, 0b00]),
        '.' => (2, [0b00, 0b00, 0b00, 0b00, 0b00, 0b11, 0b11]),
        ',' => (2, [0b00, 0b00, 0b00, 0b00, 0b11, 0b01, 0b10]),
        '-' => (4, [0b0000, 0b0000, 0b0000, 0b1111, 0b0000, 0b0000, 0b0000]),
        '+' => (3, [0b000, 0b010, 0b010, 0b111, 0b010, 0b010, 0b000]),
        '/' => (5, [0b00001, 0b00010, 0b00100, 0b00100, 0b01000, 0b10000, 0b00000]),
        '!' => (2, [0b11, 0b11, 0b11, 0b11, 0b00, 0b11, 0b11]),
        '?' => (5, [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100]),
        '_' => (4, [0b0000, 0b0000, 0b0000, 0b0000, 0b0000, 0b0000, 0b1111]),
        '#' => (5, [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0b00000]),
        '(' => (3, [0b011, 0b100, 0b100, 0b100, 0b100, 0b100, 0b011]),
        ')' => (3, [0b110, 0b001, 0b001, 0b001, 0b001, 0b001, 0b110]),
        ' ' => (3, [0; 7]),
        _ => (3, [0; 7]),
    }
}

/// Crisp single-stroke 3×5 / 4×5 micro-font for compact Telemetry, stacked Clock, and GTA VI HUD.
fn glyph_3x5(ch: char) -> (u8, [u8; 5]) {
    match ch.to_ascii_uppercase() {
        '0' => (3, [0b111, 0b101, 0b101, 0b101, 0b111]),
        '1' => (3, [0b010, 0b110, 0b010, 0b010, 0b111]),
        '2' => (3, [0b111, 0b001, 0b111, 0b100, 0b111]),
        '3' => (3, [0b111, 0b001, 0b111, 0b001, 0b111]),
        '4' => (3, [0b101, 0b101, 0b111, 0b001, 0b001]),
        '5' => (3, [0b111, 0b100, 0b111, 0b001, 0b111]),
        '6' => (3, [0b111, 0b100, 0b111, 0b101, 0b111]),
        '7' => (3, [0b111, 0b001, 0b001, 0b010, 0b010]),
        '8' => (3, [0b111, 0b101, 0b111, 0b101, 0b111]),
        '9' => (3, [0b111, 0b101, 0b111, 0b001, 0b111]),
        'C' => (3, [0b111, 0b100, 0b100, 0b100, 0b111]),
        'D' => (4, [0b1110, 0b1001, 0b1001, 0b1001, 0b1110]),
        'E' => (3, [0b111, 0b100, 0b110, 0b100, 0b111]),
        'G' => (4, [0b0111, 0b1000, 0b1011, 0b1001, 0b0111]),
        'I' => (3, [0b111, 0b010, 0b010, 0b010, 0b111]),
        'L' => (3, [0b100, 0b100, 0b100, 0b100, 0b111]),
        'M' => (5, [0b10001, 0b11011, 0b10101, 0b10001, 0b10001]),
        'P' => (3, [0b111, 0b101, 0b111, 0b100, 0b100]),
        'R' => (4, [0b1110, 0b1001, 0b1110, 0b1010, 0b1001]),
        'T' => (3, [0b111, 0b010, 0b010, 0b010, 0b010]),
        'U' => (3, [0b101, 0b101, 0b101, 0b101, 0b111]),
        'W' => (5, [0b10001, 0b10001, 0b10101, 0b11011, 0b10001]),
        '°' => (2, [0b11, 0b11, 0b00, 0b00, 0b00]),
        '-' => (3, [0b000, 0b000, 0b111, 0b000, 0b000]),
        ':' => (1, [0b0, 0b1, 0b0, 0b1, 0b0]),
        ' ' => (2, [0; 5]),
        _ => {
            let (w, r7) = glyph_5x7(ch);
            (w, [r7[0], r7[1], r7[3], r7[5], r7[6]])
        }
    }
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

fn rgb_u8_to_f32(c: [u8; 3]) -> [f32; 3] {
    [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0]
}

fn sample_media_bilinear(media: &LoadedMedia, frame_idx: usize, ux: f32, uy: f32) -> [f32; 3] {
    let frame = &media.frames[frame_idx % media.frames.len()];
    let w = media.width as f32;
    let h = media.height as f32;
    if w < 1.0 || h < 1.0 {
        return [0.0; 3];
    }
    let fx = ((ux * 0.5 + 0.5) * (w - 1.0)).clamp(0.0, w - 1.0);
    let fy = ((uy * 0.5 + 0.5) * (h - 1.0)).clamp(0.0, h - 1.0);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(media.width - 1);
    let y1 = (y0 + 1).min(media.height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let get_px = |x: u32, y: u32| -> [f32; 3] {
        let i = ((y * media.width + x) * 4) as usize;
        if i + 3 >= frame.rgba.len() {
            return [0.0; 3];
        }
        let a = frame.rgba[i + 3] as f32 / 255.0;
        [
            (frame.rgba[i] as f32 / 255.0) * a,
            (frame.rgba[i + 1] as f32 / 255.0) * a,
            (frame.rgba[i + 2] as f32 / 255.0) * a,
        ]
    };

    let p00 = get_px(x0, y0);
    let p10 = get_px(x1, y0);
    let p01 = get_px(x0, y1);
    let p11 = get_px(x1, y1);
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let top = p00[c] * (1.0 - tx) + p10[c] * tx;
        let bot = p01[c] * (1.0 - tx) + p11[c] * tx;
        out[c] = top * (1.0 - ty) + bot * ty;
    }
    out
}

pub struct MatrixRenderer {
    start: Instant,
    last_fire_step: Instant,
    fire_sim: FireSim,
    loaded_media: Option<LoadedMedia>,
    media_error: Option<String>,
    media_frame_idx: usize,
    media_frame_started: Instant,
}

impl MatrixRenderer {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            start: now,
            last_fire_step: now,
            fire_sim: FireSim::new(),
            loaded_media: None,
            media_error: None,
            media_frame_idx: 0,
            media_frame_started: now,
        }
    }

    pub fn media_status(&self) -> (Option<(u32, u32, usize)>, Option<String>) {
        let info = self
            .loaded_media
            .as_ref()
            .map(|m| (m.width, m.height, m.frames.len()));
        (info, self.media_error.clone())
    }

    pub fn sync_media(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            self.loaded_media = None;
            self.media_error = None;
            return;
        }
        if self.loaded_media.as_ref().map(|m| m.path.as_str()) == Some(trimmed) {
            return;
        }
        match load_media(trimmed) {
            Ok(m) => {
                self.loaded_media = Some(m);
                self.media_error = None;
                self.media_frame_idx = 0;
                self.media_frame_started = Instant::now();
            }
            Err(e) => {
                self.loaded_media = None;
                self.media_error = Some(e);
            }
        }
    }

    pub fn render_grid(
        &mut self,
        cfg: &MatrixConfig,
        snap: &SensorSnapshot,
    ) -> [[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS] {
        let mut grid = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
        if !cfg.enabled || cfg.mode == MatrixMode::Off {
            return grid;
        }

        if cfg.mode == MatrixMode::CustomMedia {
            self.sync_media(&cfg.media_path);
            if let Some(ref media) = self.loaded_media {
                if media.frames.len() > 1 {
                    let delay = media.frames[self.media_frame_idx % media.frames.len()].delay_ms;
                    let scaled_delay =
                        ((delay as f32) / matrix_speed_mult(cfg.speed_pct)).max(15.0) as u64;
                    if self.media_frame_started.elapsed() >= Duration::from_millis(scaled_delay) {
                        self.media_frame_idx = (self.media_frame_idx + 1) % media.frames.len();
                        self.media_frame_started = Instant::now();
                    }
                }
            }
        }

        let t = self.start.elapsed().as_secs_f32() * matrix_speed_mult(cfg.speed_pct);
        let p_col = rgb_u8_to_f32(cfg.color_primary);
        let s_col = rgb_u8_to_f32(cfg.color_secondary);

        if cfg.mode == MatrixMode::Fire {
            let now = Instant::now();
            let raw_dt = now
                .saturating_duration_since(self.last_fire_step)
                .as_secs_f32()
                .clamp(0.005, 0.08);
            self.last_fire_step = now;
            self.fire_sim.step(raw_dt, cfg);
        }

        let gta_state = if cfg.mode == MatrixMode::GtaViHud {
            Some(if cfg.gta_hud_demo {
                demo_gta_hud_state(t)
            } else {
                crate::gta_hud::get_state()
            })
        } else {
            None
        };
        let gta_damage = if cfg.mode == MatrixMode::GtaViHud && !cfg.gta_hud_demo {
            crate::gta_hud::damage_flash_intensity()
        } else {
            0.0
        };

        let canvas = match cfg.mode {
            MatrixMode::Telemetry => Some(self.build_telemetry_canvas(cfg, snap, t, p_col, s_col)),
            MatrixMode::GtaViHud => {
                gta_state.map(|st| self.build_gta_hud_canvas(st, t))
            }
            MatrixMode::ScrollingText => Some(self.build_scroll_canvas(&cfg.custom_text, t, p_col)),
            _ => None,
        };
        let screen_capture = if cfg.mode == MatrixMode::ScreenMirror {
            capture_circular_region_64(cfg)
        } else {
            None
        };

        for r in 0..MATRIX_ROWS {
            for c in 0..MATRIX_COLS {
                if LED_MAP[r][c] == 0 {
                    continue;
                }
                let (nx, ny) = physical_led_norm(c, r);
                let (ux, uy) = rotate_to_upright(nx, ny, cfg.rotation_deg, cfg.flip_h);

                let mut rgb = match cfg.mode {
                    MatrixMode::Off => [0.0; 3],
                    MatrixMode::AlignCalibration => {
                        sample_calibration_pattern(ux, uy, cfg.calibration_pattern)
                    }
                    MatrixMode::StaticColor => p_col,
                    MatrixMode::Breathing => {
                        let raw = 0.5 + 0.5 * (t * 2.2).sin();
                        let pulse = if raw < 0.08 { 0.0 } else { raw.powf(0.76) };
                        [p_col[0] * pulse, p_col[1] * pulse, p_col[2] * pulse]
                    }
                    MatrixMode::RainbowSpiral => {
                        let angle = uy.atan2(ux) / std::f32::consts::TAU;
                        let rad = (ux * ux + uy * uy).sqrt();
                        hsv_to_rgb(angle + rad * 0.45 - t * 0.35, 1.0, 1.0)
                    }
                    MatrixMode::Plasma => {
                        let v1 = (ux * 3.2 + t * 1.4).sin();
                        let v2 = (uy * 3.2 - t * 1.1).sin();
                        let v3 = ((ux + uy) * 2.5 + t * 0.9).sin();
                        let v = ((v1 + v2 + v3 + 3.0) / 6.0).clamp(0.0, 1.0);
                        let c = [
                            p_col[0] * v + s_col[0] * (1.0 - v),
                            p_col[1] * v + s_col[1] * (1.0 - v),
                            p_col[2] * v + s_col[2] * (1.0 - v),
                        ];
                        [c[0].powf(0.82), c[1].powf(0.82), c[2].powf(0.82)]
                    }
                    MatrixMode::MatrixRain => sample_matrix_rain(ux, uy, t, p_col),
                    MatrixMode::Fire => self.fire_sim.sample(ux, uy, t, cfg),
                    MatrixMode::Fireflies => sample_fireflies(ux, uy, t, p_col, s_col),
                    MatrixMode::WarpComets => sample_warp_comets(ux, uy, t, p_col, s_col),
                    MatrixMode::Lightning => sample_lightning(ux, uy, t, s_col),
                    MatrixMode::PulseRings => sample_pulse_rings(ux, uy, t, p_col, s_col),
                    MatrixMode::Radar => sample_radar(ux, uy, t, p_col, s_col),
                    MatrixMode::Starfield => sample_starfield(ux, uy, t, s_col),
                    MatrixMode::Telemetry | MatrixMode::ScrollingText => {
                        canvas.as_ref().map_or([0.0; 3], |cv| cv.sample_crisp(ux, uy))
                    }
                    MatrixMode::GtaViHud => {
                        let ammo_rgb = canvas.as_ref().map_or([0.0; 3], |cv| cv.sample_crisp(ux, uy));
                        let st = gta_state.unwrap_or_default();
                        sample_gta_hud(ux, uy, t, st, gta_damage, ammo_rgb)
                    }
                    MatrixMode::CustomMedia => self
                        .loaded_media
                        .as_ref()
                        .map_or([0.0; 3], |m| sample_media_bilinear(m, self.media_frame_idx, ux, uy)),
                    MatrixMode::ScreenMirror => screen_capture.as_ref().map_or([0.0; 3], |buf| {
                        let raw = sample_rgba_bilinear(buf, 64, 64, ux, uy);
                        apply_sat_gamma(raw, cfg.screen_saturation, cfg.screen_gamma)
                    }),
                };

                if cfg.edge_fade {
                    let fade = matrix_edge_fade_factor(nx, ny);
                    rgb[0] *= fade;
                    rgb[1] *= fade;
                    rgb[2] *= fade;
                }

                grid[r][c] = apply_matrix_brightness(rgb, cfg.brightness_pct);
            }
        }
        grid
    }

    fn build_telemetry_canvas(
        &self,
        cfg: &MatrixConfig,
        snap: &SensorSnapshot,
        t: f32,
        p_col: [f32; 3],
        s_col: [f32; 3],
    ) -> TextCanvas {
        let mut cv = TextCanvas::new();
        let src = match cfg.telemetry_source {
            MatrixTelemetrySource::Cycle => match ((t / 3.5) as usize) % 4 {
                0 => MatrixTelemetrySource::CpuTemp,
                1 => MatrixTelemetrySource::GpuTemp,
                2 => MatrixTelemetrySource::CpuPower,
                _ => MatrixTelemetrySource::Clock,
            },
            other => other,
        };

        if src == MatrixTelemetrySource::Clock {
            let now = Local::now();
            let hh = now.format("%H").to_string();
            let mm = now.format("%M").to_string();
            let clk_scale = 4.5f32;
            let clk_spacing = 1.4f32;
            let hh_w = TextCanvas::measure_3x5(&hh, clk_spacing) * clk_scale;
            let mm_w = TextCanvas::measure_3x5(&mm, clk_spacing) * clk_scale;
            let mm_col = [
                (s_col[0] * 0.55 + 0.45).min(1.0),
                (s_col[1] * 0.55 + 0.45).min(1.0),
                (s_col[2] * 0.55 + 0.45).min(1.0),
            ];
            cv.draw_text_3x5_scaled(&hh, (64.0 - hh_w) * 0.5, 6.5, clk_scale, clk_spacing, [1.0, 1.0, 1.0]);
            cv.draw_text_3x5_scaled(&mm, (64.0 - mm_w) * 0.5, 35.0, clk_scale, clk_spacing, mm_col);
            if ((t * 2.0) as i32) % 2 == 0 {
                cv.fill_rect(51.0, 29.0, 54.5, 32.5, mm_col);
            }
            return cv;
        }

        let (top_lbl, val_txt, val_col) = match src {
            MatrixTelemetrySource::CpuTemp => (
                "CPU".to_string(),
                snap.cpu
                    .temp_c
                    .map(|v| format!("{:.0}°", v))
                    .unwrap_or_else(|| "--°".into()),
                p_col,
            ),
            MatrixTelemetrySource::GpuTemp => (
                "GPU".to_string(),
                snap.gpu
                    .as_ref()
                    .and_then(|g| g.temp_c)
                    .map(|v| format!("{:.0}°", v))
                    .unwrap_or_else(|| "--°".into()),
                [0.2, 0.95, 0.55],
            ),
            MatrixTelemetrySource::CpuPower => (
                "PPT".to_string(),
                snap.cpu
                    .ppt_w
                    .map(|v| format!("{:.0}W", v))
                    .unwrap_or_else(|| "--W".into()),
                s_col,
            ),
            MatrixTelemetrySource::Clock | MatrixTelemetrySource::Cycle => unreachable!(),
        };

        let top_scale = 3.1f32;
        let top_spacing = 1.25f32;
        let top_w = TextCanvas::measure_3x5(&top_lbl, top_spacing) * top_scale;
        cv.draw_text_3x5_scaled(&top_lbl, (64.0 - top_w) * 0.5, 7.5, top_scale, top_spacing, s_col);

        let val_spacing = 1.35f32;
        let raw_w = TextCanvas::measure_3x5(&val_txt, val_spacing).max(1.0);
        let val_scale = (52.0 / raw_w).clamp(3.0, 4.6);
        let val_w = raw_w * val_scale;
        let val_h = 5.0 * val_scale;
        let val_y = 29.0 + (26.0 - val_h) * 0.5;
        cv.draw_text_3x5_scaled(&val_txt, (64.0 - val_w) * 0.5, val_y, val_scale, val_spacing, val_col);
        cv
    }

    fn build_scroll_canvas(&self, text: &str, t: f32, col: [f32; 3]) -> TextCanvas {
        let mut cv = TextCanvas::new();
        let msg = if text.trim().is_empty() { "9800X3D" } else { text.trim() };
        let scale = 5.0f32;
        let spacing = 1.6f32;
        let msg_w = TextCanvas::measure_5x7(msg, spacing) * scale;
        let span = (msg_w + 72.0).max(1.0);
        let offset = (t * 20.0).rem_euclid(span);
        let x0 = 66.0 - offset;
        let y0 = (64.0 - 7.0 * scale) * 0.5;
        cv.draw_text_5x7_scaled(msg, x0, y0, scale, spacing, col);
        cv
    }

    fn build_gta_hud_canvas(&self, st: crate::gta_hud::GtaHudState, t: f32) -> TextCanvas {
        let mut cv = TextCanvas::new();
        let low_ammo = st.ammo_clip_max > 0 && st.ammo_clip <= (st.ammo_clip_max / 5).max(3);
        let blink_on = ((t * 5.0) as i32) % 2 == 0;
        let text = if st.reloading {
            "RLD".to_string()
        } else {
            st.ammo_clip.to_string()
        };
        let col = if st.reloading || (low_ammo && blink_on) {
            [1.0, 0.20, 0.32]
        } else {
            [1.0, 1.0, 1.0]
        };
        let spacing = 1.25f32;
        let raw_w = TextCanvas::measure_3x5(&text, spacing).max(1.0);
        let scale = (31.0 / raw_w).clamp(2.8, 4.2);
        let tw = raw_w * scale;
        let th = 5.0 * scale;
        cv.draw_text_3x5_scaled(&text, 33.0 - tw * 0.5, 32.5 - th * 0.5, scale, spacing, col);
        cv
    }
}

/// Maps normalized `[0.0, 1.0]` RGB values through the RYUO III brightness curve (`0..=150%`):
/// - `0%`: complete blackout (`[0, 0, 0]`).
/// - `1..=100%`: linear ramp starting at `0.11` (the old `25%` visibility threshold) up to `1.00`.
/// Maps normalized physical `(nx, ny)` radius to a smooth 1.5-2 LED outer-rim vignette.
#[inline]
pub fn matrix_edge_fade_factor(nx: f32, ny: f32) -> f32 {
    let r = (nx * nx + ny * ny).sqrt();
    let r_inner = 0.75f32;
    let r_outer = 1.06f32;
    if r <= r_inner {
        1.0
    } else if r >= r_outer {
        0.0
    } else {
        let t = (r - r_inner) / (r_outer - r_inner);
        let s = t * t * (3.0 - 2.0 * t);
        (1.0 - s).clamp(0.0, 1.0)
    }
}

/// Maps unified `0..=100%` animation speed slider to a `0.15x..=2.0x` multiplier (`50%` ~= `1.08x`).
#[inline]
pub fn matrix_speed_mult(speed_pct: u8) -> f32 {
    0.15 + (speed_pct.min(100) as f32 / 100.0) * 1.85
}

/// Maps RYUO III brightness (`0..=100%`) so the display's physical ~25% threshold is the bottom of the range:
/// - `0%`: off (`[0, 0, 0]`)
/// - `1..=80%`: linear ramp starting at `0.11` (the old `25%` visibility threshold) up to `1.00`.
/// - `81..=100%`: overdrive mesh-punch boost (gamma lift, midtone gain, and gentle multi-die
///   luminance bleed when saturated channels exceed `1.0`).
pub fn apply_matrix_brightness(rgb: [f32; 3], brightness_pct: u8) -> [u8; 3] {
    if brightness_pct == 0 {
        return [0, 0, 0];
    }
    let r = rgb[0].clamp(0.0, 1.0);
    let g = rgb[1].clamp(0.0, 1.0);
    let b = rgb[2].clamp(0.0, 1.0);
    let peak = r.max(g).max(b);
    if peak <= 1e-4 {
        return [0, 0, 0];
    }

    if brightness_pct <= 80 {
        let t = (brightness_pct as f32) / 80.0;
        let scale = 0.11 + 0.89 * t;
        [
            (r * scale * 255.0).round() as u8,
            (g * scale * 255.0).round() as u8,
            (b * scale * 255.0).round() as u8,
        ]
    } else {
        let overdrive = ((brightness_pct.min(100) as f32) - 80.0) / 20.0;
        let gain = 1.0 + overdrive * 0.65;
        let gamma = 1.0 - overdrive * 0.16;
        let raw_v = peak.powf(gamma) * gain;
        let v = raw_v.min(1.0);
        let bleed = ((raw_v - 1.0).max(0.0) * 0.26).min(0.18);
        let map_ch = |ch: f32| -> u8 {
            let norm = ch / peak;
            let boosted = (norm + (1.0 - norm) * bleed) * v;
            (boosted.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        [map_ch(r), map_ch(g), map_ch(b)]
    }
}

/// Hardware calibration & photo test patterns for the 22×16 circular matrix.
fn sample_calibration_pattern(ux: f32, uy: f32, pat: CalibrationPattern) -> [f32; 3] {
    match pat {
        CalibrationPattern::Orientation => {
            // Bottom red horizon bar
            if uy > 0.55 && uy < 0.78 && ux.abs() < 0.55 {
                return [1.0, 0.12, 0.12];
            }
            // Right green marker dot
            if (ux - 0.65).abs() < 0.16 && uy.abs() < 0.16 {
                return [0.15, 1.0, 0.3];
            }
            // Vertical UP arrow shaft + head
            if ux.abs() < 0.11 && uy > -0.78 && uy < 0.42 {
                return [1.0, 1.0, 1.0];
            }
            if uy >= -0.82 && uy <= -0.22 && ux.abs() <= (uy + 0.85) * 0.95 {
                return [0.22, 0.85, 1.0];
            }
            [0.03, 0.03, 0.05]
        }
        CalibrationPattern::Geometry => {
            let r = (ux * ux + uy * uy).sqrt();
            // Outer cyan circular border ring
            if (0.83..=1.02).contains(&r) {
                return [0.15, 0.88, 1.0];
            }
            // Center white hub
            if r < 0.15 {
                return [1.0, 1.0, 1.0];
            }
            // Horizontal (red) & vertical (green) center crosshairs
            if uy.abs() < 0.075 {
                return [1.0, 0.16, 0.16];
            }
            if ux.abs() < 0.075 {
                return [0.18, 1.0, 0.35];
            }
            // Four colored quadrant dots to verify aspect ratio & rotation
            let quads = [
                (-0.46, -0.46, [1.0, 0.20, 0.90]), // TL: Magenta
                (0.46, -0.46, [0.15, 0.95, 1.0]),  // TR: Cyan
                (-0.46, 0.46, [1.0, 0.88, 0.15]),  // BL: Yellow
                (0.46, 0.46, [0.22, 0.45, 1.0]),   // BR: Blue
            ];
            for (qx, qy, col) in quads {
                if ((ux - qx).powi(2) + (uy - qy).powi(2)).sqrt() < 0.14 {
                    return col;
                }
            }
            [0.02, 0.02, 0.03]
        }
        CalibrationPattern::GammaRamp => {
            const STEPS: [f32; 8] = [0.05, 0.10, 0.20, 0.35, 0.50, 0.70, 0.85, 1.00];
            let idx = (((ux + 0.95) / 1.90) * 8.0).floor().clamp(0.0, 7.0) as usize;
            let v = STEPS[idx];
            if uy < -0.06 {
                [v, v, v]
            } else if uy < 0.28 {
                [v, 0.0, 0.0]
            } else if uy < 0.62 {
                [0.0, v, 0.0]
            } else {
                [0.0, 0.0, v]
            }
        }
        CalibrationPattern::SparkTest => {
            const COLS: [(f32, f32); 4] = [
                (-0.62, 0.25),
                (-0.21, 0.50),
                (0.21, 0.75),
                (0.62, 1.00),
            ];
            const ROWS: [(f32, f32, [f32; 3]); 3] = [
                (-0.50, 0.095, [1.0, 0.88, 0.45]), // Top row: 1-LED pinpoint, Warm Gold
                (0.00, 0.155, [1.0, 1.0, 1.0]),    // Mid row: 2-LED dot, Pure White
                (0.50, 0.225, [0.35, 0.92, 1.0]),  // Bot row: Bright cluster, Cyan
            ];
            let mut out = [0.0f32; 3];
            for &(cx, bright) in &COLS {
                for &(cy, rad, col) in &ROWS {
                    let d = ((ux - cx).powi(2) + (uy - cy).powi(2)).sqrt();
                    if d < rad {
                        let k = (1.0 - (d / rad).powi(2)) * bright;
                        out[0] = out[0].max(col[0] * k);
                        out[1] = out[1].max(col[1] * k);
                        out[2] = out[2].max(col[2] * k);
                    }
                }
            }
            out
        }
        CalibrationPattern::ColorBars => {
            if uy > 0.62 {
                return [1.0, 1.0, 1.0];
            }
            const BARS: [[f32; 3]; 7] = [
                [1.0, 0.0, 0.0],   // Red
                [1.0, 0.48, 0.0],  // Orange
                [1.0, 0.95, 0.0],  // Yellow
                [0.0, 1.0, 0.0],   // Green
                [0.0, 0.95, 1.0],  // Cyan
                [0.10, 0.30, 1.0], // Blue
                [0.95, 0.0, 1.0],  // Magenta
            ];
            let idx = (((ux + 0.95) / 1.90) * 7.0).floor().clamp(0.0, 6.0) as usize;
            BARS[idx]
        }
    }
}

fn sample_matrix_rain(ux: f32, uy: f32, t: f32, col: [f32; 3]) -> [f32; 3] {
    let col_idx = ((ux + 1.0) * 6.0).floor() as i32;
    let seed = ((col_idx * 73 + 19) & 0xFF) as f32 / 255.0;
    let speed = 0.72 + seed * 0.95;
    let head_y = ((t * speed + seed * 3.7).rem_euclid(2.6)) - 1.3;
    let dist = head_y - uy;
    if (0.0..0.95).contains(&dist) {
        if dist < 0.20 {
            [0.95, 1.0, 0.95]
        } else {
            let tail = 0.42 + 0.58 * (1.0 - dist / 0.95).powf(1.5);
            [
                (col[0] * 0.22 + 0.08) * tail,
                (col[1] * 0.25 + 0.88) * tail,
                (col[2] * 0.22 + 0.28) * tail,
            ]
        }
    } else {
        [0.0, 0.0, 0.0]
    }
}

const FIRE_W: usize = 24;
const FIRE_H: usize = 24;
const MAX_FIRE_SPARKS: usize = 24;
const FIRE_JETS: usize = 5;

#[derive(Debug, Clone, Copy)]
struct FireJet {
    x: f32,
    vx: f32,
    width: f32,
    power: f32,
    target_power: f32,
    timer: f32,
}

#[derive(Debug, Clone, Copy)]
struct FireSpark {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    age: f32,
    life: f32,
    hue_offset: f32,
    seed: f32,
}

struct FireSim {
    heat: [[f32; FIRE_W]; FIRE_H],
    jets: [FireJet; FIRE_JETS],
    sparks: Vec<FireSpark>,
    rng: u64,
    accum: f32,
    time: f32,
    wind: f32,
    wind_target: f32,
    wind_timer: f32,
}

impl FireSim {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
        Self::new_seeded(nanos ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn new_seeded(seed: u64) -> Self {
        let rng = if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed };
        let jets = [
            FireJet { x: -0.62, vx: 0.15, width: 0.34, power: 0.9, target_power: 1.0, timer: 0.12 },
            FireJet { x: -0.30, vx: -0.10, width: 0.36, power: 1.1, target_power: 1.2, timer: 0.25 },
            FireJet { x: 0.00, vx: 0.08, width: 0.40, power: 1.2, target_power: 1.3, timer: 0.18 },
            FireJet { x: 0.32, vx: -0.14, width: 0.36, power: 1.0, target_power: 0.8, timer: 0.34 },
            FireJet { x: 0.64, vx: -0.12, width: 0.32, power: 0.85, target_power: 1.1, timer: 0.20 },
        ];
        let mut sim = Self {
            heat: [[0.0; FIRE_W]; FIRE_H],
            jets,
            sparks: Vec::with_capacity(MAX_FIRE_SPARKS),
            rng,
            accum: 0.0,
            time: 0.0,
            wind: 0.0,
            wind_target: 0.2,
            wind_timer: 0.25,
        };
        // Pre-warm the coal bed & roaring flame column so frame 0 is already alive
        let default_cfg = MatrixConfig::default();
        for _ in 0..32 {
            sim.step_fixed(1.0 / 32.0, &default_cfg);
        }
        sim
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        ((x.wrapping_mul(0x2545_F491_4F6C_DD1D)) >> 32) as u32
    }

    fn rand_f32(&mut self) -> f32 {
        (self.next_u32() as f32) / (u32::MAX as f32)
    }

    fn step(&mut self, dt: f32, cfg: &MatrixConfig) {
        let speed = (matrix_speed_mult(cfg.speed_pct) * 1.25).clamp(0.20, 2.5);
        self.accum = (self.accum + dt * speed).min(0.15);
        let fixed_dt = 1.0 / 32.0;
        while self.accum >= fixed_dt {
            self.step_fixed(fixed_dt, cfg);
            self.accum -= fixed_dt;
        }
    }

    fn spawn_spark(&mut self, origin_x: f32, origin_y: f32, intensity: f32) {
        if self.sparks.len() >= MAX_FIRE_SPARKS {
            return;
        }
        let vx = (self.rand_f32() - 0.5) * 1.45 + self.wind * 0.38;
        let vy = -(0.78 + self.rand_f32() * 0.68) * (0.80 + 0.32 * intensity);
        let life = 0.60 + self.rand_f32() * 0.75;
        let hue_offset = self.rand_f32();
        let seed = self.rand_f32();
        let sx = (origin_x + (self.rand_f32() - 0.5) * 0.20).clamp(-0.78, 0.78);
        let sy = (origin_y + (self.rand_f32() - 0.5) * 0.16).clamp(0.38, 0.85);
        self.sparks.push(FireSpark {
            x: sx,
            y: sy,
            vx,
            vy,
            age: 0.0,
            life,
            hue_offset,
            seed,
        });
    }

    fn step_fixed(&mut self, dt: f32, cfg: &MatrixConfig) {
        self.time += dt;
        let intensity = 0.25 + (cfg.fire_intensity_pct.min(100) as f32 / 100.0) * 0.85;

        // 1. Stochastic wind gusts (non-periodic random walk)
        self.wind_timer -= dt;
        if self.wind_timer <= 0.0 {
            self.wind_target = (self.rand_f32() * 2.0 - 1.0) * 1.15;
            self.wind_timer = 0.20 + self.rand_f32() * 0.65;
        }
        self.wind = self.wind * 0.88 + self.wind_target * 0.12;

        // 2. Update 5 independent roaming campfire jets & trigger crackling bursts
        let mut burst_origins: [Option<f32>; FIRE_JETS] = [None; FIRE_JETS];
        for ji in 0..FIRE_JETS {
            self.jets[ji].timer -= dt;
            self.jets[ji].x += self.jets[ji].vx * dt;
            if self.jets[ji].x < -0.82 {
                self.jets[ji].x = -0.82;
                self.jets[ji].vx = self.jets[ji].vx.abs();
            } else if self.jets[ji].x > 0.82 {
                self.jets[ji].x = 0.82;
                self.jets[ji].vx = -self.jets[ji].vx.abs();
            }
            if self.jets[ji].timer <= 0.0 {
                let r1 = self.rand_f32();
                let r2 = self.rand_f32();
                let r3 = self.rand_f32();
                let r4 = self.rand_f32();
                let jet = &mut self.jets[ji];
                jet.target_power = 0.35 + r1 * 1.25;
                jet.width = 0.22 + r2 * 0.26;
                jet.vx = (r3 - 0.5) * 0.70;
                jet.timer = 0.12 + r4 * 0.52;
                if jet.target_power > 1.12 {
                    burst_origins[ji] = Some(jet.x);
                }
            }
            self.jets[ji].power =
                self.jets[ji].power * 0.72 + self.jets[ji].target_power * 0.28;
        }

        // 3. Seed wide ember coal bed (bottom 2 rows) from roaming jets + random crackles
        for y in (FIRE_H - 2)..FIRE_H {
            for x in 0..FIRE_W {
                let ux = (x as f32 / (FIRE_W - 1) as f32) * 2.0 - 1.0;
                let mound = 0.42 + 0.58 * (1.0 - (ux * 0.88).powi(2)).max(0.0).powf(0.45);
                let mut jet_sum = 0.0f32;
                for jet in &self.jets {
                    let d = (ux - jet.x) / jet.width;
                    jet_sum += (-d * d * 1.8).exp() * jet.power;
                }
                let r = self.rand_f32();
                let crackle = if r > 0.90 {
                    1.20 + self.rand_f32() * 0.40
                } else {
                    0.75 + r * 0.40
                };
                let target = (mound * (0.45 + 0.55 * jet_sum) * crackle * (0.78 + 0.48 * intensity))
                    .clamp(0.0, 1.55);
                self.heat[y][x] = self.heat[y][x] * 0.35 + target * 0.65;
            }
        }

        // 4. Buoyant upward convection: tall flames (~75-85% of display) + chaotic tongues
        let mut next = self.heat;
        for y in 0..(FIRE_H - 2) {
            let h_frac = 1.0 - (y as f32 / (FIRE_H - 1) as f32);
            for x in 0..FIRE_W {
                let ux = (x as f32 / (FIRE_W - 1) as f32) * 2.0 - 1.0;
                let wiggle = (self.rand_f32() - 0.5) * 0.90;
                let drift = self.wind * (0.35 + h_frac * 0.95) + wiggle;
                let src_xf = (x as f32 - drift).clamp(0.0, (FIRE_W - 1) as f32);
                let sx0 = src_xf.floor() as usize;
                let sx1 = (sx0 + 1).min(FIRE_W - 1);
                let tx = src_xf - sx0 as f32;

                let below = self.heat[y + 1][sx0] * (1.0 - tx) + self.heat[y + 1][sx1] * tx;
                let below2 = self.heat[(y + 2).min(FIRE_H - 1)][x];
                let left = self.heat[y + 1][sx0.saturating_sub(1)];
                let right = self.heat[y + 1][(sx1 + 1).min(FIRE_W - 1)];

                let advected = below * 0.64 + below2 * 0.20 + (left + right) * 0.08;
                let edge_cool = ux.abs().powf(2.4) * 0.036;
                let turb = self.rand_f32();
                // Chaotic turbulent bites carve jagged, independent flame tips
                let bite = if turb < 0.16 {
                    0.06 + self.rand_f32() * 0.10
                } else {
                    0.0
                };
                let cool = (0.014 + 0.030 * h_frac + edge_cool + bite + turb * 0.025)
                    / (0.58 + 0.55 * intensity);
                next[y][x] = (advected - cool).clamp(0.0, 1.45);
            }
        }
        self.heat = next;

        // 5. Update & emit bright shooting sparks
        for sp in &mut self.sparks {
            sp.age += dt;
            sp.vx = sp.vx * 0.975 + self.wind * 0.40 * dt;
            sp.vy = (sp.vy * 0.988 - 0.12 * dt).clamp(-2.1, -0.55);
            let flutter = (sp.age * 13.0 + sp.seed * 6.28).sin() * 0.28;
            sp.x += (sp.vx + flutter) * dt;
            sp.y += sp.vy * dt;
        }
        self.sparks
            .retain(|sp| sp.age < sp.life && sp.y > -1.25 && sp.x.abs() < 1.25);

        if cfg.fire_sparks_enabled {
            for bx in burst_origins.into_iter().flatten() {
                let count = 1 + (self.next_u32() % 2) as usize;
                for _ in 0..count {
                    self.spawn_spark(bx, 0.58, intensity);
                }
            }
            if self.sparks.len() < MAX_FIRE_SPARKS && self.rand_f32() < (0.34 * intensity) {
                let ox = (self.rand_f32() - 0.5) * 1.25;
                let oy = 0.45 + self.rand_f32() * 0.35;
                self.spawn_spark(ox, oy, intensity);
            }
        } else {
            self.sparks.clear();
        }
    }

    fn sample_heat_bilinear(&self, ux: f32, uy: f32) -> f32 {
        let fx = ((ux * 0.5 + 0.5) * (FIRE_W - 1) as f32).clamp(0.0, (FIRE_W - 1) as f32);
        let fy = ((uy * 0.5 + 0.5) * (FIRE_H - 1) as f32).clamp(0.0, (FIRE_H - 1) as f32);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(FIRE_W - 1);
        let y1 = (y0 + 1).min(FIRE_H - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let top = self.heat[y0][x0] * (1.0 - tx) + self.heat[y0][x1] * tx;
        let bot = self.heat[y1][x0] * (1.0 - tx) + self.heat[y1][x1] * tx;
        (top * (1.0 - ty) + bot * ty).clamp(0.0, 1.45)
    }

    fn sample(&self, ux: f32, uy: f32, t: f32, cfg: &MatrixConfig) -> [f32; 3] {
        let raw_heat = self.sample_heat_bilinear(ux, uy);
        // Lift mid/low heat so flame tongues punch cleanly through a front fabric mesh
        let heat = if raw_heat > 0.02 {
            raw_heat.clamp(0.0, 1.15).powf(0.72)
        } else {
            0.0
        };
        let height = ((1.0 - uy) * 0.5).clamp(0.0, 1.0);

        let mut spark_glow = 0.0f32;
        let mut spark_hue = 0.0f32;
        if cfg.fire_sparks_enabled {
            for sp in &self.sparks {
                let life_left = (1.0 - sp.age / sp.life).clamp(0.0, 1.0);
                // Stay at full brilliance for ~72% of flight so sparks pop on physical LEDs
                let fade = (life_left * 3.5).clamp(0.0, 1.0);
                let twinkle = 0.78 + 0.22 * (sp.age * 26.0 + sp.seed * 12.0).sin().abs();

                let d_head = ((ux - sp.x).powi(2) + (uy - sp.y).powi(2)).sqrt();
                let t1x = sp.x - sp.vx * 0.055;
                let t1y = sp.y - sp.vy * 0.055;
                let d_tail1 = ((ux - t1x).powi(2) + (uy - t1y).powi(2)).sqrt();

                // Tight 0.062 core / 0.098 outer radius keeps sparks to 1-3 physical LEDs
                let head_glow = if d_head < 0.062 {
                    1.0
                } else {
                    (1.0 - (d_head - 0.062) / 0.036).max(0.0).powf(1.35)
                } * 1.18
                    * fade
                    * twinkle;
                let tail1 = if d_tail1 < 0.056 {
                    0.55
                } else {
                    (1.0 - (d_tail1 - 0.056) / 0.028).max(0.0) * 0.55
                } * fade;

                let contrib = head_glow + tail1;
                if contrib > spark_glow {
                    spark_hue = sp.hue_offset;
                }
                spark_glow += contrib;
            }
        }
        let spark_glow = spark_glow.clamp(0.0, 1.35);
        let s_mix = spark_glow.clamp(0.0, 1.0);

        match cfg.fire_palette {
            FirePalette::Classic => {
                let h = heat.clamp(0.0, 1.15);
                let base = [
                    (h * 1.48).min(1.0),
                    ((h - 0.22).max(0.0) * 1.38).min(1.0),
                    ((h - 0.68).max(0.0) * 1.85).min(1.0),
                ];
                let sp = [1.0, 0.94, 0.62];
                [
                    (base[0] * (1.0 - s_mix) + sp[0] * s_mix).clamp(0.0, 1.0),
                    (base[1] * (1.0 - s_mix) + sp[1] * s_mix).clamp(0.0, 1.0),
                    (base[2] * (1.0 - s_mix) + sp[2] * s_mix).clamp(0.0, 1.0),
                ]
            }
            FirePalette::TwoColor => {
                let c1 = rgb_u8_to_f32(cfg.fire_color_base);
                let c2 = rgb_u8_to_f32(cfg.fire_color_tip);
                let h = heat.clamp(0.0, 1.15);
                let body = if h <= 0.45 {
                    let k = (h / 0.45).powf(0.80);
                    [c1[0] * k, c1[1] * k, c1[2] * k]
                } else {
                    let k = ((h - 0.45) / 0.55).clamp(0.0, 1.0);
                    let hot = ((h - 0.86) / 0.29).clamp(0.0, 0.55);
                    [
                        (c1[0] * (1.0 - k) + c2[0] * k) * (1.0 - hot) + hot,
                        (c1[1] * (1.0 - k) + c2[1] * k) * (1.0 - hot) + hot,
                        (c1[2] * (1.0 - k) + c2[2] * k) * (1.0 - hot) + hot,
                    ]
                };
                let sp = [
                    c2[0] * 0.45 + 0.55,
                    c2[1] * 0.45 + 0.55,
                    c2[2] * 0.45 + 0.55,
                ];
                [
                    (body[0] * (1.0 - s_mix) + sp[0] * s_mix).clamp(0.0, 1.0),
                    (body[1] * (1.0 - s_mix) + sp[1] * s_mix).clamp(0.0, 1.0),
                    (body[2] * (1.0 - s_mix) + sp[2] * s_mix).clamp(0.0, 1.0),
                ]
            }
            FirePalette::Rainbow => {
                let h = heat.clamp(0.0, 1.15);
                let hue = (t * 0.24 + ux * 0.28 + height * 0.52).rem_euclid(1.0);
                let sat = (1.0 - ((h - 0.78).max(0.0) * 1.1)).clamp(0.35, 1.0);
                let val = (h * 1.28).clamp(0.0, 1.0);
                let body = hsv_to_rgb(hue, sat, val);
                let sp_rgb = hsv_to_rgb((t * 0.35 + spark_hue).rem_euclid(1.0), 0.55, 1.0);
                let sp = [
                    sp_rgb[0] * 0.65 + 0.35,
                    sp_rgb[1] * 0.65 + 0.35,
                    sp_rgb[2] * 0.65 + 0.35,
                ];
                [
                    (body[0] * (1.0 - s_mix) + sp[0] * s_mix).clamp(0.0, 1.0),
                    (body[1] * (1.0 - s_mix) + sp[1] * s_mix).clamp(0.0, 1.0),
                    (body[2] * (1.0 - s_mix) + sp[2] * s_mix).clamp(0.0, 1.0),
                ]
            }
        }
    }
}

fn sample_radar(ux: f32, uy: f32, t: f32, p_col: [f32; 3], s_col: [f32; 3]) -> [f32; 3] {
    let r = (ux * ux + uy * uy).sqrt();
    let ang = uy.atan2(ux);
    let sweep = (t * 2.6).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    let diff = (sweep - ang).rem_euclid(std::f32::consts::TAU);
    let beam = if diff < 1.15 {
        let k = 1.0 - diff / 1.15;
        if diff < 0.18 { 1.0 } else { 0.35 + 0.65 * k.powf(1.8) }
    } else {
        0.0
    };
    let ring = if (r - 0.84).abs() < 0.10 { 0.58 } else { 0.0 };

    // 4 high-contrast pulsing pinpoint targets that flash when the sweep crosses them
    const BLIPS: [(f32, f32); 4] = [
        (0.42, -0.32),
        (-0.48, -0.26),
        (-0.24, 0.52),
        (0.50, 0.38),
    ];
    let mut blip_glow = 0.0f32;
    for &(bx, by) in &BLIPS {
        let b_ang = by.atan2(bx);
        let b_diff = (sweep - b_ang).rem_euclid(std::f32::consts::TAU);
        let flash = (1.0 - b_diff / 2.2).max(0.0).powf(1.6);
        let d = ((ux - bx).powi(2) + (uy - by).powi(2)).sqrt();
        if d < 0.18 && flash > 0.05 {
            let core = if d < 0.10 { 1.0 } else { (1.0 - (d - 0.10) / 0.08).max(0.0) };
            blip_glow = blip_glow.max(core * flash);
        }
    }

    [
        (s_col[0] * beam + p_col[0] * ring + blip_glow * 1.0).clamp(0.0, 1.0),
        (s_col[1] * beam + p_col[1] * ring + blip_glow * 0.95).clamp(0.0, 1.0),
        (s_col[2] * beam + p_col[2] * ring + blip_glow * 0.55).clamp(0.0, 1.0),
    ]
}

fn sample_starfield(ux: f32, uy: f32, t: f32, col: [f32; 3]) -> [f32; 3] {
    let mut best = 0.0f32;
    for i in 0..16 {
        let seed = ((i * 97 + 31) & 0xFF) as f32 / 255.0;
        let star_r = ((t * (0.58 + seed * 0.52) + seed * 2.3).rem_euclid(1.08)) + 0.06;
        let ang_c = ((i as f32 + 0.5) / 16.0 - 0.5) * std::f32::consts::TAU;
        let (ca, sa) = (ang_c.cos(), ang_c.sin());
        let sx = star_r * ca;
        let sy = star_r * sa;
        let d = ((ux - sx).powi(2) + (uy - sy).powi(2)).sqrt();
        let tx = (star_r - 0.12).max(0.02) * ca;
        let ty = (star_r - 0.12).max(0.02) * sa;
        let dt = ((ux - tx).powi(2) + (uy - ty).powi(2)).sqrt();
        let head = if d < 0.11 { 1.0 } else { (1.0 - (d - 0.11) / 0.09).max(0.0) };
        let tail = (1.0 - dt / 0.13).max(0.0) * 0.65;
        let amp = (0.55 + 0.45 * star_r).min(1.0);
        best = best.max((head + tail) * amp);
    }
    let g = best.clamp(0.0, 1.0);
    [
        (col[0] * 0.35 + 0.65) * g,
        (col[1] * 0.35 + 0.65) * g,
        (col[2] * 0.35 + 0.65) * g,
    ]
}

fn sample_fireflies(ux: f32, uy: f32, t: f32, p_col: [f32; 3], s_col: [f32; 3]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for i in 0..10 {
        let f = i as f32;
        let s1 = ((i * 73 + 17) & 0xFF) as f32 / 255.0;
        let s2 = ((i * 131 + 53) & 0xFF) as f32 / 255.0;
        let fx = (t * (0.35 + s1 * 0.35) + f * 1.7).sin() * 0.70
            + (t * 0.72 + f * 3.1).cos() * 0.18;
        let fy = (t * (0.30 + s2 * 0.40) + f * 2.4).cos() * 0.70
            + (t * 0.61 + f * 1.9).sin() * 0.18;
        let pulse = ((t * (1.2 + s1 * 0.9) + s2 * 6.28).sin() * 0.5 + 0.5).powf(2.6);
        if pulse < 0.08 {
            continue;
        }
        let d = ((ux - fx).powi(2) + (uy - fy).powi(2)).sqrt();
        // Alternate 1-px pinpoints (0.052/0.082) and 2-3-px clusters (0.068/0.098)
        let (core, span) = if i % 2 == 0 {
            (0.052, 0.030)
        } else {
            (0.068, 0.030)
        };
        let glow = if d < core {
            1.0
        } else {
            (1.0 - (d - core) / span).max(0.0).powf(1.3)
        } * pulse;
        let c = if i % 2 == 0 {
            [s_col[0] * 0.45 + 0.55, s_col[1] * 0.45 + 0.55, s_col[2] * 0.45 + 0.55]
        } else {
            [p_col[0] * 0.45 + 0.55, p_col[1] * 0.45 + 0.55, p_col[2] * 0.45 + 0.55]
        };
        out[0] = (out[0] + c[0] * glow).clamp(0.0, 1.0);
        out[1] = (out[1] + c[1] * glow).clamp(0.0, 1.0);
        out[2] = (out[2] + c[2] * glow).clamp(0.0, 1.0);
    }
    out
}

fn sample_warp_comets(ux: f32, uy: f32, t: f32, p_col: [f32; 3], s_col: [f32; 3]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for i in 0..4 {
        let f = i as f32;
        let period = 1.65 + f * 0.35;
        let phase = (t * 0.95 + f * 0.61).rem_euclid(period) / period;
        let ang = (f * 1.15 + ((t * 0.95 + f * 0.61) / period).floor() * 0.93).sin() * 0.85
            + std::f32::consts::FRAC_PI_4;
        let (dx, dy) = (ang.cos(), ang.sin());
        let (px, py) = (-dy, dx);
        let offset = (((i * 97 + 13) % 100) as f32 / 100.0 - 0.5) * 1.05;
        let travel = phase * 2.8 - 1.4;
        let hx = dx * travel + px * offset;
        let hy = dy * travel + py * offset;
        let rx = ux - hx;
        let ry = uy - hy;
        let d_head = (rx * rx + ry * ry).sqrt();
        // Crisp 1-3 LED head
        let head = if d_head < 0.064 {
            1.0
        } else {
            (1.0 - (d_head - 0.064) / 0.034).max(0.0).powf(1.3)
        };
        // Narrow 1-LED-wide trailing streak directly behind the head
        let along = -(rx * dx + ry * dy);
        let perp = (rx * px + ry * py).abs();
        let tail = if (0.0..=0.48).contains(&along) && perp < 0.068 {
            let perp_w = if perp < 0.038 {
                1.0
            } else {
                (1.0 - (perp - 0.038) / 0.030).max(0.0)
            };
            let len_w = (1.0 - along / 0.48).max(0.0).powf(1.2);
            perp_w * len_w * 0.88
        } else {
            0.0
        };
        let c = if i % 2 == 0 { s_col } else { p_col };
        out[0] = (out[0] + head + c[0] * tail).clamp(0.0, 1.0);
        out[1] = (out[1] + head + c[1] * tail).clamp(0.0, 1.0);
        out[2] = (out[2] + head + c[2] * tail).clamp(0.0, 1.0);
    }
    out
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    if len2 < 1e-6 {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let u = (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0);
    let cx = ax + u * abx;
    let cy = ay + u * aby;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn sample_lightning(ux: f32, uy: f32, t: f32, s_col: [f32; 3]) -> [f32; 3] {
    let slot = (t * 1.85).floor() as i32;
    let local = (t * 1.85).fract();
    // Double-flicker electric bolt in first 46% of each strike window, pure black between
    let flash = if local < 0.13 {
        1.0
    } else if (0.19..0.34).contains(&local) {
        0.80 * (1.0 - (local - 0.19) / 0.15)
    } else if (0.37..0.46).contains(&local) {
        0.42 * (1.0 - (local - 0.37) / 0.09)
    } else {
        0.0
    };
    if flash <= 0.02 {
        return [0.0, 0.0, 0.0];
    }
    let h = |k: i32| -> f32 {
        let v = (((slot as u32).wrapping_mul(1103515245) ^ (k as u32).wrapping_mul(2654435761))
            & 0xFFFF) as f32;
        (v / 65535.0) * 2.0 - 1.0
    };
    let kind = ((slot as u32).wrapping_mul(747796405) ^ 0x9E3779B9) % 10;

    let mut bolt = 0.0f32;
    let screen_flash;

    if kind == 9 {
        // Distant cloud-to-cloud sheet rumble in the upper sky
        let cloud_y = ((-uy - 0.05) / 0.90).clamp(0.0, 1.0);
        let cloud_x = (1.0 - (ux - h(1) * 0.45).abs() / 0.85).clamp(0.0, 1.0);
        screen_flash = flash * 0.34 * cloud_y * (0.4 + 0.6 * cloud_x);
    } else if kind <= 2 {
        // Distant thin bolt
        let cx = h(1) * 0.58;
        let pts = [
            (cx, -0.96),
            ((cx + h(2) * 0.18).clamp(-0.85, 0.85), -0.35),
            ((cx + h(3) * 0.22).clamp(-0.85, 0.85), 0.22),
            ((cx + h(4) * 0.18).clamp(-0.85, 0.85), 0.72),
        ];
        let mut min_d = 9.9f32;
        for w in pts.windows(2) {
            min_d = min_d.min(dist_to_segment(ux, uy, w[0].0, w[0].1, w[1].0, w[1].1));
        }
        min_d = min_d.min(dist_to_segment(
            ux,
            uy,
            pts[1].0,
            pts[1].1,
            (pts[1].0 + h(5) * 0.32).clamp(-0.9, 0.9),
            pts[1].1 + 0.36,
        ));
        bolt = if min_d < 0.058 {
            1.0
        } else {
            (1.0 - (min_d - 0.058) / 0.048).max(0.0)
        } * flash
            * 0.72;
        screen_flash = flash * 0.04;
    } else if kind <= 5 {
        // Big close multi-branched bolt
        let cx = h(1) * 0.38;
        let pts = [
            (cx, -0.96),
            ((cx + h(2) * 0.34).clamp(-0.85, 0.85), -0.46),
            ((cx + h(3) * 0.40).clamp(-0.85, 0.85), 0.02),
            ((cx + h(4) * 0.36).clamp(-0.85, 0.85), 0.50),
            ((cx + h(5) * 0.32).clamp(-0.85, 0.85), 0.94),
        ];
        let mut min_d = 9.9f32;
        for w in pts.windows(2) {
            min_d = min_d.min(dist_to_segment(ux, uy, w[0].0, w[0].1, w[1].0, w[1].1));
        }
        // Two long side branches
        min_d = min_d.min(dist_to_segment(
            ux,
            uy,
            pts[1].0,
            pts[1].1,
            (pts[1].0 + h(6) * 0.55).clamp(-0.9, 0.9),
            pts[1].1 + 0.52,
        ));
        min_d = min_d.min(dist_to_segment(
            ux,
            uy,
            pts[2].0,
            pts[2].1,
            (pts[2].0 - h(6) * 0.48).clamp(-0.9, 0.9),
            pts[2].1 + 0.48,
        ));
        bolt = if min_d < 0.115 {
            1.0
        } else {
            (1.0 - (min_d - 0.115) / 0.10).max(0.0)
        } * flash;
        screen_flash = flash * 0.18;
    } else {
        // Multi-ground strike (2-3 prongs hitting the ground) + full-screen flash
        let top = (h(1) * 0.25, -0.96);
        let fork = (h(2) * 0.32, -0.18);
        let mut min_d = dist_to_segment(ux, uy, top.0, top.1, fork.0, fork.1);
        let prongs = if kind == 8 { 3 } else { 2 };
        let mut impact_glow = 0.0f32;
        for p in 0..prongs {
            let spread = match (prongs, p) {
                (2, 0) => -0.45 + h(3 + p) * 0.15,
                (2, _) => 0.45 + h(3 + p) * 0.15,
                (3, 0) => -0.58 + h(3 + p) * 0.12,
                (3, 1) => h(3 + p) * 0.18,
                _ => 0.58 + h(3 + p) * 0.12,
            }
            .clamp(-0.85, 0.85);
            let mid = ((fork.0 + spread) * 0.5 + h(7 + p) * 0.18, 0.38);
            let tip = (spread, 0.93);
            min_d = min_d.min(dist_to_segment(ux, uy, fork.0, fork.1, mid.0, mid.1));
            min_d = min_d.min(dist_to_segment(ux, uy, mid.0, mid.1, tip.0, tip.1));
            let d_tip = ((ux - tip.0).powi(2) + (uy - tip.1).powi(2)).sqrt();
            impact_glow = impact_glow.max((1.0 - d_tip / 0.35).max(0.0));
        }
        bolt = if min_d < 0.105 {
            1.0
        } else {
            (1.0 - (min_d - 0.105) / 0.095).max(0.0)
        } * flash;
        screen_flash = flash * (0.52 + 0.35 * impact_glow);
    }

    let level = (bolt + screen_flash).clamp(0.0, 1.0);
    [
        (level * (0.76 + s_col[0] * 0.24)).clamp(0.0, 1.0),
        (level * (0.88 + s_col[1] * 0.12)).clamp(0.0, 1.0),
        level,
    ]
}

fn sample_pulse_rings(ux: f32, uy: f32, t: f32, p_col: [f32; 3], s_col: [f32; 3]) -> [f32; 3] {
    let r = (ux * ux + uy * uy).sqrt();
    let mut out = [0.0f32; 3];
    for i in 0..3 {
        let phase = (t * 0.85 + i as f32 * 0.333).rem_euclid(1.0);
        let ring_r = phase * 1.15;
        let d = (r - ring_r).abs();
        let ring = if d < 0.11 {
            1.0
        } else {
            (1.0 - (d - 0.11) / 0.08).max(0.0)
        } * (1.0 - phase * 0.65);
        let c = if i % 2 == 0 { s_col } else { p_col };
        out[0] = (out[0] + c[0] * ring).clamp(0.0, 1.0);
        out[1] = (out[1] + c[1] * ring).clamp(0.0, 1.0);
        out[2] = (out[2] + c[2] * ring).clamp(0.0, 1.0);
    }
    let beat = ((t * 0.85 * std::f32::consts::TAU).sin() * 0.5 + 0.5).powf(2.0);
    if r < 0.18 && beat > 0.15 {
        let hub = if r < 0.11 { 1.0 } else { (1.0 - (r - 0.11) / 0.07).max(0.0) } * beat;
        out[0] = out[0].max(hub);
        out[1] = out[1].max(hub);
        out[2] = out[2].max(hub);
    }
    out
}

fn demo_gta_hud_state(t: f32) -> crate::gta_hud::GtaHudState {
    let cycle = (t * 0.45).rem_euclid(12.0);
    let health = if cycle < 8.0 {
        (100.0 - cycle * 9.5).round() as u8
    } else {
        (24.0 + (cycle - 8.0) * 19.0).round() as u8
    };
    let armor = ((0.5 + 0.5 * (t * 0.35).cos()) * 100.0).round() as u8;
    let stamina = ((0.5 + 0.5 * (t * 0.9).sin()) * 100.0).round() as u8;
    let mag_step = ((t * 2.2) as u16) % 34;
    let reloading = mag_step >= 30;
    let ammo_clip = if reloading { 0 } else { 30 - mag_step };
    let wanted_level = (((t * 0.4) as u8) % 6).min(5);
    crate::gta_hud::GtaHudState {
        health: health.clamp(12, 100),
        armor,
        stamina,
        ammo_clip,
        ammo_clip_max: 30,
        ammo_reserve: 210u16.saturating_sub(mag_step),
        wanted_level,
        wanted_flashing: true,
        reloading,
        damage_flash_ms: 0,
    }
}

fn sample_gta_hud(
    ux: f32,
    uy: f32,
    t: f32,
    st: crate::gta_hud::GtaHudState,
    damage_flash: f32,
    ammo_rgb: [f32; 3],
) -> [f32; 3] {
    let mut out = ammo_rgb;
    let r = (ux * ux + uy * uy).sqrt();

    // 1. Top Arc: 5 Wanted Stars (uy around -0.70)
    if st.wanted_level > 0 {
        let phase = ((t * 6.5) as i32) & 1;
        for s in 0..5u8 {
            let sx = -0.52 + (s as f32) * 0.26;
            let sy = -0.70 + (sx * sx) * 0.22;
            let d = ((ux - sx).powi(2) + (uy - sy).powi(2)).sqrt();
            if s < st.wanted_level && d < 0.14 {
                let core = if d < 0.085 {
                    1.0
                } else {
                    (1.0 - (d - 0.085) / 0.055).max(0.0)
                };
                let c = if st.wanted_flashing {
                    if ((s as i32) + phase) % 2 == 0 {
                        [1.0, 0.14, 0.18]
                    } else {
                        [0.15, 0.55, 1.0]
                    }
                } else {
                    [1.0, 0.88, 0.30]
                };
                out[0] = out[0].max(c[0] * core);
                out[1] = out[1].max(c[1] * core);
                out[2] = out[2].max(c[2] * core);
            }
        }
    }

    // 2. Left Curved Rim Arc: Health (outer) + Armor (inner) filling bottom -> top
    if (0.64..=1.02).contains(&r) && ux < -0.30 && uy.abs() < 0.78 {
        let frac = ((0.76 - uy) / 1.52).clamp(0.0, 1.0);
        if r >= 0.78 {
            if frac <= (st.health as f32 / 100.0) {
                let urgent = st.health <= 25 && (((t * 7.0) as i32) & 1 == 0);
                let hc = if urgent {
                    [1.0, 0.10, 0.15]
                } else {
                    [0.10, 1.0, 0.35]
                };
                out = [out[0].max(hc[0]), out[1].max(hc[1]), out[2].max(hc[2])];
            }
        } else if st.armor > 0 && frac <= (st.armor as f32 / 100.0) {
            out = [out[0].max(0.20), out[1].max(0.85), out[2].max(1.0)];
        }
    }

    // 3. Right Curved Rim Arc: Stamina filling bottom -> top
    if (0.76..=1.02).contains(&r) && ux > 0.30 && uy.abs() < 0.78 {
        let frac = ((0.76 - uy) / 1.52).clamp(0.0, 1.0);
        if frac <= (st.stamina as f32 / 100.0) {
            let sc = if st.stamina <= 20 {
                [1.0, 0.65, 0.08]
            } else {
                [0.15, 0.88, 1.0]
            };
            out = [out[0].max(sc[0]), out[1].max(sc[1]), out[2].max(sc[2])];
        }
    }

    // 4. Bottom Micro-Bar: Clip Progress (uy in 0.62..0.78)
    if (0.62..=0.78).contains(&uy) && ux.abs() < 0.48 {
        let bar_frac = ((ux + 0.48) / 0.96).clamp(0.0, 1.0);
        let fill = if st.ammo_clip_max > 0 {
            (st.ammo_clip as f32 / st.ammo_clip_max as f32).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if bar_frac <= fill {
            out = [out[0].max(1.0), out[1].max(0.72), out[2].max(0.18)];
        }
    }

    // 5. Damage Flash Rim
    if damage_flash > 0.02 && r > 0.84 {
        out[0] = (out[0] + damage_flash).clamp(0.0, 1.0);
    }

    out
}

// ============================================================================
// Live GDI Screen Capture & Circular Region Sampler
// ============================================================================

#[derive(Debug, Clone)]
pub struct ScreenThumbnail {
    pub width: usize,
    pub height: usize,
    pub screen_w: i32,
    pub screen_h: i32,
    pub rgba: Vec<u8>,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClippedBltRects {
    pub dst_x: i32,
    pub dst_y: i32,
    pub dst_w: i32,
    pub dst_h: i32,
    pub src_x: i32,
    pub src_y: i32,
    pub src_w: i32,
    pub src_h: i32,
}

pub fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);
    (vx, vy, vw, vh)
}

/// Computes clipped source/destination sub-rectangles so out-of-bounds areas stay black
/// instead of stretching edge pixels.
pub fn compute_clipped_blt_rects(
    src_x: i32,
    src_y: i32,
    src_w: i32,
    src_h: i32,
    dst_w: i32,
    dst_h: i32,
    bounds: (i32, i32, i32, i32),
) -> Option<ClippedBltRects> {
    if src_w <= 0 || src_h <= 0 || dst_w <= 0 || dst_h <= 0 {
        return None;
    }
    let (bx, by, bw, bh) = bounds;
    let bx2 = bx.saturating_add(bw);
    let by2 = by.saturating_add(bh);
    let sx2 = src_x.saturating_add(src_w);
    let sy2 = src_y.saturating_add(src_h);

    let cx1 = src_x.max(bx);
    let cy1 = src_y.max(by);
    let cx2 = sx2.min(bx2);
    let cy2 = sy2.min(by2);
    if cx2 <= cx1 || cy2 <= cy1 {
        return None;
    }

    let scale_x = dst_w as f32 / src_w as f32;
    let scale_y = dst_h as f32 / src_h as f32;
    let dx1 = ((cx1 - src_x) as f32 * scale_x).round() as i32;
    let dy1 = ((cy1 - src_y) as f32 * scale_y).round() as i32;
    let dx2 = ((cx2 - src_x) as f32 * scale_x).round() as i32;
    let dy2 = ((cy2 - src_y) as f32 * scale_y).round() as i32;

    let dw = (dx2 - dx1).max(1);
    let dh = (dy2 - dy1).max(1);
    Some(ClippedBltRects {
        dst_x: dx1.clamp(0, dst_w - 1),
        dst_y: dy1.clamp(0, dst_h - 1),
        dst_w: dw.min(dst_w - dx1.max(0)),
        dst_h: dh.min(dst_h - dy1.max(0)),
        src_x: cx1,
        src_y: cy1,
        src_w: cx2 - cx1,
        src_h: cy2 - cy1,
    })
}

/// Persistent GDI DIBSection capturer for low-latency BGRA8 desktop lensing.
/// Reuses `screen_dc`, `mem_dc`, and the top-down DIB buffer across frames with
/// zero per-frame GDI allocations, `GetDIBits`, or CPU R↔B byte swaps.
pub struct FastDesktopCapturer {
    screen_dc: HDC,
    mem_dc: HDC,
    dib: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl FastDesktopCapturer {
    pub fn new() -> Option<Self> {
        unsafe {
            let screen_dc = GetDC(Some(HWND::default()));
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(Some(HWND::default()), screen_dc);
                return None;
            }
            let _ = SetStretchBltMode(mem_dc, COLORONCOLOR);
            Some(Self {
                screen_dc,
                mem_dc,
                dib: HBITMAP::default(),
                old_obj: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                width: 0,
                height: 0,
            })
        }
    }

    fn ensure_dib(&mut self, w: i32, h: i32) -> bool {
        if self.width == w && self.height == h && !self.dib.is_invalid() && !self.bits.is_null() {
            return true;
        }
        unsafe {
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
                self.dib = HBITMAP::default();
                self.old_obj = HGDIOBJ::default();
                self.bits = std::ptr::null_mut();
                self.width = 0;
                self.height = 0;
            }
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut raw_bits: *mut c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(
                Some(self.screen_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut raw_bits,
                None,
                0,
            ) else {
                return false;
            };
            if dib.is_invalid() || raw_bits.is_null() {
                if !dib.is_invalid() {
                    let _ = DeleteObject(dib.into());
                }
                return false;
            }
            self.old_obj = SelectObject(self.mem_dc, dib.into());
            self.dib = dib;
            self.bits = raw_bits as *mut u8;
            self.width = w;
            self.height = h;
            true
        }
    }

    pub fn capture_bgra(
        &mut self,
        src_x: i32,
        src_y: i32,
        src_w: i32,
        src_h: i32,
        dst_w: i32,
        dst_h: i32,
    ) -> Option<&[u8]> {
        if dst_w <= 0 || dst_h <= 0 || src_w <= 0 || src_h <= 0 {
            return None;
        }
        let bounds = virtual_screen_bounds();
        let rects = compute_clipped_blt_rects(src_x, src_y, src_w, src_h, dst_w, dst_h, bounds)?;
        if !self.ensure_dib(dst_w, dst_h) {
            return None;
        }
        unsafe {
            let _ = StretchBlt(
                self.mem_dc,
                rects.dst_x,
                rects.dst_y,
                rects.dst_w,
                rects.dst_h,
                Some(self.screen_dc),
                rects.src_x,
                rects.src_y,
                rects.src_w,
                rects.src_h,
                SRCCOPY,
            );
            let _ = GdiFlush();
            let byte_len = (dst_w as usize) * (dst_h as usize) * 4;
            Some(std::slice::from_raw_parts(self.bits, byte_len))
        }
    }
}

impl Drop for FastDesktopCapturer {
    fn drop(&mut self) {
        unsafe {
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_invalid() {
                ReleaseDC(Some(HWND::default()), self.screen_dc);
            }
        }
    }
}

fn capture_rect_scaled_rgba(
    src_x: i32,
    src_y: i32,
    src_w: i32,
    src_h: i32,
    dst_w: i32,
    dst_h: i32,
) -> Option<Vec<u8>> {
    if dst_w <= 0 || dst_h <= 0 {
        return None;
    }
    let bounds = virtual_screen_bounds();
    let rects = compute_clipped_blt_rects(src_x, src_y, src_w, src_h, dst_w, dst_h, bounds)?;

    unsafe {
        let screen_dc = GetDC(Some(HWND::default()));
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            ReleaseDC(Some(HWND::default()), screen_dc);
            return None;
        }
        let bmp = CreateCompatibleBitmap(screen_dc, dst_w, dst_h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(Some(HWND::default()), screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, bmp.into());

        let _ = SetStretchBltMode(mem_dc, HALFTONE);
        let _ = SetBrushOrgEx(mem_dc, 0, 0, None);
        let _ = StretchBlt(
            mem_dc,
            rects.dst_x,
            rects.dst_y,
            rects.dst_w,
            rects.dst_h,
            Some(screen_dc),
            rects.src_x,
            rects.src_y,
            rects.src_w,
            rects.src_h,
            SRCCOPY,
        );

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: dst_w,
            biHeight: -dst_h, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let byte_len = (dst_w as usize) * (dst_h as usize) * 4;
        let mut buf = vec![0u8; byte_len];
        let lines = GetDIBits(
            mem_dc,
            bmp,
            0,
            dst_h as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(Some(HWND::default()), screen_dc);

        if lines == 0 {
            return None;
        }
        // Convert BGRA -> RGBA in place
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        Some(buf)
    }
}

pub fn capture_circular_region_64(cfg: &MatrixConfig) -> Option<[u8; 64 * 64 * 4]> {
    let (vx, vy, vw, vh) = virtual_screen_bounds();
    let cx = vx + (cfg.screen_center_x.clamp(0.0, 1.0) * vw as f32).round() as i32;
    let cy = vy + (cfg.screen_center_y.clamp(0.0, 1.0) * vh as f32).round() as i32;
    let r = (cfg.screen_radius_pct.clamp(0.03, 0.50) * vw.min(vh) as f32)
        .max(16.0)
        .round() as i32;
    let vec = capture_rect_scaled_rgba(cx - r, cy - r, r * 2, r * 2, 64, 64)?;
    let mut out = [0u8; 64 * 64 * 4];
    if vec.len() == out.len() {
        out.copy_from_slice(&vec);
        Some(out)
    } else {
        None
    }
}

pub fn capture_desktop_thumbnail(generation: u64) -> Option<ScreenThumbnail> {
    let (vx, vy, vw, vh) = virtual_screen_bounds();
    let dst_w = 320i32;
    let dst_h = ((320.0 * vh as f32 / vw as f32).round() as i32).clamp(90, 240);
    let rgba = capture_rect_scaled_rgba(vx, vy, vw, vh, dst_w, dst_h)?;
    Some(ScreenThumbnail {
        width: dst_w as usize,
        height: dst_h as usize,
        screen_w: vw,
        screen_h: vh,
        rgba,
        generation,
    })
}

pub fn sample_rgba_bilinear(rgba: &[u8], w: usize, h: usize, ux: f32, uy: f32) -> [f32; 3] {
    if w < 1 || h < 1 || rgba.len() < w * h * 4 {
        return [0.0; 3];
    }
    let fx = ((ux * 0.5 + 0.5) * (w - 1) as f32).clamp(0.0, (w - 1) as f32);
    let fy = ((uy * 0.5 + 0.5) * (h - 1) as f32).clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let get_px = |x: usize, y: usize| -> [f32; 3] {
        let i = (y * w + x) * 4;
        [
            rgba[i] as f32 / 255.0,
            rgba[i + 1] as f32 / 255.0,
            rgba[i + 2] as f32 / 255.0,
        ]
    };
    let p00 = get_px(x0, y0);
    let p10 = get_px(x1, y0);
    let p01 = get_px(x0, y1);
    let p11 = get_px(x1, y1);
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let top = p00[c] * (1.0 - tx) + p10[c] * tx;
        let bot = p01[c] * (1.0 - tx) + p11[c] * tx;
        out[c] = top * (1.0 - ty) + bot * ty;
    }
    out
}

pub fn apply_sat_gamma(rgb: [f32; 3], saturation: f32, gamma: f32) -> [f32; 3] {
    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    let sat = saturation.clamp(0.0, 3.0);
    let gam = gamma.clamp(0.2, 4.0);
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let s = (luma + (rgb[c] - luma) * sat).clamp(0.0, 1.0);
        out[c] = s.powf(gam).clamp(0.0, 1.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn led_map_covers_1_through_255_uniquely() {
        let mut seen = [false; 256];
        let mut count = 0usize;
        for row in LED_MAP {
            for id in row {
                if id != 0 {
                    assert!(!seen[id as usize], "duplicate LED id {id}");
                    seen[id as usize] = true;
                    count += 1;
                }
            }
        }
        assert_eq!(count, MATRIX_LEDS);
        for id in 1..=255 {
            assert!(seen[id], "missing LED id {id}");
        }
    }

    #[test]
    fn encode_payload_packs_16_rgb_planar_blocks() {
        let mut leds = [[0u8; 3]; MATRIX_LEDS];
        leds[0] = [11, 22, 33]; // LED #1 (block 0, idx 0)
        leds[16] = [44, 55, 66]; // LED #17 (block 1, idx 0)
        leds[254] = [77, 88, 99]; // LED #255 (block 15, idx 14)

        let payload = encode_matrix_payload(&leds);
        assert_eq!(payload[0], 11);
        assert_eq!(payload[16], 22);
        assert_eq!(payload[32], 33);

        assert_eq!(payload[48], 44);
        assert_eq!(payload[64], 55);
        assert_eq!(payload[80], 66);

        let b15 = 15 * 48;
        assert_eq!(payload[b15 + 14], 77);
        assert_eq!(payload[b15 + 16 + 14], 88);
        assert_eq!(payload[b15 + 32 + 14], 99);
        // Pad slot 256 must be zero
        assert_eq!(payload[b15 + 15], 0);
        assert_eq!(payload[b15 + 31], 0);
        assert_eq!(payload[b15 + 47], 0);
    }

    #[test]
    fn rotation_preserves_unit_radius_and_rotates_90_deg() {
        let (ux, uy) = rotate_to_upright(0.0, -1.0, 90, false);
        assert!((ux - 1.0).abs() < 1e-5);
        assert!(uy.abs() < 1e-5);
    }

    #[test]
    fn renderer_produces_non_empty_align_frame() {
        let mut renderer = MatrixRenderer::new();
        let cfg = MatrixConfig {
            enabled: true,
            mode: MatrixMode::AlignCalibration,
            rotation_deg: 45,
            brightness_pct: 100,
            ..Default::default()
        };
        let grid = renderer.render_grid(&cfg, &SensorSnapshot::default());
        let lit = grid
            .iter()
            .flatten()
            .filter(|px| px[0] > 10 || px[1] > 10 || px[2] > 10)
            .count();
        assert!(lit > 10, "expected lit pixels in AlignCalibration, got {lit}");
    }

    #[test]
    fn sat_gamma_identity_and_chroma_boost() {
        let rgb = [0.8, 0.2, 0.2];
        let id = apply_sat_gamma(rgb, 1.0, 1.0);
        assert!((id[0] - rgb[0]).abs() < 1e-5);
        assert!((id[1] - rgb[1]).abs() < 1e-5);
        let boosted = apply_sat_gamma(rgb, 1.5, 1.0);
        assert!(boosted[0] > rgb[0]);
        assert!(boosted[1] < rgb[1]);
        for c in boosted {
            assert!((0.0..=1.0).contains(&c));
        }
    }

    #[test]
    fn clipped_blt_rects_handles_center_and_overhangs() {
        let bounds = (0, 0, 1920, 1080);
        let center = compute_clipped_blt_rects(500, 300, 200, 200, 64, 64, bounds).unwrap();
        assert_eq!(
            center,
            ClippedBltRects {
                dst_x: 0,
                dst_y: 0,
                dst_w: 64,
                dst_h: 64,
                src_x: 500,
                src_y: 300,
                src_w: 200,
                src_h: 200,
            }
        );

        let left_over = compute_clipped_blt_rects(-100, 100, 200, 200, 64, 64, bounds).unwrap();
        assert_eq!(left_over.src_x, 0);
        assert_eq!(left_over.src_w, 100);
        assert_eq!(left_over.dst_x, 32);
        assert_eq!(left_over.dst_w, 32);

        let outside = compute_clipped_blt_rects(-300, -300, 100, 100, 64, 64, bounds);
        assert!(outside.is_none());
    }

    #[test]
    fn chunky_5x7_font_covers_alphanumerics_and_renders_crisp_text() {
        for ch in ('0'..='9').chain('A'..='Z') {
            let (w, rows) = glyph_5x7(ch);
            assert!((3..=5).contains(&w));
            assert!(rows.iter().any(|&r| r != 0), "empty glyph for {ch}");
        }
        assert_ne!(glyph_5x7('M'), glyph_5x7('N'), "M and N must be distinct");
        let (_, zero_rows) = glyph_5x7('0');
        assert_eq!(zero_rows[1] & 0b01110, 0, "0 should have an open interior hole");

        for ch in ('0'..='9').chain(['C', 'P', 'U', 'G', 'R', 'L', 'D', 'T', 'W']) {
            let (w, rows) = glyph_3x5(ch);
            assert!((3..=5).contains(&w));
            assert!(rows.iter().any(|&r| r != 0), "empty 3x5 glyph for {ch}");
        }

        let mut renderer = MatrixRenderer::new();
        for angle in [45, 225] {
            let cfg_tel = MatrixConfig {
                enabled: true,
                mode: MatrixMode::Telemetry,
                rotation_deg: angle,
                brightness_pct: 100,
                telemetry_source: MatrixTelemetrySource::Clock,
                ..Default::default()
            };
            let grid_tel = renderer.render_grid(&cfg_tel, &SensorSnapshot::default());
            let lit_tel = grid_tel
                .iter()
                .flatten()
                .filter(|px| px[0] > 20 || px[1] > 20 || px[2] > 20)
                .count();
            assert!(lit_tel > 25, "expected chunky telemetry LEDs at {angle}°, got {lit_tel}");

            let cfg_scr = MatrixConfig {
                enabled: true,
                mode: MatrixMode::ScrollingText,
                rotation_deg: angle,
                brightness_pct: 100,
                custom_text: "9800X3D".to_string(),
                ..Default::default()
            };
            let grid_scr = renderer.render_grid(&cfg_scr, &SensorSnapshot::default());
            // At t~0 text enters from right; verify build_scroll_canvas centered text has lit pixels
            let cv = renderer.build_scroll_canvas(&cfg_scr.custom_text, 1.5, [1.0, 0.2, 0.2]);
            let lit_cv = cv
                .px
                .iter()
                .flatten()
                .filter(|px| px[0] > 0.1 || px[1] > 0.1 || px[2] > 0.1)
                .count();
            assert!(lit_cv > 200, "expected chunky scroll canvas pixels, got {lit_cv}");
            let _ = grid_scr;
        }
    }

    #[test]
    fn fire_sim_crackles_and_emits_rising_sparks() {
        let mut sim = FireSim::new_seeded(0x1234_5678_9ABC_DEF1);
        let cfg = MatrixConfig {
            enabled: true,
            mode: MatrixMode::Fire,
            fire_sparks_enabled: true,
            fire_intensity_pct: 80,
            ..Default::default()
        };
        let f0 = [
            sim.sample(-0.35, -0.35, 0.0, &cfg),
            sim.sample(0.0, -0.35, 0.0, &cfg),
            sim.sample(0.35, -0.35, 0.0, &cfg),
        ];
        for _ in 0..60 {
            sim.step(1.0 / 30.0, &cfg);
        }
        let f1 = [
            sim.sample(-0.35, -0.35, 2.0, &cfg),
            sim.sample(0.0, -0.35, 2.0, &cfg),
            sim.sample(0.35, -0.35, 2.0, &cfg),
        ];
        assert_ne!(f0, f1, "campfire simulation should evolve dynamically");

        // Flames must reach well into the mid-display (uy = 0.0)
        let mid_avg: f32 = [-0.45, -0.2, 0.0, 0.2, 0.45]
            .iter()
            .map(|&ux| sim.sample(ux, 0.0, 2.0, &cfg)[0])
            .sum::<f32>()
            / 5.0;
        assert!(
            mid_avg > 0.30,
            "campfire should fill mid-display brightly: mid_avg={mid_avg}"
        );

        let bot = sim.sample(0.0, 0.85, 2.0, &cfg);
        let top = sim.sample(0.0, -0.85, 2.0, &cfg);
        assert!(
            bot[0] > top[0],
            "coal bed at bottom should burn brighter than top tips: bot={bot:?}, top={top:?}"
        );
        assert!(
            !sim.sparks.is_empty(),
            "shooting sparks should be active when fire_sparks_enabled=true"
        );
        assert!(
            sim.sparks.iter().all(|s| s.vy < 0.0),
            "all shooting sparks must travel upward (vy < 0)"
        );
        let sp = sim
            .sparks
            .iter()
            .find(|s| s.age < s.life * 0.65)
            .copied()
            .unwrap_or(sim.sparks[0]);
        let sp_px = sim.sample(sp.x, sp.y, 2.0, &cfg);
        let sp_max = sp_px[0].max(sp_px[1]).max(sp_px[2]);
        assert!(
            sp_max >= 0.85,
            "active spark must illuminate its position brightly, got {sp_px:?}"
        );
    }

    #[test]
    fn calibration_patterns_render_distinct_nonempty_frames() {
        let mut renderer = MatrixRenderer::new();
        let mut frames = Vec::new();
        for pat in CalibrationPattern::ALL {
            let cfg = MatrixConfig {
                enabled: true,
                mode: MatrixMode::AlignCalibration,
                calibration_pattern: pat,
                brightness_pct: 100,
                ..Default::default()
            };
            let grid = renderer.render_grid(&cfg, &SensorSnapshot::default());
            let lit = grid
                .iter()
                .flatten()
                .filter(|px| px[0] > 10 || px[1] > 10 || px[2] > 10)
                .count();
            assert!(lit > 10, "calibration pattern {pat:?} should light LEDs, got {lit}");
            frames.push(grid);
        }
        for i in 0..frames.len() {
            for j in (i + 1)..frames.len() {
                assert_ne!(frames[i], frames[j], "patterns {i} and {j} must be distinct");
            }
        }
    }

    #[test]
    fn fire_palettes_support_classic_two_color_and_rainbow() {
        let sim = FireSim::new();
        let cfg_two = MatrixConfig {
            mode: MatrixMode::Fire,
            fire_palette: FirePalette::TwoColor,
            fire_color_base: [15, 65, 255],
            fire_color_tip: [80, 235, 255],
            fire_sparks_enabled: false,
            ..Default::default()
        };
        let px_two = sim.sample(0.0, 0.65, 1.0, &cfg_two);
        assert!(
            px_two[2] > px_two[0],
            "blue/cyan two-color fire should be blue-dominant: {px_two:?}"
        );

        let cfg_rb = MatrixConfig {
            mode: MatrixMode::Fire,
            fire_palette: FirePalette::Rainbow,
            fire_sparks_enabled: false,
            ..Default::default()
        };
        let left = sim.sample(-0.55, 0.55, 0.5, &cfg_rb);
        let right = sim.sample(0.55, 0.55, 0.5, &cfg_rb);
        assert!(
            (left[0] - right[0]).abs() > 0.1
                || (left[1] - right[1]).abs() > 0.1
                || (left[2] - right[2]).abs() > 0.1,
            "rainbow fire should vary hue across the flame: left={left:?}, right={right:?}"
        );
    }

    #[test]
    fn new_pinpoint_effects_and_gta_hud_render_correctly() {
        let mut renderer = MatrixRenderer::new();
        for mode in [
            MatrixMode::Fireflies,
            MatrixMode::WarpComets,
            MatrixMode::Lightning,
            MatrixMode::PulseRings,
        ] {
            let cfg = MatrixConfig {
                enabled: true,
                mode,
                brightness_pct: 100,
                ..Default::default()
            };
            let grid = renderer.render_grid(&cfg, &SensorSnapshot::default());
            let lit = grid
                .iter()
                .flatten()
                .filter(|px| px[0] > 15 || px[1] > 15 || px[2] > 15)
                .count();
            assert!(
                lit > 0 || mode == MatrixMode::Lightning,
                "mode {mode:?} should render LEDs"
            );
        }

        crate::gta_hud::set_wanted(4, false);
        crate::gta_hud::set_health(80);
        crate::gta_hud::set_ammo(18, 30, 120);
        let cfg_hud = MatrixConfig {
            enabled: true,
            mode: MatrixMode::GtaViHud,
            brightness_pct: 100,
            gta_hud_demo: false,
            ..Default::default()
        };
        let g_wanted = renderer.render_grid(&cfg_hud, &SensorSnapshot::default());
        let lit_hud = g_wanted
            .iter()
            .flatten()
            .filter(|px| px[0] > 20 || px[1] > 20 || px[2] > 20)
            .count();
        assert!(
            lit_hud > 20,
            "GTA VI HUD should render crisp bars, stars, and ammo: {lit_hud}"
        );
    }

    #[test]
    fn matrix_brightness_remaps_dead_zone_and_overdrives_within_100() {
        assert_eq!(apply_matrix_brightness([1.0, 1.0, 1.0], 0), [0, 0, 0]);
        assert_eq!(apply_matrix_brightness([0.0, 0.0, 0.0], 100), [0, 0, 0]);

        let w1 = apply_matrix_brightness([1.0, 1.0, 1.0], 1);
        let w25 = apply_matrix_brightness([1.0, 1.0, 1.0], 25);
        let w50 = apply_matrix_brightness([1.0, 1.0, 1.0], 50);
        let w80 = apply_matrix_brightness([1.0, 1.0, 1.0], 80);
        let w100 = apply_matrix_brightness([1.0, 1.0, 1.0], 100);
        assert!(w1[0] >= 30, "1% should start above old 25% floor: {w1:?}");
        assert!(w1[0] < w25[0] && w25[0] < w50[0] && w50[0] < w80[0]);
        assert_eq!(w80, [255, 255, 255]);
        assert_eq!(w100, [255, 255, 255]);

        let mid_80 = apply_matrix_brightness([0.5, 0.25, 0.0], 80);
        assert_eq!(mid_80, [128, 64, 0]);
        let mid_100 = apply_matrix_brightness([0.5, 0.25, 0.0], 100);
        assert!(
            mid_100[0] > mid_80[0] && mid_100[1] > mid_80[1],
            "100% should boost midtones: 80%={mid_80:?}, 100%={mid_100:?}"
        );
        assert!(
            mid_100[0] > mid_100[1] && mid_100[1] > mid_100[2],
            "100% should preserve hue ordering: {mid_100:?}"
        );

        let red_100 = apply_matrix_brightness([1.0, 0.0, 0.0], 100);
        assert_eq!(red_100[0], 255);
        assert!(
            red_100[1] > 0 && red_100[1] < 70,
            "100% should add gentle multi-die luminance lift on saturated red: {red_100:?}"
        );
    }

    #[test]
    fn pinpoint_clusters_stay_tight_and_lightning_has_ground_flash_variations() {
        // Fireflies and comets should stay crisp (high off-center contrast, not flooded)
        let mut ff_bright = 0usize;
        let mut comet_bright = 0usize;
        for y in 0..26 {
            for x in 0..26 {
                let ux = (x as f32 / 12.5) * 2.0 - 1.0;
                let uy = (y as f32 / 12.5) * 2.0 - 1.0;
                let ff = sample_fireflies(ux, uy, 1.25, [0.2, 1.0, 0.4], [1.0, 0.9, 0.3]);
                if ff[0].max(ff[1]).max(ff[2]) > 0.35 {
                    ff_bright += 1;
                }
                let cm = sample_warp_comets(ux, uy, 0.85, [0.3, 0.6, 1.0], [1.0, 0.4, 0.9]);
                if cm[0].max(cm[1]).max(cm[2]) > 0.35 {
                    comet_bright += 1;
                }
            }
        }
        assert!(
            (2..=45).contains(&ff_bright),
            "fireflies should render crisp 1-3 px clusters, got {ff_bright} lit cells"
        );
        assert!(
            (3..=70).contains(&comet_bright),
            "nebula comets should render tight heads + thin tails, got {comet_bright} lit cells"
        );

        // Find a multi-ground strike slot (kind 6..=8) and verify full-screen flash
        let mut ground_slot = None;
        for s in 0..30i32 {
            let kind = ((s as u32).wrapping_mul(747796405) ^ 0x9E3779B9) % 10;
            if (6..=8).contains(&kind) {
                ground_slot = Some(s);
                break;
            }
        }
        let slot = ground_slot.expect("expected a multi-ground strike slot");
        let t_flash = (slot as f32 + 0.05) / 1.85;
        let corner = sample_lightning(-0.95, 0.95, t_flash, [0.4, 0.8, 1.0]);
        assert!(
            corner[2] >= 0.45,
            "multi-ground strike should flash the whole screen: {corner:?}"
        );
    }

    #[test]
    fn edge_fade_preserves_center_and_softens_outer_rim() {
        assert_eq!(matrix_edge_fade_factor(0.0, 0.0), 1.0);
        assert_eq!(matrix_edge_fade_factor(0.5, 0.5), 1.0);
        let mid_rim = matrix_edge_fade_factor(0.85, 0.0);
        assert!(
            mid_rim > 0.5 && mid_rim < 0.9,
            "expected ~1.5px inner rim fade in 0.5..0.9, got {mid_rim}"
        );
        let outer_rim = matrix_edge_fade_factor(1.0, 0.0);
        assert!(
            outer_rim < 0.25,
            "expected outermost rim LED fade < 0.25, got {outer_rim}"
        );

        let mut renderer = MatrixRenderer::new();
        let cfg = MatrixConfig {
            enabled: true,
            mode: MatrixMode::StaticColor,
            color_primary: [255, 255, 255],
            brightness_pct: 100,
            edge_fade: true,
            ..Default::default()
        };
        let grid = renderer.render_grid(&cfg, &SensorSnapshot::default());
        assert!(
            grid[7][11][0] >= 200,
            "center LED should stay bright: {:?}",
            grid[7][11]
        );
        assert!(
            grid[15][10][0] < 80,
            "outer rim LED should be strongly dimmed: {:?}",
            grid[15][10]
        );
    }
}
