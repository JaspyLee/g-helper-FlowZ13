use crate::config::PerformanceMode;
use crate::controller::Controller;
use crate::hardware::controllers::{MAX_BT_CONTROLLERS, MAX_TOTAL_CONTROLLERS};
use crate::hardware::display::BuiltInDisplayState;
use crate::hardware::tv_wake::TvWakeTrigger;
use crate::ui::icon::tray_icon_rgba;
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tray_icon::{Icon, MouseButton, TrayIconBuilder, TrayIconEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
};

pub struct TrayHandles {
    stop: Arc<AtomicBool>,
}

impl Drop for TrayHandles {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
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
    if !state.has_internal {
        ("Built-In Display: Unavailable", false)
    } else if !state.internal_active {
        ("Turn On Built-In Display", true)
    } else if state.external_connected {
        ("Shut Off Built-In Display", true)
    } else {
        ("Shut Off Built-In Display (No External)", false)
    }
}

pub fn create_tray(ctrl: Arc<Controller>) -> Option<TrayHandles> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    // Run the Win32 tray icon + muda menu on its own dedicated message-pump thread so
    // non-Send muda handles stay thread-local AND live controller counts keep updating
    // even while the main G-Helper window is hidden in the tray.
    std::thread::Builder::new()
        .name("tray-thread".into())
        .spawn(move || {
            let (rgba, w, h) = tray_icon_rgba();
            let Ok(icon) = Icon::from_rgba(rgba, w, h) else {
                return;
            };

            let (init_total, init_bt, init_usb) = {
                let r = ctrl.controller_roster.lock();
                (r.total_count(), r.bt_count(), r.usb_count())
            };
            let init_disp_state = ctrl.builtin_display.lock().clone();
            let (init_disp_lbl, init_disp_en) = format_builtin_display_menu(&init_disp_state);

            let menu = Menu::new();
            let item_toggle = MenuItem::new("Open / Hide G-Helper Z13", true, None);

            // Controllers dropdown submenu (live count + link to Controllers tab + Disconnect All)
            let submenu_controllers =
                Submenu::new(format_controllers_submenu_label(init_total), true);
            let item_ctrl_status = MenuItem::new(
                format_controllers_status_label(init_total, init_bt, init_usb),
                false,
                None,
            );
            let item_ctrl_open = MenuItem::new("Open Controllers Tab", true, None);
            let item_ctrl_disconnect_all =
                MenuItem::new("Disconnect All Controllers", init_total > 0, None);
            let _ = submenu_controllers.append_items(&[
                &item_ctrl_status,
                &PredefinedMenuItem::separator(),
                &item_ctrl_open,
                &item_ctrl_disconnect_all,
            ]);

            let item_silent = MenuItem::new("Mode: Silent", true, None);
            let item_balanced = MenuItem::new("Mode: Balanced", true, None);
            let item_turbo = MenuItem::new("Mode: Turbo", true, None);
            let item_hz = MenuItem::new("Toggle Refresh Rate (60 / Max Hz)", true, None);
            let item_builtin_disp = MenuItem::new(init_disp_lbl, init_disp_en, None);
            let item_charge80 = MenuItem::new("Battery Limit: 80%", true, None);
            let item_charge100 = MenuItem::new("Battery Limit: 100% (Once)", true, None);
            let item_wake_tv = MenuItem::new("Wake LG C1 TV", true, None);
            let item_quit = MenuItem::new("Quit", true, None);

            let id_toggle = item_toggle.id().clone();
            let id_ctrl_open = item_ctrl_open.id().clone();
            let id_ctrl_disconnect_all = item_ctrl_disconnect_all.id().clone();
            let id_silent = item_silent.id().clone();
            let id_balanced = item_balanced.id().clone();
            let id_turbo = item_turbo.id().clone();
            let id_hz = item_hz.id().clone();
            let id_builtin_disp = item_builtin_disp.id().clone();
            let id_charge80 = item_charge80.id().clone();
            let id_charge100 = item_charge100.id().clone();
            let id_wake_tv = item_wake_tv.id().clone();
            let id_quit = item_quit.id().clone();

            let _ = menu.append_items(&[
                &item_toggle,
                &PredefinedMenuItem::separator(),
                &submenu_controllers,
                &PredefinedMenuItem::separator(),
                &item_silent,
                &item_balanced,
                &item_turbo,
                &PredefinedMenuItem::separator(),
                &item_hz,
                &item_builtin_disp,
                &item_charge80,
                &item_charge100,
                &item_wake_tv,
                &PredefinedMenuItem::separator(),
                &item_quit,
            ]);

            let Ok(tray) = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("G-Helper Z13")
                .with_icon(icon)
                .build()
            else {
                return;
            };

            let menu_rx = MenuEvent::receiver();
            let tray_rx = TrayIconEvent::receiver();
            let mut last_counts = (init_total, init_bt, init_usb);
            let mut last_disp = (init_disp_lbl, init_disp_en);
            let mut last_sync = Instant::now();

            while !stop_bg.load(Ordering::Relaxed) {
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                }

                while let Ok(ev) = tray_rx.try_recv() {
                    if let TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } = ev
                    {
                        ctrl.show_window();
                    }
                }

                while let Ok(ev) = menu_rx.try_recv() {
                    if ev.id == id_toggle {
                        ctrl.toggle_window();
                    } else if ev.id == id_ctrl_open {
                        ctrl.open_controllers_tab();
                    } else if ev.id == id_ctrl_disconnect_all {
                        ctrl.disconnect_all_controllers_async();
                    } else if ev.id == id_silent {
                        ctrl.set_performance_mode(PerformanceMode::Silent, true);
                    } else if ev.id == id_balanced {
                        ctrl.set_performance_mode(PerformanceMode::Balanced, true);
                    } else if ev.id == id_turbo {
                        ctrl.set_performance_mode(PerformanceMode::Turbo, true);
                    } else if ev.id == id_hz {
                        ctrl.toggle_refresh_rate();
                    } else if ev.id == id_builtin_disp {
                        ctrl.toggle_internal_display();
                    } else if ev.id == id_charge80 {
                        ctrl.set_charge_limit(80);
                    } else if ev.id == id_charge100 {
                        ctrl.toggle_charge_full_once();
                    } else if ev.id == id_wake_tv {
                        ctrl.trigger_tv_wake_async(TvWakeTrigger::Manual);
                    } else if ev.id == id_quit {
                        drop(tray);
                        ctrl.request_quit();
                        return;
                    }
                }

                if last_sync.elapsed() >= Duration::from_millis(450) {
                    last_sync = Instant::now();
                    let counts = {
                        let r = ctrl.controller_roster.lock();
                        (r.total_count(), r.bt_count(), r.usb_count())
                    };
                    if counts != last_counts {
                        last_counts = counts;
                        let (total, bt, usb) = counts;
                        submenu_controllers.set_text(format_controllers_submenu_label(total));
                        item_ctrl_status.set_text(format_controllers_status_label(total, bt, usb));
                        item_ctrl_disconnect_all.set_enabled(total > 0);
                        let tip = if total > 0 {
                            format!("G-Helper Z13 • {total}/{MAX_TOTAL_CONTROLLERS} Controllers")
                        } else {
                            "G-Helper Z13".to_string()
                        };
                        let _ = tray.set_tooltip(Some(tip));
                    }

                    let disp_pair = {
                        let st = ctrl.builtin_display.lock();
                        format_builtin_display_menu(&st)
                    };
                    if disp_pair != last_disp {
                        last_disp = disp_pair;
                        item_builtin_disp.set_text(disp_pair.0);
                        item_builtin_disp.set_enabled(disp_pair.1);
                    }
                }

                std::thread::sleep(Duration::from_millis(25));
            }
        })
        .ok()?;

    Some(TrayHandles { stop })
}
