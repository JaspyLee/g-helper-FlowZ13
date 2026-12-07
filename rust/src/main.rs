#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod controller;
mod hardware;
mod logger;
mod ui;

use config::{AppConfig, PerformanceMode};
use controller::{Controller, WINDOW_TITLE};
use hardware::acpi::AsusAcpi;
use hardware::display;
use hardware::hid;
use hardware::sensors::{self, SystemInfo};
use hardware::smu::RyzenSmu;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use ui::app::GHelperApp;
use ui::icon::window_icon_rgba;
use ui::tray;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Headless CLI actions (great for Task Scheduler startup battery limit or quick scripting)
    if let Some(cmd) = args.first().map(|s| s.as_str()) {
        match cmd {
            "--charge" | "charge" => {
                run_charge_only();
                return;
            }
            "--info" | "info" => {
                run_diagnostics();
                return;
            }
            "--mode" => {
                if let Some(m) = args.get(1) {
                    run_cli_mode(m);
                    return;
                }
            }
            "--wake-tv" | "wake-tv" => {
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
            "--help" | "-h" => {
                println!(
                    "g-helper-z13 {}\n\
                     Usage:\n  \
                     g-helper-z13                   Launch GUI + system tray\n  \
                     g-helper-z13 --minimized       Start hidden in system tray\n  \
                     g-helper-z13 --charge          Apply saved battery charge limit & exit\n  \
                     g-helper-z13 --mode <m>        Set silent|balanced|turbo & exit\n  \
                     g-helper-z13 --wake-tv         Send LG C1 wake (WoL / HDMI-CEC) & exit\n  \
                     g-helper-z13 --info            Print live Flow Z13 hardware diagnostics",
                    env!("CARGO_PKG_VERSION")
                );
                return;
            }
            _ => {}
        }
    }

    // Single-instance guard (wait up to 5s on --relaunch for the previous instance to exit)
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
        log_info!("Another instance of G-Helper Z13 is already running.");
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
    let icon_data = egui::IconData {
        rgba,
        width: w,
        height: h,
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_inner_size([460.0, 620.0])
        .with_min_inner_size([420.0, 520.0])
        .with_resizable(true)
        .with_visible(!start_minimized)
        .with_icon(icon_data);
    if start_minimized {
        // Place off-screen until first user-triggered open so eframe's post-frame-1
        // auto-show never flashes on screen before SW_HIDE takes effect.
        viewport = viewport.with_position([-32000.0, -32000.0]);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let app_ctrl = ctrl.clone();
    let res = eframe::run_native(
        "G-Helper Z13",
        options,
        Box::new(move |cc| {
            app_ctrl.attach_ui_context(cc.egui_ctx.clone(), start_minimized);
            Ok(Box::new(GHelperApp::new(app_ctrl, start_minimized)))
        }),
    );

    ctrl.shutdown();
    if let Err(e) = res {
        log_info!("eframe exited with error: {e}");
    }
}

fn acquire_single_instance_mutex() -> Option<windows::Win32::Foundation::HANDLE> {
    let name: Vec<u16> = OsStr::new(r"Local\GHelperZ13RustSingleInstance")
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

fn run_charge_only() {
    hid::init_z13_hid();
    let cfg = AppConfig::load();
    let acpi = AsusAcpi::connect();
    if cfg.charge_limit >= 40 && cfg.charge_limit < 100 {
        acpi.set_battery_limit(cfg.charge_limit);
    }
    hid::set_keyboard_brightness(cfg.keyboard_brightness);
}

fn run_cli_mode(name: &str) {
    let mode = match name.to_ascii_lowercase().as_str() {
        "silent" | "quiet" => PerformanceMode::Silent,
        "turbo" | "perf" | "performance" => PerformanceMode::Turbo,
        _ => PerformanceMode::Balanced,
    };
    let acpi = AsusAcpi::connect();
    acpi.set_performance_mode(mode);
    hardware::power::set_windows_power_mode(mode);
    println!("Set mode to {}", mode.label());
}

fn run_diagnostics() {
    let info = SystemInfo::detect();
    let acpi = AsusAcpi::connect();
    let smu = RyzenSmu::new();
    let snap = sensors::read_sensors(&acpi);
    let disp = display::find_internal_display();
    let vram = acpi.get_vram_config();
    let hids = hid::enumerate_asus_hid(None);

    println!("=== G-Helper Z13 Diagnostics ===");
    println!("Model        : {} (Z13={}, GZ302E={})", info.model, info.is_z13, info.is_gz302e);
    println!("BIOS         : {}", info.bios_version);
    println!("CPU          : {}", info.cpu_name);
    println!("Elevated     : {}", hardware::services::is_elevated());
    println!("ASUS ACPI    : {}", if acpi.is_connected() { "Connected" } else { "Unavailable" });
    println!("PawnIO SMU   : {:?} ({})", smu.status(), smu.info_summary().unwrap_or_else(|| "n/a".into()));
    println!("APU Temp     : {:?}", snap.cpu_temp_c);
    println!("Fans (RPM)   : CPU={:?} GPU={:?}", snap.cpu_fan_rpm, snap.gpu_fan_rpm);
    println!(
        "Battery      : {:?}% | Rate={:?}W | Source={:?}",
        snap.battery_percent, snap.battery_rate_w, snap.power_source
    );
    if let Some(d) = disp {
        println!(
            "Display      : {} ({}) {}x{} @ {}Hz (avail: {:?})",
            d.friendly_name, d.gdi_name, d.width, d.height, d.current_hz, d.available_hz
        );
    }
    if let Some(v) = vram {
        println!("APU VRAM     : current_raw={} options={:?}", v.current_raw, v.options);
    }
    println!("ASUS HIDs    : {} vendor endpoint(s)", hids.len());
    println!(
        "DualSense    : {}",
        if hardware::tv_wake::is_dualsense_connected() {
            "Connected"
        } else {
            "Not detected"
        }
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
    println!(
        "cec-client   : {}",
        hardware::tv_wake::resolve_cec_client("")
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Not installed".into())
    );
    println!(
        "LAN WoL NICs : {:?}",
        hardware::tv_wake::local_lan_broadcasts()
    );
    for ep in hids {
        println!(
            "  PID=0x{:04X} usage=0x{:04X} feat={} out={} in={}",
            ep.pid, ep.usage_page, ep.feature_len, ep.output_len, ep.input_len
        );
    }
}
