use crate::config::{
    AuraMode, AuraSpeed, OsBackdropMode, PerformanceMode, SideButtonAction, TvWakeMethod,
};
use crate::controller::{Controller, UiSignal};
use crate::hardware::acpi::{MAX_WATTS_GZ302E, MIN_WATTS};
use crate::hardware::controllers::{
    ControllerKind, ControllerTransport, MAX_BT_CONTROLLERS, MAX_TOTAL_CONTROLLERS,
};
use crate::hardware::haptics;
use crate::hardware::hid;
use crate::hardware::power::{self, CPU_BOOST_MODES};
use crate::hardware::services;
use crate::hardware::smu::PawnStatus;
use crate::hardware::tv_wake::{self, TvWakeTrigger};
use crate::hardware::updates::{self, HardwareUpdateItem, UpdateStatus};
use crate::logger;
use crate::ui::backdrop::{
    load_custom_backdrop_image, pick_backdrop_image_dialog, BACKDROPS,
};
use crate::ui::fan_chart::fan_curve_editor;
use rust_glass::context::{Cursor, HostCommand};
use rust_glass::prelude::*;
use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rust_glass::winit::window::ResizeDirection;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

const ROG_RED: Color = Color::hex(0xEB263C);
const ROG_CYAN: Color = Color::hex(0x38BDF8);
const ROG_GREEN: Color = Color::hex(0x34D399);
const ROG_AMBER: Color = Color::hex(0xFBBF24);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Control,
    FansPower,
    Controllers,
    Updates,
    Extra,
    Logs,
}

impl Tab {
    const ALL: [Tab; 6] = [
        Tab::Control,
        Tab::FansPower,
        Tab::Controllers,
        Tab::Updates,
        Tab::Extra,
        Tab::Logs,
    ];

    fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(Tab::Control)
    }
}

pub struct GHelperApp {
    ctrl: Arc<Controller>,
    tab_idx: usize,
    prev_tab_idx: usize,
    smu_feedback: String,
    service_feedback: String,
    updates_only_new: bool,
    update_section_open: HashMap<String, bool>,
    backdrop_img: Option<ImageId>,
    backdrop_idx: usize,
    custom_backdrop_img: Option<ImageId>,
    custom_backdrop_path: String,
    custom_backdrop_err: String,
    desktop_lens_img: Option<ImageId>,
    desktop_lens_cap_rect: Option<(i32, i32, i32, i32)>,
    last_client_rect: Option<(i32, i32, i32, i32)>,
    last_capture_excluded: Option<bool>,
    config_dirty_since: Option<Instant>,
    last_dwm_state: Option<(OsBackdropMode, bool)>,
    start_minimized: bool,
    relaunch_pending: bool,
    last_topmost: Option<bool>,
}

impl GHelperApp {
    pub fn new(ctrl: Arc<Controller>, start_minimized: bool, is_relaunch: bool) -> Self {
        Self {
            ctrl,
            tab_idx: 0,
            prev_tab_idx: 0,
            smu_feedback: String::new(),
            service_feedback: String::new(),
            updates_only_new: false,
            update_section_open: HashMap::new(),
            backdrop_img: None,
            backdrop_idx: usize::MAX,
            custom_backdrop_img: None,
            custom_backdrop_path: String::new(),
            custom_backdrop_err: String::new(),
            desktop_lens_img: None,
            desktop_lens_cap_rect: None,
            last_client_rect: None,
            last_capture_excluded: None,
            config_dirty_since: None,
            last_dwm_state: None,
            start_minimized,
            relaunch_pending: is_relaunch,
            last_topmost: None,
        }
    }

    fn tab(&self) -> Tab {
        Tab::from_index(self.tab_idx)
    }

    fn sync_backdrop(&mut self, ctx: &mut Context, idx: usize, custom_path: &str) {
        let idx = idx.min(BACKDROPS.len().saturating_sub(1));
        if self.backdrop_idx != idx || self.backdrop_img.is_none() {
            if let Some(old) = self.backdrop_img.take() {
                ctx.remove_image(old);
            }
            let rgba = BACKDROPS[idx].render(720, 480);
            self.backdrop_img = Some(ctx.add_image(720, 480, rgba));
            self.backdrop_idx = idx;
        }

        if self.custom_backdrop_path != custom_path {
            self.custom_backdrop_path = custom_path.to_string();
            if let Some(old) = self.custom_backdrop_img.take() {
                ctx.remove_image(old);
            }
            self.custom_backdrop_err.clear();
            if !custom_path.trim().is_empty() {
                match load_custom_backdrop_image(custom_path) {
                    Ok((w, h, rgba)) => {
                        self.custom_backdrop_img = Some(ctx.add_image(w, h, rgba));
                    }
                    Err(e) => {
                        self.custom_backdrop_err = e;
                    }
                }
            }
        }
    }

    fn sync_theme(&mut self, ctx: &mut Context) {
        let (
            dark,
            tint,
            liquidity,
            liquid_cards,
            desktop_lens,
            reduce_tr,
            reduce_mo,
            backdrop,
            backdrop_img_path,
            bg_op,
            os_backdrop,
            card_opacity,
            topmost,
        ) = {
            let c = self.ctrl.config.lock();
            (
                c.dark_theme,
                c.glass_tint,
                c.glass_liquidity,
                c.glass_liquid_cards,
                c.glass_desktop_lens,
                c.glass_reduce_transparency,
                c.glass_reduce_motion,
                c.glass_backdrop,
                c.glass_backdrop_image.clone(),
                c.glass_backdrop_opacity,
                c.glass_os_backdrop,
                c.glass_card_opacity,
                c.always_on_top,
            )
        };
        ctx.theme.dark = dark;
        ctx.theme.accent = ROG_RED;
        ctx.theme.glass_tint = tint;
        ctx.theme.liquid_cards = liquid_cards;
        ctx.theme.apply_liquidity(liquidity);
        ctx.theme.reduce_transparency = reduce_tr;
        ctx.theme.reduce_motion = reduce_mo;
        ctx.theme.control_height = 34.0;
        ctx.theme.card_opacity = card_opacity;
        ctx.clear_color = Color::TRANSPARENT;
        self.sync_backdrop(ctx, backdrop, &backdrop_img_path);

        let want_desktop_lens =
            desktop_lens && os_backdrop == OsBackdropMode::Clear && bg_op < 0.98;
        if self.last_capture_excluded != Some(want_desktop_lens) {
            let ok = self.ctrl.set_capture_excluded(want_desktop_lens);
            self.last_capture_excluded = Some(want_desktop_lens && ok);
        }
        if want_desktop_lens {
            if let Some(frame) = self.ctrl.desktop_lens_frame.lock().take() {
                self.desktop_lens_cap_rect =
                    Some((frame.cap_x, frame.cap_y, frame.cap_w, frame.cap_h));
                if let Some(id) = self.desktop_lens_img {
                    ctx.update_image_bgra(id, frame.w, frame.h, frame.bgra);
                } else {
                    self.desktop_lens_img =
                        Some(ctx.add_image_bgra(frame.w, frame.h, frame.bgra));
                }
            }
            if let Some((cur_x, cur_y, cur_w, cur_h)) = self.ctrl.client_screen_rect() {
                if self.last_client_rect != Some((cur_x, cur_y, cur_w, cur_h)) {
                    self.last_client_rect = Some((cur_x, cur_y, cur_w, cur_h));
                    self.ctrl.notify_desktop_lens();
                }
                if let Some((cap_x, cap_y, cap_w, cap_h)) = self.desktop_lens_cap_rect {
                    let u0 = ((cur_x - cap_x) as f32 / cap_w.max(1) as f32).clamp(0.0, 1.0);
                    let v0 = ((cur_y - cap_y) as f32 / cap_h.max(1) as f32).clamp(0.0, 1.0);
                    let du = (cur_w as f32 / cap_w.max(1) as f32).clamp(0.01, 1.0 - u0);
                    let dv = (cur_h as f32 / cap_h.max(1) as f32).clamp(0.01, 1.0 - v0);
                    ctx.set_refraction_uv([u0, v0, du, dv]);
                } else {
                    ctx.set_refraction_uv([0.0, 0.0, 1.0, 1.0]);
                }
            }
            ctx.set_refraction_backdrop(self.desktop_lens_img);
        } else {
            ctx.set_refraction_backdrop(None);
            ctx.set_refraction_uv([0.0, 0.0, 1.0, 1.0]);
        }

        if self.last_dwm_state != Some((os_backdrop, dark)) {
            self.last_dwm_state = Some((os_backdrop, dark));
            self.ctrl.apply_dwm_backdrop(os_backdrop, dark);
        }
        if self.last_topmost != Some(topmost) {
            self.last_topmost = Some(topmost);
            self.ctrl.set_always_on_top(topmost);
        }
    }

    fn process_signals(&mut self, ctx: &mut Context) {
        while let Ok(sig) = self.ctrl.ui_rx.try_recv() {
            match sig {
                UiSignal::Toast(msg) => {
                    ctx.toast(Some(Icon::Info), msg);
                }
                UiSignal::OpenControllersTab => {
                    self.tab_idx = 2;
                    self.on_tab_changed();
                }
                UiSignal::ShowWindow => {
                    ctx.show_window();
                }
                UiSignal::HideWindow => {
                    ctx.hide_window();
                }
                UiSignal::Quit => {
                    ctx.host_commands.push(HostCommand::Close);
                }
            }
        }
    }

    fn on_tab_changed(&mut self) {
        if self.tab_idx != self.prev_tab_idx {
            self.prev_tab_idx = self.tab_idx;
            match self.tab() {
                Tab::Extra => self.ctrl.refresh_services(),
                Tab::Updates => {
                    let loaded = self.ctrl.updates_snapshot.lock().loaded;
                    if !loaded {
                        self.ctrl.refresh_updates_async(false);
                    }
                }
                _ => {}
            }
        }
    }

    fn draw_background(&self, ctx: &mut Context, shell: Rect, shell_corner: f32) {
        let dark = ctx.theme.dark;
        let (bg_op, shell_op) = {
            let c = self.ctrl.config.lock();
            (c.glass_backdrop_opacity, c.glass_shell_opacity)
        };
        let active_img = if !self.custom_backdrop_path.trim().is_empty() {
            self.custom_backdrop_img.or(self.backdrop_img)
        } else {
            self.backdrop_img
        };

        let mut p = ctx.background();
        let mask = p.add_mask(shell, shell_corner, false, Default::default());
        p.with_mask(mask, |p| {
            if bg_op > 0.005 {
                if let Some(id) = active_img {
                    p.image(shell, 0.0, id, rect(0.0, 0.0, 1.0, 1.0), Color::white(bg_op));
                }
            }
            if shell_op > 0.005 {
                let veil = if dark {
                    Color::rgba(0.05, 0.07, 0.11, shell_op)
                } else {
                    Color::rgba(0.96, 0.98, 1.0, shell_op)
                };
                p.fill(shell, 0.0, veil);
            }
        });
        if shell_op > 0.01 || bg_op > 0.01 {
            let rim_col = if dark {
                Color::white(0.18)
            } else {
                Color::white(0.55)
            };
            p.stroke(shell, shell_corner, 1.0, rim_col);
        }
    }

    fn draw_unified_top_bar(&self, ctx: &mut Context, bar_rect: Rect) {
        let snap = self.ctrl.sensors.lock().clone();
        let mode = self.ctrl.config.lock().active_mode;

        Panel::new("unified_top_bar", bar_rect)
            .corner(Corner::Capsule)
            .padding(8.0)
            .adaptive()
            .show(ctx, |ui| {
                let controls_w = 108.0;
                let drag_rect = rect(
                    bar_rect.min.x + 8.0,
                    bar_rect.min.y,
                    (bar_rect.width() - controls_w - 16.0).max(80.0),
                    bar_rect.height(),
                );
                let drag_resp = ui.interact(ui.make_id("window_drag"), drag_rect, Sense::Press);
                if drag_resp.double_clicked {
                    ui.ctx.toggle_maximize();
                } else if drag_resp.pressed {
                    ui.ctx.drag_window();
                }

                ui.horizontal(|ui| {
                    ui.space(6.0);
                    ui.styled_text(
                        "G-HELPER",
                        TextStyle::new(15.0).weight(Weight::Bold),
                        ROG_RED,
                    );
                    status_pill(ui, "FLOW Z13", ROG_CYAN);

                    ui.separator();

                    let st_bold =
                        TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold);
                    let apu_t = snap
                        .cpu_temp_c
                        .map(|t| format!("{t:.0}°C"))
                        .unwrap_or_else(|| "--°C".into());
                    ui.styled_text(&format!("APU  {apu_t}"), st_bold, ROG_CYAN);

                    ui.separator();

                    let f_cpu = snap
                        .cpu_fan_rpm
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "--".into());
                    let f_gpu = snap
                        .gpu_fan_rpm
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "--".into());
                    ui.caption(&format!("Fans: {f_cpu} / {f_gpu} RPM"));

                    ui.separator();

                    let bat_str = match (snap.battery_percent, snap.battery_rate_w) {
                        (Some(p), Some(w)) => format!("Bat {p}% ({w:+.1}W)"),
                        (Some(p), None) => format!("Bat {p}%"),
                        _ => "AC Power".into(),
                    };
                    let bat_col = if snap.charging {
                        ROG_GREEN
                    } else if snap.battery_percent.unwrap_or(100) <= 20 {
                        ROG_RED
                    } else {
                        ui.surface.text_color()
                    };
                    ui.styled_text(&bat_str, st_bold, bat_col);

                    if let Some(src) = snap.power_source {
                        ui.caption(src.label());
                    }

                    ui.space(4.0);
                    let mode_col = match mode {
                        PerformanceMode::Silent => ROG_GREEN,
                        PerformanceMode::Balanced => ROG_CYAN,
                        PerformanceMode::Turbo => ROG_RED,
                    };
                    status_pill(ui, mode.label(), mode_col);
                });

                // Right-aligned fused liquid window controls inside the unified top bar
                let right_rect = rect(
                    bar_rect.max.x - controls_w - 8.0,
                    bar_rect.min.y + (bar_rect.height() - 32.0) * 0.5,
                    controls_w,
                    32.0,
                );
                ui.row_in_rect("window_controls", right_rect, |ui| {
                    let mut dark = self.ctrl.config.lock().dark_theme;
                    let theme_icon = if dark { Icon::Moon } else { Icon::Sun };
                    let items = [
                        (theme_icon, "Toggle Dark / Light"),
                        (Icon::Minus, "Minimize"),
                        (Icon::Close, "Hide to System Tray"),
                    ];
                    if let Some(idx) =
                        ButtonGroup::new(&items).compact().accent_last(ROG_RED).show(ui)
                    {
                        match idx {
                            0 => {
                                dark = !dark;
                                let mut c = self.ctrl.config.lock();
                                c.dark_theme = dark;
                                let _ = c.save();
                            }
                            1 => ui.ctx.minimize_window(),
                            2 => {
                                ui.ctx.hide_window();
                            }
                            _ => {}
                        }
                    }
                });
            });
    }

    fn draw_resize_handles(&self, ctx: &mut Context) {
        let s = ctx.screen;
        let e = 6.0;
        let c = 14.0;
        let layer = ctx.layer(Id::new("resize_handles"), Order::Tooltip);

        let zones = [
            (
                "nw",
                rect(s.min.x, s.min.y, c, c),
                ResizeDirection::NorthWest,
                Cursor::ResizeNwSe,
            ),
            (
                "ne",
                rect(s.max.x - c, s.min.y, c, c),
                ResizeDirection::NorthEast,
                Cursor::ResizeNeSw,
            ),
            (
                "sw",
                rect(s.min.x, s.max.y - c, c, c),
                ResizeDirection::SouthWest,
                Cursor::ResizeNeSw,
            ),
            (
                "se",
                rect(s.max.x - c, s.max.y - c, c, c),
                ResizeDirection::SouthEast,
                Cursor::ResizeNwSe,
            ),
            (
                "n",
                rect(s.min.x + c, s.min.y, (s.width() - c * 2.0).max(0.0), e),
                ResizeDirection::North,
                Cursor::ResizeVertical,
            ),
            (
                "s",
                rect(
                    s.min.x + c,
                    s.max.y - e,
                    (s.width() - c * 2.0).max(0.0),
                    e,
                ),
                ResizeDirection::South,
                Cursor::ResizeVertical,
            ),
            (
                "w",
                rect(s.min.x, s.min.y + c, e, (s.height() - c * 2.0).max(0.0)),
                ResizeDirection::West,
                Cursor::ResizeHorizontal,
            ),
            (
                "e",
                rect(
                    s.max.x - e,
                    s.min.y + c,
                    e,
                    (s.height() - c * 2.0).max(0.0),
                ),
                ResizeDirection::East,
                Cursor::ResizeHorizontal,
            ),
        ];

        for (tag, zrect, dir, cursor) in zones {
            if !zrect.is_positive() {
                continue;
            }
            let r = ctx.interact(Id::new(("resize", tag)), zrect, s, layer, Sense::Press);
            if r.hovered {
                ctx.cursor = cursor;
            }
            if r.pressed {
                ctx.drag_resize_window(dir);
            }
        }
    }

    fn draw_sidebar(&mut self, ctx: &mut Context, side_rect: Rect) {
        let new_updates = self.ctrl.updates_snapshot.lock().new_updates_count();
        let updates_label = if new_updates > 0 {
            format!("Updates ({new_updates})")
        } else {
            "Updates".to_string()
        };

        #[cfg(test)]
        let acpi_ok = self.ctrl.demo_hw_connected || self.ctrl.acpi.is_connected();
        #[cfg(not(test))]
        let acpi_ok = self.ctrl.acpi.is_connected();
        #[cfg(test)]
        let smu_st = if self.ctrl.demo_hw_connected {
            PawnStatus::Connected
        } else {
            self.ctrl.smu.status()
        };
        #[cfg(not(test))]
        let smu_st = self.ctrl.smu.status();

        Panel::new("sidebar", side_rect)
            .corner(22.0)
            .padding(12.0)
            .show(ctx, |ui| {
                let (model_short, bios_cur) = updates::parse_bios_and_model(
                    &self.ctrl.sys_info.bios_version,
                    &self.ctrl.sys_info.model,
                );
                let sub = if bios_cur.is_empty() {
                    model_short
                } else {
                    format!("{model_short} • {bios_cur}")
                };
                ui.caption(&sub);

                ui.horizontal(|ui| {
                    if self.ctrl.is_admin {
                        status_pill(ui, "ADMIN", ROG_CYAN);
                    }
                    status_pill(
                        ui,
                        if acpi_ok { "ACPI OK" } else { "NO ACPI" },
                        if acpi_ok { ROG_GREEN } else { ROG_AMBER },
                    );
                });
                ui.horizontal(|ui| {
                    status_pill(
                        ui,
                        if smu_st == PawnStatus::Connected {
                            "SMU OK"
                        } else {
                            "SMU OFF"
                        },
                        if smu_st == PawnStatus::Connected {
                            ROG_GREEN
                        } else {
                            ROG_AMBER
                        },
                    );
                });

                ui.space(2.0);
                ui.separator();
                ui.space(2.0);

                let items: [(Icon, &str); 6] = [
                    (Icon::Home, "Control"),
                    (Icon::Sliders, "Fans & Power"),
                    (Icon::Bluetooth, "Controllers"),
                    (Icon::Download, updates_label.as_str()),
                    (Icon::Gear, "Extra"),
                    (Icon::Info, "Logs"),
                ];
                if nav_list(ui, &mut self.tab_idx, &items) {
                    self.on_tab_changed();
                }

                // Bottom utility footer anchored inside the sidebar
                let full = ui.max_rect;
                let footer_h = 54.0;
                if full.height() > 360.0 {
                    let foot = rect(
                        full.min.x,
                        full.max.y - footer_h,
                        full.width(),
                        footer_h,
                    );
                    ui.in_rect("sidebar_footer", foot, |ui| {
                        ui.separator();
                        ui.horizontal(|ui| {
                            if ui
                                .add(Button::new("Hide").small().width(86.0))
                                .on_hover_text(ui, "Minimize to System Tray")
                                .clicked()
                            {
                                ui.ctx.hide_window();
                            }
                            if ui
                                .add(Button::new("Quit").small().tinted(ROG_RED).width(80.0))
                                .clicked()
                            {
                                ui.ctx.host_commands.push(HostCommand::Close);
                                self.ctrl.request_quit();
                            }
                        });
                    });
                }
            });
    }

    fn draw_control_tab(&mut self, ui: &mut Ui) {
        let cfg = self.ctrl.config.lock().clone();
        let disp = self.ctrl.display.lock().clone();
        let bstate = self.ctrl.builtin_display.lock().clone();
        let snap = self.ctrl.sensors.lock().clone();

        // 1. Hero Telemetry Gauges Card
        ui.card(|ui| {
            ui.grid(4, 12.0, |ui, col| match col {
                0 => {
                    let t = snap.cpu_temp_c.unwrap_or(0.0);
                    let lbl = snap
                        .cpu_temp_c
                        .map(|v| format!("{v:.0}°C"))
                        .unwrap_or_else(|| "--".into());
                    let g_col = if t > 85.0 {
                        ROG_RED
                    } else if t > 70.0 {
                        ROG_AMBER
                    } else {
                        ROG_CYAN
                    };
                    ui.add(Gauge::new((t / 95.0).clamp(0.0, 1.0), &lbl).size(68.0).tint(g_col));
                    ui.caption("APU Temp");
                }
                1 => {
                    let rpm = snap.cpu_fan_rpm.unwrap_or(0) as f32;
                    let lbl = snap
                        .cpu_fan_rpm
                        .map(|r| format!("{r}"))
                        .unwrap_or_else(|| "--".into());
                    ui.add(Gauge::new((rpm / 6000.0).clamp(0.0, 1.0), &lbl).size(68.0).tint(ROG_CYAN));
                    ui.caption("CPU Fan RPM");
                }
                2 => {
                    let rpm = snap.gpu_fan_rpm.unwrap_or(0) as f32;
                    let lbl = snap
                        .gpu_fan_rpm
                        .map(|r| format!("{r}"))
                        .unwrap_or_else(|| "--".into());
                    ui.add(Gauge::new((rpm / 6000.0).clamp(0.0, 1.0), &lbl).size(68.0).tint(ROG_RED));
                    ui.caption("GPU Fan RPM");
                }
                _ => {
                    let pct = snap.battery_percent.unwrap_or(100) as f32;
                    let lbl = snap
                        .battery_percent
                        .map(|p| format!("{p}%"))
                        .unwrap_or_else(|| "AC".into());
                    let b_col = if snap.charging {
                        ROG_GREEN
                    } else if pct <= 20.0 {
                        ROG_RED
                    } else {
                        ROG_AMBER
                    };
                    ui.add(Gauge::new((pct / 100.0).clamp(0.0, 1.0), &lbl).size(68.0).tint(b_col));
                    let sub = match (snap.battery_rate_w, snap.power_source) {
                        (Some(w), _) => format!("Battery {w:+.1}W"),
                        (None, Some(src)) => src.label().to_string(),
                        _ => "Battery".into(),
                    };
                    ui.caption(&sub);
                }
            });
        });

        // 2. Performance Mode & Nebula Display Deck
        ui.grid(2, 12.0, |ui, col| {
            if col == 0 {
                section(ui, "Performance Mode", |ui| {
                    let prof = cfg.profile(cfg.active_mode);
                    let mut mode_idx = PerformanceMode::ALL
                        .iter()
                        .position(|&m| m == cfg.active_mode)
                        .unwrap_or(1);
                    let labels: Vec<&str> =
                        PerformanceMode::ALL.iter().map(|m| m.label()).collect();
                    if ui.add(Segmented::new(&mut mode_idx, &labels)).changed() {
                        self.ctrl
                            .set_performance_mode(PerformanceMode::ALL[mode_idx], true);
                    }

                    ui.horizontal(|ui| {
                        if prof.apply_power {
                            status_pill(
                                ui,
                                &format!("{}W / {}W", prof.spl_watts, prof.fppt_watts),
                                ROG_AMBER,
                            );
                        }
                        if prof.apply_fans {
                            status_pill(ui, "+Custom Fans", ROG_CYAN);
                        }
                    });

                    ui.caption(&format!(
                        "Auto: Bat={} • AC={} • USB-C={}",
                        cfg.mode_on_battery.label(),
                        cfg.mode_on_barrel.label(),
                        cfg.mode_on_usbc.label()
                    ));
                });
            } else {
                section(ui, "Nebula Display", |ui| {
                    ui.horizontal(|ui| {
                        if !bstate.internal_active && bstate.has_internal {
                            status_pill(ui, "Built-In OFF", ROG_AMBER);
                        } else if let Some(ref d) = disp {
                            ui.caption(&format!("{}×{} @ {} Hz", d.width, d.height, d.current_hz));
                        } else {
                            ui.caption("Internal panel standby");
                        }
                        if bstate.external_connected {
                            status_pill(
                                ui,
                                &format!("{} Ext", bstate.external_count.max(1)),
                                ROG_CYAN,
                            );
                        } else if bstate.vdd_backend.is_available() {
                            status_pill(ui, bstate.vdd_backend.label(), ROG_GREEN);
                        }
                    });

                    let min_hz = disp
                        .as_ref()
                        .map(|d| d.min_hz())
                        .unwrap_or(cfg.min_refresh_rate);
                    let max_hz = disp
                        .as_ref()
                        .map(|d| d.max_hz())
                        .unwrap_or(cfg.max_refresh_rate);
                    let cur_hz = disp.as_ref().map(|d| d.current_hz).unwrap_or(max_hz);
                    let panel_on = bstate.internal_active;

                    ui.horizontal(|ui| {
                        let auto_btn = if cfg.auto_refresh_rate {
                            Button::new("Auto").small().prominent()
                        } else {
                            Button::new("Auto").small()
                        };
                        if ui.add_enabled(panel_on, |ui| ui.add(auto_btn)).clicked() {
                            let next = !cfg.auto_refresh_rate;
                            {
                                let mut c = self.ctrl.config.lock();
                                c.auto_refresh_rate = next;
                                let _ = c.save();
                            }
                            if next {
                                self.ctrl.apply_auto_for_power_source(false);
                            }
                        }

                        let min_lbl = format!("{min_hz} Hz");
                        let min_active = panel_on && !cfg.auto_refresh_rate && cur_hz == min_hz;
                        let min_btn = if min_active {
                            Button::new(&min_lbl).small().tinted(ROG_CYAN)
                        } else {
                            Button::new(&min_lbl).small()
                        };
                        if ui.add_enabled(panel_on, |ui| ui.add(min_btn)).clicked() {
                            {
                                let mut c = self.ctrl.config.lock();
                                c.auto_refresh_rate = false;
                                let _ = c.save();
                            }
                            self.ctrl.set_refresh_rate(min_hz);
                        }

                        let max_lbl = format!("{max_hz} Hz");
                        let max_active = panel_on && !cfg.auto_refresh_rate && cur_hz == max_hz;
                        let max_btn = if max_active {
                            Button::new(&max_lbl).small().tinted(ROG_CYAN)
                        } else {
                            Button::new(&max_lbl).small()
                        };
                        if ui.add_enabled(panel_on, |ui| ui.add(max_btn)).clicked() {
                            {
                                let mut c = self.ctrl.config.lock();
                                c.auto_refresh_rate = false;
                                let _ = c.save();
                            }
                            self.ctrl.set_refresh_rate(max_hz);
                        }

                        let od_btn = if cfg.overdrive {
                            Button::new("Overdrive").small().tinted(ROG_GREEN)
                        } else {
                            Button::new("Overdrive").small()
                        };
                        if ui
                            .add_enabled(panel_on && self.ctrl.overdrive_supported, |ui| {
                                ui.add(od_btn)
                            })
                            .clicked()
                        {
                            let next = !cfg.overdrive;
                            {
                                let mut c = self.ctrl.config.lock();
                                c.overdrive = next;
                                let _ = c.save();
                            }
                            self.ctrl.acpi.set_overdrive(next);
                        }
                    });

                    ui.separator();

                    // Quick Toggle Button: Shut Off / Turn On Built-In Display (works anytime)
                    ui.horizontal(|ui| {
                        if bstate.can_turn_on_internal() {
                            if ui
                                .add(
                                    Button::new("Turn On Built-In Display")
                                        .icon(Icon::Window)
                                        .small()
                                        .prominent(),
                                )
                                .on_hover_text(
                                    ui,
                                    "Re-enable the internal Flow Z13 Nebula panel (Extend desktop).",
                                )
                                .clicked()
                            {
                                self.ctrl.set_internal_display_enabled(true);
                            }
                        } else {
                            let tip = if bstate.external_connected {
                                "Turn off the built-in Flow Z13 panel while keeping your connected external display/TV active."
                            } else if bstate.vdd_backend.is_available() {
                                "Physically power off the built-in Nebula panel via on-demand Virtual Display (0% idle overhead, dead-man's switch failsafe, zero Modern Standby lockups). Touch screen, press any key, click mouse, Volume, or Power to wake."
                            } else {
                                "Zero-suspend blackout (0% backlight — never triggers Modern Standby). Install Parsec VDD for true physical panel power-off. Touch screen, press any key, Volume, or Power to wake."
                            };
                            if ui
                                .add(
                                    Button::new("Shut Off Built-In Display")
                                        .icon(Icon::Window)
                                        .small()
                                        .tinted(ROG_AMBER),
                                )
                                .on_hover_text(ui, tip)
                                .clicked()
                            {
                                self.ctrl.set_internal_display_enabled(false);
                            }
                            if !bstate.external_connected {
                                if bstate.vdd_backend.is_available() {
                                    ui.caption("Wake: Touch, key, Vol, Power");
                                } else if ui
                                    .add(Button::new("Get Parsec VDD").small())
                                    .on_hover_text(
                                        ui,
                                        "Install the signed Parsec Virtual Display Driver once to enable true physical panel power-off without an external monitor (0% overhead when screen is on).",
                                    )
                                    .clicked()
                                {
                                    let _ = updates::open_download_url(
                                        crate::hardware::display::PARSEC_VDD_DOWNLOAD_URL,
                                    );
                                }
                            }
                        }
                    });
                });
            }
        });

        // 3. Keyboard & Rear Window RGB + Battery Charge Limit Deck
        ui.grid(2, 12.0, |ui, col| {
            if col == 0 {
                section(ui, "Keyboard & Rear Window RGB", |ui| {
                    let mut kb_lvl = cfg.keyboard_brightness.min(3) as usize;
                    if ui
                        .add(Segmented::new(&mut kb_lvl, &["Off", "Low", "Med", "Max"]))
                        .changed()
                    {
                        self.ctrl.set_keyboard_brightness(kb_lvl as u8);
                    }

                    let mut kb_mode = cfg.aura_mode;
                    let mut speed = cfg.aura_speed;
                    let mut c1 = cfg.aura_color1;
                    let mut c2 = cfg.aura_color2;
                    let mut rear_mode = cfg.rear_mode;
                    let mut rc = cfg.rear_color;
                    let mut aura_dirty = false;

                    ui.horizontal(|ui| {
                        ui.caption("Keyboard:");
                        let mut m_idx = AuraMode::ALL
                            .iter()
                            .position(|&m| m == kb_mode)
                            .unwrap_or(0);
                        let m_labels: Vec<&str> =
                            AuraMode::ALL.iter().map(|m| m.label()).collect();
                        if ComboBox::new(&mut m_idx, &m_labels).width(114.0).show(ui) {
                            kb_mode = AuraMode::ALL[m_idx];
                            aura_dirty = true;
                        }

                        let mut s_idx = AuraSpeed::ALL
                            .iter()
                            .position(|&s| s == speed)
                            .unwrap_or(1);
                        let s_labels: Vec<&str> =
                            AuraSpeed::ALL.iter().map(|s| s.label()).collect();
                        if ComboBox::new(&mut s_idx, &s_labels).width(84.0).show(ui) {
                            speed = AuraSpeed::ALL[s_idx];
                            aura_dirty = true;
                        }

                        let mut col1 = rgb_to_color(c1);
                        if ui.color_picker(&mut col1).changed() {
                            c1 = color_to_rgb(col1);
                            aura_dirty = true;
                        }
                        if kb_mode == AuraMode::Breathe {
                            let mut col2 = rgb_to_color(c2);
                            if ui.color_picker(&mut col2).changed() {
                                c2 = color_to_rgb(col2);
                                aura_dirty = true;
                            }
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.caption("Rear Window:");
                        let mut rm_idx = AuraMode::ALL
                            .iter()
                            .position(|&m| m == rear_mode)
                            .unwrap_or(0);
                        let m_labels: Vec<&str> =
                            AuraMode::ALL.iter().map(|m| m.label()).collect();
                        if ComboBox::new(&mut rm_idx, &m_labels).width(114.0).show(ui) {
                            rear_mode = AuraMode::ALL[rm_idx];
                            aura_dirty = true;
                        }

                        let mut rcol = rgb_to_color(rc);
                        if ui.color_picker(&mut rcol).changed() {
                            rc = color_to_rgb(rcol);
                            aura_dirty = true;
                        }
                        if ui.add(Button::new("Sync").small()).clicked() {
                            rear_mode = kb_mode;
                            rc = c1;
                            aura_dirty = true;
                        }
                    });

                    if aura_dirty {
                        {
                            let mut c = self.ctrl.config.lock();
                            c.aura_mode = kb_mode;
                            c.aura_speed = speed;
                            c.aura_color1 = c1;
                            c.aura_color2 = c2;
                            c.rear_mode = rear_mode;
                            c.rear_color = rc;
                            let _ = c.save();
                        }
                        self.ctrl.apply_aura_all();
                    }
                });
            } else {
                section(ui, "Battery Charge Limit", |ui| {
                    let mut limit = cfg.charge_limit;
                    ui.horizontal(|ui| {
                        let effective = if cfg.charge_full_once { 100 } else { limit };
                        status_pill(
                            ui,
                            &format!("Target {effective}%"),
                            if cfg.charge_full_once {
                                ROG_GREEN
                            } else {
                                ROG_CYAN
                            },
                        );
                        let full_btn = if cfg.charge_full_once {
                            Button::new("100% Once: ON").small().tinted(ROG_GREEN)
                        } else {
                            Button::new("Charge to 100% Once").small()
                        };
                        if ui.add(full_btn).clicked() {
                            self.ctrl.toggle_charge_full_once();
                        }
                    });

                    let mut lim_f = limit as f32;
                    let resp = ui.add(Slider::new(&mut lim_f, 40.0..=100.0).step(5.0));
                    if resp.changed() {
                        limit = (lim_f.round() as u8).clamp(40, 100);
                        self.ctrl.config.lock().charge_limit = limit;
                    }
                    if resp.released || (resp.changed() && !resp.held) {
                        self.ctrl.set_charge_limit(limit);
                    }

                    ui.caption("Protects battery health by capping daily charge (auto-restores after a one-time 100% fill).");
                });
            }
        });

        // 4. AI Appliance Mode Card (100% reversible runtime-only AI host optimization)
        let app_st = self.ctrl.appliance_status();
        let app_busy = self.ctrl.appliance_busy.load(Ordering::Relaxed);
        section(ui, "AI Appliance Mode", |ui| {
            ui.horizontal(|ui| {
                if app_st.active {
                    status_pill(
                        ui,
                        if app_st.headless {
                            "Headless ON"
                        } else {
                            "Appliance ON"
                        },
                        if app_st.headless { ROG_AMBER } else { ROG_GREEN },
                    );
                } else {
                    status_pill(ui, "Desktop Mode", ROG_CYAN);
                }
                status_pill(
                    ui,
                    if app_st.tailscale_running {
                        "Tailscale OK"
                    } else {
                        "Tailscale Off"
                    },
                    if app_st.tailscale_running {
                        ROG_GREEN
                    } else {
                        ROG_RED
                    },
                );
                status_pill(
                    ui,
                    &format!(
                        "RAM {:.1}/{:.1} GB Free",
                        app_st.ram_free_gb, app_st.ram_total_gb
                    ),
                    ROG_CYAN,
                );
                status_pill(
                    ui,
                    &format!("Commit {:.1} GB Free", app_st.commit_free_gb),
                    if app_st.commit_free_gb < 6.0 {
                        ROG_AMBER
                    } else {
                        ROG_GREEN
                    },
                );
            });

            ui.horizontal(|ui| {
                if app_st.active {
                    if ui
                        .add_enabled(!app_busy, |ui| {
                            ui.add(
                                Button::new(if app_busy {
                                    "Restoring..."
                                } else {
                                    "Disable & Restore Desktop"
                                })
                                .small()
                                .prominent(),
                            )
                        })
                        .on_hover_text(
                            ui,
                            "Restore prior power settings, restart stopped services, relaunch Explorer if stopped, and wake the built-in display.",
                        )
                        .clicked()
                    {
                        self.ctrl.set_appliance_mode_async(false, false);
                    }
                    if !app_st.headless
                        && ui
                            .add_enabled(!app_busy, |ui| {
                                ui.add(
                                    Button::new("Go Headless (Panel Off)")
                                        .small()
                                        .tinted(ROG_AMBER),
                                )
                            })
                            .on_hover_text(
                                ui,
                                "Also stops explorer.exe (reducing DWM VRAM footprint) and physically powers off the built-in Nebula panel via Parsec VDD.",
                            )
                            .clicked()
                    {
                        self.ctrl.set_appliance_mode_async(true, true);
                    }
                } else {
                    if ui
                        .add_enabled(!app_busy, |ui| {
                            ui.add(
                                Button::new(if app_busy {
                                    "Applying..."
                                } else {
                                    "Enable AI Appliance Mode"
                                })
                                .small()
                                .tinted(ROG_GREEN),
                            )
                        })
                        .on_hover_text(
                            ui,
                            "Runtime-only: stops non-essential RAM/VRAM bloat and background services, sets Best Performance + no idle sleep, while keeping Tailscale, networking, RDP/SSH, and local AI engines untouched.",
                        )
                        .clicked()
                    {
                        self.ctrl.set_appliance_mode_async(true, false);
                    }
                    if ui
                        .add_enabled(!app_busy, |ui| {
                            ui.add(
                                Button::new("Enable Headless (Panel Off)")
                                    .small()
                                    .tinted(ROG_AMBER),
                            )
                        })
                        .on_hover_text(
                            ui,
                            "Enables AI Appliance Mode, stops explorer.exe to reclaim DWM/Shell RAM & VRAM, and physically powers off the Nebula panel via Parsec VDD.",
                        )
                        .clicked()
                    {
                        self.ctrl.set_appliance_mode_async(true, true);
                    }
                }

                let mut api_on = cfg.appliance_api_enabled;
                let api_lbl = format!("Tailnet API (:{} )", cfg.appliance_api_port)
                    .replace(" )", ")");
                if ui
                    .add(Toggle::new(&mut api_on).label(&api_lbl))
                    .on_hover_text(
                        ui,
                        "Exposes GET /sm-api/appliance/status and POST /sm-api/appliance/mode strictly to localhost and Tailscale (100.64.0.0/10).",
                    )
                    .changed()
                {
                    self.ctrl.set_appliance_api_enabled(api_on);
                }
            });

            if app_st.active {
                ui.caption(&format!(
                    "Runtime-only active • Stopped {} service(s) & {} background app(s) • Reboot always restores desktop",
                    app_st.stopped_services.len(),
                    app_st.stopped_processes.len()
                ));
            } else {
                ui.caption("Reversible headless/network AI host preset — frees desktop RAM & VRAM while preserving Tailscale, RDP/SSH, and local AI engines.");
            }
        });
    }

    fn draw_fans_power_tab(&mut self, ui: &mut Ui) {
        let mode = self.ctrl.config.lock().active_mode;
        let snap = self.ctrl.sensors.lock().clone();
        let clamp_grid = self.ctrl.config.lock().clamp_fan_grid;

        // Profile Switcher Bar
        ui.card(|ui| {
            ui.horizontal(|ui| {
                ui.strong("Editing Profile:");
                let mut m_idx = PerformanceMode::ALL
                    .iter()
                    .position(|&m| m == mode)
                    .unwrap_or(1);
                let labels: Vec<&str> = PerformanceMode::ALL.iter().map(|m| m.label()).collect();
                if ui.add(Segmented::new(&mut m_idx, &labels)).changed() {
                    self.ctrl
                        .set_performance_mode(PerformanceMode::ALL[m_idx], false);
                }
            });
        });

        // 1. APU Power Limits + Ryzen AI Max SMU side-by-side
        ui.grid(2, 12.0, |ui, col| {
            if col == 0 {
                section(ui, "APU Power Limits (5–93W)", |ui| {
                    let mut prof = self.ctrl.config.lock().profile(mode).clone();
                    let mut changed = false;

                    ui.horizontal(|ui| {
                        if ui
                            .add(Toggle::new(&mut prof.apply_power).label("Auto-Apply"))
                            .changed()
                        {
                            changed = true;
                        }
                        if ui.add(Button::new("Apply Now").small().prominent()).clicked() {
                            prof.apply_power = true;
                            changed = true;
                        }
                    });

                    if labeled_slider_u32(
                        ui,
                        "SPL (Sustained)",
                        &mut prof.spl_watts,
                        MIN_WATTS..=MAX_WATTS_GZ302E,
                        "W",
                    )
                    .changed()
                    {
                        if prof.sppt_watts < prof.spl_watts {
                            prof.sppt_watts = prof.spl_watts;
                        }
                        if prof.fppt_watts < prof.sppt_watts {
                            prof.fppt_watts = prof.sppt_watts;
                        }
                        changed = true;
                    }
                    if labeled_slider_u32(
                        ui,
                        "sPPT (2 min)",
                        &mut prof.sppt_watts,
                        MIN_WATTS..=MAX_WATTS_GZ302E,
                        "W",
                    )
                    .changed()
                    {
                        if prof.fppt_watts < prof.sppt_watts {
                            prof.fppt_watts = prof.sppt_watts;
                        }
                        changed = true;
                    }
                    if labeled_slider_u32(
                        ui,
                        "fPPT (Fast)",
                        &mut prof.fppt_watts,
                        MIN_WATTS..=MAX_WATTS_GZ302E,
                        "W",
                    )
                    .changed()
                    {
                        changed = true;
                    }

                    ui.horizontal(|ui| {
                        ui.caption("CPU Boost:");
                        let mut b_idx = CPU_BOOST_MODES
                            .iter()
                            .position(|&(id, _, _)| id == prof.cpu_boost)
                            .unwrap_or(2);
                        let b_labels: Vec<&str> =
                            CPU_BOOST_MODES.iter().map(|&(_, lbl, _)| lbl).collect();
                        if ComboBox::new(&mut b_idx, &b_labels).width(190.0).show(ui) {
                            let id = CPU_BOOST_MODES[b_idx].0;
                            prof.cpu_boost = id;
                            power::set_cpu_boost(id);
                            changed = true;
                        }
                    });

                    if changed {
                        {
                            let mut c = self.ctrl.config.lock();
                            *c.profile_mut(mode) = prof.clone();
                            self.config_dirty_since.get_or_insert_with(Instant::now);
                            if !ui.ctx.input.down {
                                let _ = c.save();
                                self.config_dirty_since = None;
                            }
                        }
                        if prof.apply_power && !ui.ctx.input.down {
                            self.ctrl.apply_power_limits_for(mode);
                        }
                    }
                });
            } else {
                section(ui, "Ryzen AI Max SMU (PawnIO)", |ui| {
                    #[cfg(test)]
                    let smu_status = if self.ctrl.demo_hw_connected {
                        PawnStatus::Connected
                    } else {
                        self.ctrl.smu.status()
                    };
                    #[cfg(not(test))]
                    let smu_status = self.ctrl.smu.status();
                    let mut prof = self.ctrl.config.lock().profile(mode).clone();
                    let mut smu_cfg_dirty = false;

                    ui.horizontal(|ui| {
                        status_pill(
                            ui,
                            smu_status.label(),
                            if smu_status == PawnStatus::Connected {
                                ROG_GREEN
                            } else {
                                ROG_AMBER
                            },
                        );
                        if ui
                            .add(Toggle::new(&mut prof.apply_smu).label("Auto-Apply"))
                            .changed()
                        {
                            smu_cfg_dirty = true;
                        }
                    });

                    if let Some(info) = self.ctrl.smu.info_summary() {
                        ui.caption(&info);
                    }

                    if labeled_slider_i32(
                        ui,
                        "CPU Curve Optimizer",
                        &mut prof.cpu_undervolt,
                        -40..=0,
                        "steps",
                    )
                    .changed()
                    {
                        smu_cfg_dirty = true;
                    }
                    if labeled_slider_i32(
                        ui,
                        "iGPU Curve Optimizer",
                        &mut prof.igpu_undervolt,
                        -30..=0,
                        "steps",
                    )
                    .changed()
                    {
                        smu_cfg_dirty = true;
                    }
                    if labeled_slider_u32(
                        ui,
                        "CPU Temp Limit",
                        &mut prof.cpu_temp_limit,
                        75..=96,
                        "°C",
                    )
                    .changed()
                    {
                        smu_cfg_dirty = true;
                    }

                    if smu_cfg_dirty {
                        let mut c = self.ctrl.config.lock();
                        *c.profile_mut(mode) = prof;
                        self.config_dirty_since.get_or_insert_with(Instant::now);
                        if !ui.ctx.input.down {
                            let _ = c.save();
                            self.config_dirty_since = None;
                        }
                    }

                    ui.horizontal(|ui| {
                        if ui.add(Button::new("Apply SMU").small().prominent()).clicked() {
                            self.smu_feedback = self.ctrl.apply_smu_for(mode);
                        }
                        if ui.add(Button::new("PM Table").small()).clicked() {
                            match self.ctrl.read_smu_pm_table() {
                                Some(r) => {
                                    self.smu_feedback = format!(
                                        "SPL {:.1}W | sPPT {:.1}W | fPPT {:.1}W | Tctl {:.0}°C",
                                        r.stapm_w, r.slow_w, r.fast_w, r.tctl_temp_c
                                    );
                                }
                                None => {
                                    self.smu_feedback =
                                        "Could not read PM table (requires PawnIO + Admin)".into();
                                }
                            }
                        }
                        if smu_status != PawnStatus::Connected
                            && ui.add(Button::new("Retry").small()).clicked()
                        {
                            self.ctrl.smu.try_connect();
                        }
                    });

                    if !self.smu_feedback.is_empty() {
                        ui.styled_text(
                            &self.smu_feedback,
                            TextStyle::new(ui.ctx.theme.caption_size),
                            ROG_CYAN,
                        );
                    }
                });
            }
        });

        // 2. Interactive Dual BIOS Fan Curves (CPU + GPU Arc Flow Fans)
        section(ui, "BIOS Fan Curves", |ui| {
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut fan_changed = false;

            ui.horizontal(|ui| {
                if ui
                    .add(Toggle::new(&mut prof.apply_fans).label("Apply Custom"))
                    .changed()
                {
                    fan_changed = true;
                }
                if ui.add(Button::new("Factory Defaults").small()).clicked() {
                    self.ctrl.load_factory_fan_curves(mode);
                    ui.ctx.toast(
                        Some(Icon::Check),
                        format!("Restored factory fans for {}", mode.label()),
                    );
                    return;
                }

                ui.caption("Hysteresis Up:");
                if drag_u8(ui, &mut prof.hysteresis_up, 1..=15) {
                    fan_changed = true;
                }
                ui.caption("Down:");
                if drag_u8(ui, &mut prof.hysteresis_down, 1..=15) {
                    fan_changed = true;
                }
                let mut clamp = clamp_grid;
                if ui.add(Checkbox::new(&mut clamp, "Clamp Grid")).changed() {
                    let mut c = self.ctrl.config.lock();
                    c.clamp_fan_grid = clamp;
                    let _ = c.save();
                }
            });

            if fan_curve_editor(
                ui,
                "cpu_fan_chart",
                "CPU / APU Fan",
                &mut prof.cpu_fan,
                ROG_CYAN,
                snap.cpu_temp_c,
                snap.cpu_fan_rpm,
                clamp_grid,
            ) {
                fan_changed = true;
            }

            if fan_curve_editor(
                ui,
                "gpu_fan_chart",
                "Secondary / iGPU Fan",
                &mut prof.gpu_fan,
                ROG_RED,
                snap.gpu_temp_c.or(snap.cpu_temp_c),
                snap.gpu_fan_rpm,
                clamp_grid,
            ) {
                fan_changed = true;
            }

            if fan_changed {
                {
                    let mut c = self.ctrl.config.lock();
                    *c.profile_mut(mode) = prof.clone();
                    self.config_dirty_since.get_or_insert_with(Instant::now);
                    if !ui.ctx.input.down {
                        let _ = c.save();
                        self.config_dirty_since = None;
                    }
                }
                if prof.apply_fans && !ui.ctx.input.down {
                    self.ctrl.apply_fan_curves_for(mode);
                }
            }
        });
    }

    fn draw_controllers_tab(&mut self, ui: &mut Ui) {
        let roster = self.ctrl.controller_roster.lock().clone();
        let busy = self.ctrl.controller_busy.load(Ordering::Relaxed);
        let mut cfg = self.ctrl.config.lock().clone();
        cfg.visible_controller_slots = cfg.visible_controller_slots.clamp(2, MAX_TOTAL_CONTROLLERS);
        let mut dirty = false;

        let effective_slots = cfg
            .visible_controller_slots
            .max(roster.total_count())
            .clamp(2, MAX_TOTAL_CONTROLLERS);

        section(ui, "Controller Roster", |ui| {
            let total = roster.total_count();
            let bt = roster.bt_count();
            let usb = roster.usb_count();

            ui.horizontal(|ui| {
                status_pill(
                    ui,
                    &format!("{total}/{MAX_TOTAL_CONTROLLERS} Active"),
                    ROG_CYAN,
                );
                status_pill(
                    ui,
                    &format!("BT {bt}/{MAX_BT_CONTROLLERS}"),
                    if bt >= MAX_BT_CONTROLLERS {
                        ROG_AMBER
                    } else {
                        ROG_CYAN
                    },
                );
                status_pill(ui, &format!("USB {usb}"), ROG_GREEN);
            });

            if bt >= MAX_BT_CONTROLLERS || roster.bt_overflow_dropped > 0 {
                ui.styled_text(
                    &format!("Bluetooth limit ({MAX_BT_CONTROLLERS}/{MAX_BT_CONTROLLERS}) reached — plug additional controllers via USB."),
                    TextStyle::new(ui.ctx.theme.caption_size),
                    ROG_AMBER,
                );
            }

            ui.horizontal(|ui| {
                let mut slots_i32 = effective_slots as i32;
                let min_slots = 2.max(roster.total_count()) as i32;
                ui.caption("Visible Slots:");
                if ui
                    .add(Stepper::new(
                        &mut slots_i32,
                        min_slots..=MAX_TOTAL_CONTROLLERS as i32,
                    ))
                    .changed()
                {
                    cfg.visible_controller_slots = slots_i32 as usize;
                    dirty = true;
                }

                if total > 0
                    && ui
                        .prominent_button("Test All Rumble")
                        .on_hover_text(
                            ui,
                            "Fires native haptic/rumble pulses across all connected controllers.",
                        )
                        .clicked()
                {
                    self.ctrl.test_all_controllers_rumble_async();
                }

                if total > 0
                    && ui
                        .add_enabled(!busy, |ui| ui.button("Disconnect All"))
                        .clicked()
                {
                    self.ctrl.disconnect_all_controllers_async();
                }
            });

            let ctrl_fb = self.ctrl.controller_feedback.lock().clone();
            if !ctrl_fb.is_empty() {
                ui.styled_text(
                    &ctrl_fb,
                    TextStyle::new(ui.ctx.theme.caption_size),
                    ROG_CYAN,
                );
            }
        });

        let pairs = effective_slots.div_ceil(2);
        for row in 0..pairs {
            ui.grid(2, 12.0, |ui, col| {
                let slot_num = row * 2 + col + 1;
                if slot_num > effective_slots {
                    return;
                }
                let dev = roster.devices.iter().find(|d| d.slot_index == slot_num);
                ui.card(|ui| {
                    ui.horizontal(|ui| {
                        ui.strong(&format!("#{slot_num}"));
                        if let Some(d) = dev {
                            let kind_col = match d.kind {
                                ControllerKind::DualSense | ControllerKind::DualSenseEdge => {
                                    ROG_CYAN
                                }
                                ControllerKind::Xbox => ROG_GREEN,
                                _ => ui.surface.text_color(),
                            };
                            ui.styled_text(
                                &d.name,
                                TextStyle::new(ui.ctx.theme.body_size).weight(Weight::Semibold),
                                kind_col,
                            );
                            let tr_col = match d.transport {
                                ControllerTransport::Bluetooth => ROG_CYAN,
                                ControllerTransport::Usb => ROG_GREEN,
                            };
                            status_pill(ui, d.transport.label(), tr_col);
                        } else {
                            let hint = if slot_num == MAX_TOTAL_CONTROLLERS
                                && roster.bt_count() >= MAX_BT_CONTROLLERS
                            {
                                "Empty (USB Only — BT 7/7)"
                            } else {
                                "Empty Slot (BT or USB)"
                            };
                            ui.caption(hint);
                        }
                    });
                    if let Some(d) = dev {
                        ui.caption(&format!(
                            "{} • {:04X}:{:04X}",
                            d.kind.badge(),
                            d.vid,
                            d.pid
                        ));
                        ui.horizontal(|ui| {
                            if haptics::supports_haptics(d.kind)
                                && ui
                                    .add(Button::new("Rumble").small())
                                    .on_hover_text(ui, haptics::haptics_tooltip(d.kind))
                                    .clicked()
                            {
                                self.ctrl.test_controller_rumble_slot_async(slot_num);
                            }
                            if ui
                                .add_enabled(!busy, |ui| {
                                    ui.add(Button::new("Disconnect").small().tinted(ROG_RED))
                                })
                                .on_hover_text(
                                    ui,
                                    "Ends this controller's Windows Bluetooth link without unpairing.",
                                )
                                .clicked()
                            {
                                self.ctrl.disconnect_controller_slot_async(slot_num);
                            }
                        });
                    }
                });
            });
        }

        if dirty {
            let mut lock = self.ctrl.config.lock();
            *lock = cfg;
            self.config_dirty_since.get_or_insert_with(Instant::now);
            if !ui.ctx.input.down {
                let _ = lock.save();
                self.config_dirty_since = None;
            }
        }
    }

    fn draw_update_row(ui: &mut Ui, item: &HardwareUpdateItem) {
        let (dot, col) = match item.status {
            UpdateStatus::UpdateAvailable => ("●", ROG_RED),
            UpdateStatus::UpToDate => ("•", ROG_GREEN),
            UpdateStatus::NotInstalled | UpdateStatus::Hidden => {
                ("○", ui.surface.secondary_color())
            }
        };

        ui.horizontal(|ui| {
            ui.styled_text(dot, TextStyle::new(13.0).weight(Weight::Bold), col);
            let title_st = if item.status == UpdateStatus::UpdateAvailable {
                TextStyle::new(ui.ctx.theme.body_size).weight(Weight::Semibold)
            } else {
                TextStyle::new(ui.ctx.theme.body_size)
            };
            ui.styled_text(&item.title, title_st, ui.surface.text_color())
                .on_hover_text(ui, &item.tip);

            if !item.date.is_empty() {
                ui.caption(&item.date);
            }

            let ver_text = if item.version.is_empty() {
                "Download"
            } else {
                item.version.as_str()
            };
            if ui
                .add_enabled(!item.download_url.is_empty(), |ui| {
                    ui.add(Button::new(ver_text).small().plain())
                })
                .on_hover_text(ui, &format!("{}\nClick to open ASUS download link", item.tip))
                .clicked()
            {
                updates::open_download_url(&item.download_url);
            }
        });
    }

    fn draw_collapsible_subheading(
        ui: &mut Ui,
        id_key: &str,
        title: &str,
        count: usize,
        new_count: usize,
        accent: Color,
        default_open: bool,
        state: &mut HashMap<String, bool>,
    ) -> bool {
        let mut open = *state.entry(id_key.to_string()).or_insert(default_open);
        let id = ui.make_id(("upd_sub", id_key));
        let w = ui.available_width();
        let rect = ui.allocate(vec2(w, 28.0));
        let resp = ui.interact(id, rect, Sense::Click);
        if resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        if resp.clicked {
            open = !open;
            state.insert(id_key.to_string(), open);
        }

        let t = ui.ctx.animate_bool(id.with("arrow"), open, Tuning::SNAP);
        let hov = ui.ctx.animate_bool(id.with("hov"), resp.hovered, Tuning::SNAP);

        let title_layout = ui.layout_text(
            &format!("{title} ({count})"),
            &TextStyle::new(ui.ctx.theme.body_size).weight(Weight::Semibold),
        );
        let badge_layout = (new_count > 0).then(|| {
            ui.layout_text(
                &format!("{new_count} new"),
                &TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold),
            )
        });
        let bg = ui.surface.fill_color();
        let arrow_col = if resp.hovered {
            accent
        } else {
            ui.surface.text_color()
        };

        let mut p = ui.painter();
        p.fill(rect, 8.0, bg.fade(hov * 0.8));

        let m = vec2(rect.max.x - 14.0, rect.center().y);
        let a = -t * (TAU / 4.0);
        let rot = |v: Vec2| vec2(v.x * a.cos() - v.y * a.sin(), v.x * a.sin() + v.y * a.cos());
        p.line(
            m + rot(vec2(2.6, -5.0)),
            m + rot(vec2(-2.6, 0.0)),
            2.0,
            arrow_col,
        );
        p.line(
            m + rot(vec2(-2.6, 0.0)),
            m + rot(vec2(2.6, 5.0)),
            2.0,
            arrow_col,
        );

        let text_pos = vec2(rect.min.x + 6.0, rect.center().y - title_layout.size.y * 0.5);
        p.text(text_pos, &title_layout, accent);
        if let Some(ref b) = badge_layout {
            p.text(
                vec2(
                    text_pos.x + title_layout.size.x + 10.0,
                    rect.center().y - b.size.y * 0.5,
                ),
                b,
                ROG_RED,
            );
        }
        open
    }

    fn draw_updates_tab(&mut self, ui: &mut Ui) {
        let snap = self.ctrl.updates_snapshot.lock().clone();
        let loading = self.ctrl.updates_loading.load(Ordering::Relaxed);
        let new_count = snap.new_updates_count();

        let visible_bios: Vec<&HardwareUpdateItem> = snap
            .bios_items
            .iter()
            .filter(|u| {
                u.status != UpdateStatus::Hidden
                    && (!self.updates_only_new || u.status == UpdateStatus::UpdateAvailable)
            })
            .collect();

        let mut driver_groups: Vec<(String, Vec<&HardwareUpdateItem>)> = Vec::new();
        for item in &snap.driver_items {
            if item.status == UpdateStatus::Hidden {
                continue;
            }
            if self.updates_only_new && item.status != UpdateStatus::UpdateAvailable {
                continue;
            }
            if let Some((_, list)) = driver_groups.iter_mut().find(|(c, _)| c == &item.category) {
                list.push(item);
            } else {
                driver_groups.push((item.category.clone(), vec![item]));
            }
        }

        section(ui, "BIOS & Driver Updates", |ui| {
            ui.horizontal(|ui| {
                let model = if snap.model_short.is_empty() {
                    self.ctrl.sys_info.model.as_str()
                } else {
                    snap.model_short.as_str()
                };
                let bios = if snap.bios_current.is_empty() {
                    self.ctrl.sys_info.bios_version.as_str()
                } else {
                    snap.bios_current.as_str()
                };
                ui.caption(&format!("{model} • BIOS {bios}"));

                if loading {
                    status_pill(ui, "Checking...", ROG_CYAN);
                } else if new_count > 0 {
                    status_pill(ui, &format!("{new_count} New"), ROG_RED);
                } else if snap.loaded {
                    status_pill(ui, "Up to Date", ROG_GREEN);
                }
            });

            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!loading, |ui| {
                        ui.add(Button::new("Refresh").small().prominent())
                    })
                    .clicked()
                {
                    self.ctrl.refresh_updates_async(true);
                }
                ui.add(Checkbox::new(
                    &mut self.updates_only_new,
                    "Only Show Available",
                ));
            });

            ui.horizontal(|ui| {
                status_pill(ui, "● New", ROG_RED);
                status_pill(ui, "• Up to date", ROG_GREEN);
                ui.caption("○ Unknown");
                ui.space(8.0);
                if ui.add(Button::new("Expand All").small()).clicked() {
                    self.update_section_open.insert("__bios__".into(), true);
                    for (cat, _) in &driver_groups {
                        self.update_section_open.insert(cat.clone(), true);
                    }
                }
                if ui.add(Button::new("Collapse All").small()).clicked() {
                    self.update_section_open.insert("__bios__".into(), false);
                    for (cat, _) in &driver_groups {
                        self.update_section_open.insert(cat.clone(), false);
                    }
                }
            });

            if let Some(ref err) = snap.last_error {
                ui.styled_text(err, TextStyle::new(ui.ctx.theme.caption_size), ROG_AMBER);
            }
        });

        ui.card(|ui| {
            let bios_new = visible_bios
                .iter()
                .filter(|u| u.status == UpdateStatus::UpdateAvailable)
                .count();
            let text_col = ui.surface.text_color();
            let bios_open = Self::draw_collapsible_subheading(
                ui,
                "__bios__",
                "BIOS & Firmware",
                visible_bios.len(),
                bios_new,
                text_col,
                bios_new > 0 || !snap.loaded,
                &mut self.update_section_open,
            );
            if bios_open {
                if loading && !snap.loaded {
                    ui.caption("Loading BIOS releases from ASUS...");
                } else if visible_bios.is_empty() {
                    ui.caption(if self.updates_only_new {
                        "BIOS & firmware are up to date."
                    } else {
                        "No BIOS packages returned for this model."
                    });
                } else {
                    for item in visible_bios {
                        Self::draw_update_row(ui, item);
                    }
                }
            }
        });

        section(ui, "Drivers & Software", |ui| {
            if loading && !snap.loaded {
                ui.caption(
                    "Scanning installed Windows PnP drivers, registry & vendor directories...",
                );
            } else if driver_groups.is_empty() {
                ui.caption(if self.updates_only_new {
                    "All detected drivers are up to date."
                } else {
                    "No driver packages returned for this model."
                });
            } else {
                for (cat, items) in driver_groups {
                    let cat_new = items
                        .iter()
                        .filter(|u| u.status == UpdateStatus::UpdateAvailable)
                        .count();
                    let open = Self::draw_collapsible_subheading(
                        ui,
                        &cat,
                        &cat,
                        items.len(),
                        cat_new,
                        ROG_CYAN,
                        cat_new > 0,
                        &mut self.update_section_open,
                    );
                    if open {
                        for item in items {
                            Self::draw_update_row(ui, item);
                        }
                    }
                }
            }
        });
    }

    fn draw_extra_tab(&mut self, ui: &mut Ui) {
        let mut cfg = self.ctrl.config.lock().clone();
        let mut dirty = false;

        ui.grid(2, 12.0, |ui, col| {
            if col == 0 {
                section(ui, "Glass, Transparency & Backdrop", |ui| {
                    let mut dark_idx = if cfg.dark_theme { 0 } else { 1 };
                    if ui
                        .add(Segmented::new(&mut dark_idx, &["Dark", "Light"]))
                        .changed()
                    {
                        cfg.dark_theme = dark_idx == 0;
                        dirty = true;
                    }

                    ui.caption("OS Window Transparency:");
                    let mut os_idx = OsBackdropMode::ALL
                        .iter()
                        .position(|&m| m == cfg.glass_os_backdrop)
                        .unwrap_or(0);
                    let os_labels: Vec<&str> =
                        OsBackdropMode::ALL.iter().map(|m| m.label()).collect();
                    if ui.add(Segmented::new(&mut os_idx, &os_labels)).changed() {
                        cfg.glass_os_backdrop = OsBackdropMode::ALL[os_idx];
                        dirty = true;
                    }

                    ui.caption("Imposed Glassy Backdrop:");
                    ui.horizontal(|ui| {
                        for (i, b) in BACKDROPS.iter().enumerate() {
                            let active = cfg.glass_backdrop_opacity >= 0.01
                                && cfg.glass_backdrop_image.trim().is_empty()
                                && cfg.glass_backdrop == i;
                            let btn = if active {
                                Button::new(b.name).small().prominent()
                            } else {
                                Button::new(b.name).small()
                            };
                            if ui.add(btn).clicked() {
                                cfg.glass_backdrop = i;
                                cfg.glass_backdrop_image.clear();
                                cfg.dark_theme = b.dark;
                                if cfg.glass_backdrop_opacity < 0.05 {
                                    cfg.glass_backdrop_opacity = 0.55;
                                }
                                dirty = true;
                            }
                        }
                    });

                    ui.horizontal(|ui| {
                        let none_active = cfg.glass_backdrop_opacity < 0.01;
                        let none_btn = if none_active {
                            Button::new("None").small().prominent()
                        } else {
                            Button::new("None").small()
                        };
                        if ui.add(none_btn).clicked() {
                            cfg.glass_backdrop_opacity = 0.0;
                            dirty = true;
                        }
                        if ui
                            .add(Button::new("Custom Image...").icon(Icon::Photo).small())
                            .clicked()
                        {
                            if let Some(chosen) = pick_backdrop_image_dialog() {
                                cfg.glass_backdrop_image = chosen;
                                if cfg.glass_backdrop_opacity < 0.05 {
                                    cfg.glass_backdrop_opacity = 0.55;
                                }
                                dirty = true;
                            }
                        }
                        if !cfg.glass_backdrop_image.trim().is_empty() {
                            let name = std::path::Path::new(&cfg.glass_backdrop_image)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("image");
                            ui.caption(name);
                            if ui.add(Button::new("Clear").small()).clicked() {
                                cfg.glass_backdrop_image.clear();
                                dirty = true;
                            }
                        }
                    });
                    if !self.custom_backdrop_err.is_empty() {
                        ui.styled_text(
                            &self.custom_backdrop_err,
                            TextStyle::new(ui.ctx.theme.caption_size),
                            ROG_AMBER,
                        );
                    }

                    let mut bg_pct = cfg.glass_backdrop_opacity * 100.0;
                    if labeled_slider_f32(
                        ui,
                        "Backdrop Opacity",
                        &mut bg_pct,
                        0.0..=100.0,
                        "%",
                        0,
                    )
                    .changed()
                    {
                        cfg.glass_backdrop_opacity = (bg_pct / 100.0).clamp(0.0, 1.0);
                        dirty = true;
                    }

                    let mut veil_pct = cfg.glass_shell_opacity * 100.0;
                    if labeled_slider_f32(ui, "Shell Veil", &mut veil_pct, 0.0..=100.0, "%", 0)
                        .changed()
                    {
                        cfg.glass_shell_opacity = (veil_pct / 100.0).clamp(0.0, 1.0);
                        dirty = true;
                    }

                    let mut card_pct = cfg.glass_card_opacity * 100.0;
                    if labeled_slider_f32(ui, "Card Opacity", &mut card_pct, 10.0..=100.0, "%", 0)
                        .changed()
                    {
                        cfg.glass_card_opacity = (card_pct / 100.0).clamp(0.10, 1.0);
                        dirty = true;
                    }

                    let mut tint_pct = cfg.glass_tint * 100.0;
                    if labeled_slider_f32(ui, "Glass Frost", &mut tint_pct, 0.0..=100.0, "%", 0)
                        .changed()
                    {
                        cfg.glass_tint = (tint_pct / 100.0).clamp(0.0, 1.0);
                        dirty = true;
                    }

                    let mut liq_pct = cfg.glass_liquidity * 100.0;
                    if labeled_slider_f32(ui, "Liquidity", &mut liq_pct, 0.0..=100.0, "%", 0)
                        .changed()
                    {
                        cfg.glass_liquidity = (liq_pct / 100.0).clamp(0.0, 1.0);
                        dirty = true;
                    }

                    if ui
                        .add(Toggle::new(&mut cfg.glass_liquid_cards).label("Liquid Glass Cards"))
                        .changed()
                    {
                        dirty = true;
                    }
                    if ui
                        .add(
                            Toggle::new(&mut cfg.glass_desktop_lens)
                                .label("Live Desktop Lensing"),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.caption(
                        "Refracts the real desktop behind transparent glass (excludes window from OS capture).",
                    );

                    if ui
                        .add(
                            Toggle::new(&mut cfg.glass_reduce_transparency)
                                .label("Reduce Transparency"),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    if ui
                        .add(Toggle::new(&mut cfg.glass_reduce_motion).label("Reduce Motion"))
                        .changed()
                    {
                        dirty = true;
                    }
                });
            } else {
                section(ui, "Flow Z13 Hardware & Startup", |ui| {
                    // Unified VRAM Allocation
                    let vram = self.ctrl.vram.lock().clone();
                    if let Some(v) = vram {
                        ui.horizontal(|ui| {
                            ui.caption("Unified VRAM:");
                            let mut v_idx = v
                                .options
                                .iter()
                                .position(|(raw, _)| *raw == v.current_raw)
                                .unwrap_or(0);
                            let v_labels: Vec<&str> =
                                v.options.iter().map(|(_, s)| s.as_str()).collect();
                            if ComboBox::new(&mut v_idx, &v_labels).width(140.0).show(ui) {
                                let raw = v.options[v_idx].0;
                                if self.ctrl.set_vram_allocation(raw) {
                                    ui.ctx.toast(
                                        Some(Icon::Info),
                                        "VRAM updated — reboot to apply",
                                    );
                                }
                            }
                        });
                    } else {
                        ui.caption("Unified VRAM: ACPI unavailable");
                    }

                    // Side Button Action
                    ui.horizontal(|ui| {
                        ui.caption("Z13 Side Button:");
                        let mut sb_idx = SideButtonAction::ALL
                            .iter()
                            .position(|&a| a == cfg.side_button_action)
                            .unwrap_or(0);
                        let sb_labels: Vec<&str> = SideButtonAction::ALL
                            .iter()
                            .map(|a| a.label())
                            .collect();
                        if ComboBox::new(&mut sb_idx, &sb_labels).width(185.0).show(ui) {
                            cfg.side_button_action = SideButtonAction::ALL[sb_idx];
                            dirty = true;
                        }
                    });

                    // Auto Power Source Modes
                    let mode_labels: Vec<&str> =
                        PerformanceMode::ALL.iter().map(|m| m.label()).collect();
                    ui.horizontal(|ui| {
                        ui.caption("On Battery:");
                        let mut i = PerformanceMode::ALL
                            .iter()
                            .position(|&m| m == cfg.mode_on_battery)
                            .unwrap_or(0);
                        if ComboBox::new(&mut i, &mode_labels).width(108.0).show(ui) {
                            cfg.mode_on_battery = PerformanceMode::ALL[i];
                            dirty = true;
                        }
                        ui.caption("AC:");
                        let mut j = PerformanceMode::ALL
                            .iter()
                            .position(|&m| m == cfg.mode_on_barrel)
                            .unwrap_or(1);
                        if ComboBox::new(&mut j, &mode_labels).width(108.0).show(ui) {
                            cfg.mode_on_barrel = PerformanceMode::ALL[j];
                            dirty = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui
                            .add(Checkbox::new(
                                &mut cfg.separate_usbc_profile,
                                "Separate USB-C PD:",
                            ))
                            .changed()
                        {
                            dirty = true;
                        }
                        if cfg.separate_usbc_profile {
                            let mut k = PerformanceMode::ALL
                                .iter()
                                .position(|&m| m == cfg.mode_on_usbc)
                                .unwrap_or(1);
                            if ComboBox::new(&mut k, &mode_labels).width(108.0).show(ui) {
                                cfg.mode_on_usbc = PerformanceMode::ALL[k];
                                dirty = true;
                            }
                        }
                    });

                    ui.separator();

                    // Z13 Chassis Toggles
                    ui.horizontal(|ui| {
                        if ui.add(Checkbox::new(&mut cfg.fn_lock, "Fn-Lock")).changed() {
                            self.ctrl.acpi.set_fn_lock(cfg.fn_lock);
                            dirty = true;
                        }
                        if ui
                            .add(Checkbox::new(&mut cfg.boot_sound, "Boot Sound"))
                            .changed()
                        {
                            self.ctrl.acpi.set_boot_sound(cfg.boot_sound);
                            dirty = true;
                        }
                        if ui
                            .add(Checkbox::new(&mut cfg.status_led, "Status LED"))
                            .changed()
                        {
                            self.ctrl.acpi.set_status_led(cfg.status_led);
                            dirty = true;
                        }
                    });

                    // Aura Power States
                    let mut ap_dirty = false;
                    ui.caption("Aura Power States (Awake / Boot / Sleep / Off):");
                    ui.horizontal(|ui| {
                        ui.caption("KB:");
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.keyboard_awake, "Awake")).changed();
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.keyboard_boot, "Boot")).changed();
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.keyboard_sleep, "Sleep")).changed();
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.keyboard_shutdown, "Off")).changed();
                    });
                    ui.horizontal(|ui| {
                        ui.caption("Rear:");
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.rear_awake, "Awake")).changed();
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.rear_boot, "Boot")).changed();
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.rear_sleep, "Sleep")).changed();
                        ap_dirty |= ui.add(Checkbox::new(&mut cfg.aura_power.rear_shutdown, "Off")).changed();
                    });
                    if ap_dirty {
                        hid::apply_aura_power(&cfg.aura_power);
                        dirty = true;
                    }

                    ui.separator();

                    SettingsRow::new("Disable PCIe ASPM")
                        .icon(Icon::Flash, ROG_AMBER)
                        .show(ui, |ui| {
                            if ui.add(Toggle::new(&mut cfg.disable_aspm)).changed() {
                                power::set_pcie_aspm(cfg.disable_aspm);
                                dirty = true;
                            }
                        });
                    SettingsRow::new("Disable Standby Networking")
                        .icon(Icon::Wifi, ROG_CYAN)
                        .show(ui, |ui| {
                            if ui.add(Toggle::new(&mut cfg.disable_standby_net)).changed() {
                                power::set_standby_networking(cfg.disable_standby_net);
                                dirty = true;
                            }
                        });
                    SettingsRow::new("Always On Top")
                        .icon(Icon::Layers, ROG_RED)
                        .show(ui, |ui| {
                            if ui.add(Toggle::new(&mut cfg.always_on_top)).changed() {
                                dirty = true;
                            }
                        });
                    SettingsRow::new("Start Minimized to Tray")
                        .icon(Icon::Window, Color::INDIGO)
                        .show(ui, |ui| {
                            if ui.add(Toggle::new(&mut cfg.start_minimized)).changed() {
                                dirty = true;
                            }
                        });
                    let mut run_startup = self.ctrl.run_at_startup.load(Ordering::Relaxed);
                    SettingsRow::new("Run at Startup")
                        .icon(Icon::Play, ROG_GREEN)
                        .show(ui, |ui| {
                            if ui.add(Toggle::new(&mut run_startup)).changed() {
                                self.ctrl.set_run_at_startup_async(run_startup);
                            }
                        });
                });
            }
        });

        // LG C1 TV Auto-Wake
        section(ui, "LG C1 TV Auto-Wake", |ui| {
            let ds_connected = self.ctrl.dualsense_connected.load(Ordering::Relaxed);
            let cec_found = tv_wake::resolve_cec_client(&cfg.tv_wake.cec_client_path).is_some();

            ui.horizontal(|ui| {
                if ui
                    .add(Toggle::new(&mut cfg.tv_wake.enabled).label("Auto-Wake Enabled"))
                    .changed()
                {
                    dirty = true;
                }
                status_pill(
                    ui,
                    if ds_connected {
                        "DualSense ON"
                    } else {
                        "DualSense Off"
                    },
                    if ds_connected {
                        ROG_GREEN
                    } else {
                        ui.surface.secondary_color()
                    },
                );
            });

            if !cfg.tv_wake.enabled {
                ui.styled_text(
                    "Auto-Wake is OFF — enable above to wake on Screen Wake / DualSense.",
                    TextStyle::new(ui.ctx.theme.caption_size),
                    ROG_AMBER,
                );
            }

            ui.horizontal(|ui| {
                ui.caption("Method:");
                let mut m_idx = TvWakeMethod::ALL
                    .iter()
                    .position(|&m| m == cfg.tv_wake.method)
                    .unwrap_or(0);
                let m_labels: Vec<&str> = TvWakeMethod::ALL.iter().map(|m| m.label()).collect();
                if ComboBox::new(&mut m_idx, &m_labels).width(220.0).show(ui) {
                    cfg.tv_wake.method = TvWakeMethod::ALL[m_idx];
                    dirty = true;
                }

                if ui
                    .add(Checkbox::new(
                        &mut cfg.tv_wake.wake_on_screen_wake,
                        "On Screen Wake",
                    ))
                    .changed()
                {
                    dirty = true;
                }
                if ui
                    .add(Checkbox::new(
                        &mut cfg.tv_wake.wake_on_dualsense,
                        "On DualSense Connect",
                    ))
                    .changed()
                {
                    dirty = true;
                }
            });

            if matches!(
                cfg.tv_wake.method,
                TvWakeMethod::Both | TvWakeMethod::WakeOnLan
            ) {
                ui.grid(2, 10.0, |ui, col| {
                    if col == 0 {
                        ui.horizontal(|ui| {
                            ui.caption("LG C1 MAC:");
                            if ui
                                .add(
                                    TextEdit::new(&mut cfg.tv_wake.mac_address)
                                        .hint("AA:BB:CC:DD:EE:FF")
                                        .width(170.0),
                                )
                                .changed()
                            {
                                dirty = true;
                            }
                            if !cfg.tv_wake.mac_address.trim().is_empty() {
                                let valid = tv_wake::parse_mac(&cfg.tv_wake.mac_address).is_some();
                                status_pill(
                                    ui,
                                    if valid { "OK" } else { "Invalid" },
                                    if valid { ROG_GREEN } else { ROG_RED },
                                );
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.caption("Target IP:");
                            if ui
                                .add(
                                    TextEdit::new(&mut cfg.tv_wake.broadcast_ip)
                                        .hint("Auto (all LAN subnets)")
                                        .width(175.0),
                                )
                                .changed()
                            {
                                dirty = true;
                            }
                        });
                    }
                });
            }

            if matches!(
                cfg.tv_wake.method,
                TvWakeMethod::Both | TvWakeMethod::HdmiCec
            ) {
                ui.horizontal(|ui| {
                    ui.caption("cec-client:");
                    if ui
                        .add(
                            TextEdit::new(&mut cfg.tv_wake.cec_client_path)
                                .hint("Auto-detect cec-client.exe")
                                .width(240.0),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    status_pill(
                        ui,
                        if cec_found { "Found" } else { "Missing" },
                        if cec_found { ROG_GREEN } else { ROG_AMBER },
                    );
                });
            }

            ui.horizontal(|ui| {
                if ui
                    .add(Checkbox::new(
                        &mut cfg.tv_wake.cec_active_source,
                        "Switch HDMI Input:",
                    ))
                    .changed()
                {
                    dirty = true;
                }
                let ports = [4u8, 3, 2, 1, 0];
                let port_labels = ["HDMI 4", "HDMI 3", "HDMI 2", "HDMI 1", "Auto (as)"];
                let mut p_idx = ports
                    .iter()
                    .position(|&p| p == cfg.tv_wake.cec_hdmi_port)
                    .unwrap_or(0);
                if ComboBox::new(&mut p_idx, &port_labels).width(110.0).show(ui) {
                    cfg.tv_wake.cec_hdmi_port = ports[p_idx];
                    dirty = true;
                }
            });

            if cfg.tv_wake.cec_active_source {
                let paired = !cfg.tv_wake.webos_client_key.trim().is_empty();
                ui.horizontal(|ui| {
                    if ui
                        .add(Checkbox::new(
                            &mut cfg.tv_wake.webos_enabled,
                            "LG webOS LAN Switch",
                        ))
                        .changed()
                    {
                        dirty = true;
                    }
                    status_pill(
                        ui,
                        if paired { "Paired" } else { "Not Paired" },
                        if paired { ROG_GREEN } else { ROG_AMBER },
                    );
                });

                if cfg.tv_wake.webos_enabled {
                    ui.horizontal(|ui| {
                        ui.caption("LG C1 IP:");
                        if ui
                            .add(
                                TextEdit::new(&mut cfg.tv_wake.tv_ip)
                                    .hint("192.168.0.x")
                                    .width(160.0),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui.add(Button::new("Auto-Find").small()).clicked() {
                            match tv_wake::find_ip_by_mac(&cfg.tv_wake.mac_address) {
                                Some(ip) => {
                                    cfg.tv_wake.tv_ip = ip.clone();
                                    dirty = true;
                                    *self.ctrl.tv_wake_status.lock() =
                                        format!("Found LG C1 at {ip}");
                                }
                                None => {
                                    *self.ctrl.tv_wake_status.lock() =
                                        "MAC not in ARP cache — turn LG C1 on or enter IP manually"
                                            .into();
                                }
                            }
                        }
                        if ui
                            .add(Button::new(if paired { "Re-Pair" } else { "Pair LG C1" }).small())
                            .clicked()
                        {
                            {
                                let mut lock = self.ctrl.config.lock();
                                lock.tv_wake = cfg.tv_wake.clone();
                                let _ = lock.save();
                            }
                            self.ctrl.pair_webos_async();
                        }
                    });
                }
            }

            let silenced_now = tv_wake::is_quiet_hours_active_now(&cfg.tv_wake);
            ui.horizontal(|ui| {
                if ui
                    .add(Checkbox::new(
                        &mut cfg.tv_wake.quiet_hours_enabled,
                        "Wake Silencer (Quiet Hours)",
                    ))
                    .changed()
                {
                    dirty = true;
                }
                if silenced_now {
                    status_pill(ui, "SILENCED NOW", ROG_AMBER);
                }
            });

            if cfg.tv_wake.quiet_hours_enabled {
                ui.horizontal(|ui| {
                    ui.caption("From:");
                    if drag_u8(ui, &mut cfg.tv_wake.quiet_start_hour, 0..=23) {
                        dirty = true;
                    }
                    ui.caption(":");
                    if drag_u8(ui, &mut cfg.tv_wake.quiet_start_minute, 0..=59) {
                        dirty = true;
                    }
                    ui.caption("To:");
                    if drag_u8(ui, &mut cfg.tv_wake.quiet_end_hour, 0..=23) {
                        dirty = true;
                    }
                    ui.caption(":");
                    if drag_u8(ui, &mut cfg.tv_wake.quiet_end_minute, 0..=59) {
                        dirty = true;
                    }
                    ui.caption(&format!(
                        "({} – {})",
                        tv_wake::format_12h(
                            cfg.tv_wake.quiet_start_hour,
                            cfg.tv_wake.quiet_start_minute
                        ),
                        tv_wake::format_12h(
                            cfg.tv_wake.quiet_end_hour,
                            cfg.tv_wake.quiet_end_minute
                        )
                    ));
                });

                if ui
                    .add(Checkbox::new(
                        &mut cfg.tv_wake.quiet_allow_dualsense,
                        "Still allow DualSense during quiet hours",
                    ))
                    .changed()
                {
                    dirty = true;
                }
            }

            ui.horizontal(|ui| {
                if ui.prominent_button("Test Wake LG C1").clicked() {
                    {
                        let mut lock = self.ctrl.config.lock();
                        lock.tv_wake = cfg.tv_wake.clone();
                        let _ = lock.save();
                    }
                    self.ctrl.trigger_tv_wake_async(TvWakeTrigger::Manual);
                }
                ui.caption("Cooldown:");
                let mut cd = cfg.tv_wake.cooldown_secs as f32;
                if ui
                    .add(
                        DragValue::new(&mut cd)
                            .speed(0.5)
                            .range(2.0..=120.0)
                            .decimals(0)
                            .suffix("s"),
                    )
                    .changed()
                {
                    cfg.tv_wake.cooldown_secs = cd.round() as u64;
                    dirty = true;
                }
            });

            let tv_status = self.ctrl.tv_wake_status.lock().clone();
            if !tv_status.is_empty() {
                ui.styled_text(
                    &tv_status,
                    TextStyle::new(ui.ctx.theme.caption_size),
                    ROG_CYAN,
                );
            }
        });

        // ASUS Background Services Manager
        section(ui, "ASUS Background Services", |ui| {
            let svcs = self.ctrl.services_cache.lock().clone();
            let running = svcs.iter().filter(|s| s.running).count();
            let installed = svcs.iter().filter(|s| s.installed).count();

            ui.horizontal(|ui| {
                status_pill(
                    ui,
                    &format!("{running} running / {installed} installed"),
                    if running == 0 { ROG_GREEN } else { ROG_AMBER },
                );
                if ui.button("Stop All").clicked() {
                    match services::stop_all_asus_services(true) {
                        Ok(n) => {
                            self.service_feedback = format!("Stopped {n} ASUS service(s).");
                            self.ctrl.refresh_services();
                        }
                        Err(e) => self.service_feedback = e,
                    }
                }
                if ui.button("Start All").clicked() {
                    match services::start_all_asus_services(true) {
                        Ok(n) => {
                            self.service_feedback = format!("Started {n} ASUS service(s).");
                            self.ctrl.refresh_services();
                        }
                        Err(e) => self.service_feedback = e,
                    }
                }
                if ui.button("Refresh").clicked() {
                    self.ctrl.refresh_services();
                }
                if !self.ctrl.is_admin
                    && ui.prominent_button("Relaunch as Admin").clicked()
                    && services::relaunch_as_admin()
                {
                    ui.ctx.host_commands.push(HostCommand::Close);
                    self.ctrl.request_quit();
                }
            });

            if !self.service_feedback.is_empty() {
                ui.styled_text(
                    &self.service_feedback,
                    TextStyle::new(ui.ctx.theme.caption_size),
                    ROG_AMBER,
                );
            }
        });

        if dirty {
            let mut lock = self.ctrl.config.lock();
            *lock = cfg;
            self.config_dirty_since.get_or_insert_with(Instant::now);
            if !ui.ctx.input.down {
                let _ = lock.save();
                self.config_dirty_since = None;
            }
        } else if let Some(since) = self.config_dirty_since {
            if !ui.ctx.input.down || since.elapsed() >= Duration::from_millis(300) {
                let _ = self.ctrl.config.lock().save();
                self.config_dirty_since = None;
            }
        }
    }

    fn draw_logs_tab(&mut self, ui: &mut Ui) {
        section(ui, "System Info", |ui| {
            ui.label(&format!("Model: {}", self.ctrl.sys_info.model));
            ui.label(&format!("BIOS: {}", self.ctrl.sys_info.bios_version));
            ui.label(&format!("CPU: {}", self.ctrl.sys_info.cpu_name));
            ui.caption(&format!(
                "Config: {}",
                crate::config::AppConfig::config_path().display()
            ));
        });

        section(ui, "Event Log", |ui| {
            ui.horizontal(|ui| {
                if ui
                    .add(Button::new("Copy All").icon(Icon::Copy).small())
                    .clicked()
                {
                    let all = logger::recent_lines().join("\n");
                    ui.ctx.copy_text(all);
                    ui.ctx.toast(Some(Icon::Copy), "Copied log to clipboard");
                }
                if ui
                    .add(Button::new("Clear").icon(Icon::Trash).small())
                    .clicked()
                {
                    logger::clear();
                }
            });

            let lines = logger::recent_lines();
            let mono = TextStyle::new(11.5).mono();
            let col = ui.surface.secondary_color();
            ScrollArea::new()
                .id("log_scroll")
                .height(360.0)
                .show(ui, |ui| {
                    for line in &lines {
                        ui.styled_text(line, mono, col);
                    }
                });
        });
    }
}

impl App for GHelperApp {
    fn window_created(&mut self, window: &rust_glass::winit::window::Window) {
        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(h) = handle.as_raw() {
                let hwnd = HWND(h.hwnd.get() as *mut core::ffi::c_void);
                self.ctrl.set_hwnd(hwnd);
                if !self.start_minimized {
                    self.ctrl.snap_window_bottom_right(hwnd);
                }
                let (topmost, os_backdrop, dark) = {
                    let c = self.ctrl.config.lock();
                    (c.always_on_top, c.glass_os_backdrop, c.dark_theme)
                };
                self.last_topmost = Some(topmost);
                self.ctrl.set_always_on_top(topmost);
                self.last_dwm_state = Some((os_backdrop, dark));
                self.ctrl.apply_dwm_backdrop(os_backdrop, dark);
            }
        }
    }

    fn setup(&mut self, ctx: &mut Context) {
        self.ctrl.attach_waker(ctx.waker(), self.start_minimized);
        self.sync_theme(ctx);
        if self.relaunch_pending {
            self.relaunch_pending = false;
            self.ctrl.show_window();
        }
    }

    fn close_requested(&mut self, ctx: &mut Context) -> bool {
        if self.config_dirty_since.take().is_some() {
            let _ = self.ctrl.config.lock().save();
        }
        if self.ctrl.is_quitting() {
            return true;
        }
        ctx.hide_window();
        false
    }

    fn file_dropped(&mut self, ctx: &mut Context, path: &std::path::Path) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp") {
            let p_str = path.to_string_lossy().to_string();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image");
            {
                let mut c = self.ctrl.config.lock();
                c.glass_backdrop_image = p_str;
                if c.glass_backdrop_opacity < 0.05 {
                    c.glass_backdrop_opacity = 0.55;
                }
                let _ = c.save();
            }
            ctx.toast(Some(Icon::Photo), format!("Imposed backdrop: {name}"));
        }
    }

    fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
        self.process_signals(ctx);
        self.sync_theme(ctx);
        if let Some(since) = self.config_dirty_since {
            if !ctx.input.down || since.elapsed() >= Duration::from_millis(300) {
                let _ = self.ctrl.config.lock().save();
                self.config_dirty_since = None;
            }
        }

        let (liquidity, reduce_mo) = {
            let c = self.ctrl.config.lock();
            (c.glass_liquidity, c.glass_reduce_motion)
        };
        if !reduce_mo && liquidity > 0.01 {
            if let Some(pos) = ctx.input.pointer {
                let c = ctx.screen.center();
                let half = ctx.screen.size() * 0.5;
                let norm = vec2(
                    ((pos.x - c.x) / half.x.max(1.0)).clamp(-1.0, 1.0),
                    ((pos.y - c.y) / half.y.max(1.0)).clamp(-1.0, 1.0),
                );
                ctx.set_tilt(norm * (0.48 * liquidity));
            } else {
                ctx.set_tilt(Vec2::ZERO);
            }
        } else {
            ctx.set_tilt(Vec2::ZERO);
        }

        let os_backdrop = self.ctrl.config.lock().glass_os_backdrop;
        let shell = if os_backdrop == OsBackdropMode::Clear {
            ctx.screen.shrink(4.0)
        } else {
            ctx.screen
        };
        let shell_corner = if os_backdrop == OsBackdropMode::Clear {
            24.0
        } else {
            10.0
        };

        self.draw_background(ctx, shell, shell_corner);

        let pad = 12.0;
        let top_h = 46.0;
        let top_rect = rect(
            shell.min.x + pad,
            shell.min.y + 10.0,
            (shell.width() - pad * 2.0).max(280.0),
            top_h,
        );
        let sidebar_w = 204.0;
        let body_top = top_rect.max.y + 10.0;
        let side_rect = rect(
            shell.min.x + pad,
            body_top,
            sidebar_w,
            (shell.max.y - body_top - pad).max(200.0),
        );
        let content_x = side_rect.max.x + 8.0;
        let content_w = (shell.max.x - content_x - 4.0).max(320.0);
        let page_rect = rect(content_x, shell.min.y, content_w, shell.height());

        // 1. Main scrolling content first so unified top bar refracts it cleanly
        region(ctx, "page", page_rect, |ui| {
            ScrollArea::new()
                .id("main_scroll")
                .insets(top_h + 22.0, 18.0)
                .fade(8.0, 14.0)
                .show(ui, |ui| {
                    ui.padded(vec2(10.0, 0.0), |ui| match self.tab() {
                        Tab::Control => self.draw_control_tab(ui),
                        Tab::FansPower => self.draw_fans_power_tab(ui),
                        Tab::Controllers => self.draw_controllers_tab(ui),
                        Tab::Updates => self.draw_updates_tab(ui),
                        Tab::Extra => self.draw_extra_tab(ui),
                        Tab::Logs => self.draw_logs_tab(ui),
                    });
                });
        });

        // 2. Unified Liquid Glass top bar, sidebar & resize handles
        self.draw_unified_top_bar(ctx, top_rect);
        self.draw_sidebar(ctx, side_rect);
        self.draw_resize_handles(ctx);

        if !crate::hardware::display::is_display_powered_off() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

fn rgb_to_color(rgb: [u8; 3]) -> Color {
    Color::rgb(
        rgb[0] as f32 / 255.0,
        rgb[1] as f32 / 255.0,
        rgb[2] as f32 / 255.0,
    )
}

fn color_to_rgb(c: Color) -> [u8; 3] {
    [
        (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn status_pill(ui: &mut Ui, text: &str, color: Color) {
    let st = TextStyle::new(11.0).weight(Weight::Semibold);
    let l = ui.layout_text(text, &st);
    let r = ui.allocate(l.size + vec2(14.0, 6.0));
    let mut p = ui.painter();
    p.fill(r, Corner::Capsule, color.alpha(0.18));
    p.stroke(r, Corner::Capsule, 1.0, color.alpha(0.55));
    p.text_centered(r, &l, color, 1.0);
}

fn labeled_slider_u32(
    ui: &mut Ui,
    label: &str,
    value: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    unit: &str,
) -> Response {
    ui.horizontal(|ui| {
        ui.caption(label);
        ui.space(8.0);
        ui.strong(&if unit.is_empty() {
            format!("{value}")
        } else {
            format!("{value} {unit}")
        });
    });
    let mut f = *value as f32;
    let resp = ui.add(Slider::new(
        &mut f,
        (*range.start() as f32)..=(*range.end() as f32),
    ));
    if resp.changed() {
        *value = (f.round() as u32).clamp(*range.start(), *range.end());
    }
    resp
}

fn labeled_slider_i32(
    ui: &mut Ui,
    label: &str,
    value: &mut i32,
    range: std::ops::RangeInclusive<i32>,
    unit: &str,
) -> Response {
    ui.horizontal(|ui| {
        ui.caption(label);
        ui.space(8.0);
        ui.strong(&if unit.is_empty() {
            format!("{value}")
        } else {
            format!("{value} {unit}")
        });
    });
    let mut f = *value as f32;
    let resp = ui.add(Slider::new(
        &mut f,
        (*range.start() as f32)..=(*range.end() as f32),
    ));
    if resp.changed() {
        *value = (f.round() as i32).clamp(*range.start(), *range.end());
    }
    resp
}

fn labeled_slider_f32(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: &str,
    decimals: usize,
) -> Response {
    ui.horizontal(|ui| {
        ui.caption(label);
        ui.space(8.0);
        ui.strong(&format!("{:.*}{unit}", decimals, *value));
    });
    ui.add(Slider::new(value, range))
}

fn drag_u8(ui: &mut Ui, val: &mut u8, range: std::ops::RangeInclusive<u8>) -> bool {
    let mut f = *val as f32;
    let resp = ui.add(
        DragValue::new(&mut f)
            .speed(0.25)
            .range((*range.start() as f32)..=(*range.end() as f32))
            .decimals(0),
    );
    if resp.changed() {
        *val = (f.round() as u8).clamp(*range.start(), *range.end());
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::headless::Headless;

    struct TransparentTestApp;
    impl App for TransparentTestApp {
        fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
            ctx.theme.dark = true;
            ctx.theme.card_opacity = 0.55;
            ctx.clear_color = Color::TRANSPARENT;

            let bar = rect(40.0, 40.0, 160.0, 80.0);
            Panel::new("bar", bar).corner(20.0).show(ctx, |ui| {
                ui.strong("G-Helper Z13");
            });
        }
    }

    #[test]
    fn transparent_liquid_glass_preserves_alpha_margin() {
        let Ok(mut h) = Headless::new(240, 160, 1.0) else {
            return;
        };
        let mut app = TransparentTestApp;
        h.step(&mut app, 1.0 / 60.0, &[]);
        let px = h.pixels();
        assert_eq!(px.len(), 240 * 160 * 4);
        let corner_idx = (2 * 240 + 2) * 4;
        assert_eq!(
            px[corner_idx + 3],
            0,
            "outer margin (2, 2) must stay transparent"
        );
        let center_idx = (80 * 240 + 120) * 4;
        assert!(
            px[center_idx + 3] > 40,
            "center UI pixel should be visible, got alpha={}",
            px[center_idx + 3]
        );
    }

    struct LiquidCardTestApp;
    impl App for LiquidCardTestApp {
        fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
            ctx.theme.dark = true;
            ctx.theme.card_opacity = 0.52;
            ctx.theme.liquid_cards = true;
            ctx.theme.apply_liquidity(0.85);
            ctx.set_tilt(vec2(0.3, -0.2));
            ctx.clear_color = Color::TRANSPARENT;

            let area = rect(30.0, 24.0, 180.0, 112.0);
            region(ctx, "liquid_card_region", area, |ui| {
                ui.card(|ui| {
                    ui.strong("Liquid Glass Card");
                    ui.caption("Refractive crystal surface");
                });
            });
        }
    }

    #[test]
    fn liquid_glass_cards_preserve_outer_transparency() {
        let Ok(mut h) = Headless::new(240, 160, 1.0) else {
            return;
        };
        let mut app = LiquidCardTestApp;
        h.step(&mut app, 1.0 / 60.0, &[]);
        h.step(&mut app, 1.0 / 60.0, &[]);
        let px = h.pixels();
        assert_eq!(px.len(), 240 * 160 * 4);
        let corner_idx = (2 * 240 + 2) * 4;
        assert_eq!(
            px[corner_idx + 3],
            0,
            "outer corner (2, 2) must stay transparent"
        );
        let center_idx = (60 * 240 + 120) * 4;
        assert!(
            px[center_idx + 3] > 10,
            "liquid card center must have visible alpha, got {}",
            px[center_idx + 3]
        );
        assert!(
            px[center_idx] > 0 || px[center_idx + 1] > 0 || px[center_idx + 2] > 0,
            "liquid card center must render non-zero RGB"
        );
    }

    struct RefractionBackdropTestApp {
        bg: Option<ImageId>,
    }

    impl App for RefractionBackdropTestApp {
        fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
            if self.bg.is_none() {
                let w = 64u32;
                let h = 64u32;
                let mut bgra = Vec::with_capacity((w * h * 4) as usize);
                for _y in 0..h {
                    for x in 0..w {
                        if (x / 8) % 2 == 0 {
                            bgra.extend_from_slice(&[65, 35, 240, 255]);
                        } else {
                            bgra.extend_from_slice(&[250, 210, 40, 255]);
                        }
                    }
                }
                self.bg = Some(ctx.add_image_bgra(w, h, bgra));
            }
            ctx.theme.dark = true;
            ctx.theme.glass_tint = 0.16;
            ctx.theme.apply_liquidity(0.85);
            ctx.clear_color = Color::TRANSPARENT;
            ctx.set_refraction_backdrop(self.bg);
            ctx.set_refraction_uv([0.1, 0.1, 0.8, 0.8]);

            Panel::new("lens_bar", rect(60.0, 40.0, 120.0, 80.0))
                .corner(Corner::Capsule)
                .show(ctx, |_ui| {});
        }
    }

    #[test]
    fn refraction_backdrop_lenses_through_glass_while_keeping_margin_transparent() {
        let Ok(mut h) = Headless::new(240, 160, 1.0) else {
            return;
        };
        let mut app = RefractionBackdropTestApp { bg: None };
        h.step(&mut app, 1.0 / 60.0, &[]);
        h.step(&mut app, 1.0 / 60.0, &[]);
        let px = h.pixels();
        assert_eq!(px.len(), 240 * 160 * 4);
        let corner_idx = (2 * 240 + 2) * 4;
        assert_eq!(
            px[corner_idx + 3],
            0,
            "outer margin (2, 2) must stay alpha=0"
        );
        let mut max_spread = 0i32;
        for x in 80..160 {
            let idx = (80 * 240 + x) * 4;
            assert!(
                px[idx + 3] > 200,
                "glass interior should be opaque over backdrop"
            );
            let r = px[idx] as i32;
            let b = px[idx + 2] as i32;
            max_spread = max_spread.max((r - b).abs());
        }
        assert!(
            max_spread > 40,
            "expected vivid refracted color spread across glass lens, got max_spread={max_spread}"
        );
    }

    struct TouchTapButtonApp {
        clicks: usize,
    }

    impl App for TouchTapButtonApp {
        fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
            region(ctx, "touch_test", rect(20.0, 20.0, 160.0, 80.0), |ui| {
                if ui.add(Button::new("Close").width(120.0)).clicked() {
                    self.clicks += 1;
                    ui.ctx.host_commands.push(HostCommand::Close);
                }
            });
        }
    }

    #[test]
    fn touch_tap_same_frame_release_and_leave_still_clicks_button() {
        use rust_glass::input::Event;

        let Ok(mut h) = Headless::new(200, 120, 1.0) else {
            return;
        };
        let mut app = TouchTapButtonApp { clicks: 0 };
        h.step(&mut app, 1.0 / 60.0, &[]);
        // Simulate touchscreen tap: TouchPhase::Started -> PointerMoved + PointerDown
        h.step(
            &mut app,
            1.0 / 60.0,
            &[Event::PointerMoved(vec2(60.0, 38.0)), Event::PointerDown],
        );
        // Simulate touchscreen lift: TouchPhase::Ended -> PointerMoved + PointerUp + PointerLeft
        h.step(
            &mut app,
            1.0 / 60.0,
            &[
                Event::PointerMoved(vec2(60.0, 38.0)),
                Event::PointerUp,
                Event::PointerLeft,
            ],
        );
        assert_eq!(app.clicks, 1, "touchscreen tap must fire button click");
    }

    #[test]
    #[ignore]
    fn capture_readme_screenshots() {
        let out_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("docs")
            .join("screenshots");
        std::fs::create_dir_all(&out_dir).expect("create screenshots dir");

        let ctrl = Controller::new_demo_for_screenshots();
        {
            let mut c = ctrl.config.lock();
            c.glass_backdrop = 0; // ROG Aurora refractive backdrop
            c.glass_backdrop_opacity = 0.78;
            c.glass_shell_opacity = 0.16;
            c.glass_card_opacity = 0.50;
            c.glass_tint = 0.18;
            c.glass_liquidity = 0.82;
            c.glass_liquid_cards = true;
            c.glass_desktop_lens = false;
        }

        let scale = 1.5f32;
        let pad = 28u32;

        let tabs: [(usize, &str, u32, u32); 5] = [
            (0, "hero-control.png", 1560, 1020),
            (1, "fans-power.png", 1560, 1320),
            (2, "controllers.png", 1560, 960),
            (3, "updates.png", 1560, 1020),
            (4, "extra-glass.png", 1560, 1080),
        ];

        for (tab_idx, filename, pw, ph) in tabs {
            let mut headless = Headless::new(pw, ph, scale).expect("init headless GPU");
            let mut app = GHelperApp::new(ctrl.clone(), false, false);
            let canvas_w = pw + pad * 2;
            let canvas_h = ph + pad * 2;

            app.tab_idx = tab_idx;
            app.prev_tab_idx = tab_idx;
            if tab_idx == 3 {
                app.update_section_open.insert("__bios__".into(), true);
                app.update_section_open.insert("Graphics".into(), true);
                app.update_section_open.insert("Chipset".into(), true);
                app.update_section_open.insert("Wireless".into(), false);
                app.update_section_open.insert("Audio".into(), false);
            }
            for _ in 0..24 {
                headless.step(&mut app, 1.0 / 60.0, &[]);
            }
            let px = headless.pixels();
            assert_eq!(px.len(), (pw * ph * 4) as usize);

            // Composite premultiplied/straight RGBA window onto a sleek studio dark gradient mat
            let mut canvas = vec![0u8; (canvas_w * canvas_h * 4) as usize];
            for y in 0..canvas_h {
                let fy = y as f32 / canvas_h as f32;
                for x in 0..canvas_w {
                    let fx = x as f32 / canvas_w as f32;
                    let glow_r = ((-((fx - 0.18).powi(2) + (fy - 0.22).powi(2)) * 5.0).exp()) * 32.0;
                    let glow_c = ((-((fx - 0.82).powi(2) + (fy - 0.78).powi(2)) * 4.5).exp()) * 28.0;
                    let bg_r = (9.0 + glow_r).min(255.0) as u8;
                    let bg_g = (11.0 + glow_c * 0.85).min(255.0) as u8;
                    let bg_b = (18.0 + glow_c * 1.15 + glow_r * 0.35).min(255.0) as u8;
                    let i = ((y * canvas_w + x) * 4) as usize;
                    canvas[i] = bg_r;
                    canvas[i + 1] = bg_g;
                    canvas[i + 2] = bg_b;
                    canvas[i + 3] = 255;
                }
            }

            for y in 0..ph {
                for x in 0..pw {
                    let si = ((y * pw + x) * 4) as usize;
                    let a = px[si + 3] as f32 / 255.0;
                    if a <= 0.0 {
                        continue;
                    }
                    let di = (((y + pad) * canvas_w + (x + pad)) * 4) as usize;
                    // Headless wgpu output uses premultiplied alpha
                    let sr = px[si] as f32;
                    let sg = px[si + 1] as f32;
                    let sb = px[si + 2] as f32;
                    let dr = canvas[di] as f32;
                    let dg = canvas[di + 1] as f32;
                    let db = canvas[di + 2] as f32;
                    canvas[di] = (sr + dr * (1.0 - a)).clamp(0.0, 255.0).round() as u8;
                    canvas[di + 1] = (sg + dg * (1.0 - a)).clamp(0.0, 255.0).round() as u8;
                    canvas[di + 2] = (sb + db * (1.0 - a)).clamp(0.0, 255.0).round() as u8;
                    canvas[di + 3] = 255;
                }
            }

            let out_path = out_dir.join(filename);
            image::save_buffer(
                &out_path,
                &canvas,
                canvas_w,
                canvas_h,
                image::ColorType::Rgba8,
            )
            .expect("save screenshot png");
            println!("Saved screenshot: {}", out_path.display());
        }
    }
}
