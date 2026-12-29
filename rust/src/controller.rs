use crate::config::{
    AppConfig, AuraMode, FanCurve, OsBackdropMode, PerformanceMode, PowerSource, SideButtonAction,
};
use crate::hardware::acpi::{AsusAcpi, AsusFan, VramConfig};
use crate::hardware::appliance::{self, ApplianceStatus};
use crate::hardware::controllers::{self, ControllerKind, ControllerRoster};
use crate::hardware::display::{self, BuiltInDisplayState, DisplayInfo};
use crate::hardware::haptics;
use crate::hardware::hid::{self, HidEvent};
use crate::hardware::power;
use crate::hardware::sensors::{self, SensorSnapshot, SystemInfo};
use crate::hardware::services::{self, ServiceInfo};
use crate::hardware::smu::{PawnStatus, PowerLimitsReading, RyzenSmu};
use crate::hardware::tv_wake::{self, TvWakeTrigger};
use crate::hardware::updates::{self, UpdatesSnapshot};
use crate::hardware::webos;
use crate::ui::backdrop::FastDesktopCapturer;
use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::time::{Duration, Instant};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMNCRP_ENABLED,
    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClientRect, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, PostThreadMessageW,
    SetForegroundWindow, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, SystemParametersInfoW,
    HWND_NOTOPMOST, HWND_TOPMOST, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_CLOSE, WM_QUIT,
};

pub const WINDOW_TITLE: &str = "G-Helper Z13";

#[derive(Debug, Clone)]
pub enum UiSignal {
    Toast(String),
    OpenControllersTab,
    ShowWindow,
    HideWindow,
    Quit,
}

#[derive(Debug, Clone)]
pub struct DesktopLensFrame {
    pub w: u32,
    pub h: u32,
    pub cap_x: i32,
    pub cap_y: i32,
    pub cap_w: i32,
    pub cap_h: i32,
    pub bgra: Vec<u8>,
}

pub struct Controller {
    pub acpi: Arc<AsusAcpi>,
    pub smu: Arc<RyzenSmu>,
    #[cfg(test)]
    pub demo_hw_connected: bool,
    pub sys_info: SystemInfo,
    pub config: Arc<Mutex<AppConfig>>,
    pub sensors: Arc<Mutex<SensorSnapshot>>,
    pub display: Arc<Mutex<Option<DisplayInfo>>>,
    pub builtin_display: Arc<Mutex<BuiltInDisplayState>>,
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
    pub appliance_status: Arc<Mutex<ApplianceStatus>>,
    pub appliance_busy: Arc<AtomicBool>,
    appliance_api_enabled: Arc<AtomicBool>,
    pub ui_tx: Sender<UiSignal>,
    pub ui_rx: Receiver<UiSignal>,
    waker: Mutex<Option<rust_glass::Waker>>,
    hwnd: AtomicIsize,
    ui_thread_id: AtomicU32,
    pub desktop_lens_frame: Mutex<Option<DesktopLensFrame>>,
    desktop_lens_excluded: AtomicBool,
    desktop_lens_wake: Arc<(StdMutex<bool>, Condvar)>,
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

        // Initialize hardware drivers on a dedicated worker thread so any COM MTA
        // never gets bound to the Win32 GUI main thread (which requires STA for winit/OleInitialize).
        let (acpi, smu, sensors_snap, vram_cfg, overdrive_supported) = std::thread::Builder::new()
            .name("hw-init".into())
            .spawn(|| {
                let acpi = Arc::new(AsusAcpi::connect());
                let smu = Arc::new(RyzenSmu::new());
                let snap = sensors::read_sensors(&acpi);
                let vram = acpi.get_vram_config();
                let od = acpi.is_overdrive_supported();
                (acpi, smu, snap, vram, od)
            })
            .expect("spawn hw-init")
            .join()
            .expect("hw-init panicked");

        let config = Arc::new(Mutex::new(AppConfig::load()));
        let sensors_snap = Arc::new(Mutex::new(sensors_snap));
        let builtin_state = Arc::new(Mutex::new(display::query_builtin_display_state()));
        let display_info = Arc::new(Mutex::new(display::find_internal_display()));
        let vram_cfg = Arc::new(Mutex::new(vram_cfg));
        let services_cache = Arc::new(Mutex::new(services::query_asus_services(true)));

        // Sync detected display max Hz into config if available
        if let Some(ref d) = *display_info.lock() {
            let mut cfg = config.lock();
            cfg.min_refresh_rate = d.min_hz();
            cfg.max_refresh_rate = d.max_hz();
        }

        let (ui_tx, ui_rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        appliance::sync_keep_awake_on_startup();
        let init_appliance = Arc::new(Mutex::new(appliance::query_status_fast()));
        let api_enabled_flag = Arc::new(AtomicBool::new(config.lock().appliance_api_enabled));

        let ctrl = Arc::new(Self {
            acpi,
            smu,
            #[cfg(test)]
            demo_hw_connected: false,
            sys_info,
            config,
            sensors: sensors_snap,
            display: display_info,
            builtin_display: builtin_state,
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
            appliance_status: init_appliance,
            appliance_busy: Arc::new(AtomicBool::new(false)),
            appliance_api_enabled: api_enabled_flag,
            ui_tx,
            ui_rx,
            waker: Mutex::new(None),
            hwnd: AtomicIsize::new(0),
            ui_thread_id: AtomicU32::new(0),
            desktop_lens_frame: Mutex::new(None),
            desktop_lens_excluded: AtomicBool::new(false),
            desktop_lens_wake: Arc::new((StdMutex::new(false), Condvar::new())),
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
        self.apply_battery_limit(if cfg.charge_full_once {
            100
        } else {
            cfg.charge_limit
        });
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
        // 1. Sensor, display topology & power-source poller (1.5s interval)
        let ctrl_poll = Arc::clone(self);
        let stop_poll = Arc::clone(&self.stop);
        std::thread::Builder::new()
            .name("sensor-poller".into())
            .spawn(move || {
                let mut last_source = ctrl_poll.sensors.lock().power_source;
                let mut tick = 0u32;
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
                            crate::log_info!(
                                "Battery reached 99%+: restored charge limit to {limit}%"
                            );
                        }
                    }

                    let new_source = snap.power_source;
                    *ctrl_poll.sensors.lock() = snap;

                    if new_source != last_source && new_source.is_some() {
                        crate::log_info!(
                            "Power source changed: {:?} -> {:?}",
                            last_source,
                            new_source
                        );
                        last_source = new_source;
                        ctrl_poll.apply_auto_for_power_source(true);
                    }

                    // Keep built-in / external display topology & AI Appliance telemetry fresh every ~3s
                    tick = tick.wrapping_add(1);
                    if tick % 2 == 0 {
                        let st = display::query_builtin_display_state();
                        let prev_active = ctrl_poll.builtin_display.lock().internal_active;
                        *ctrl_poll.builtin_display.lock() = st.clone();
                        if st.internal_active != prev_active {
                            *ctrl_poll.display.lock() = display::find_internal_display();
                        }
                        *ctrl_poll.appliance_status.lock() = appliance::query_status_fast();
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

        // 4. Tailnet-only AI Appliance Mode HTTP API (127.0.0.1 + Tailscale 100.64.0.0/10)
        let api_port = self.config.lock().appliance_api_port;
        let ctrl_api = Arc::clone(self);
        appliance::spawn_tailnet_api_server(
            api_port,
            Arc::clone(&self.stop),
            Arc::clone(&self.appliance_api_enabled),
            move |st| {
                *ctrl_api.appliance_status.lock() = st.clone();
                ctrl_api.wake_ui();
            },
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

        // 4. Live Desktop-Behind-Window Lens Capture (WDA_EXCLUDEFROMCAPTURE + FastDesktopCapturer)
        let ctrl_lens = Arc::clone(self);
        let stop_lens = Arc::clone(&self.stop);
        let wake_lens = Arc::clone(&self.desktop_lens_wake);
        std::thread::Builder::new()
            .name("desktop-lens".into())
            .spawn(move || {
                let mut capturer = FastDesktopCapturer::new();
                let mut prev_hash = 0u64;
                let mut prev_rect = (0i32, 0i32, 0i32, 0i32);
                let mut last_move = Instant::now() - Duration::from_secs(10);
                let mut settled_sent = true;

                let wait_or_wake = |dur: Duration| {
                    let (lock, cv) = &*wake_lens;
                    if let Ok(mut guard) = lock.lock() {
                        if !*guard {
                            let (g, _) = cv
                                .wait_timeout(guard, dur)
                                .unwrap_or_else(|e| e.into_inner());
                            guard = g;
                        }
                        *guard = false;
                    } else {
                        std::thread::sleep(dur);
                    }
                };

                while !stop_lens.load(Ordering::Relaxed) {
                    let enabled = {
                        let c = ctrl_lens.config.lock();
                        c.glass_desktop_lens
                            && c.glass_os_backdrop == OsBackdropMode::Clear
                            && c.glass_backdrop_opacity < 0.98
                    };
                    if !enabled
                        || !ctrl_lens.desktop_lens_excluded.load(Ordering::Relaxed)
                        || display::is_display_powered_off()
                    {
                        wait_or_wake(Duration::from_millis(200));
                        continue;
                    }
                    let Some(hwnd) = ctrl_lens.resolve_hwnd() else {
                        wait_or_wake(Duration::from_millis(200));
                        continue;
                    };
                    let visible =
                        unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
                    if !visible {
                        wait_or_wake(Duration::from_millis(200));
                        continue;
                    }
                    let Some((cx, cy, cw, ch)) = ctrl_lens.client_screen_rect() else {
                        wait_or_wake(Duration::from_millis(120));
                        continue;
                    };
                    if (cx, cy, cw, ch) != prev_rect {
                        prev_rect = (cx, cy, cw, ch);
                        last_move = Instant::now();
                        settled_sent = false;
                    }

                    let moving = last_move.elapsed() < Duration::from_millis(180);
                    let overscan = 96i32;
                    let cap_x = cx - overscan;
                    let cap_y = cy - overscan;
                    let cap_w = cw + overscan * 2;
                    let cap_h = ch + overscan * 2;

                    let (max_w, max_h, max_scale) = if moving {
                        (480.0f32, 300.0f32, 0.35f32)
                    } else {
                        (640.0f32, 400.0f32, 0.5f32)
                    };
                    let scale = (max_w / cap_w as f32)
                        .min(max_h / cap_h as f32)
                        .min(max_scale);
                    let dw = ((cap_w as f32 * scale).round() as i32).max(32);
                    let dh = ((cap_h as f32 * scale).round() as i32).max(32);

                    if capturer.is_none() {
                        capturer = FastDesktopCapturer::new();
                    }
                    if let Some(cap) = capturer.as_mut() {
                        if let Some(bgra) = cap.capture_bgra(cap_x, cap_y, cap_w, cap_h, dw, dh) {
                            let mut hash = 0xcbf29ce484222325u64;
                            for v in [cap_x as u64, cap_y as u64, cap_w as u64, cap_h as u64] {
                                hash ^= v;
                                hash = hash.wrapping_mul(0x100000001b3);
                            }
                            let step = (bgra.len() / 64).max(4);
                            for chunk in bgra.chunks(step) {
                                hash ^= chunk[0] as u64
                                    | ((chunk.get(1).copied().unwrap_or(0) as u64) << 8)
                                    | ((chunk.get(2).copied().unwrap_or(0) as u64) << 16);
                                hash = hash.wrapping_mul(0x100000001b3);
                            }
                            if hash != prev_hash || (!moving && !settled_sent) {
                                prev_hash = hash;
                                if !moving {
                                    settled_sent = true;
                                }
                                *ctrl_lens.desktop_lens_frame.lock() = Some(DesktopLensFrame {
                                    w: dw as u32,
                                    h: dh as u32,
                                    cap_x,
                                    cap_y,
                                    cap_w,
                                    cap_h,
                                    bgra: bgra.to_vec(),
                                });
                                ctrl_lens.wake_ui();
                            }
                        }
                    }

                    wait_or_wake(Duration::from_millis(if moving { 32 } else { 90 }));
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

        *self.controller_feedback.lock() = format!(
            "Testing haptics on Slot {} ({})...",
            dev.slot_index, dev.name
        );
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
        display::cancel_display_off_guard();
        self.notify_desktop_lens();
        let _ = self.config.lock().save();
    }

    pub fn set_hwnd(&self, hwnd: HWND) {
        self.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);
    }

    pub fn set_always_on_top(&self, topmost: bool) {
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let insert_after = if topmost {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                };
                let _ = SetWindowPos(
                    hwnd,
                    Some(insert_after),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    pub fn apply_dwm_backdrop(&self, mode: OsBackdropMode, dark: bool) {
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let margins = match mode {
                    OsBackdropMode::Clear => MARGINS {
                        cxLeftWidth: 0,
                        cxRightWidth: 0,
                        cyTopHeight: 0,
                        cyBottomHeight: 0,
                    },
                    OsBackdropMode::Acrylic | OsBackdropMode::Mica => MARGINS {
                        cxLeftWidth: -1,
                        cxRightWidth: -1,
                        cyTopHeight: -1,
                        cyBottomHeight: -1,
                    },
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

                let nc_policy = match mode {
                    OsBackdropMode::Clear => DWMNCRP_DISABLED,
                    OsBackdropMode::Acrylic | OsBackdropMode::Mica => DWMNCRP_ENABLED,
                };
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_NCRENDERING_POLICY,
                    std::ptr::addr_of!(nc_policy).cast(),
                    std::mem::size_of_val(&nc_policy) as u32,
                );

                let border_none = DWMWA_COLOR_NONE;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR,
                    std::ptr::addr_of!(border_none).cast(),
                    std::mem::size_of_val(&border_none) as u32,
                );

                let dark_val: i32 = if dark { 1 } else { 0 };
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&dark_val as *const i32).cast(),
                    std::mem::size_of::<i32>() as u32,
                );

                let corner = match mode {
                    OsBackdropMode::Clear => DWMWCP_DONOTROUND,
                    OsBackdropMode::Acrylic | OsBackdropMode::Mica => DWMWCP_ROUND,
                };
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    std::ptr::addr_of!(corner).cast(),
                    std::mem::size_of_val(&corner) as u32,
                );

                let sys_backdrop = match mode {
                    OsBackdropMode::Clear => DWMSBT_NONE,
                    OsBackdropMode::Acrylic => DWMSBT_TRANSIENTWINDOW,
                    OsBackdropMode::Mica => DWMSBT_MAINWINDOW,
                };
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    std::ptr::addr_of!(sys_backdrop).cast(),
                    std::mem::size_of_val(&sys_backdrop) as u32,
                );
            }
        }
    }

    pub fn attach_waker(self: &Arc<Self>, waker: Option<rust_glass::Waker>, start_minimized: bool) {
        self.ui_thread_id
            .store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
        *self.waker.lock() = waker;

        if start_minimized {
            self.hide_window();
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
                Some(HWND::default()),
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

    pub fn set_capture_excluded(&self, exclude: bool) -> bool {
        let Some(hwnd) = self.resolve_hwnd() else {
            self.desktop_lens_excluded.store(false, Ordering::Relaxed);
            return false;
        };
        let affinity = if exclude {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        let ok = unsafe { SetWindowDisplayAffinity(hwnd, affinity) }.is_ok();
        self.desktop_lens_excluded
            .store(exclude && ok, Ordering::Relaxed);
        if exclude && ok {
            self.notify_desktop_lens();
        }
        ok
    }

    pub fn client_screen_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let hwnd = self.resolve_hwnd()?;
        unsafe {
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc).ok()?;
            let mut tl = POINT {
                x: rc.left,
                y: rc.top,
            };
            if !ClientToScreen(hwnd, &mut tl).as_bool() {
                return None;
            }
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w <= 0 || h <= 0 {
                return None;
            }
            Some((tl.x, tl.y, w, h))
        }
    }

    pub fn notify_desktop_lens(&self) {
        let (lock, cv) = &*self.desktop_lens_wake;
        if let Ok(mut guard) = lock.lock() {
            *guard = true;
            cv.notify_one();
        }
    }

    fn wake_ui(&self) {
        if let Some(w) = self.waker.lock().as_ref() {
            w.wake();
        }
    }

    pub fn resolve_hwnd(&self) -> Option<HWND> {
        let cached = self.hwnd.load(Ordering::Relaxed);
        if cached != 0 {
            return Some(HWND(cached as *mut core::ffi::c_void));
        }

        struct SearchState {
            target_pid: u32,
            found: Option<HWND>,
        }
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let state = unsafe { &mut *(lparam.0 as *mut SearchState) };
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid != state.target_pid {
                return BOOL(1);
            }
            let mut buf = [0u16; 128];
            let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title == WINDOW_TITLE {
                    state.found = Some(hwnd);
                    return BOOL(0);
                }
            }
            BOOL(1)
        }

        let mut state = SearchState {
            target_pid: unsafe { GetCurrentProcessId() },
            found: None,
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_proc),
                LPARAM((&mut state as *mut SearchState) as isize),
            );
        }
        if let Some(found) = state.found {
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
        let _ = self.ui_tx.send(UiSignal::ShowWindow);
        self.notify_desktop_lens();
        self.wake_ui();
    }

    pub fn hide_window(&self) {
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        let _ = self.ui_tx.send(UiSignal::HideWindow);
        self.wake_ui();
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

    pub fn appliance_status(&self) -> ApplianceStatus {
        self.appliance_status.lock().clone()
    }

    pub fn set_appliance_api_enabled(&self, enabled: bool) {
        {
            let mut c = self.config.lock();
            c.appliance_api_enabled = enabled;
            let _ = c.save();
        }
        self.appliance_api_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn set_appliance_mode_async(self: &Arc<Self>, enabled: bool, headless: bool) {
        if self.appliance_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let ctrl = Arc::clone(self);
        std::thread::Builder::new()
            .name("appliance-toggle".into())
            .spawn(move || {
                let res = if enabled {
                    appliance::enable_appliance_mode(headless)
                } else {
                    appliance::disable_appliance_mode()
                };
                match res {
                    Ok(st) => {
                        let msg = if st.active {
                            if st.headless {
                                format!(
                                    "AI Appliance Headless ON • RAM {:.1} GB free",
                                    st.ram_free_gb
                                )
                            } else {
                                format!(
                                    "AI Appliance Mode ON • RAM {:.1} GB free (stopped {} svcs)",
                                    st.ram_free_gb,
                                    st.stopped_services.len()
                                )
                            }
                        } else {
                            "AI Appliance Mode OFF — desktop restored".to_string()
                        };
                        *ctrl.appliance_status.lock() = st;
                        if !enabled {
                            let mode = ctrl.config.lock().active_mode;
                            power::set_windows_power_mode(mode);
                        }
                        ctrl.send_toast(msg);
                    }
                    Err(e) => {
                        crate::log_info!("AI Appliance toggle error: {e}");
                        ctrl.send_toast(format!("AI Appliance error: {e}"));
                    }
                }
                ctrl.appliance_busy.store(false, Ordering::SeqCst);
                ctrl.wake_ui();
            })
            .ok();
    }

    pub fn request_quit(&self) {
        if self.quitting.swap(true, Ordering::SeqCst) {
            return;
        }
        crate::log_info!("Quit requested — shutting down G-Helper Z13");

        // Arm failsafe watchdog FIRST so a blocked PnP/COM call can never prevent exit.
        std::thread::Builder::new()
            .name("quit-watchdog".into())
            .spawn(|| {
                std::thread::sleep(Duration::from_millis(350));
                std::process::exit(0);
            })
            .ok();

        // Hide the window immediately for instant visual feedback.
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }

        self.shutdown();
        let _ = self.ui_tx.send(UiSignal::Quit);
        self.wake_ui();

        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        let tid = self.ui_thread_id.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }

        // Re-enable any pending BLE nodes in a short background task without blocking quit.
        std::thread::Builder::new()
            .name("ble-reenable-shutdown".into())
            .spawn(|| {
                controllers::reenable_pending_ble_nodes();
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
                    SideButtonAction::ToggleBuiltInDisplay => self.toggle_internal_display(),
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

        self.acpi.set_performance_mode(mode);
        power::set_windows_power_mode(mode);
        power::set_cpu_boost(profile.cpu_boost);

        if profile.apply_fans {
            self.apply_fan_curves_for(mode);
        }
        if profile.apply_power {
            self.apply_power_limits_for(mode);
        }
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
        let acpi_ok = self
            .acpi
            .set_ppt_limits(p.spl_watts, p.sppt_watts, p.fppt_watts);
        if !acpi_ok && self.smu.status() == PawnStatus::Connected {
            let _ = self
                .smu
                .set_all_limits(p.spl_watts, p.fppt_watts, p.sppt_watts);
        }
    }

    pub fn apply_fan_curves_for(&self, mode: PerformanceMode) {
        let p = self.config.lock().profile(mode).clone();
        let _ = self.acpi.set_fan_curve(AsusFan::Cpu, &p.cpu_fan);
        let _ = self.acpi.set_fan_curve(AsusFan::Gpu, &p.gpu_fan);
        if p.hysteresis_up > 0 && p.hysteresis_down > 0 {
            let _ = self
                .acpi
                .set_fan_hysteresis(p.hysteresis_up, p.hysteresis_down);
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
        *self.builtin_display.lock() = display::query_builtin_display_state();
        *self.display.lock() = display::find_internal_display();
    }

    pub fn set_internal_display_enabled(&self, enable: bool) {
        let had_external = self.builtin_display.lock().external_connected;
        match display::set_internal_display_enabled(enable) {
            Ok(msg) => {
                if enable || had_external {
                    std::thread::sleep(Duration::from_millis(250));
                    self.refresh_display_info();
                    self.notify_desktop_lens();
                }
                self.send_toast(msg);
            }
            Err(err) => {
                self.refresh_display_info();
                self.send_toast(err);
            }
        }
    }

    pub fn toggle_internal_display(&self) {
        if display::is_display_powered_off() {
            self.set_internal_display_enabled(true);
            return;
        }
        let state = display::query_builtin_display_state();
        *self.builtin_display.lock() = state.clone();
        let target_enable = !state.internal_active;
        self.set_internal_display_enabled(target_enable);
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
                *ctrl.updates_snapshot.lock() = snap;
                ctrl.updates_loading.store(false, Ordering::SeqCst);
                if new_cnt > 0 {
                    ctrl.send_toast(format!("{new_cnt} hardware update(s) available"));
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

    #[cfg(test)]
    pub fn new_demo_for_screenshots() -> Arc<Self> {
        use crate::hardware::controllers::{ControllerDevice, ControllerTransport};
        use crate::hardware::updates::{HardwareUpdateItem, UpdateStatus};

        let mut cfg = AppConfig::default();
        cfg.active_mode = PerformanceMode::Balanced;
        cfg.dark_theme = true;
        cfg.glass_os_backdrop = OsBackdropMode::Clear;
        cfg.glass_backdrop = 0;
        cfg.glass_backdrop_opacity = 0.0;
        cfg.glass_shell_opacity = 0.18;
        cfg.glass_card_opacity = 0.52;
        cfg.glass_tint = 0.16;
        cfg.glass_liquidity = 0.80;
        cfg.glass_liquid_cards = true;
        cfg.glass_desktop_lens = false;
        cfg.visible_controller_slots = 4;
        cfg.tv_wake.enabled = true;
        cfg.tv_wake.mac_address = "AA:BB:CC:DD:EE:FF".into();
        cfg.tv_wake.tv_ip = "192.168.1.50".into();
        cfg.tv_wake.quiet_hours_enabled = true;
        {
            let p = cfg.profile_mut(PerformanceMode::Balanced);
            p.apply_power = true;
            p.spl_watts = 55;
            p.sppt_watts = 65;
            p.fppt_watts = 80;
            p.apply_fans = true;
            p.apply_smu = true;
            p.cpu_undervolt = -15;
            p.igpu_undervolt = -10;
            p.cpu_temp_limit = 90;
        }

        let snap = SensorSnapshot {
            cpu_temp_c: Some(58.0),
            gpu_temp_c: Some(54.0),
            cpu_fan_rpm: Some(2400),
            gpu_fan_rpm: Some(2600),
            battery_percent: Some(82),
            battery_rate_w: Some(28.4),
            charging: true,
            discharging: false,
            remaining_wh: Some(57.4),
            full_wh: Some(70.0),
            power_source: Some(PowerSource::Barrel),
        };

        let disp = DisplayInfo {
            gdi_name: r"\\.\DISPLAY1".into(),
            friendly_name: "ROG Nebula Display".into(),
            current_hz: 180,
            available_hz: vec![60, 180],
            width: 2560,
            height: 1600,
        };

        let bstate = BuiltInDisplayState {
            has_internal: true,
            internal_active: true,
            external_connected: true,
            external_active: true,
            external_count: 1,
            internal_name: "ROG Nebula Display".into(),
            vdd_backend: crate::hardware::display::VirtualDisplayBackend::ParsecVdd,
        };

        let roster = ControllerRoster {
            devices: vec![
                ControllerDevice {
                    slot_index: 1,
                    name: "DualSense Wireless Controller".into(),
                    kind: ControllerKind::DualSense,
                    transport: ControllerTransport::Bluetooth,
                    vid: 0x054C,
                    pid: 0x0CE6,
                    device_path: String::new(),
                },
                ControllerDevice {
                    slot_index: 2,
                    name: "Xbox Wireless Controller".into(),
                    kind: ControllerKind::Xbox,
                    transport: ControllerTransport::Bluetooth,
                    vid: 0x045E,
                    pid: 0x0B13,
                    device_path: String::new(),
                },
            ],
            bt_overflow_dropped: 0,
        };

        let updates = UpdatesSnapshot {
            model_short: "GZ302EA".into(),
            bios_current: "314".into(),
            bios_items: vec![
                HardwareUpdateItem {
                    category: "BIOS".into(),
                    title: "BIOS 316 for ROG Flow Z13 (GZ302EA)".into(),
                    version: "316".into(),
                    installed_version: Some("314".into()),
                    download_url: "https://rog.asus.com".into(),
                    date: "2026/11/18".into(),
                    hardwares: vec![],
                    status: UpdateStatus::UpdateAvailable,
                    tip: "Download: 316\nInstalled: 314".into(),
                },
                HardwareUpdateItem {
                    category: "BIOS".into(),
                    title: "BIOS 314 for ROG Flow Z13 (GZ302EA)".into(),
                    version: "314".into(),
                    installed_version: Some("314".into()),
                    download_url: "https://rog.asus.com".into(),
                    date: "2026/08/10".into(),
                    hardwares: vec![],
                    status: UpdateStatus::UpToDate,
                    tip: "Download: 314\nInstalled: 314".into(),
                },
            ],
            driver_items: vec![
                HardwareUpdateItem {
                    category: "Graphics".into(),
                    title: "AMD Radeon 8060S Graphics Driver".into(),
                    version: "32.0.14012.3001".into(),
                    installed_version: Some("32.0.13001.2001".into()),
                    download_url: "https://rog.asus.com".into(),
                    date: "2026/12/02".into(),
                    hardwares: vec![],
                    status: UpdateStatus::UpdateAvailable,
                    tip: "Download: 32.0.14012.3001\nInstalled: 32.0.13001.2001 (PnP)".into(),
                },
                HardwareUpdateItem {
                    category: "Chipset".into(),
                    title: "AMD Strix Halo Chipset Driver".into(),
                    version: "8.09.10.2141".into(),
                    installed_version: Some("8.09.10.2141".into()),
                    download_url: "https://rog.asus.com".into(),
                    date: "2026/10/14".into(),
                    hardwares: vec![],
                    status: UpdateStatus::UpToDate,
                    tip: "Download: 8.09.10.2141\nInstalled: 8.09.10.2141 (Registry)".into(),
                },
                HardwareUpdateItem {
                    category: "Wireless".into(),
                    title: "MediaTek Wi-Fi 7 Wireless LAN Driver".into(),
                    version: "5.4.0.2980".into(),
                    installed_version: Some("5.4.0.2980".into()),
                    download_url: "https://rog.asus.com".into(),
                    date: "2026/09/22".into(),
                    hardwares: vec![],
                    status: UpdateStatus::UpToDate,
                    tip: "Download: 5.4.0.2980\nInstalled: 5.4.0.2980 (PnP)".into(),
                },
                HardwareUpdateItem {
                    category: "Audio".into(),
                    title: "Realtek High Definition Audio Driver".into(),
                    version: "6.0.9744.1".into(),
                    installed_version: Some("6.0.9744.1".into()),
                    download_url: "https://rog.asus.com".into(),
                    date: "2026/09/05".into(),
                    hardwares: vec![],
                    status: UpdateStatus::UpToDate,
                    tip: "Download: 6.0.9744.1\nInstalled: 6.0.9744.1 (PnP)".into(),
                },
            ],
            last_error: None,
            loaded: true,
        };

        let vram = VramConfig {
            current_raw: 8,
            uses_dynamic_vram_mem: true,
            options: vec![
                (0, "Auto".into()),
                (4, "4 GB".into()),
                (8, "8 GB".into()),
                (16, "16 GB".into()),
                (32, "32 GB".into()),
            ],
        };

        let (ui_tx, ui_rx) = unbounded();
        Arc::new(Self {
            acpi: Arc::new(AsusAcpi::connect()),
            smu: Arc::new(RyzenSmu::new()),
            #[cfg(test)]
            demo_hw_connected: true,
            sys_info: SystemInfo {
                model: "ROG Flow Z13 GZ302EA_GZ302EA".into(),
                bios_version: "GZ302EA.314".into(),
                cpu_name: "AMD Ryzen AI Max+ 395 w/ Radeon 8060S".into(),
                is_z13: true,
                is_gz302e: true,
            },
            config: Arc::new(Mutex::new(cfg)),
            sensors: Arc::new(Mutex::new(snap)),
            display: Arc::new(Mutex::new(Some(disp))),
            builtin_display: Arc::new(Mutex::new(bstate)),
            vram: Arc::new(Mutex::new(Some(vram))),
            services_cache: Arc::new(Mutex::new(Vec::new())),
            last_pm_table: Arc::new(Mutex::new(None)),
            overdrive_supported: true,
            is_admin: true,
            run_at_startup: Arc::new(AtomicBool::new(true)),
            dualsense_connected: Arc::new(AtomicBool::new(true)),
            controller_roster: Arc::new(Mutex::new(roster)),
            controller_feedback: Arc::new(Mutex::new(String::new())),
            controller_busy: Arc::new(AtomicBool::new(false)),
            updates_snapshot: Arc::new(Mutex::new(updates)),
            updates_loading: Arc::new(AtomicBool::new(false)),
            last_updates_check: Mutex::new(None),
            tv_wake_status: Arc::new(Mutex::new(String::new())),
            last_tv_wake: Mutex::new(None),
            appliance_status: Arc::new(Mutex::new(ApplianceStatus {
                active: false,
                headless: false,
                ram_free_gb: 18.4,
                ram_total_gb: 31.65,
                commit_free_gb: 12.2,
                commit_total_gb: 119.54,
                vram_free_gb: Some(6.8),
                vram_total_gb: Some(96.0),
                tailscale_running: true,
                stopped_services: vec![],
                stopped_processes: vec![],
                top_vram_procs: vec![],
            })),
            appliance_busy: Arc::new(AtomicBool::new(false)),
            appliance_api_enabled: Arc::new(AtomicBool::new(true)),
            ui_tx,
            ui_rx,
            waker: Mutex::new(None),
            hwnd: AtomicIsize::new(0),
            ui_thread_id: AtomicU32::new(0),
            desktop_lens_frame: Mutex::new(None),
            desktop_lens_excluded: AtomicBool::new(false),
            desktop_lens_wake: Arc::new((StdMutex::new(false), Condvar::new())),
            user_opened: Arc::new(AtomicBool::new(true)),
            quitting: AtomicBool::new(false),
            stop: Arc::new(AtomicBool::new(true)),
        })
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
