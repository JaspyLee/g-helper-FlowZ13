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

    // Headless CLI actions (great for Task Scheduler startup battery limit or quick scripting)
    if let Some(cmd) = args.first().map(|s| s.as_str()) {
        match cmd {
            "--charge" | "charge" => {
                attach_parent_console();
                run_charge_only();
                return;
            }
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
            "--toggle-display" | "toggle-display" => {
                attach_parent_console();
                let state = display::query_builtin_display_state();
                match display::set_internal_display_enabled(!state.internal_active) {
                    Ok(msg) => println!("{msg}"),
                    Err(e) => eprintln!("{e}"),
                }
                return;
            }
            "--appliance" | "appliance" => {
                attach_parent_console();
                let sub = args.get(1).map(|s| s.as_str()).unwrap_or("status");
                let res = match sub.to_ascii_lowercase().as_str() {
                    "on" => hardware::appliance::enable_appliance_mode(false),
                    "headless" => hardware::appliance::enable_appliance_mode(true),
                    "off" => hardware::appliance::disable_appliance_mode(),
                    _ => Ok(hardware::appliance::query_status_fast()),
                };
                match res {
                    Ok(st) => println!(
                        "{}",
                        serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".into())
                    ),
                    Err(e) => eprintln!("{e}"),
                }
                return;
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
            "--help" | "-h" => {
                attach_parent_console();
                println!(
                    "g-helper-z13 {}\n\
                     Usage:\n  \
                     g-helper-z13                   Launch GUI + system tray\n  \
                     g-helper-z13 --minimized       Start hidden in system tray\n  \
                     g-helper-z13 --charge          Apply saved battery charge limit & exit\n  \
                     g-helper-z13 --mode <m>        Set silent|balanced|turbo & exit\n  \
                     g-helper-z13 --toggle-display  Shut off or re-enable built-in display & exit\n  \
                     g-helper-z13 --appliance <m>   AI Appliance Mode: on|headless|off|status (JSON)\n  \
                     g-helper-z13 --wake-tv         Send LG C1 wake (WoL / HDMI-CEC) & exit\n  \
                     g-helper-z13 --check-updates   Query ASUS BIOS/Driver updates & exit\n  \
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
    let options = rust_glass::Options {
        title: WINDOW_TITLE.to_string(),
        size: (980.0, 680.0),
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
        log_info!("UI runtime exited with error: {e}");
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
    let bstate = display::query_builtin_display_state();
    let vram = acpi.get_vram_config();
    let hids = hid::enumerate_asus_hid(None);

    println!("=== G-Helper Z13 Diagnostics ===");
    println!(
        "Model        : {} (Z13={}, GZ302E={})",
        info.model, info.is_z13, info.is_gz302e
    );
    println!("BIOS         : {}", info.bios_version);
    println!("CPU          : {}", info.cpu_name);
    println!("Elevated     : {}", hardware::services::is_elevated());
    println!(
        "ASUS ACPI    : {}",
        if acpi.is_connected() {
            "Connected"
        } else {
            "Unavailable"
        }
    );
    println!(
        "PawnIO SMU   : {:?} ({})",
        smu.status(),
        smu.info_summary().unwrap_or_else(|| "n/a".into())
    );
    println!("APU Temp     : {:?}", snap.cpu_temp_c);
    println!(
        "Fans (RPM)   : CPU={:?} GPU={:?}",
        snap.cpu_fan_rpm, snap.gpu_fan_rpm
    );
    println!(
        "Battery      : {:?}% | Rate={:?}W | Source={:?}",
        snap.battery_percent, snap.battery_rate_w, snap.power_source
    );
    println!(
        "Display Topo : internal={} (active={}) | external={} (active={}, count={}) | vdd={}",
        bstate.has_internal,
        bstate.internal_active,
        bstate.external_connected,
        bstate.external_active,
        bstate.external_count,
        bstate.vdd_backend.label()
    );
    if let Some(d) = disp {
        println!(
            "Display      : {} ({}) {}x{} @ {}Hz (avail: {:?})",
            d.friendly_name, d.gdi_name, d.width, d.height, d.current_hz, d.available_hz
        );
    }
    if let Some(v) = vram {
        println!(
            "APU VRAM     : current_raw={} options={:?}",
            v.current_raw, v.options
        );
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
