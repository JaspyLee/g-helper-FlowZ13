use crate::config::PerformanceMode;
use crate::controller::Controller;
use crate::hardware::controllers::{MAX_BT_CONTROLLERS, MAX_TOTAL_CONTROLLERS};
use crate::hardware::display::{self, BuiltInDisplayState};
use crate::hardware::tv_wake::TvWakeTrigger;
use crate::ui::icon::tray_icon_rgba;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetDC,
    GetDeviceCaps, GetTextExtentPoint32W, ReleaseDC, RoundRect, SelectObject, SetBkMode,
    SetTextColor, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HFONT, HGDIOBJ,
    LOGPIXELSY, OUT_DEFAULT_PRECIS, PS_NULL, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODA_DRAWENTIRE, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEHID, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageExtraInfo, PeekMessageW, PostMessageW,
    RegisterClassW, SetForegroundWindow, SetMenuInfo, TrackPopupMenuEx, TranslateMessage,
    HMENU, MENUINFO, MF_DISABLED, MF_GRAYED, MF_OWNERDRAW, MF_POPUP, MF_SEPARATOR,
    MIM_APPLYTOSUBMENUS, MIM_BACKGROUND, MSG, PM_REMOVE, RI_MOUSE_LEFT_BUTTON_DOWN,
    RI_MOUSE_RIGHT_BUTTON_DOWN, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_DRAWITEM, WM_INPUT, WM_MEASUREITEM,
    WM_NULL, WNDCLASSW,
};

const CLEARTYPE_QUALITY: u32 = 5;
const MI_WP_SIGNATURE_MASK: usize = 0xFFFFFF00;
const MI_WP_SIGNATURE: usize = 0xFF515700;

// Menu command IDs
const CMD_TOGGLE_WINDOW: usize = 1001;
const CMD_CTRL_OPEN: usize = 1002;
const CMD_CTRL_DISCONNECT_ALL: usize = 1003;
const CMD_MODE_SILENT: usize = 1004;
const CMD_MODE_BALANCED: usize = 1005;
const CMD_MODE_TURBO: usize = 1006;
const CMD_TOGGLE_HZ: usize = 1007;
const CMD_BUILTIN_DISP: usize = 1008;
const CMD_CHARGE_80: usize = 1009;
const CMD_CHARGE_100: usize = 1010;
const CMD_WAKE_TV: usize = 1011;
const CMD_APPLIANCE_ON: usize = 1012;
const CMD_APPLIANCE_HEADLESS: usize = 1013;
const CMD_APPLIANCE_OFF: usize = 1014;
const CMD_QUIT: usize = 1099;

static LAST_TOUCH_MS: AtomicU64 = AtomicU64::new(0);
static LAST_MOUSE_MS: AtomicU64 = AtomicU64::new(0);

pub struct TrayHandles {
    stop: Arc<AtomicBool>,
}

impl Drop for TrayHandles {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn monotonic_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Returns `true` when the tray menu was opened via touch screen rather than a mouse right-click.
fn is_recent_touch_interaction(
    now_ms: u64,
    last_touch_ms: u64,
    last_mouse_ms: u64,
    msg_extra: usize,
) -> bool {
    if (msg_extra & MI_WP_SIGNATURE_MASK) == MI_WP_SIGNATURE {
        return true;
    }
    last_touch_ms > 0
        && now_ms.saturating_sub(last_touch_ms) <= 2500
        && last_touch_ms >= last_mouse_ms
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn scale_dpi(px: i32, dpi: i32) -> i32 {
    ((px as i64 * dpi as i64 + 48) / 96).max(1) as i32
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

#[derive(Clone)]
struct TrayMenuEntry {
    label: String,
    is_separator: bool,
    disabled: bool,
    checked: bool,
    accent_red: bool,
    has_submenu: bool,
}

struct ActiveMenuCtx {
    touch: bool,
    dark: bool,
    dpi: i32,
    row_height: i32,
    sep_height: i32,
    pad_x: i32,
    min_width: i32,
    font: HFONT,
    bg_brush: HBRUSH,
}

thread_local! {
    static ACTIVE_MENU_CTX: RefCell<Option<ActiveMenuCtx>> = const { RefCell::new(None) };
}

fn format_controllers_submenu_label(total: usize) -> String {
    format!("Controllers ({total}/{MAX_TOTAL_CONTROLLERS})")
}

fn format_controllers_status_label(total: usize, bt: usize, usb: usize) -> String {
    if total == 0 {
        format!("Connected: 0/{MAX_TOTAL_CONTROLLERS} (None)")
    } else {
        format!(
            "Connected: {total}/{MAX_TOTAL_CONTROLLERS} (BT {bt}/{MAX_BT_CONTROLLERS}, USB {usb})"
        )
    }
}

fn format_builtin_display_menu(state: &BuiltInDisplayState) -> (&'static str, bool) {
    if state.has_internal && !state.internal_active {
        ("Turn On Built-In Display", true)
    } else {
        ("Shut Off Built-In Display", true)
    }
}

fn record_raw_input_source(lparam: LPARAM) {
    let hraw = HRAWINPUT(lparam.0 as *mut core::ffi::c_void);
    let mut size = 0u32;
    let hdr_size = size_of::<RAWINPUTHEADER>() as u32;
    if unsafe { GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_size) } != 0 || size == 0 {
        return;
    }
    let mut buf = vec![0u8; size as usize];
    let read = unsafe {
        GetRawInputData(
            hraw,
            RID_INPUT,
            Some(buf.as_mut_ptr().cast()),
            &mut size,
            hdr_size,
        )
    };
    if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    let now = monotonic_ms();
    if raw.header.dwType == RIM_TYPEHID.0 {
        // Passive Raw Input from Touch Screen (0x0D:0x04)
        LAST_TOUCH_MS.store(now, Ordering::Relaxed);
        if display::is_display_powered_off() {
            let hid = unsafe { &raw.data.hid };
            let byte_size = hid.dwSizeHid as usize;
            let count = hid.dwCount as usize;
            let data_offset = size_of::<RAWINPUTHEADER>() + size_of::<u32>() * 2;
            if byte_size > 0 && count > 0 && data_offset + byte_size <= buf.len() {
                let report = &buf[data_offset..data_offset + byte_size];
                if display::is_consumer_hid_press(report) {
                    display::notify_external_wake_input("touch screen");
                }
            }
        }
    } else if raw.header.dwType == RIM_TYPEMOUSE.0 {
        let mouse = unsafe { raw.data.mouse };
        let flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags } as u32;
        let is_btn = (flags & (RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_RIGHT_BUTTON_DOWN)) != 0;
        let extra = mouse.ulExtraInformation as usize;
        let synth_touch = (extra & MI_WP_SIGNATURE_MASK) == MI_WP_SIGNATURE;
        if synth_touch {
            LAST_TOUCH_MS.store(now, Ordering::Relaxed);
        } else if is_btn {
            // Ignore Windows' delayed touch long-press-to-right-click mouse synthesis
            let last_t = LAST_TOUCH_MS.load(Ordering::Relaxed);
            if now.saturating_sub(last_t) > 1500 {
                LAST_MOUSE_MS.store(now, Ordering::Relaxed);
            }
        }
        if is_btn && display::is_display_powered_off() {
            display::notify_external_wake_input("mouse click");
        }
    }
}

unsafe extern "system" fn tray_menu_host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_INPUT => {
            record_raw_input_source(lparam);
            return LRESULT(0);
        }
        WM_MEASUREITEM => {
            if lparam.0 != 0 {
                let mis = unsafe { &mut *(lparam.0 as *mut MEASUREITEMSTRUCT) };
                if mis.itemData != 0 {
                    let entry = unsafe { &*(mis.itemData as *const TrayMenuEntry) };
                    ACTIVE_MENU_CTX.with(|cell| {
                        if let Some(ctx) = cell.borrow().as_ref() {
                            if entry.is_separator {
                                mis.itemWidth = ctx.min_width as u32;
                                mis.itemHeight = ctx.sep_height as u32;
                            } else {
                                let hdc = unsafe { GetDC(Some(hwnd)) };
                                let old = unsafe { SelectObject(hdc, HGDIOBJ(ctx.font.0)) };
                                let wide: Vec<u16> =
                                    OsStr::new(&entry.label).encode_wide().collect();
                                let mut sz = SIZE::default();
                                unsafe {
                                    let _ = GetTextExtentPoint32W(hdc, &wide, &mut sz);
                                    SelectObject(hdc, old);
                                    let _ = ReleaseDC(Some(hwnd), hdc);
                                }
                                let extra = scale_dpi(if ctx.touch { 60 } else { 44 }, ctx.dpi);
                                let width = (sz.cx + ctx.pad_x * 2 + extra).max(ctx.min_width);
                                mis.itemWidth = width as u32;
                                mis.itemHeight = ctx.row_height as u32;
                            }
                        }
                    });
                    return LRESULT(1);
                }
            }
        }
        WM_DRAWITEM => {
            if lparam.0 != 0 {
                let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                if dis.itemData != 0 && (dis.itemAction.0 & (ODA_DRAWENTIRE.0 | 2 | 4)) != 0 {
                    let entry = unsafe { &*(dis.itemData as *const TrayMenuEntry) };
                    ACTIVE_MENU_CTX.with(|cell| {
                        if let Some(ctx) = cell.borrow().as_ref() {
                            unsafe { draw_owner_item(dis, entry, ctx) };
                        }
                    });
                    return LRESULT(1);
                }
            }
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn draw_owner_item(dis: &DRAWITEMSTRUCT, entry: &TrayMenuEntry, ctx: &ActiveMenuCtx) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;

    let (bg_col, sel_col, text_col, muted_col, sep_col, accent_col) = if ctx.dark {
        (
            rgb(30, 31, 38),
            rgb(48, 55, 72),
            rgb(242, 244, 248),
            rgb(142, 150, 168),
            rgb(56, 60, 74),
            if entry.accent_red {
                rgb(235, 38, 60)
            } else {
                rgb(56, 189, 248)
            },
        )
    } else {
        (
            rgb(247, 248, 252),
            rgb(226, 232, 245),
            rgb(23, 25, 35),
            rgb(112, 118, 134),
            rgb(218, 222, 232),
            if entry.accent_red {
                rgb(220, 38, 58)
            } else {
                rgb(14, 145, 212)
            },
        )
    };

    unsafe {
        FillRect(hdc, &rc, ctx.bg_brush);
    }

    if entry.is_separator {
        let mid_y = (rc.top + rc.bottom) / 2;
        let sep_rc = RECT {
            left: rc.left + ctx.pad_x / 2,
            top: mid_y,
            right: rc.right - ctx.pad_x / 2,
            bottom: mid_y + 1,
        };
        unsafe {
            let br = CreateSolidBrush(sep_col);
            FillRect(hdc, &sep_rc, br);
            let _ = DeleteObject(HGDIOBJ(br.0));
        }
        return;
    }

    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let disabled = entry.disabled || (dis.itemState.0 & ODS_DISABLED.0) != 0;

    if selected && !disabled {
        let inset_x = scale_dpi(4, ctx.dpi);
        let inset_y = scale_dpi(2, ctx.dpi);
        let radius = scale_dpi(if ctx.touch { 10 } else { 6 }, ctx.dpi);
        unsafe {
            let br = CreateSolidBrush(sel_col);
            let pen = CreatePen(PS_NULL, 0, bg_col);
            let old_br = SelectObject(hdc, HGDIOBJ(br.0));
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = RoundRect(
                hdc,
                rc.left + inset_x,
                rc.top + inset_y,
                rc.right - inset_x,
                rc.bottom - inset_y,
                radius,
                radius,
            );
            SelectObject(hdc, old_br);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(br.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));

            // Left accent indicator pill on hovered/pressed row
            let bar_w = scale_dpi(3, ctx.dpi);
            let bar_pad = scale_dpi(if ctx.touch { 10 } else { 6 }, ctx.dpi);
            let bar_rc = RECT {
                left: rc.left + inset_x + scale_dpi(3, ctx.dpi),
                top: rc.top + bar_pad,
                right: rc.left + inset_x + scale_dpi(3, ctx.dpi) + bar_w,
                bottom: rc.bottom - bar_pad,
            };
            let abr = CreateSolidBrush(accent_col);
            FillRect(hdc, &bar_rc, abr);
            let _ = DeleteObject(HGDIOBJ(abr.0));
        }
    }

    unsafe {
        let old_font = SelectObject(hdc, HGDIOBJ(ctx.font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(
            hdc,
            if disabled {
                muted_col
            } else if entry.accent_red && !selected {
                accent_col
            } else {
                text_col
            },
        );

        let check_w = scale_dpi(if ctx.touch { 22 } else { 16 }, ctx.dpi);
        if entry.checked {
            let mut check_rc = RECT {
                left: rc.left + ctx.pad_x / 2 + scale_dpi(4, ctx.dpi),
                top: rc.top,
                right: rc.left + ctx.pad_x / 2 + scale_dpi(4, ctx.dpi) + check_w,
                bottom: rc.bottom,
            };
            let mut check_txt: Vec<u16> = OsStr::new("✓").encode_wide().collect();
            SetTextColor(hdc, accent_col);
            let _ = DrawTextW(
                hdc,
                &mut check_txt,
                &mut check_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SetTextColor(hdc, if disabled { muted_col } else { text_col });
        }

        let right_margin = if entry.has_submenu {
            scale_dpi(26, ctx.dpi)
        } else {
            ctx.pad_x
        };
        let mut text_rc = RECT {
            left: rc.left + ctx.pad_x / 2 + check_w,
            top: rc.top,
            right: rc.right - right_margin,
            bottom: rc.bottom,
        };
        let mut wide: Vec<u16> = OsStr::new(&entry.label).encode_wide().collect();
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut text_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        // Subtle border around subtle checked badge if needed
        let _ = PS_SOLID;
        SelectObject(hdc, old_font);
    }
}

fn append_owner_item(
    menu: HMENU,
    entries: &mut Vec<TrayMenuEntry>,
    cmd_id: usize,
    label: impl Into<String>,
    disabled: bool,
    checked: bool,
    accent_red: bool,
) {
    let idx = entries.len();
    entries.push(TrayMenuEntry {
        label: label.into(),
        is_separator: false,
        disabled,
        checked,
        accent_red,
        has_submenu: false,
    });
    let ptr = &entries[idx] as *const TrayMenuEntry;
    let mut flags = MF_OWNERDRAW;
    if disabled {
        flags |= MF_DISABLED | MF_GRAYED;
    }
    unsafe {
        let _ = AppendMenuW(menu, flags, cmd_id, PCWSTR(ptr as *const u16));
    }
}

fn append_owner_separator(menu: HMENU, entries: &mut Vec<TrayMenuEntry>) {
    let idx = entries.len();
    entries.push(TrayMenuEntry {
        label: String::new(),
        is_separator: true,
        disabled: true,
        checked: false,
        accent_red: false,
        has_submenu: false,
    });
    let ptr = &entries[idx] as *const TrayMenuEntry;
    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_OWNERDRAW | MF_SEPARATOR,
            0,
            PCWSTR(ptr as *const u16),
        );
    }
}

fn append_owner_submenu(
    parent: HMENU,
    submenu: HMENU,
    entries: &mut Vec<TrayMenuEntry>,
    label: impl Into<String>,
    checked: bool,
) {
    let idx = entries.len();
    entries.push(TrayMenuEntry {
        label: label.into(),
        is_separator: false,
        disabled: false,
        checked,
        accent_red: false,
        has_submenu: true,
    });
    let ptr = &entries[idx] as *const TrayMenuEntry;
    unsafe {
        let _ = AppendMenuW(
            parent,
            MF_OWNERDRAW | MF_POPUP,
            submenu.0 as usize,
            PCWSTR(ptr as *const u16),
        );
    }
}

fn show_adaptive_tray_menu(hwnd: HWND, ctrl: &Arc<Controller>, is_touch: bool) -> usize {
    let dark = ctrl.config.lock().dark_theme;
    let active_mode = ctrl.config.lock().active_mode;
    let (total, bt, usb) = {
        let r = ctrl.controller_roster.lock();
        (r.total_count(), r.bt_count(), r.usb_count())
    };
    let disp_state = ctrl.builtin_display.lock().clone();
    let (disp_lbl, disp_en) = format_builtin_display_menu(&disp_state);
    let app_st = ctrl.appliance_status();

    let dpi = unsafe {
        let hdc = GetDC(None);
        let d = GetDeviceCaps(Some(hdc), LOGPIXELSY);
        let _ = ReleaseDC(None, hdc);
        if d > 0 { d } else { 96 }
    };

    let font_height = if is_touch {
        -((125 * dpi + 360) / 720) // 12.5pt touch-friendly
    } else {
        -((95 * dpi + 360) / 720) // 9.5pt crisp desktop
    };
    let font_weight = if is_touch { FW_SEMIBOLD.0 } else { FW_NORMAL.0 } as i32;
    let face = to_wide("Segoe UI");
    let font = unsafe {
        CreateFontW(
            font_height,
            0,
            0,
            0,
            font_weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::FONT_QUALITY(CLEARTYPE_QUALITY as u8),
            ((DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32)) as u32,
            PCWSTR(face.as_ptr()),
        )
    };
    let bg_col = if dark { rgb(30, 31, 38) } else { rgb(247, 248, 252) };
    let bg_brush = unsafe { CreateSolidBrush(bg_col) };

    // Pre-allocate with ample capacity so pushing never reallocates while pointers are held!
    let mut entries: Vec<TrayMenuEntry> = Vec::with_capacity(48);

    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        }
        return 0;
    };
    let Ok(sub_ctrl) = (unsafe { CreatePopupMenu() }) else {
        unsafe {
            let _ = DestroyMenu(menu);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        }
        return 0;
    };
    let Ok(sub_app) = (unsafe { CreatePopupMenu() }) else {
        unsafe {
            let _ = DestroyMenu(sub_ctrl);
            let _ = DestroyMenu(menu);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        }
        return 0;
    };

    // Controllers submenu
    append_owner_item(
        sub_ctrl,
        &mut entries,
        0,
        format_controllers_status_label(total, bt, usb),
        true,
        false,
        false,
    );
    append_owner_separator(sub_ctrl, &mut entries);
    append_owner_item(
        sub_ctrl,
        &mut entries,
        CMD_CTRL_OPEN,
        "Open Controllers Tab",
        false,
        false,
        false,
    );
    append_owner_item(
        sub_ctrl,
        &mut entries,
        CMD_CTRL_DISCONNECT_ALL,
        "Disconnect All Controllers",
        total == 0,
        false,
        true,
    );

    // AI Appliance Mode submenu
    let app_summary = format!(
        "RAM {:.1}/{:.1} GB Free • Commit {:.1} GB Free",
        app_st.ram_free_gb, app_st.ram_total_gb, app_st.commit_free_gb
    );
    append_owner_item(sub_app, &mut entries, 0, app_summary, true, false, false);
    append_owner_separator(sub_app, &mut entries);
    if app_st.active {
        append_owner_item(
            sub_app,
            &mut entries,
            CMD_APPLIANCE_OFF,
            "Disable AI Appliance Mode (Restore)",
            false,
            false,
            true,
        );
        if !app_st.headless {
            append_owner_item(
                sub_app,
                &mut entries,
                CMD_APPLIANCE_HEADLESS,
                "Switch to Headless (Panel Off)",
                false,
                false,
                false,
            );
        }
    } else {
        append_owner_item(
            sub_app,
            &mut entries,
            CMD_APPLIANCE_ON,
            "Enable AI Appliance Mode",
            false,
            false,
            false,
        );
        append_owner_item(
            sub_app,
            &mut entries,
            CMD_APPLIANCE_HEADLESS,
            "Enable Headless Appliance (Panel Off)",
            false,
            false,
            false,
        );
    }

    // Main menu layout
    append_owner_item(
        menu,
        &mut entries,
        CMD_TOGGLE_WINDOW,
        "Open / Hide G-Helper Z13",
        false,
        false,
        false,
    );
    append_owner_separator(menu, &mut entries);
    append_owner_submenu(
        menu,
        sub_ctrl,
        &mut entries,
        format_controllers_submenu_label(total),
        false,
    );
    let app_lbl = if app_st.active {
        if app_st.headless {
            "AI Appliance Mode (Headless ON)"
        } else {
            "AI Appliance Mode (ON)"
        }
    } else {
        "AI Appliance Mode"
    };
    append_owner_submenu(menu, sub_app, &mut entries, app_lbl, app_st.active);
    append_owner_separator(menu, &mut entries);
    append_owner_item(
        menu,
        &mut entries,
        CMD_MODE_SILENT,
        "Mode: Silent",
        false,
        active_mode == PerformanceMode::Silent,
        false,
    );
    append_owner_item(
        menu,
        &mut entries,
        CMD_MODE_BALANCED,
        "Mode: Balanced",
        false,
        active_mode == PerformanceMode::Balanced,
        false,
    );
    append_owner_item(
        menu,
        &mut entries,
        CMD_MODE_TURBO,
        "Mode: Turbo",
        false,
        active_mode == PerformanceMode::Turbo,
        false,
    );
    append_owner_separator(menu, &mut entries);
    append_owner_item(
        menu,
        &mut entries,
        CMD_TOGGLE_HZ,
        "Toggle Refresh Rate (60 / Max Hz)",
        false,
        false,
        false,
    );
    append_owner_item(
        menu,
        &mut entries,
        CMD_BUILTIN_DISP,
        disp_lbl,
        !disp_en,
        false,
        false,
    );
    append_owner_item(
        menu,
        &mut entries,
        CMD_CHARGE_80,
        "Battery Limit: 80%",
        false,
        false,
        false,
    );
    append_owner_item(
        menu,
        &mut entries,
        CMD_CHARGE_100,
        "Battery Limit: 100% (Once)",
        false,
        false,
        false,
    );
    append_owner_item(
        menu,
        &mut entries,
        CMD_WAKE_TV,
        "Wake LG C1 TV",
        false,
        false,
        false,
    );
    append_owner_separator(menu, &mut entries);
    append_owner_item(menu, &mut entries, CMD_QUIT, "Quit", false, false, true);

    let mi = MENUINFO {
        cbSize: size_of::<MENUINFO>() as u32,
        fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
        hbrBack: bg_brush,
        ..Default::default()
    };
    unsafe {
        let _ = SetMenuInfo(menu, &mi);
    }

    ACTIVE_MENU_CTX.with(|cell| {
        *cell.borrow_mut() = Some(ActiveMenuCtx {
            touch: is_touch,
            dark,
            dpi,
            row_height: scale_dpi(if is_touch { 46 } else { 28 }, dpi),
            sep_height: scale_dpi(if is_touch { 12 } else { 9 }, dpi),
            pad_x: scale_dpi(if is_touch { 20 } else { 14 }, dpi),
            min_width: scale_dpi(if is_touch { 310 } else { 248 }, dpi),
            font,
            bg_brush,
        });
    });

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
    }

    let cmd = unsafe {
        TrackPopupMenuEx(
            menu,
            (TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        )
    };

    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }

    ACTIVE_MENU_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });

    unsafe {
        let _ = DestroyMenu(menu);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
    }

    if cmd.0 > 0 { cmd.0 as usize } else { 0 }
}

unsafe fn register_tray_touch_raw_input(hwnd: HWND) -> bool {
    let rids = [
        RAWINPUTDEVICE {
            usUsagePage: 0x0D, // Digitizer -> Touch Screen
            usUsage: 0x04,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x01, // Mouse (for distinguishing mouse vs touch timestamps)
            usUsage: 0x02,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
    ];
    let ok = unsafe { RegisterRawInputDevices(&rids, size_of::<RAWINPUTDEVICE>() as u32).is_ok() };
    display::set_tray_owns_touch_mouse_raw_input(ok);
    ok
}

unsafe fn unregister_tray_touch_raw_input() {
    display::set_tray_owns_touch_mouse_raw_input(false);
    let rids = [
        RAWINPUTDEVICE {
            usUsagePage: 0x0D,
            usUsage: 0x04,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
    ];
    unsafe {
        let _ = RegisterRawInputDevices(&rids, size_of::<RAWINPUTDEVICE>() as u32);
    }
}

pub fn create_tray(ctrl: Arc<Controller>) -> Option<TrayHandles> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    std::thread::Builder::new()
        .name("tray-thread".into())
        .spawn(move || {
            let (rgba, w, h) = tray_icon_rgba();
            let Ok(icon) = Icon::from_rgba(rgba, w, h) else {
                return;
            };

            // Hidden host window for owner-drawn touch-adaptive popup menu & passive touch detection
            let menu_hwnd = unsafe {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let class_name = to_wide("GHelperZ13TrayMenuHost");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(tray_menu_host_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR::null(),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(hinst.into()),
                    None,
                )
                .ok()
            };
            let rid_ok = menu_hwnd
                .map(|hw| unsafe { register_tray_touch_raw_input(hw) })
                .unwrap_or(false);

            let Ok(tray) = TrayIconBuilder::new()
                .with_menu_on_left_click(false)
                .with_tooltip("G-Helper Z13")
                .with_icon(icon)
                .build()
            else {
                if rid_ok {
                    unsafe { unregister_tray_touch_raw_input() };
                }
                if let Some(hw) = menu_hwnd {
                    unsafe {
                        let _ = DestroyWindow(hw);
                    }
                }
                return;
            };

            let tray_rx = TrayIconEvent::receiver();
            let mut last_total = ctrl.controller_roster.lock().total_count();
            let mut last_app_active = ctrl.appliance_status().active;
            let mut last_sync = Instant::now();
            let mut last_msg_extra = 0usize;

            while !stop_bg.load(Ordering::Relaxed) && !ctrl.is_quitting() {
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let extra = GetMessageExtraInfo().0 as usize;
                        if (extra & MI_WP_SIGNATURE_MASK) == MI_WP_SIGNATURE {
                            LAST_TOUCH_MS.store(monotonic_ms(), Ordering::Relaxed);
                            last_msg_extra = extra;
                        }
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                }

                while let Ok(ev) = tray_rx.try_recv() {
                    match ev {
                        TrayIconEvent::DoubleClick {
                            button: MouseButton::Left,
                            ..
                        } => {
                            ctrl.show_window();
                        }
                        TrayIconEvent::Click {
                            button: MouseButton::Right,
                            button_state: MouseButtonState::Up,
                            ..
                        } => {
                            if let Some(hw) = menu_hwnd {
                                let now = monotonic_ms();
                                let is_touch = is_recent_touch_interaction(
                                    now,
                                    LAST_TOUCH_MS.load(Ordering::Relaxed),
                                    LAST_MOUSE_MS.load(Ordering::Relaxed),
                                    last_msg_extra,
                                );
                                last_msg_extra = 0;
                                let cmd = show_adaptive_tray_menu(hw, &ctrl, is_touch);
                                match cmd {
                                    CMD_TOGGLE_WINDOW => ctrl.toggle_window(),
                                    CMD_CTRL_OPEN => ctrl.open_controllers_tab(),
                                    CMD_CTRL_DISCONNECT_ALL => {
                                        ctrl.disconnect_all_controllers_async()
                                    }
                                    CMD_APPLIANCE_ON => ctrl.set_appliance_mode_async(true, false),
                                    CMD_APPLIANCE_HEADLESS => {
                                        ctrl.set_appliance_mode_async(true, true)
                                    }
                                    CMD_APPLIANCE_OFF => {
                                        ctrl.set_appliance_mode_async(false, false)
                                    }
                                    CMD_MODE_SILENT => {
                                        ctrl.set_performance_mode(PerformanceMode::Silent, true)
                                    }
                                    CMD_MODE_BALANCED => {
                                        ctrl.set_performance_mode(PerformanceMode::Balanced, true)
                                    }
                                    CMD_MODE_TURBO => {
                                        ctrl.set_performance_mode(PerformanceMode::Turbo, true)
                                    }
                                    CMD_TOGGLE_HZ => ctrl.toggle_refresh_rate(),
                                    CMD_BUILTIN_DISP => ctrl.toggle_internal_display(),
                                    CMD_CHARGE_80 => ctrl.set_charge_limit(80),
                                    CMD_CHARGE_100 => ctrl.toggle_charge_full_once(),
                                    CMD_WAKE_TV => {
                                        ctrl.trigger_tv_wake_async(TvWakeTrigger::Manual)
                                    }
                                    CMD_QUIT => {
                                        drop(tray);
                                        if rid_ok {
                                            unsafe { unregister_tray_touch_raw_input() };
                                        }
                                        if let Some(h) = menu_hwnd {
                                            unsafe {
                                                let _ = DestroyWindow(h);
                                            }
                                        }
                                        ctrl.request_quit();
                                        return;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }

                if last_sync.elapsed() >= Duration::from_millis(600) {
                    last_sync = Instant::now();
                    let total = ctrl.controller_roster.lock().total_count();
                    let app_active = ctrl.appliance_status().active;
                    if total != last_total || app_active != last_app_active {
                        last_total = total;
                        last_app_active = app_active;
                        let mut parts = vec!["G-Helper Z13".to_string()];
                        if app_active {
                            parts.push("AI Appliance ON".to_string());
                        }
                        if total > 0 {
                            parts.push(format!("{total}/{MAX_TOTAL_CONTROLLERS} Controllers"));
                        }
                        let _ = tray.set_tooltip(Some(parts.join(" • ")));
                    }
                }

                std::thread::sleep(Duration::from_millis(25));
            }

            drop(tray);
            if rid_ok {
                unsafe { unregister_tray_touch_raw_input() };
            }
            if let Some(hw) = menu_hwnd {
                unsafe {
                    let _ = DestroyWindow(hw);
                }
            }
        })
        .ok()?;

    Some(TrayHandles { stop })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_touch_vs_mouse_tray_trigger() {
        // Recent touch screen contact within 2.5s -> touch-sized menu
        assert!(is_recent_touch_interaction(5000, 4200, 1000, 0));
        // Touch signature in GetMessageExtraInfo -> touch-sized menu
        assert!(is_recent_touch_interaction(5000, 0, 4900, 0xFF515781));
        // Mouse clicked more recently than touch -> desktop mouse menu
        assert!(!is_recent_touch_interaction(5000, 3500, 4900, 0));
        // Stale touch (>2.5s ago) -> desktop mouse menu
        assert!(!is_recent_touch_interaction(10000, 5000, 0, 0));
    }
}
