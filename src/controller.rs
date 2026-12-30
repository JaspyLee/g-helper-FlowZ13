use crate::config::{AppConfig, AuraMode, FanCurve, MatrixMode, OsBackdropMode, PerformanceMode};
use crate::hardware::aura::{
    render_aura_frame, AuraControl, RyuoAuraSyncState, AURA_DIRECT_LEDS_PER_CH,
};
use crate::hardware::controllers::{self, ControllerKind, ControllerRoster};
use crate::hardware::display::{self, DisplayInfo};
use crate::hardware::gpu::GpuControl;
use crate::hardware::haptics;
use crate::hardware::matrix::{
    capture_desktop_thumbnail, grid_to_leds, FastDesktopCapturer, MatrixControl,
    MatrixPreviewFrame, MatrixRenderer, ScreenThumbnail,
};
use crate::hardware::mobo::{MoboControl, MoboFan};
use crate::hardware::power;
use crate::hardware::ryzen::RyzenControl;
use crate::hardware::sensors::{self, SensorSnapshot, SystemInfo};
use crate::hardware::services::{self, ServiceInfo};
use crate::hardware::smu::{PawnStatus, PowerLimitsReading};
use crate::hardware::tv_wake::{self, TvWakeTrigger};
use crate::hardware::updates::{self, UpdatesSnapshot};
use crate::hardware::webos;
use crate::modules::ds_bt_mic::DsBtMicManager;
use crate::wall_power::{PowerTelemetryInput, WallPowerEstimate, WallPowerTracker};
use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMNCRP_ENABLED,
    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWCP_ROUND, DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Controls::MARGINS;
use windows::core::BOOL;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClientRect, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, PostThreadMessageW,
    SetForegroundWindow, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, SystemParametersInfoW,
    HWND_NOTOPMOST, HWND_TOPMOST, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_CLOSE, WM_QUIT,
};

pub const WINDOW_TITLE: &str = "G-Helper X3D";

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
    pub ryzen: Arc<RyzenControl>,
    pub mobo: Arc<MoboControl>,
    pub gpu: Arc<GpuControl>,
    pub aura: Arc<AuraControl>,
    pub matrix: Arc<MatrixControl>,
    pub matrix_preview: Arc<Mutex<MatrixPreviewFrame>>,
    pub matrix_media_status: Arc<Mutex<(Option<(u32, u32, usize)>, Option<String>)>>,
    pub matrix_screen_thumb: Arc<Mutex<Option<ScreenThumbnail>>>,
    pub matrix_tab_active: Arc<AtomicBool>,
    pub sys_info: SystemInfo,
    pub config: Arc<Mutex<AppConfig>>,
    pub sensors: Arc<Mutex<SensorSnapshot>>,
    pub display: Arc<Mutex<Option<DisplayInfo>>>,
    pub services_cache: Arc<Mutex<Vec<ServiceInfo>>>,
    pub last_pm_table: Arc<Mutex<Option<PowerLimitsReading>>>,
    pub is_admin: bool,
    pub run_at_startup: Arc<AtomicBool>,
    pub dualsense_connected: Arc<AtomicBool>,
    pub controller_roster: Arc<Mutex<ControllerRoster>>,
    pub controller_feedback: Arc<Mutex<String>>,
    pub controller_busy: Arc<AtomicBool>,
    pub ds_bt_mic: Arc<DsBtMicManager>,
    pub wall_power: Arc<Mutex<WallPowerTracker>>,
    pub wall_power_est: Arc<Mutex<Option<WallPowerEstimate>>>,
    pub updates_snapshot: Arc<Mutex<UpdatesSnapshot>>,
    pub updates_loading: Arc<AtomicBool>,
    last_updates_check: Mutex<Option<Instant>>,
    pub tv_wake_status: Arc<Mutex<String>>,
    last_tv_wake: Mutex<Option<Instant>>,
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
            "G-Helper X3D starting | Board: {} | BIOS: {} | CPU: {} | Admin: {}",
            sys_info.model,
            sys_info.bios_version,
            sys_info.cpu_name,
            is_admin
        );

        // Initialize Platform.dll & COM/WMI on a dedicated worker thread so COM MTA
        // never gets bound to the Win32 GUI main thread (which requires STA for winit/OleInitialize).
        let (ryzen, mobo, gpu, sensors_snap) = std::thread::Builder::new()
            .name("hw-init".into())
            .spawn(|| {
                let ryzen = Arc::new(RyzenControl::new());
                let mobo = Arc::new(MoboControl::new());
                let gpu = Arc::new(GpuControl::new());
                let snap = sensors::read_sensors(&ryzen, &mobo, &gpu);
                (ryzen, mobo, gpu, snap)
            })
            .expect("spawn hw-init")
            .join()
            .expect("hw-init panicked");
        let aura = Arc::new(AuraControl::detect());
        let matrix = Arc::new(MatrixControl::detect());
        let config = Arc::new(Mutex::new(AppConfig::load()));
        let ds_bt_mic = Arc::new(DsBtMicManager::new(config.lock().ds_bt_mic.clone()));
        let wall_power = {
            let wp_cfg = &config.lock().wall_power;
            Arc::new(Mutex::new(WallPowerTracker::new(
                wp_cfg.preset.to_profile(wp_cfg.psu_rated_w),
            )))
        };
        let sensors_snap = Arc::new(Mutex::new(sensors_snap));
        let display_info = Arc::new(Mutex::new(display::find_primary_display()));
        let services_cache = Arc::new(Mutex::new(services::query_asus_services(true)));

        let (ui_tx, ui_rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));

        let ctrl = Arc::new(Self {
            ryzen,
            mobo,
            gpu,
            aura,
            matrix,
            matrix_preview: Arc::new(Mutex::new(MatrixPreviewFrame::default())),
            matrix_media_status: Arc::new(Mutex::new((None, None))),
            matrix_screen_thumb: Arc::new(Mutex::new(None)),
            matrix_tab_active: Arc::new(AtomicBool::new(false)),
            sys_info,
            config,
            sensors: sensors_snap,
            display: display_info,
            services_cache,
            last_pm_table: Arc::new(Mutex::new(None)),
            is_admin,
            run_at_startup: Arc::new(AtomicBool::new(false)),
            dualsense_connected: Arc::new(AtomicBool::new(false)),
            controller_roster: Arc::new(Mutex::new(ControllerRoster::default())),
            controller_feedback: Arc::new(Mutex::new(String::new())),
            controller_busy: Arc::new(AtomicBool::new(false)),
            ds_bt_mic,
            wall_power,
            wall_power_est: Arc::new(Mutex::new(None)),
            updates_snapshot: Arc::new(Mutex::new(UpdatesSnapshot::default())),
            updates_loading: Arc::new(AtomicBool::new(false)),
            last_updates_check: Mutex::new(None),
            tv_wake_status: Arc::new(Mutex::new(String::new())),
            last_tv_wake: Mutex::new(None),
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
        let initial_snap = ctrl.sensors.lock().clone();
        ctrl.update_wall_power_from_snapshot(&initial_snap);
        ctrl.start_background_tasks();
        ctrl
    }

    fn init_hardware(&self) {
        let cfg = self.config.lock().clone();
        let prof = cfg.profile(cfg.active_mode);
        power::set_windows_power_mode(cfg.active_mode);
        power::set_cpu_boost(prof.cpu_boost);

        if prof.apply_power {
            let _ = self
                .ryzen
                .set_pbo_limits(prof.ppt_watts, prof.tdc_amps, prof.edc_amps);
            if prof.pbo_boost_mhz > 0 || prof.pbo_scalar > 1 {
                let _ = self
                    .ryzen
                    .set_pbo_boost_and_scalar(prof.pbo_boost_mhz, prof.pbo_scalar as u32);
            }
        }
        if prof.apply_co {
            let _ = self.apply_co_for(cfg.active_mode);
        }
        if prof.apply_gpu {
            let _ = self.gpu.set_power_limit_watts(prof.gpu_power_watts);
        }
        if prof.apply_fans {
            self.apply_fan_curves_for(cfg.active_mode);
        }
        if cfg.ds_bt_mic.enabled {
            self.ds_bt_mic.start();
        }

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
        // 1. Sensor poller (1.5s interval, matching AMD Ryzen Master SDK >=1s guideline)
        let ctrl_poll = Arc::clone(self);
        let stop_poll = Arc::clone(&self.stop);
        std::thread::Builder::new()
            .name("sensor-poller".into())
            .spawn(move || {
                while !stop_poll.load(Ordering::Relaxed) {
                    let snap = sensors::read_sensors(
                        &ctrl_poll.ryzen,
                        &ctrl_poll.mobo,
                        &ctrl_poll.gpu,
                    );
                    *ctrl_poll.sensors.lock() = snap.clone();
                    ctrl_poll.update_wall_power_from_snapshot(&snap);
                    std::thread::sleep(Duration::from_millis(1500));
                }
            })
            .ok();

        // 2. LG C1 TV Wake + Unified 8-Slot Controller Watcher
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

        // 3. ROG RYUO III 22x16 Pixel Matrix Animator
        let ctrl_mx = Arc::clone(self);
        let stop_mx = Arc::clone(&self.stop);
        std::thread::Builder::new()
            .name("matrix-animator".into())
            .spawn(move || {
                let mut renderer = MatrixRenderer::new();
                let mut was_active = false;
                let mut last_hw_retry = Instant::now() - Duration::from_secs(10);
                let mut last_thumb_at = Instant::now() - Duration::from_secs(1);
                let mut thumb_gen = 1u64;

                while !stop_mx.load(Ordering::Relaxed) {
                    let m_cfg = ctrl_mx.config.lock().matrix.clone();
                    let active = m_cfg.enabled && m_cfg.mode != MatrixMode::Off;

                    if m_cfg.mode == MatrixMode::ScreenMirror
                        && ctrl_mx.matrix_tab_active.load(Ordering::Relaxed)
                        && last_thumb_at.elapsed() >= Duration::from_millis(160)
                    {
                        if let Some(thumb) = capture_desktop_thumbnail(thumb_gen) {
                            *ctrl_mx.matrix_screen_thumb.lock() = Some(thumb);
                            thumb_gen = thumb_gen.wrapping_add(1).max(1);
                        }
                        last_thumb_at = Instant::now();
                    }

                    if active {
                        let snap = ctrl_mx.sensors.lock().clone();
                        let grid = renderer.render_grid(&m_cfg, &snap);
                        *ctrl_mx.matrix_preview.lock() = MatrixPreviewFrame { grid };
                        *ctrl_mx.matrix_media_status.lock() = renderer.media_status();

                        if ctrl_mx.matrix.is_ready() {
                            let info = ctrl_mx.matrix.info();
                            if info.last_error.is_none() || last_hw_retry.elapsed() >= Duration::from_secs(3) {
                                let leds = grid_to_leds(&grid);
                                if ctrl_mx.matrix.send_frame(&leds).is_err() {
                                    last_hw_retry = Instant::now();
                                }
                            }
                        }
                        was_active = true;
                        let fps = m_cfg.fps.clamp(5, 30) as u64;
                        std::thread::sleep(Duration::from_millis((1000 / fps).max(16)));
                    } else {
                        if was_active {
                            *ctrl_mx.matrix_preview.lock() = MatrixPreviewFrame::default();
                            ctrl_mx.matrix.send_blackout();
                            was_active = false;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
                if was_active {
                    ctrl_mx.matrix.send_blackout();
                }
            })
            .ok();

        // 5. GTA VI HUD Loopback UDP Hook Listener (127.0.0.1:27645)
        let gta_port = self.config.lock().matrix.gta_hud_port;
        if let Some(bound) = crate::gta_hud::spawn_udp_listener(gta_port, Arc::clone(&self.stop)) {
            crate::log_info!("GTA VI HUD UDP hook listening on 127.0.0.1:{bound}");
        }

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
                            let (g, _) = cv.wait_timeout(guard, dur).unwrap_or_else(|e| e.into_inner());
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
                    if !enabled || !ctrl_lens.desktop_lens_excluded.load(Ordering::Relaxed) {
                        wait_or_wake(Duration::from_millis(200));
                        continue;
                    }
                    let Some(hwnd) = ctrl_lens.resolve_hwnd() else {
                        wait_or_wake(Duration::from_millis(200));
                        continue;
                    };
                    let visible = unsafe {
                        IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
                    };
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
                    wait_or_wake(Duration::from_millis(if moving { 10 } else { 28 }));
                }
            })
            .ok();

        // 5. Aura Direct Mode Animator (20-25 FPS software effects + true per-LED brightness)
        let ctrl_aura = Arc::clone(self);
        let stop_aura = Arc::clone(&self.stop);
        std::thread::Builder::new()
            .name("aura-worker".into())
            .spawn(move || {
                let start = Instant::now();
                let mut last_static: Option<(AuraMode, [u8; 3], u8, u8, bool)> = None;
                let mut ryuo_sync = RyuoAuraSyncState::new();

                while !stop_aura.load(Ordering::Relaxed) {
                    let (
                        wdl,
                        mode,
                        speed,
                        color,
                        brightness,
                        saturation,
                        hyper_sat,
                        ryuo_style,
                        matrix_active,
                        matrix_mode,
                        matrix_rot,
                        matrix_flip,
                    ) = {
                        let c = ctrl_aura.config.lock();
                        (
                            c.windows_dynamic_lighting,
                            c.aura_mode,
                            c.aura_speed,
                            c.aura_color,
                            c.aura_brightness_pct,
                            c.aura_saturation_pct,
                            c.aura_hyper_saturation,
                            c.aura_ryuo_style,
                            c.matrix.enabled && c.matrix.mode != MatrixMode::Off,
                            c.matrix.mode,
                            c.matrix.rotation_deg,
                            c.matrix.flip_h,
                        )
                    };

                    if !ctrl_aura.aura.is_connected() || wdl {
                        ctrl_aura.aura.close_session();
                        last_static = None;
                        std::thread::sleep(Duration::from_millis(250));
                    } else if mode == AuraMode::Off || brightness == 0 {
                        if last_static != Some((AuraMode::Off, [0; 3], 0, 0, false)) {
                            let _ = ctrl_aura
                                .aura
                                .apply(AuraMode::Off, speed, color, 0, saturation, hyper_sat);
                            last_static = Some((AuraMode::Off, [0; 3], 0, 0, false));
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    } else if mode == AuraMode::Static {
                        if last_static != Some((AuraMode::Static, color, brightness, saturation, hyper_sat)) {
                            let _ = ctrl_aura.aura.apply(
                                AuraMode::Static,
                                speed,
                                color,
                                brightness,
                                saturation,
                                hyper_sat,
                            );
                            last_static =
                                Some((AuraMode::Static, color, brightness, saturation, hyper_sat));
                        }
                        std::thread::sleep(Duration::from_millis(150));
                    } else if mode == AuraMode::RyuoSync {
                        last_static = None;
                        let grid = ctrl_aura.matrix_preview.lock().grid;
                        let leds = ryuo_sync.render_frame(
                            &grid,
                            matrix_rot,
                            matrix_flip,
                            matrix_active,
                            matrix_mode,
                            ryuo_style,
                            speed,
                            brightness,
                            saturation,
                            hyper_sat,
                            start.elapsed().as_secs_f32(),
                            AURA_DIRECT_LEDS_PER_CH,
                        );
                        if ctrl_aura.aura.send_direct_frame(&leds).is_ok() {
                            std::thread::sleep(Duration::from_millis(40));
                        } else {
                            std::thread::sleep(Duration::from_millis(500));
                        }
                    } else {
                        last_static = None;
                        let leds = render_aura_frame(
                            mode,
                            speed,
                            color,
                            brightness,
                            saturation,
                            hyper_sat,
                            start.elapsed().as_secs_f32(),
                            AURA_DIRECT_LEDS_PER_CH,
                        );
                        if ctrl_aura.aura.send_direct_frame(&leds).is_ok() {
                            std::thread::sleep(Duration::from_millis(45));
                        } else {
                            std::thread::sleep(Duration::from_millis(500));
                        }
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
        self.ds_bt_mic.stop();
        self.aura.close_session();
        let _ = self.config.lock().save();
    }

    pub fn set_hwnd(&self, hwnd: HWND) {
        self.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);
    }

    pub fn set_always_on_top(&self, topmost: bool) {
        if let Some(hwnd) = self.resolve_hwnd() {
            unsafe {
                let insert_after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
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

    pub fn attach_waker(
        self: &Arc<Self>,
        waker: Option<rust_glass::Waker>,
        start_minimized: bool,
    ) {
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
        let active = exclude && ok;
        self.desktop_lens_excluded.store(active, Ordering::Relaxed);
        if active {
            self.notify_desktop_lens();
        }
        active
    }

    pub fn client_screen_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let hwnd = self.resolve_hwnd()?;
        let mut rc = RECT::default();
        let mut pt = POINT::default();
        let ok = unsafe {
            GetClientRect(hwnd, &mut rc).is_ok() && ClientToScreen(hwnd, &mut pt).as_bool()
        };
        if !ok {
            return None;
        }
        let cw = rc.right - rc.left;
        let ch = rc.bottom - rc.top;
        if cw <= 0 || ch <= 0 {
            return None;
        }
        Some((pt.x, pt.y, cw, ch))
    }

    pub fn notify_desktop_lens(&self) {
        let (lock, cv) = &*self.desktop_lens_wake;
        if let Ok(mut guard) = lock.lock() {
            *guard = true;
            cv.notify_one();
        }
    }

    pub fn wake_ui(&self) {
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
            let _ = EnumWindows(Some(enum_proc), LPARAM((&mut state as *mut SearchState) as isize));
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

    pub fn request_quit(&self) {
        if self.quitting.swap(true, Ordering::SeqCst) {
            return;
        }
        crate::log_info!("Quit requested — shutting down G-Helper X3D");
        controllers::reenable_pending_ble_nodes();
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

        std::thread::Builder::new()
            .name("quit-watchdog".into())
            .spawn(|| {
                std::thread::sleep(Duration::from_millis(400));
                std::process::exit(0);
            })
            .ok();
    }

    pub fn set_performance_mode(&self, mode: PerformanceMode, notify: bool) {
        let profile = {
            let mut cfg = self.config.lock();
            cfg.active_mode = mode;
            let _ = cfg.save();
            cfg.profile(mode).clone()
        };

        power::set_windows_power_mode(mode);
        power::set_cpu_boost(profile.cpu_boost);

        if profile.apply_power {
            let _ = self.apply_pbo_for(mode);
        }
        if profile.apply_co {
            let _ = self.apply_co_for(mode);
        }
        if profile.apply_gpu {
            let _ = self.gpu.set_power_limit_watts(profile.gpu_power_watts);
        }
        if profile.apply_fans {
            self.apply_fan_curves_for(mode);
        }

        if notify {
            self.send_toast(format!("Mode: {}", mode.label()));
        }
    }

    pub fn apply_eco_preset(&self, ppt_w: u32, tdc_a: u32, edc_a: u32) -> String {
        let mode = self.config.lock().active_mode;
        {
            let mut cfg = self.config.lock();
            let prof = cfg.profile_mut(mode);
            prof.apply_power = true;
            prof.ppt_watts = ppt_w;
            prof.tdc_amps = tdc_a;
            prof.edc_amps = edc_a;
            let _ = cfg.save();
        }
        let msg = self.ryzen.set_pbo_limits(ppt_w, tdc_a, edc_a);
        self.send_toast(format!("9800X3D PPT -> {ppt_w}W"));
        msg
    }

    pub fn apply_pbo_for(&self, mode: PerformanceMode) -> String {
        let p = self.config.lock().profile(mode).clone();
        let lim = self.ryzen.set_pbo_limits(p.ppt_watts, p.tdc_amps, p.edc_amps);
        let boost = self
            .ryzen
            .set_pbo_boost_and_scalar(p.pbo_boost_mhz, p.pbo_scalar as u32);
        let thm = self.ryzen.set_temp_limit(p.tjmax_c);
        format!("{lim} | {boost} | {thm}")
    }

    pub fn apply_co_for(&self, mode: PerformanceMode) -> String {
        let p = self.config.lock().profile(mode).clone();
        if p.co_per_core_enabled {
            let mut last = String::new();
            for core in 0..8u8 {
                last = self.ryzen.set_co_per_core(core, p.co_per_core[core as usize]);
            }
            format!("Per-Core CO applied ({last})")
        } else {
            self.ryzen.set_co_all(p.co_all_core)
        }
    }

    pub fn read_smu_pm_table(&self) -> Option<PowerLimitsReading> {
        if self.ryzen.smu.status() != PawnStatus::Connected {
            self.ryzen.smu.try_connect();
        }
        let res = self.ryzen.smu.read_power_limits();
        *self.last_pm_table.lock() = res.clone();
        res
    }

    pub fn apply_fan_curves_for(&self, mode: PerformanceMode) {
        let p = self.config.lock().profile(mode).clone();
        let _ = self.mobo.set_fan_curve(MoboFan::CpuFan, &p.cpu_fan);
        let _ = self.mobo.set_fan_curve(MoboFan::ChassisFan, &p.chassis_fan);
        let _ = self.mobo.set_fan_curve(MoboFan::AioPump, &p.aio_pump);
    }

    pub fn load_factory_fan_curves(&self, mode: PerformanceMode) {
        for fan in MoboFan::ALL {
            let _ = self.mobo.restore_factory_fan(fan, mode);
        }
        let cpu = self
            .mobo
            .get_fan_curve(MoboFan::CpuFan)
            .unwrap_or_else(|| FanCurve::default_cpu(mode));
        let cha = self
            .mobo
            .get_fan_curve(MoboFan::ChassisFan)
            .unwrap_or_else(|| FanCurve::default_chassis(mode));
        let aio = self
            .mobo
            .get_fan_curve(MoboFan::AioPump)
            .unwrap_or_else(|| FanCurve::default_pump(mode));

        let mut cfg = self.config.lock();
        let prof = cfg.profile_mut(mode);
        prof.cpu_fan = cpu;
        prof.chassis_fan = cha;
        prof.aio_pump = aio;
        prof.apply_fans = false;
        let _ = cfg.save();
        crate::log_info!("Restored factory motherboard fan curves for {}", mode.label());
    }

    pub fn refresh_display_info(&self) {
        *self.display.lock() = display::find_primary_display();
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
            let d = self.display.lock();
            match d.as_ref() {
                Some(info) => (info.current_hz, info.min_hz(), info.max_hz()),
                None => (60, 60, 120),
            }
        };
        let next = if cur > min_hz { min_hz } else { max_hz };
        self.set_refresh_rate(next);
        self.send_toast(format!("Display: {next} Hz"));
    }

    pub fn apply_aura(&self) -> Result<(), String> {
        let cfg = self.config.lock().clone();
        if cfg.aura_mode == AuraMode::RyuoSync && cfg.aura_brightness_pct > 0 {
            let grid = self.matrix_preview.lock().grid;
            let mut sync = RyuoAuraSyncState::new();
            let leds = sync.render_frame(
                &grid,
                cfg.matrix.rotation_deg,
                cfg.matrix.flip_h,
                cfg.matrix.enabled && cfg.matrix.mode != MatrixMode::Off,
                cfg.matrix.mode,
                cfg.aura_ryuo_style,
                cfg.aura_speed,
                cfg.aura_brightness_pct,
                cfg.aura_saturation_pct,
                cfg.aura_hyper_saturation,
                0.0,
                AURA_DIRECT_LEDS_PER_CH,
            );
            return self.aura.send_direct_frame(&leds);
        }
        self.aura.apply(
            cfg.aura_mode,
            cfg.aura_speed,
            cfg.aura_color,
            cfg.aura_brightness_pct,
            cfg.aura_saturation_pct,
            cfg.aura_hyper_saturation,
        )
    }

    pub fn update_wall_power_from_snapshot(&self, snap: &SensorSnapshot) {
        let (wp_cfg, active_ppt_w, disp_hz) = {
            let c = self.config.lock();
            let ppt = c.profile(c.active_mode).ppt_watts as f32;
            let hz = self.display.lock().as_ref().map(|d| d.current_hz);
            (c.wall_power.clone(), ppt, hz)
        };
        if !wp_cfg.enabled {
            return;
        }
        let mut fan_rpms = Vec::new();
        for rpm in [
            snap.mobo.cpu_fan_rpm,
            snap.mobo.chassis_fan_rpm,
            snap.mobo.aio_pump_rpm,
            snap.mobo.vrm_fan_rpm,
        ]
        .into_iter()
        .flatten()
        {
            fan_rpms.push(rpm);
        }
        let input = PowerTelemetryInput {
            apu_package_w: snap.cpu.ppt_w,
            dgpu_power_w: snap.gpu.as_ref().and_then(|g| g.power_w),
            configured_tdp_w: Some(active_ppt_w),
            cpu_temp_c: snap.cpu.temp_c,
            fan_rpms,
            builtin_display_on: false,
            display_hz: disp_hz,
            peripherals_w: wp_cfg.peripherals_w as f32,
            supply: wp_cfg.supply,
            wall_path: wp_cfg.wall_path,
            ..Default::default()
        };
        let est = self.wall_power.lock().update(&input);
        *self.wall_power_est.lock() = Some(est);
    }

    pub fn sync_wall_power_config(&self) {
        let wp_cfg = self.config.lock().wall_power.clone();
        self.wall_power
            .lock()
            .set_profile(wp_cfg.preset.to_profile(wp_cfg.psu_rated_w));
        let snap = self.sensors.lock().clone();
        self.update_wall_power_from_snapshot(&snap);
    }

    pub fn reset_wall_power_session(&self) {
        self.wall_power.lock().reset_session();
        let snap = self.sensors.lock().clone();
        self.update_wall_power_from_snapshot(&snap);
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
}

#[cfg(test)]
mod tests {
    use super::Controller;

    #[test]
    fn snaps_window_to_bottom_right_above_taskbar() {
        let (x, y) = Controller::calc_bottom_right_pos(0, 0, 2560, 1528, 700, 950, 10);
        assert_eq!(x, 1850);
        assert_eq!(y, 568);

        let (cx, cy) = Controller::calc_bottom_right_pos(0, 0, 640, 480, 800, 600, 10);
        assert_eq!((cx, cy), (0, 0));
    }
}
