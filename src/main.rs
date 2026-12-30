#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod controller;
pub use g_helper_x3d::gta_hud;
pub use g_helper_x3d::wall_power;
mod hardware;
mod logger;
mod modules;
mod ui;

use config::{AppConfig, MatrixMode, PerformanceMode};
use controller::{Controller, WINDOW_TITLE};
use hardware::aura::{self, AuraControl};
use hardware::display;
use hardware::gpu::GpuControl;
use hardware::matrix::{grid_to_leds, MatrixControl, MatrixRenderer};
use hardware::mobo::MoboControl;
use hardware::ryzen::RyzenControl;
use hardware::sensors::SystemInfo;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use ui::app::GHelperApp;
use ui::icon::window_icon_rgba;
use ui::tray;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

fn attach_parent_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
    }
    unsafe {
        let _ = AttachConsole(0xFFFF_FFFF);
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        log_info!("PANIC: {info}");
    }));

    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(cmd) = args.first().map(|s| s.as_str()) {
        match cmd {
            "--info" | "info" => {
                attach_parent_console();
                run_diagnostics();
                return;
            }
            "--check-updates" | "check-updates" => {
                attach_parent_console();
                let info = SystemInfo::detect();
                let snap = hardware::updates::check_all_updates(&info.bios_version, &info.model);
                println!(
                    "Updates for {} (BIOS {}): {} BIOS, {} drivers, {} new",
                    snap.model_short,
                    snap.bios_current,
                    snap.bios_items.len(),
                    snap.driver_items.len(),
                    snap.new_updates_count()
                );
                for item in snap.bios_items.iter().chain(snap.driver_items.iter()) {
                    println!(
                        "  [{:?}] [{}] {} | web={} | inst={:?}",
                        item.status, item.category, item.title, item.version, item.installed_version
                    );
                }
                if let Some(err) = snap.last_error {
                    eprintln!("Errors: {err}");
                }
                return;
            }
            "--mode" => {
                if let Some(m) = args.get(1) {
                    attach_parent_console();
                    run_cli_mode(m);
                    return;
                }
            }
            "--wake-tv" | "wake-tv" => {
                attach_parent_console();
                let cfg = AppConfig::load();
                match hardware::tv_wake::execute_tv_wake(
                    &cfg.tv_wake,
                    hardware::tv_wake::TvWakeTrigger::Manual,
                ) {
                    Ok(msg) => println!("LG C1 wake OK: {msg}"),
                    Err(e) => eprintln!("LG C1 wake failed: {e}"),
                }
                return;
            }
            "--matrix-test" | "matrix-test" => {
                attach_parent_console();
                let angle_override = args.get(1).and_then(|s| s.parse::<i32>().ok());
                run_matrix_test(angle_override);
                return;
            }
            "--aura-test" | "aura-test" => {
                attach_parent_console();
                run_aura_test();
                return;
            }
            "--ds-mic-probe" | "ds-mic-probe" => {
                attach_parent_console();
                let cfg = AppConfig::load();
                println!("{}", modules::ds_bt_mic::probe_bt_mic(&cfg.ds_bt_mic));
                return;
            }
            "--ds-mic-devices" | "ds-mic-devices" => {
                attach_parent_console();
                let cfg = AppConfig::load();
                match modules::ds_bt_mic::opus::OpusDecoderLib::load(&cfg.ds_bt_mic.opus_dll_path) {
                    Ok(lib) => println!("Opus DLL: {}", lib.loaded_path),
                    Err(e) => println!("Opus DLL: MISSING ({e})"),
                }
                for d in modules::ds_bt_mic::wasapi::list_render_devices() {
                    println!(
                        "  {} [{}] {}",
                        if d.is_virtual_cable { "[VIRTUAL]" } else { "         " },
                        d.name,
                        d.id
                    );
                }
                return;
            }
            "--ds-mic-hidhide" | "ds-mic-hidhide" => {
                attach_parent_console();
                match modules::ds_bt_mic::hid::register_hidhide_exe() {
                    Ok(msg) => println!("{msg}"),
                    Err(e) => eprintln!("{e}"),
                }
                return;
            }
            "--wall-power" | "wall-power" => {
                attach_parent_console();
                let cfg = AppConfig::load();
                let ryzen = RyzenControl::new();
                let mobo = MoboControl::new();
                let gpu = GpuControl::new();
                let snap = hardware::sensors::read_sensors(&ryzen, &mobo, &gpu);
                let mut tracker = wall_power::WallPowerTracker::new(
                    cfg.wall_power.preset.to_profile(cfg.wall_power.psu_rated_w),
                );
                let fan_rpms: Vec<u32> = [
                    snap.mobo.cpu_fan_rpm,
                    snap.mobo.chassis_fan_rpm,
                    snap.mobo.aio_pump_rpm,
                    snap.mobo.vrm_fan_rpm,
                ]
                .into_iter()
                .flatten()
                .collect();
                let est = tracker.update(&wall_power::PowerTelemetryInput {
                    apu_package_w: snap.cpu.ppt_w,
                    dgpu_power_w: snap.gpu.as_ref().and_then(|g| g.power_w),
                    configured_tdp_w: Some(cfg.profile(cfg.active_mode).ppt_watts as f32),
                    cpu_temp_c: snap.cpu.temp_c,
                    fan_rpms,
                    peripherals_w: cfg.wall_power.peripherals_w as f32,
                    supply: cfg.wall_power.supply,
                    wall_path: cfg.wall_power.wall_path,
                    ..Default::default()
                });
                println!(
                    "Wall: {:.1} W ({:.0}..{:.0} W) [{}] | PSU {:.1}% | E2E {:.1}% | Daily {:.2} kWh\n  CPU={:.1}W GPU={:.1}W Board={:.1}W Fans={:.1}W Periph={:.1}W | Losses: VRM={:.1}W Cable/Mobo={:.1}W PSU={:.1}W Outlet/Cord={:.1}W",
                    est.wall_w,
                    est.wall_low_w,
                    est.wall_high_w,
                    est.confidence.label(),
                    est.psu_efficiency * 100.0,
                    est.end_to_end_efficiency * 100.0,
                    est.daily_kwh,
                    est.breakdown.apu_w,
                    est.breakdown.dgpu_w,
                    est.breakdown.board_and_ram_w,
                    est.breakdown.fans_w,
                    est.breakdown.peripherals_w,
                    est.breakdown.vrm_loss_w,
                    est.breakdown.cable_and_mobo_loss_w,
                    est.breakdown.psu_loss_w,
                    est.breakdown.outlet_and_cord_loss_w,
                );
                return;
            }
            "--help" | "-h" => {
                attach_parent_console();
                println!(
                    "g-helper-x3d {}\n\
                     Usage:\n  \
                     g-helper-x3d                     Launch GUI + system tray\n  \
                     g-helper-x3d --minimized         Start hidden in system tray\n  \
                     g-helper-x3d --mode <m>          Set silent|balanced|turbo & exit\n  \
                     g-helper-x3d --wake-tv           Send LG C1 wake (WoL / HDMI-CEC) & exit\n  \
                     g-helper-x3d --matrix-test [deg] Send RYUO III 22x16 Align test frame & exit\n  \
                     g-helper-x3d --aura-test         Probe & apply 0B05:19AF Aura RGB channels & exit\n  \
                     g-helper-x3d --ds-mic-probe      Probe DualSense BT 0x31 mic packets (3s)\n  \
                     g-helper-x3d --ds-mic-devices    List WASAPI render endpoints & Opus DLL\n  \
                     g-helper-x3d --ds-mic-hidhide    Register exe with HidHideCLI --app-reg\n  \
                     g-helper-x3d --wall-power        Estimate live AC wall power & breakdown\n  \
                     g-helper-x3d --info              Print live 9800X3D desktop diagnostics",
                    env!("CARGO_PKG_VERSION")
                );
                return;
            }
            _ => {}
        }
    }

    let is_relaunch = args.iter().any(|a| a == "--relaunch");
    let mut _instance_mutex = acquire_single_instance_mutex();
    if _instance_mutex.is_none() && is_relaunch {
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            _instance_mutex = acquire_single_instance_mutex();
            if _instance_mutex.is_some() {
                break;
            }
        }
    }
    if _instance_mutex.is_none() {
        log_info!("Another instance of G-Helper X3D is already running.");
        return;
    }

    let start_minimized = if is_relaunch {
        false
    } else {
        args.iter().any(|a| a == "--minimized") || AppConfig::load().start_minimized
    };

    let ctrl = Controller::new();
    let _tray_handles = tray::create_tray(ctrl.clone());

    let (rgba, w, h) = window_icon_rgba();
    let options = rust_glass::Options {
        title: WINDOW_TITLE.to_string(),
        size: (1020.0, 700.0),
        min_size: (760.0, 560.0),
        vsync: true,
        low_power: false,
        visible: !start_minimized,
        decorations: false,
        transparent: true,
        icon: Some(rust_glass::WindowIcon {
            width: w,
            height: h,
            rgba,
        }),
        title_bar_follows_theme: false,
        ..Default::default()
    };

    let res = rust_glass::run(
        options,
        GHelperApp::new(ctrl.clone(), start_minimized, is_relaunch),
    );

    ctrl.shutdown();
    if let Err(e) = res {
        log_info!("rust-glass exited with error: {e}");
    }
}

fn acquire_single_instance_mutex() -> Option<windows::Win32::Foundation::HANDLE> {
    let name: Vec<u16> = OsStr::new(r"Local\GHelperX3DRustSingleInstance")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let h = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.ok()?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(h);
        }
        return None;
    }
    Some(h)
}

fn run_cli_mode(name: &str) {
    let mode = match name.to_ascii_lowercase().as_str() {
        "silent" | "quiet" => PerformanceMode::Silent,
        "turbo" | "perf" | "performance" => PerformanceMode::Turbo,
        _ => PerformanceMode::Balanced,
    };
    let cfg = AppConfig::load();
    let prof = cfg.profile(mode);
    let ryzen = RyzenControl::new();
    let gpu = GpuControl::new();
    hardware::power::set_windows_power_mode(mode);
    hardware::power::set_cpu_boost(prof.cpu_boost);
    if prof.apply_power {
        let msg = ryzen.set_pbo_limits(prof.ppt_watts, prof.tdc_amps, prof.edc_amps);
        println!("PBO: {msg}");
    }
    if prof.apply_gpu {
        let _ = gpu.set_power_limit_watts(prof.gpu_power_watts);
    }
    println!("Set mode to {}", mode.label());
}

fn run_aura_test() {
    let cfg = AppConfig::load();
    let aura = AuraControl::detect();
    let hdr = format!(
        "Aura 0B05:19AF: connected={} fw='{}' channels=0..={}",
        aura.is_connected(),
        aura.fw_version,
        aura.argb_channels
    );
    println!("{hdr}");
    log_info!("{hdr}");
    if !aura.is_connected() {
        eprintln!("Aura USB HID (0B05:19AF) not detected.");
        return;
    }
    match aura.apply(
        cfg.aura_mode,
        cfg.aura_speed,
        cfg.aura_color,
        cfg.aura_brightness_pct,
        cfg.aura_saturation_pct,
        cfg.aura_hyper_saturation,
    ) {
        Ok(()) => {
            let msg = format!(
                "Aura test apply OK: {} ({}%) RGB({},{},{}) ch=0..={}",
                cfg.aura_mode.label(),
                cfg.aura_brightness_pct,
                cfg.aura_color[0],
                cfg.aura_color[1],
                cfg.aura_color[2],
                aura.argb_channels
            );
            println!("{msg}");
            log_info!("{msg}");
        }
        Err(e) => {
            eprintln!("Aura test apply FAILED: {e}");
            log_info!("Aura test apply FAILED: {e}");
        }
    }
}

fn run_matrix_test(angle_override: Option<i32>) {
    let mut cfg = AppConfig::load().matrix;
    cfg.enabled = true;
    cfg.mode = MatrixMode::AlignCalibration;
    if let Some(deg) = angle_override {
        cfg.rotation_deg = deg.rem_euclid(360);
    }
    let matrix = MatrixControl::detect();
    let info = matrix.info();
    let hdr = format!(
        "RYUO III Matrix: HID={} WinUSB={} angle={}°",
        info.hid_detected, info.winusb_detected, cfg.rotation_deg
    );
    println!("{hdr}");
    log_info!("{hdr}");
    if !matrix.is_ready() {
        let msg = "Matrix hardware not ready (missing HID or WinUSB endpoint).";
        eprintln!("{msg}");
        log_info!("{msg}");
        return;
    }
    let mut renderer = MatrixRenderer::new();
    let grid = renderer.render_grid(&cfg, &hardware::sensors::SensorSnapshot::default());
    let leds = grid_to_leds(&grid);
    for i in 1..=5 {
        match matrix.send_frame(&leds) {
            Ok(()) => {
                let msg = format!("Matrix test frame {i}/5 OK (255 LEDs, 768 bytes)");
                println!("{msg}");
                log_info!("{msg}");
            }
            Err(e) => {
                let msg = format!("Matrix test frame {i}/5 FAILED: {e}");
                eprintln!("{msg}");
                log_info!("{msg}");
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn run_diagnostics() {
    let info = SystemInfo::detect();
    let ryzen = RyzenControl::new();
    let mobo = MoboControl::new();
    let gpu = GpuControl::new();
    let aura = AuraControl::detect();
    let matrix = MatrixControl::detect();
    let disp = display::find_primary_display();
    let hids = aura::enumerate_asus_hid(None);

    println!("=== G-Helper X3D Diagnostics ===");
    println!("Motherboard  : {} ({})", info.model, info.manufacturer);
    println!("BIOS         : {}", info.bios_version);
    println!("CPU          : {}", info.cpu_name);
    println!("Elevated     : {}", hardware::services::is_elevated());
    println!(
        "Ryzen Ctrl   : {} ({})",
        ryzen.backend_status().label(),
        ryzen.info_summary()
    );
    println!("Mobo WMI     : {}", mobo.status().label());
    let ms = mobo.read_sensors();
    println!(
        "Mobo Sensors : CPU Fan={:?} RPM | CHA={:?} RPM | AIO={:?} RPM | MB={:?}°C",
        ms.cpu_fan_rpm, ms.chassis_fan_rpm, ms.aio_pump_rpm, ms.mobo_temp_c
    );
    if let Some(gt) = gpu.read_telemetry() {
        println!(
            "GPU (NVML)   : {} | {:.0}°C | {:.1}W / {}W ({}-{}W) | {}MHz | Fan {:?}%",
            gt.name,
            gt.temp_c.unwrap_or(0.0),
            gt.power_w.unwrap_or(0.0),
            gt.power_limit_w,
            gt.min_power_w,
            gt.max_power_w,
            gt.core_clock_mhz.unwrap_or(0),
            gt.fan_percent
        );
    } else {
        println!("GPU (NVML)   : Unavailable");
    }
    if let Some(d) = disp {
        println!(
            "Display      : {} ({}) {}x{} @ {}Hz (avail: {:?})",
            d.friendly_name, d.gdi_name, d.width, d.height, d.current_hz, d.available_hz
        );
    }
    println!(
        "Aura MB HID  : {}",
        if aura.is_connected() {
            format!("Connected (0B05:19AF, fw='{}', ch=0..={})", aura.fw_version, aura.argb_channels)
        } else {
            "Not detected".to_string()
        }
    );
    let mx = matrix.info();
    println!(
        "RYUO III Matrix: {}",
        if mx.is_ready() {
            "Ready (HID + WinUSB 0B05:1A51, 22x16 255-LED)"
        } else if mx.is_detected() {
            "Partial (0B05:1A51)"
        } else {
            "Not detected"
        }
    );
    println!(
        "DualSense    : {}",
        if hardware::tv_wake::is_dualsense_connected() { "Connected" } else { "Not detected" }
    );
    let roster = hardware::controllers::scan_controllers();
    println!(
        "Controllers  : {}/8 (BT {}/7, USB {})",
        roster.total_count(),
        roster.bt_count(),
        roster.usb_count()
    );
    for dev in &roster.devices {
        println!(
            "  Slot {}: {} [{}] ({}) {:04X}:{:04X}",
            dev.slot_index,
            dev.name,
            dev.kind.badge(),
            dev.transport.label(),
            dev.vid,
            dev.pid
        );
    }
    println!("ASUS HIDs    : {} vendor endpoint(s)", hids.len());
    for ep in hids {
        println!(
            "  PID=0x{:04X} usage=0x{:04X} feat={} out={} in={}",
            ep.pid, ep.usage_page, ep.feature_len, ep.output_len, ep.input_len
        );
    }
}
