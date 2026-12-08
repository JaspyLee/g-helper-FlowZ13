use crate::config::{
    AppConfig, AuraMode, FanCurve, PerformanceMode, PowerSource, SideButtonAction,
};
use crate::hardware::acpi::{AsusAcpi, AsusFan, VramConfig};
use crate::hardware::controllers::{self, ControllerKind, ControllerRoster};
use crate::hardware::display::{self, DisplayInfo};
use crate::hardware::haptics;
use crate::hardware::hid::{self, HidEvent};
use crate::hardware::power;
use crate::hardware::sensors::{self, SensorSnapshot, SystemInfo};
use crate::hardware::services::{self, ServiceInfo};
use crate::hardware::smu::{PawnStatus, PowerLimitsReading, RyzenSmu};
use crate::hardware::tv_wake::{self, TvWakeTrigger};
use crate::hardware::updates::{self, UpdatesSnapshot};
use crate::hardware::webos;
use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, FindWindowW, GetWindowRect, IsIconic, IsWindowVisible, PostMessageW,
    PostThreadMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, SystemParametersInfoW,
    SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CLOSE, WM_QUIT,
};

pub const WINDOW_TITLE: &str = "G-Helper Z13";

#[derive(Debug, Clone)]
pub enum UiSignal {
    Toast(String),
    OpenControllersTab,
    Quit,
}

pub struct Controller {
    pub acpi: Arc<AsusAcpi>,
    pub smu: Arc<RyzenSmu>,
    pub sys_info: SystemInfo,
    pub config: Arc<Mutex<AppConfig>>,
    pub sensors: Arc<Mutex<SensorSnapshot>>,
    pub display: Arc<Mutex<Option<DisplayInfo>>>,
    pub vram: Arc<Mutex<Option<VramConfig>>>,
    pub services_cache: Arc<Mutex<Vec<ServiceInfo>>>,
    pub last_pm_table: Arc<Mutex<Option<PowerLimitsReading>>>,
    pub overdrive_supported: bool,
    pub is_admin: bool,
    pub run_at_startup: Arc<AtomicBool>,
    pub dualsense_connected: Arc<AtomicBool>,
    pub controller_roster: Arc<Mutex<ControllerRoster>>,
    pub controller_feedback: Arc<Mutex<String>>,
    pub controller_busy: Arc<AtomicBool>,
    pub updates_snapshot: Arc<Mutex<UpdatesSnapshot>>,
    pub updates_loading: Arc<AtomicBool>,
    last_updates_check: Mutex<Option<Instant>>,
    pub tv_wake_status: Arc<Mutex<String>>,
    last_tv_wake: Mutex<Option<Instant>>,
    pub ui_tx: Sender<UiSignal>,
    pub ui_rx: Receiver<UiSignal>,
    egui_ctx: Mutex<Option<egui::Context>>,
    hwnd: AtomicIsize,
    ui_thread_id: AtomicU32,
    user_opened: Arc<AtomicBool>,
    quitting: AtomicBool,
    stop: Arc<AtomicBool>,
}

impl Controller {
    pub fn new() -> Arc<Self> {
        let sys_info = SystemInfo::detect();
        let is_admin = services::is_elevated();
        crate::log_info!(
            "G-Helper Z13 starting | Model: {} | CPU: {} | Admin: {}",
            sys_info.model,
            sys_info.cpu_name,
            is_admin
        );

        let acpi = Arc::new(AsusAcpi::connect());
        let smu = Arc::new(RyzenSmu::new());
        let config = Arc::new(Mutex::new(AppConfig::load()));
        let sensors_snap = Arc::new(Mutex::new(sensors::read_sensors(&acpi)));
        let display_info = Arc::new(Mutex::new(display::find_internal_display()));
        let vram_cfg = Arc::new(Mutex::new(acpi.get_vram_config()));
        let services_cache = Arc::new(Mutex::new(services::query_asus_services(true)));
        let overdrive_supported = acpi.is_overdrive_supported();

        // Sync detected display max Hz into config if available
        if let Some(ref d) = *display_info.lock() {
            let mut cfg = config.lock();
            cfg.min_refresh_rate = d.min_hz();
            cfg.max_refresh_rate = d.max_hz();
        }

        let (ui_tx, ui_rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));

        let ctrl = Arc::new(Self {
            acpi,
            smu,
            sys_info,
            config,
            sensors: sensors_snap,
            display: display_info,
            vram: vram_cfg,
            services_cache,
            last_pm_table: Arc::new(Mutex::new(None)),
            overdrive_supported,
            is_admin,
            run_at_startup: Arc::new(AtomicBool::new(false)),
            dualsense_connected: Arc::new(AtomicBool::new(false)),
            controller_roster: Arc::new(Mutex::new(ControllerRoster::default())),
            controller_feedback: Arc::new(Mutex::new(String::new())),
            controller_busy: Arc::new(AtomicBool::new(false)),
            updates_snapshot: Arc::new(Mutex::new(UpdatesSnapshot::default())),
            updates_loading: Arc::new(AtomicBool::new(false)),
            last_updates_check: Mutex::new(None),
            tv_wake_status: Arc::new(Mutex::new(String::new())),
            last_tv_wake: Mutex::new(None),
            ui_tx,
            ui_rx,
            egui_ctx: Mutex::new(None),
            hwnd: AtomicIsize::new(0),
            ui_thread_id: AtomicU32::new(0),
            user_opened: Arc::new(AtomicBool::new(false)),
            quitting: AtomicBool::new(false),
            stop,
        });

        ctrl.init_hardware();
        ctrl.start_background_tasks();
        ctrl
    }

    fn init_hardware(&self) {
        hid::init_z13_hid();

        let cfg = self.config.lock().clone();
        self.apply_battery_limit(if cfg.charge_full_once { 100 } else { cfg.charge_limit });
        self.apply_auto_for_power_source(false);
        self.apply_aura_all();
        hid::set_keyboard_brightness(cfg.keyboard_brightness);
        hid::apply_aura_power(&cfg.aura_power);

        if self.overdrive_supported {
            self.acpi.set_overdrive(cfg.overdrive);
        }
        self.acpi.set_fn_lock(cfg.fn_lock);
        self.acpi.set_status_led(cfg.status_led);

        // Probe & sync Windows startup registration asynchronously so app launch stays instant
        let startup_flag = Arc::clone(&self.run_at_startup);
        std::thread::Builder::new()
            .name("startup-sync".into())
            .spawn(move || {
                let enabled = services::sync_startup_if_enabled();
                startup_flag.store(enabled, Ordering::Relaxed);
            })
            .ok();
    }

    fn start_background_tasks(self: &Arc<Self>) {
        // 1. Sensor & power-source poller (1.5s interval)
        let ctrl_poll = Arc::clone(self);
        let stop_poll = Arc::clone(&self.stop);
        std::thread::Builder::new()
            .name("sensor-poller".into())
            .spawn(move || {
                let mut last_source = ctrl_poll.sensors.lock().power_source;
                while !stop_poll.load(Ordering::Relaxed) {
                    let snap = sensors::read_sensors(&ctrl_poll.acpi);

                    // Auto-unset one-time 100% charge when battery reaches >= 99%
                    if snap.battery_percent.unwrap_or(0) >= 99 {
                        let mut cfg = ctrl_poll.config.lock();
                        if cfg.charge_full_once {
                            cfg.charge_full_once = false;
                            let limit = cfg.charge_limit;
                            let _ = cfg.save();
                            drop(cfg);
                            ctrl_poll.acpi.set_battery_limit(limit);
                            crate::log_info!("Battery reached 99%+: restored charge limit to {limit}%");
                        }
                    }

                    let new_source = snap.power_source;
                    *ctrl_poll.sensors.lock() = snap;

                    if new_source != last_source && new_source.is_some() {
                        crate::log_info!("Power source changed: {:?} -> {:?}", last_source, new_source);
                        last_source = new_source;
                        ctrl_poll.apply_auto_for_power_source(true);
                    }

                    std::thread::sleep(Duration::from_millis(1500));
                }
            })
            .ok();

        // 2. ASUS HID hotkey listener
        let (hid_tx, hid_rx) = unbounded::<HidEvent>();
        hid::spawn_input_listener(hid_tx, Arc::clone(&self.stop));

        let ctrl_hid = Arc::clone(self);
        let stop_hid = Arc::clone(&self.stop);
        std::thread::Builder::new()
            .name("hid-dispatcher".into())
            .spawn(move || {
                while !stop_hid.load(Ordering::Relaxed) {
                    match hid_rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(ev) => ctrl_hid.handle_hid_event(ev),
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .ok();

        // 3. LG C1 TV Wake + Unified 8-Slot Controller Watcher (max 7 BT + any wired USB)
        let (tv_tx, tv_rx) = unbounded::<TvWakeTrigger>();
        tv_wake::spawn_tv_watchers(
            tv_tx,
            Arc::clone(&self.dualsense_connected),
            Arc::clone(&self.controller_roster),
            Arc::clone(&self.stop),
        );

        let ctrl_tv = Arc::clone(self);
        let stop_tv = Arc::clone(&self.stop);
        std::thread::Builder::new()
            .name("tv-wake-dispatcher".into())
            .spawn(move || {
                while !stop_tv.load(Ordering::Relaxed) {
                    match tv_rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(trigger) => ctrl_tv.handle_tv_trigger(trigger),
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .ok();
    }

    fn handle_tv_trigger(self: &Arc<Self>, trigger: TvWakeTrigger) {
        let tv_cfg = self.config.lock().tv_wake.clone();
        if !tv_cfg.enabled {
            return;
        }
        let allowed = match trigger {
            TvWakeTrigger::ScreenWake | TvWakeTrigger::SystemResume => tv_cfg.wake_on_screen_wake,
            TvWakeTrigger::DualSenseConnected => tv_cfg.wake_on_dualsense,
            TvWakeTrigger::Manual => true,
        };
        if !allowed {
            return;
        }

        // Wake Silencer (Quiet Hours) check — suppresses accidental wakes during configured clock window
        if tv_wake::is_silenced(&tv_cfg, trigger) {
            let range = format!(
                "{}–{}",
                tv_wake::format_12h(tv_cfg.quiet_start_hour, tv_cfg.quiet_start_minute),
                tv_wake::format_12h(tv_cfg.quiet_end_hour, tv_cfg.quiet_end_minute),
            );
            crate::log_info!(
                "TV Wake ({}) silenced by Quiet Hours ({range})",
                trigger.label()
            );
            *self.tv_wake_status.lock() =
                format!("Silenced ({}) during {range}", trigger.label());
            return;
        }

        // Enforce cooldown so simultaneous Screen Wake + DualSense events don't double-fire
        {
            let mut last = self.last_tv_wake.lock();
            if let Some(prev) = *last {
                if prev.elapsed() < Duration::from_secs(tv_cfg.cooldown_secs.max(2)) {
                    crate::log_info!(
                        "TV Wake ({}) skipped: within {}s cooldown",
                        trigger.label(),
                        tv_cfg.cooldown_secs
                    );
                    return;
                }
            }
            *last = Some(Instant::now());
        }

        self.trigger_tv_wake_async(trigger);
    }

    pub fn trigger_tv_wake_async(self: &Arc<Self>, trigger: TvWakeTrigger) {
        let tv_cfg = self.config.lock().tv_wake.clone();
        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name("tv-wake-exec".into())
            .spawn(move || match tv_wake::execute_tv_wake(&tv_cfg, trigger) {
                Ok(msg) => {
                    let full = format!("{}: {msg}", trigger.label());
                    *ctrl.tv_wake_status.lock() = full.clone();
                    ctrl.send_toast(format!("LG C1: {msg}"));
                }
                Err(err) => {
                    *ctrl.tv_wake_status.lock() = format!("Error: {err}");
                    ctrl.send_toast(format!("LG C1 wake failed: {err}"));
                }
            })
            .ok();
    }

    pub fn pair_webos_async(self: &Arc<Self>) {
        let (ip, mac) = {
            let cfg = self.config.lock();
            (cfg.tv_wake.tv_ip.clone(), cfg.tv_wake.mac_address.clone())
        };
        let resolved_ip = if !ip.trim().is_empty() {
            ip.trim().to_string()
        } else if let Some(found) = tv_wake::find_ip_by_mac(&mac) {
            let mut cfg = self.config.lock();
            cfg.tv_wake.tv_ip = found.clone();
            let _ = cfg.save();
            found
        } else {
            *self.tv_wake_status.lock() =
                "Enter LG C1 IP (Settings -> General -> Network) or turn TV on and click Auto-Find"
                    .into();
            return;
        };

        *self.tv_wake_status.lock() =
            format!("Pairing with {resolved_ip}... Click 'Yes' on your LG C1 screen!");
        self.send_toast("Check LG C1 screen and accept pairing prompt");

        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name("webos-pair".into())
            .spawn(move || match webos::pair_tv(&resolved_ip) {
                Ok(key) => {
                    {
                        let mut cfg = ctrl.config.lock();
                        cfg.tv_wake.tv_ip = resolved_ip.clone();
                        cfg.tv_wake.webos_client_key = key;
                        cfg.tv_wake.webos_enabled = true;
                        let _ = cfg.save();
                    }
                    *ctrl.tv_wake_status.lock() =
                        format!("Paired with LG C1 ({resolved_ip})! HDMI input switching ready.");
                    ctrl.send_toast("LG C1 paired!");
                }
                Err(e) => {
                    *ctrl.tv_wake_status.lock() = format!("Pairing failed: {e}");
                    ctrl.send_toast(format!("Pairing failed: {e}"));
                }
            })
            .ok();
    }

    pub fn test_controller_rumble_slot_async(self: &Arc<Self>, slot_num: usize) {
        let (target, xinput_hint) = {
            let roster = self.controller_roster.lock();
            let dev = roster
                .devices
                .iter()
                .find(|d| d.slot_index == slot_num)
                .cloned();
            let hint = dev.as_ref().and_then(|d| {
                if d.kind == ControllerKind::Xbox {
                    roster
                        .devices
                        .iter()
                        .filter(|x| x.kind == ControllerKind::Xbox)
                        .position(|x| x.slot_index == d.slot_index)
                        .map(|i| i as u32)
                } else {
                    None
                }
            });
            (dev, hint)
        };

        let Some(dev) = target else {
            return;
        };

        *self.controller_feedback.lock() =
            format!("Testing haptics on Slot {} ({})...", dev.slot_index, dev.name);
        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name(format!("rumble-slot-{slot_num}"))
            .spawn(move || match haptics::test_controller_haptics(&dev, xinput_hint) {
                Ok(msg) => {
                    *ctrl.controller_feedback.lock() = msg.clone();
                    ctrl.send_toast(msg);
                }
                Err(e) => {
                    *ctrl.controller_feedback.lock() = e.clone();
                    ctrl.send_toast(e);
                }
            })
            .ok();
    }

    pub fn test_all_controllers_rumble_async(self: &Arc<Self>) {
        let targets: Vec<_> = {
            let roster = self.controller_roster.lock();
            let mut xinput_idx = 0u32;
            roster
                .devices
                .iter()
                .filter(|d| haptics::supports_haptics(d.kind))
                .map(|d| {
                    let hint = if d.kind == ControllerKind::Xbox {
                        let idx = xinput_idx;
                        xinput_idx += 1;
                        Some(idx)
                    } else {
                        None
                    };
                    (d.clone(), hint)
                })
                .collect()
        };

        if targets.is_empty() {
            *self.controller_feedback.lock() =
                "No haptic-capable controllers connected to test.".into();
            return;
        }

        *self.controller_feedback.lock() =
            format!("Testing haptics on {} controller(s)...", targets.len());
        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name("rumble-all".into())
            .spawn(move || {
                let handles: Vec<_> = targets
                    .into_iter()
                    .map(|(dev, hint)| {
                        std::thread::spawn(move || haptics::test_controller_haptics(&dev, hint))
                    })
                    .collect();

                let mut ok_count = 0usize;
                let mut last_err = String::new();
                for h in handles {
                    match h.join() {
                        Ok(Ok(_)) => ok_count += 1,
                        Ok(Err(e)) => last_err = e,
                        Err(_) => last_err = "Rumble worker panicked".into(),
                    }
                }
                let msg = if ok_count > 0 && last_err.is_empty() {
                    format!("Haptics test OK on {ok_count} controller(s)")
                } else if ok_count > 0 {
                    format!("Haptics OK on {ok_count} controller(s) ({last_err})")
                } else {
                    last_err
                };
                *ctrl.controller_feedback.lock() = msg.clone();
                ctrl.send_toast(msg);
            })
            .ok();
    }

    pub fn disconnect_controller_slot_async(self: &Arc<Self>, slot_num: usize) {
        if self.controller_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let target = self
            .controller_roster
            .lock()
            .devices
            .iter()
            .find(|d| d.slot_index == slot_num)
            .map(|d| {
                (
                    d.device_path.clone(),
                    d.kind,
                    format!("Slot {slot_num} ({})", d.name),
                )
            });

        let Some((dev_path, kind, label)) = target else {
            self.controller_busy.store(false, Ordering::SeqCst);
            return;
        };

        *self.controller_feedback.lock() = format!("Disconnecting {label}...");
        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name("controller-disconnect".into())
            .spawn(move || {
                match controllers::disconnect_device(&dev_path, kind, &label) {
                    Ok(msg) => {
                        *ctrl.controller_feedback.lock() = msg.clone();
                        ctrl.send_toast(msg);
                    }
                    Err(e) => {
                        *ctrl.controller_feedback.lock() = e.clone();
                        ctrl.send_toast(e);
                    }
                }
                *ctrl.controller_roster.lock() = controllers::scan_controllers();
                ctrl.controller_busy.store(false, Ordering::SeqCst);
            })
            .ok();
    }

    pub fn disconnect_all_controllers_async(self: &Arc<Self>) {
        if self.controller_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let targets: Vec<_> = self
            .controller_roster
            .lock()
            .devices
            .iter()
            .map(|d| {
                (
                    d.device_path.clone(),
                    d.kind,
                    format!("Slot {} ({})", d.slot_index, d.name),
                )
            })
            .collect();
        if targets.is_empty() {
            self.controller_busy.store(false, Ordering::SeqCst);
            return;
        }

        *self.controller_feedback.lock() =
            format!("Disconnecting {} controller(s)...", targets.len());
        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name("controller-disconnect-all".into())
            .spawn(move || {
                let mut ok_count = 0usize;
                let mut last_err = String::new();
                for (path, kind, label) in targets {
                    match controllers::disconnect_device(&path, kind, &label) {
                        Ok(_) => ok_count += 1,
                        Err(e) => last_err = e,
                    }
                }
                let msg = if ok_count > 0 {
                    format!("Disconnected {ok_count} controller(s)")
                } else {
                    last_err
                };
                *ctrl.controller_feedback.lock() = msg.clone();
                ctrl.send_toast(msg);
                *ctrl.controller_roster.lock() = controllers::scan_controllers();
                ctrl.controller_busy.store(false, Ordering::SeqCst);
            })
            .ok();
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.config.lock().save();
    }

    pub fn attach_ui_context(self: &Arc<Self>, ctx: egui::Context, start_minimized: bool) {
        self.ui_thread_id
            .store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
        *self.egui_ctx.lock() = Some(ctx.clone());

        if start_minimized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hide_window();
            // eframe 0.31 unconditionally unhides the winit window right after frame 1
            // completes OpenGL init. Re-hide cleanly unless the user already opened it.
            let ctrl = Arc::clone(self);
            std::thread::Builder::new()
                .name("startup-tray-hide".into())
                .spawn(move || {
                    for delay_ms in [40u64, 120, 260, 500] {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                        if ctrl.user_opened.load(Ordering::SeqCst)
                            || ctrl.quitting.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        if let Some(hwnd) = ctrl.resolve_hwnd() {
                            unsafe {
                                if IsWindowVisible(hwnd).as_bool() {
                                    let _ = ShowWindow(hwnd, SW_HIDE);
                                }
                            }
                        }
                    }
                })
                .ok();
        } else {
            self.user_opened.store(true, Ordering::SeqCst);
            if let Some(hwnd) = self.resolve_hwnd() {
                self.snap_window_bottom_right(hwnd);
            }
        }
    }

    /// Computes `(x, y)` to snap a window of size `(win_w, win_h)` to the lower-right
    /// corner of the given desktop work area (above the taskbar) with a sleek margin.
    pub fn calc_bottom_right_pos(
        work_left: i32,
        work_top: i32,
        work_right: i32,
        work_bottom: i32,
        win_w: i32,
        win_h: i32,
        margin: i32,
    ) -> (i32, i32) {
        let x = (work_right - win_w - margin).max(work_left);
        let y = (work_bottom - win_h - margin).max(work_top);
        (x, y)
    }

    /// Snaps the G-Helper window to the lower-right corner of the primary desktop work area
    /// (directly above the Windows taskbar).
    pub fn snap_window_bottom_right(&self, hwnd: HWND) {
        unsafe {
            let mut work = RECT::default();
            if SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_err()
            {
                return;
            }
            let mut win = RECT::default();
            if GetWindowRect(hwnd, &mut win).is_err() {
                return;
            }
            let win_w = win.right - win.left;
            let win_h = win.bottom - win.top;
            if win_w <= 0 || win_h <= 0 {
                return;
            }
            let (x, y) = Self::calc_bottom_right_pos(
                work.left,
                work.top,
                work.right,
                work.bottom,
                win_w,
                win_h,
                10,
            );
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    pub fn was_user_opened(&self) -> bool {
        self.user_opened.load(Ordering::SeqCst)
    }

    fn wake_ui(&self) {
        if let Some(ctx) = self.egui_ctx.lock().as_ref() {
            ctx.request_repaint();
        }
    }

    pub fn resolve_hwnd(&self) -> Option<HWND> {
        let cached = self.hwnd.load(Ordering::Relaxed);
        if cached != 0 {
            return Some(HWND(cached as *mut core::ffi::c_void));
        }
        let wide: Vec<u16> = OsStr::new(WINDOW_TITLE)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let found = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())) }.ok()?;
        if !found.is_invalid() && !found.0.is_null() {
            self.hwnd.store(found.0 as isize, Ordering::Relaxed);
            return Some(found);
        }
        None
    }

    pub fn show_window(&self) {
        self.user_opened.store(true, Ordering::SeqCst);
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                self.snap_window_bottom_right(hwnd);
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
            }
        }
        if let Some(ctx) = self.egui_ctx.lock().as_ref() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
    }

    pub fn hide_window(&self) {
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    pub fn toggle_window(&self) {
        if let Some(hwnd) = self.resolve_hwnd() {
            let visible = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
            if visible {
                self.hide_window();
            } else {
                self.show_window();
            }
        } else {
            self.wake_ui();
        }
    }

    pub fn send_toast(&self, msg: impl Into<String>) {
        let _ = self.ui_tx.send(UiSignal::Toast(msg.into()));
        self.wake_ui();
    }

    pub fn open_controllers_tab(&self) {
        let _ = self.ui_tx.send(UiSignal::OpenControllersTab);
        self.show_window();
    }

    pub fn request_quit(&self) {
        if self.quitting.swap(true, Ordering::SeqCst) {
            return;
        }
        crate::log_info!("Quit requested — shutting down G-Helper Z13");
        controllers::reenable_pending_ble_nodes();
        self.shutdown();
        let _ = self.ui_tx.send(UiSignal::Quit);

        if let Some(ctx) = self.egui_ctx.lock().as_ref() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        let tid = self.ui_thread_id.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe {
                // Breaks winit's GetMessageW loop immediately even while the window is SW_HIDE
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }

        // Failsafe: if eframe/OpenGL stalls during hidden shutdown, exit cleanly after 400ms
        std::thread::Builder::new()
            .name("quit-watchdog".into())
            .spawn(|| {
                std::thread::sleep(Duration::from_millis(400));
                std::process::exit(0);
            })
            .ok();
    }

    fn handle_hid_event(&self, ev: HidEvent) {
        match ev {
            HidEvent::Z13SideButton => {
                let action = self.config.lock().side_button_action;
                match action {
                    SideButtonAction::ToggleWindow => self.toggle_window(),
                    SideButtonAction::CyclePerformance => self.cycle_performance_mode(false),
                    SideButtonAction::ToggleRefreshRate => self.toggle_refresh_rate(),
                    SideButtonAction::ToggleBacklight => self.cycle_keyboard_brightness(),
                    SideButtonAction::ToggleTouchscreen => {
                        self.send_toast("Touchscreen toggle requested");
                    }
                    SideButtonAction::None => {}
                }
            }
            HidEvent::CyclePerformance => self.cycle_performance_mode(false),
            HidEvent::CycleBacklight => self.cycle_keyboard_brightness(),
            HidEvent::BacklightDown => self.step_keyboard_brightness(-1),
            HidEvent::BacklightUp => self.step_keyboard_brightness(1),
            HidEvent::CycleAuraMode => self.cycle_aura_mode(),
            HidEvent::ToggleFnLock => {
                let next = {
                    let mut cfg = self.config.lock();
                    cfg.fn_lock = !cfg.fn_lock;
                    let _ = cfg.save();
                    cfg.fn_lock
                };
                self.acpi.set_fn_lock(next);
                self.send_toast(format!("Fn-Lock: {}", if next { "ON" } else { "OFF" }));
            }
            HidEvent::TabletModeChanged => {
                crate::log_info!("Tablet/detachable keyboard state changed");
            }
            HidEvent::RawKey(_) => {}
        }
    }

    pub fn apply_auto_for_power_source(&self, notify: bool) {
        let source = sensors::read_power_source(&self.acpi);
        let (target_mode, auto_hz, min_hz, max_hz) = {
            let cfg = self.config.lock();
            let mode = match source {
                PowerSource::Battery => cfg.mode_on_battery,
                PowerSource::UsbC if cfg.separate_usbc_profile => cfg.mode_on_usbc,
                _ => cfg.mode_on_barrel,
            };
            (
                mode,
                cfg.auto_refresh_rate,
                cfg.min_refresh_rate,
                cfg.max_refresh_rate,
            )
        };

        self.set_performance_mode(target_mode, false);

        if auto_hz {
            let target_hz = match source {
                PowerSource::Battery => min_hz,
                _ => max_hz,
            };
            self.set_refresh_rate(target_hz);
            if self.overdrive_supported {
                self.acpi.set_overdrive(source != PowerSource::Battery);
            }
        }

        if notify {
            self.send_toast(format!("{} -> {}", source.label(), target_mode.label()));
        }
    }

    pub fn set_performance_mode(&self, mode: PerformanceMode, remember_for_power: bool) {
        let profile = {
            let mut cfg = self.config.lock();
            cfg.active_mode = mode;
            if remember_for_power {
                match sensors::read_power_source(&self.acpi) {
                    PowerSource::Battery => cfg.mode_on_battery = mode,
                    PowerSource::UsbC if cfg.separate_usbc_profile => cfg.mode_on_usbc = mode,
                    _ => cfg.mode_on_barrel = mode,
                }
            }
            let _ = cfg.save();
            cfg.profile(mode).clone()
        };

        // 1. ASUS ACPI base performance mode
        self.acpi.set_performance_mode(mode);

        // 2. Windows Power Overlay + CPU Boost
        power::set_windows_power_mode(mode);
        power::set_cpu_boost(profile.cpu_boost);

        // 3. Custom BIOS fan curves (if enabled for this mode)
        if profile.apply_fans {
            self.apply_fan_curves_for(mode);
        }

        // 4. Custom PPT power limits (ACPI first, SMU fallback)
        if profile.apply_power {
            self.apply_power_limits_for(mode);
        }

        // 5. AMD Ryzen SMU undervolting & temp limit
        if profile.apply_smu && self.smu.status() == PawnStatus::Connected {
            self.apply_smu_for(mode);
        }

        self.send_toast(format!("Mode: {}", mode.label()));
    }

    pub fn cycle_performance_mode(&self, backwards: bool) {
        let cur = self.config.lock().active_mode;
        let next = if backwards { cur.prev() } else { cur.next() };
        self.set_performance_mode(next, true);
    }

    pub fn apply_power_limits_for(&self, mode: PerformanceMode) {
        let p = self.config.lock().profile(mode).clone();
        let acpi_ok = self.acpi.set_ppt_limits(p.spl_watts, p.sppt_watts, p.fppt_watts);
        if !acpi_ok && self.smu.status() == PawnStatus::Connected {
            let _ = self.smu.set_all_limits(p.spl_watts, p.fppt_watts, p.sppt_watts);
        }
    }

    pub fn apply_fan_curves_for(&self, mode: PerformanceMode) {
        let p = self.config.lock().profile(mode).clone();
        let _ = self.acpi.set_fan_curve(AsusFan::Cpu, &p.cpu_fan);
        let _ = self.acpi.set_fan_curve(AsusFan::Gpu, &p.gpu_fan);
        if p.hysteresis_up > 0 && p.hysteresis_down > 0 {
            let _ = self.acpi.set_fan_hysteresis(p.hysteresis_up, p.hysteresis_down);
        }
    }

    pub fn load_factory_fan_curves(&self, mode: PerformanceMode) {
        let cpu = self
            .acpi
            .get_fan_curve(AsusFan::Cpu, mode)
            .unwrap_or_else(|| FanCurve::default_cpu(mode));
        let gpu = self
            .acpi
            .get_fan_curve(AsusFan::Gpu, mode)
            .unwrap_or_else(|| FanCurve::default_gpu(mode));

        let mut cfg = self.config.lock();
        let prof = cfg.profile_mut(mode);
        prof.cpu_fan = cpu;
        prof.gpu_fan = gpu;
        prof.apply_fans = false;
        let _ = cfg.save();
        drop(cfg);

        // Reset BIOS to factory curve by re-sending base performance mode
        self.acpi.set_performance_mode(mode);
        crate::log_info!("Restored factory fan curves for {}", mode.label());
    }

    pub fn apply_smu_for(&self, mode: PerformanceMode) -> String {
        if self.smu.status() != PawnStatus::Connected {
            self.smu.try_connect();
        }
        if self.smu.status() != PawnStatus::Connected {
            return format!("PawnIO unavailable: {}", self.smu.status().label());
        }

        let p = self.config.lock().profile(mode).clone();
        let s_co = self.smu.set_co_all(p.cpu_undervolt);
        let s_gfx = self.smu.set_co_gfx(p.igpu_undervolt);
        let s_thm = self.smu.set_temp_limit(p.cpu_temp_limit);
        format!(
            "CO: {} ({s_co:?}) | iGPU: {} ({s_gfx:?}) | Temp: {}°C ({s_thm:?})",
            p.cpu_undervolt, p.igpu_undervolt, p.cpu_temp_limit
        )
    }

    pub fn read_smu_pm_table(&self) -> Option<PowerLimitsReading> {
        let res = self.smu.read_power_limits();
        *self.last_pm_table.lock() = res.clone();
        res
    }

    pub fn apply_battery_limit(&self, limit: u8) {
        let clamped = limit.clamp(40, 100);
        self.acpi.set_battery_limit(clamped);
    }

    pub fn set_charge_limit(&self, limit: u8) {
        let clamped = limit.clamp(40, 100);
        {
            let mut cfg = self.config.lock();
            cfg.charge_limit = clamped;
            cfg.charge_full_once = false;
            let _ = cfg.save();
        }
        self.apply_battery_limit(clamped);
    }

    pub fn toggle_charge_full_once(&self) {
        let full = {
            let mut cfg = self.config.lock();
            cfg.charge_full_once = !cfg.charge_full_once;
            let _ = cfg.save();
            cfg.charge_full_once
        };
        let limit = if full {
            100
        } else {
            self.config.lock().charge_limit
        };
        self.apply_battery_limit(limit);
    }

    pub fn refresh_display_info(&self) {
        *self.display.lock() = display::find_internal_display();
    }

    pub fn set_refresh_rate(&self, hz: u32) {
        let gdi = self.display.lock().as_ref().map(|d| d.gdi_name.clone());
        if let Some(name) = gdi {
            if display::set_refresh_rate(&name, hz) {
                self.refresh_display_info();
            }
        }
    }

    pub fn toggle_refresh_rate(&self) {
        let (cur, min_hz, max_hz) = {
            let cfg = self.config.lock();
            let cur = self
                .display
                .lock()
                .as_ref()
                .map(|d| d.current_hz)
                .unwrap_or(cfg.max_refresh_rate);
            (cur, cfg.min_refresh_rate, cfg.max_refresh_rate)
        };
        let next = if cur > min_hz { min_hz } else { max_hz };
        self.set_refresh_rate(next);
        self.send_toast(format!("Display: {next} Hz"));
    }

    pub fn set_keyboard_brightness(&self, level: u8) {
        let lvl = level.min(3);
        {
            let mut cfg = self.config.lock();
            cfg.keyboard_brightness = lvl;
            let _ = cfg.save();
        }
        hid::set_keyboard_brightness(lvl);
    }

    pub fn cycle_keyboard_brightness(&self) {
        let cur = self.config.lock().keyboard_brightness;
        let next = (cur + 1) % 4;
        self.set_keyboard_brightness(next);
        self.send_toast(format!("Backlight: {next}/3"));
    }

    pub fn step_keyboard_brightness(&self, delta: i8) {
        let cur = self.config.lock().keyboard_brightness as i8;
        let next = (cur + delta).clamp(0, 3) as u8;
        self.set_keyboard_brightness(next);
    }

    pub fn cycle_aura_mode(&self) {
        let cur = self.config.lock().aura_mode;
        let idx = AuraMode::ALL
            .iter()
            .position(|&m| m == cur)
            .unwrap_or(0);
        let next = AuraMode::ALL[(idx + 1) % AuraMode::ALL.len()];
        {
            let mut cfg = self.config.lock();
            cfg.aura_mode = next;
            let _ = cfg.save();
        }
        self.apply_aura_all();
        self.send_toast(format!("Aura: {}", next.label()));
    }

    pub fn apply_aura_all(&self) {
        let cfg = self.config.lock().clone();
        hid::apply_keyboard_aura(cfg.aura_mode, cfg.aura_speed, cfg.aura_color1, cfg.aura_color2);
        hid::apply_rear_window_aura(cfg.rear_mode, cfg.aura_speed, cfg.rear_color);
    }

    pub fn refresh_services(&self) {
        *self.services_cache.lock() = services::query_asus_services(true);
    }

    pub fn set_run_at_startup_async(self: &Arc<Self>, enable: bool) {
        self.run_at_startup.store(enable, Ordering::Relaxed);
        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name("startup-toggle".into())
            .spawn(move || match services::set_run_at_startup(enable) {
                Ok(msg) => {
                    ctrl.run_at_startup
                        .store(services::is_run_at_startup_enabled(), Ordering::Relaxed);
                    ctrl.send_toast(msg);
                }
                Err(e) => {
                    ctrl.run_at_startup
                        .store(services::is_run_at_startup_enabled(), Ordering::Relaxed);
                    ctrl.send_toast(e);
                }
            })
            .ok();
    }

    pub fn refresh_updates_async(self: &Arc<Self>, force: bool) {
        if self.updates_loading.load(Ordering::SeqCst) {
            return;
        }
        if !force {
            if let Some(prev) = *self.last_updates_check.lock() {
                if prev.elapsed() < Duration::from_secs(5) {
                    return;
                }
            }
        }
        if self.updates_loading.swap(true, Ordering::SeqCst) {
            return;
        }
        *self.last_updates_check.lock() = Some(Instant::now());

        let ctrl = Arc::clone(self);
        let bios = self.sys_info.bios_version.clone();
        let model = self.sys_info.model.clone();
        std::thread::Builder::new()
            .name("asus-updates-check".into())
            .spawn(move || {
                let snap = updates::check_all_updates(&bios, &model);
                let new_cnt = snap.new_updates_count();
                let had_err = snap.last_error.is_some();
                *ctrl.updates_snapshot.lock() = snap;
                ctrl.updates_loading.store(false, Ordering::SeqCst);
                if new_cnt > 0 {
                    ctrl.send_toast(format!("{new_cnt} hardware update(s) available"));
                } else if !had_err {
                    ctrl.wake_ui();
                } else {
                    ctrl.wake_ui();
                }
            })
            .ok();
    }

    pub fn set_vram_allocation(&self, raw_value: u32) -> bool {
        let dynamic = self
            .vram
            .lock()
            .as_ref()
            .map(|v| v.uses_dynamic_vram_mem)
            .unwrap_or(true);
        let res = self.acpi.set_vram_mem(raw_value, dynamic);
        *self.vram.lock() = self.acpi.get_vram_config();
        res == 1
    }
}

#[cfg(test)]
mod tests {
    use super::Controller;

    #[test]
    fn snaps_window_to_bottom_right_above_taskbar() {
        // 2560x1600 screen with 72px taskbar at bottom -> work area (0, 0, 2560, 1528)
        let (x, y) = Controller::calc_bottom_right_pos(0, 0, 2560, 1528, 700, 950, 10);
        assert_eq!(x, 1850);
        assert_eq!(y, 568);

        // Clamps safely to work area top/left if window exceeds screen
        let (cx, cy) = Controller::calc_bottom_right_pos(0, 0, 640, 480, 800, 600, 10);
        assert_eq!((cx, cy), (0, 0));
    }
}
