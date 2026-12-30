use crate::config::{
    AuraMode, AuraRyuoStyle, AuraSpeed, CalibrationPattern, DsMicInputSource, FirePalette,
    MatrixMode, MatrixTelemetrySource, OsBackdropMode, PerformanceMode, TvWakeMethod,
    WallPowerPreset,
};
use crate::controller::{Controller, UiSignal};
use crate::modules::{ds_bt_mic, REGISTERED_MODULES};
use crate::wall_power::{PowerConfidence, SupplyMode, WallPathMode};
use crate::hardware::controllers::{
    ControllerTransport, MAX_BT_CONTROLLERS, MAX_TOTAL_CONTROLLERS,
};
use crate::hardware::haptics;
use crate::hardware::matrix::{
    discover_armoury_crate_gifs, physical_led_norm, pick_media_file_dialog, rotate_to_upright,
    LED_MAP, MATRIX_COLS, MATRIX_ROWS,
};
use crate::hardware::mobo::{MoboFan, MoboWmiStatus};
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
use std::path::PathBuf;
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
    Matrix,
    Controllers,
    Modules,
    Updates,
    System,
    Logs,
}

impl Tab {
    const ALL: [Tab; 8] = [
        Tab::Control,
        Tab::FansPower,
        Tab::Matrix,
        Tab::Controllers,
        Tab::Modules,
        Tab::Updates,
        Tab::System,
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
    selected_fan_idx: usize,
    ryzen_feedback: String,
    aura_feedback: String,
    service_feedback: String,
    ds_mic_feedback: String,
    updates_only_new: bool,
    update_section_open: HashMap<String, bool>,
    matrix_media_presets: Vec<PathBuf>,
    matrix_calibrating_prev_mode: Option<MatrixMode>,
    screen_thumb_img: Option<ImageId>,
    screen_thumb_gen: u64,
    screen_dragging_radius: bool,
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
            selected_fan_idx: 0,
            ryzen_feedback: String::new(),
            aura_feedback: String::new(),
            service_feedback: String::new(),
            ds_mic_feedback: String::new(),
            updates_only_new: false,
            update_section_open: HashMap::new(),
            matrix_media_presets: discover_armoury_crate_gifs(),
            matrix_calibrating_prev_mode: None,
            screen_thumb_img: None,
            screen_thumb_gen: 0,
            screen_dragging_radius: false,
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

    fn selected_fan(&self) -> MoboFan {
        MoboFan::ALL
            .get(self.selected_fan_idx)
            .copied()
            .unwrap_or(MoboFan::CpuFan)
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

        let want_desktop_lens = desktop_lens && os_backdrop == OsBackdropMode::Clear && bg_op < 0.98;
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
                    self.tab_idx = 3;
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
                Tab::System => self.ctrl.refresh_services(),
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
                    status_pill(ui, "9800X3D", ROG_CYAN);

                    ui.separator();

                    let cpu_t = snap
                        .cpu
                        .temp_c
                        .map(|t| format!("{t:.0}°C"))
                        .unwrap_or_else(|| "--°C".into());
                    let cpu_w = snap
                        .cpu
                        .ppt_w
                        .map(|w| format!("{w:.0}W"))
                        .unwrap_or_else(|| "--W".into());
                    let cpu_clk = snap
                        .cpu
                        .fmax_mhz
                        .map(|m| format!("{:.2}GHz", m as f32 / 1000.0))
                        .unwrap_or_default();
                    let st_bold =
                        TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold);
                    ui.styled_text(
                        format!("CPU  {cpu_t}  {cpu_w}  {cpu_clk}").trim(),
                        st_bold,
                        ROG_CYAN,
                    );

                    ui.separator();

                    if let Some(ref g) = snap.gpu {
                        let gt = g
                            .temp_c
                            .map(|t| format!("{t:.0}°C"))
                            .unwrap_or_else(|| "--°C".into());
                        let gw = g
                            .power_w
                            .map(|w| format!("{w:.0}W"))
                            .unwrap_or_else(|| "--W".into());
                        let gf = g
                            .fan_percent
                            .map(|f| format!("{f}%"))
                            .unwrap_or_else(|| "--%".into());
                        ui.styled_text(&format!("GPU  {gt}  {gw}  {gf}"), st_bold, ROG_GREEN);
                    } else {
                        ui.caption("GPU  --");
                    }

                    ui.separator();

                    let f_cpu = snap
                        .mobo
                        .cpu_fan_rpm
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "--".into());
                    let f_cha = snap
                        .mobo
                        .chassis_fan_rpm
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "--".into());
                    let f_aio = snap
                        .mobo
                        .aio_pump_rpm
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "--".into());
                    ui.caption(&format!("Fans: {f_cpu} / {f_cha} / {f_aio}"));

                    ui.space(6.0);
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
                                self.ctrl.hide_window();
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

        let ryzen_st = self.ctrl.ryzen.backend_status();
        let mobo_st = self.ctrl.mobo.status();
        let nvml_ok = self.ctrl.gpu.is_connected();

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
                        status_pill(ui, "ADMIN", ROG_GREEN);
                    }
                    status_pill(
                        ui,
                        ryzen_st.label(),
                        if ryzen_st.is_ready() { ROG_CYAN } else { ROG_AMBER },
                    );
                });
                ui.horizontal(|ui| {
                    status_pill(
                        ui,
                        if mobo_st == MoboWmiStatus::Connected {
                            "WMI"
                        } else {
                            "NO WMI"
                        },
                        if mobo_st == MoboWmiStatus::Connected {
                            ROG_GREEN
                        } else {
                            ROG_AMBER
                        },
                    );
                    status_pill(
                        ui,
                        if nvml_ok { "NVML" } else { "NO GPU" },
                        if nvml_ok { ROG_GREEN } else { ROG_AMBER },
                    );
                });

                ui.space(2.0);
                ui.separator();
                ui.space(2.0);

                let items: [(Icon, &str); 8] = [
                    (Icon::Home, "Control"),
                    (Icon::Sliders, "Fans & Power"),
                    (Icon::Grid, "Pixel Matrix"),
                    (Icon::Bluetooth, "Controllers"),
                    (Icon::Layers, "Modules"),
                    (Icon::Download, updates_label.as_str()),
                    (Icon::Gear, "System"),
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
                                self.ctrl.hide_window();
                            }
                            if ui
                                .add(Button::new("Quit").small().tinted(ROG_RED).width(80.0))
                                .clicked()
                            {
                                self.ctrl.request_quit();
                            }
                        });
                    });
                }
            });
    }

    fn draw_control_tab(&mut self, ui: &mut Ui) {
        let mut cfg = self.ctrl.config.lock().clone();
        let disp = self.ctrl.display.lock().clone();
        let snap = self.ctrl.sensors.lock().clone();

        // 1. Hero Telemetry Gauges Card
        ui.card(|ui| {
            ui.grid(4, 12.0, |ui, col| match col {
                0 => {
                    let t = snap.cpu.temp_c.unwrap_or(0.0);
                    let lbl = snap
                        .cpu
                        .temp_c
                        .map(|v| format!("{v:.0}°C"))
                        .unwrap_or_else(|| "--".into());
                    let g_col = if t > 85.0 {
                        ROG_RED
                    } else if t > 70.0 {
                        ROG_AMBER
                    } else {
                        ROG_CYAN
                    };
                    ui.horizontal_centered(|ui| {
                        ui.add(Gauge::new((t / 95.0).clamp(0.0, 1.0), &lbl).size(68.0).tint(g_col));
                    });
                    ui.horizontal_centered(|ui| {
                        ui.caption("CPU Temp");
                    });
                }
                1 => {
                    let w = snap.cpu.ppt_w.unwrap_or(0.0);
                    let lbl = snap
                        .cpu
                        .ppt_w
                        .map(|v| format!("{v:.0}W"))
                        .unwrap_or_else(|| "--".into());
                    ui.horizontal_centered(|ui| {
                        ui.add(Gauge::new((w / 162.0).clamp(0.0, 1.0), &lbl).size(68.0).tint(ROG_AMBER));
                    });
                    let clk = snap
                        .cpu
                        .fmax_mhz
                        .map(|m| format!("{:.2} GHz", m as f32 / 1000.0))
                        .unwrap_or_else(|| "CPU PPT".into());
                    ui.horizontal_centered(|ui| {
                        ui.caption(&clk);
                    });
                }
                2 => {
                    let t = snap.gpu.as_ref().and_then(|g| g.temp_c).unwrap_or(0.0);
                    let lbl = snap
                        .gpu
                        .as_ref()
                        .and_then(|g| g.temp_c)
                        .map(|v| format!("{v:.0}°C"))
                        .unwrap_or_else(|| "--".into());
                    ui.horizontal_centered(|ui| {
                        ui.add(Gauge::new((t / 90.0).clamp(0.0, 1.0), &lbl).size(68.0).tint(ROG_GREEN));
                    });
                    let fan = snap
                        .gpu
                        .as_ref()
                        .and_then(|g| g.fan_percent)
                        .map(|f| format!("GPU Fan {f}%"))
                        .unwrap_or_else(|| "GPU Temp".into());
                    ui.horizontal_centered(|ui| {
                        ui.caption(&fan);
                    });
                }
                _ => {
                    let w = snap.gpu.as_ref().and_then(|g| g.power_w).unwrap_or(0.0);
                    let max_w = snap
                        .gpu
                        .as_ref()
                        .map(|g| g.power_limit_w as f32)
                        .unwrap_or(300.0)
                        .max(1.0);
                    let lbl = snap
                        .gpu
                        .as_ref()
                        .and_then(|g| g.power_w)
                        .map(|v| format!("{v:.0}W"))
                        .unwrap_or_else(|| "--".into());
                    ui.horizontal_centered(|ui| {
                        ui.add(Gauge::new((w / max_w).clamp(0.0, 1.0), &lbl).size(68.0).tint(ROG_RED));
                    });
                    ui.horizontal_centered(|ui| {
                        ui.caption("GPU Power");
                    });
                }
            });
        });

        // 2. Balanced 2-Column Masonry Deck
        ui.grid(2, 12.0, |ui, col| {
            if col == 0 {
                section(ui, "Performance & 9800X3D", |ui| {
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

                    if prof.apply_power || prof.apply_fans {
                        ui.horizontal(|ui| {
                            if prof.apply_power {
                                status_pill(
                                    ui,
                                    &format!("{}W / +{}MHz", prof.ppt_watts, prof.pbo_boost_mhz),
                                    ROG_AMBER,
                                );
                            }
                            if prof.apply_fans {
                                status_pill(ui, "Custom Fans", ROG_CYAN);
                            }
                        });
                    }

                    ui.caption("9800X3D PPT Preset:");
                    let presets = [
                        ("65W Eco", 65u32, 45u32, 75u32),
                        ("88W Eco", 88, 75, 120),
                        ("120W", 120, 90, 140),
                        ("162W Max", 162, 120, 180),
                    ];
                    ui.horizontal(|ui| {
                        for &(label, ppt, tdc, edc) in &presets {
                            let active = prof.ppt_watts == ppt;
                            let btn = if active {
                                Button::new(label).small().prominent()
                            } else {
                                Button::new(label).small()
                            };
                            if ui.add(btn).clicked() {
                                self.ryzen_feedback = self.ctrl.apply_eco_preset(ppt, tdc, edc);
                            }
                        }
                    });
                });

                ui.space(2.0);

                section(ui, "Motherboard Aura RGB", |ui| {
                    let aura_ok = self.ctrl.aura.is_connected();
                    ui.horizontal(|ui| {
                        status_pill(
                            ui,
                            if aura_ok { "0B05:19AF Ready" } else { "Offline" },
                            if aura_ok { ROG_GREEN } else { ROG_AMBER },
                        );
                        if ui
                            .add(Checkbox::new(
                                &mut cfg.windows_dynamic_lighting,
                                "Win Dynamic Lighting",
                            ))
                            .changed()
                        {
                            match self
                                .ctrl
                                .mobo
                                .set_windows_dynamic_lighting(cfg.windows_dynamic_lighting)
                            {
                                Ok(()) => {
                                    {
                                        let mut c = self.ctrl.config.lock();
                                        c.windows_dynamic_lighting = cfg.windows_dynamic_lighting;
                                        let _ = c.save();
                                    }
                                    if !cfg.windows_dynamic_lighting {
                                        match self.ctrl.apply_aura() {
                                            Ok(()) => {
                                                self.aura_feedback.clear();
                                                ui.ctx.toast(
                                                    Some(Icon::Palette),
                                                    "Windows Dynamic Lighting -> OFF (Aura active)",
                                                );
                                            }
                                            Err(e) => self.aura_feedback = e,
                                        }
                                    } else {
                                        self.ctrl.aura.close_session();
                                        self.aura_feedback.clear();
                                        ui.ctx.toast(
                                            Some(Icon::Palette),
                                            "Windows Dynamic Lighting -> ON",
                                        );
                                    }
                                }
                                Err(e) => {
                                    self.aura_feedback = e;
                                }
                            }
                        }
                    });

                    let mut aura_dirty = false;
                    ui.horizontal(|ui| {
                        let mut m_idx = AuraMode::ALL
                            .iter()
                            .position(|&m| m == cfg.aura_mode)
                            .unwrap_or(0);
                        let m_labels: Vec<&str> =
                            AuraMode::ALL.iter().map(|m| m.label()).collect();
                        if ComboBox::new(&mut m_idx, &m_labels).width(134.0).show(ui) {
                            cfg.aura_mode = AuraMode::ALL[m_idx];
                            aura_dirty = true;
                        }

                        let mut s_idx = AuraSpeed::ALL
                            .iter()
                            .position(|&s| s == cfg.aura_speed)
                            .unwrap_or(1);
                        let s_labels: Vec<&str> =
                            AuraSpeed::ALL.iter().map(|s| s.label()).collect();
                        if ComboBox::new(&mut s_idx, &s_labels).width(96.0).show(ui) {
                            cfg.aura_speed = AuraSpeed::ALL[s_idx];
                            aura_dirty = true;
                        }

                        if cfg.aura_mode != AuraMode::RyuoSync {
                            let mut col = rgb_to_color(cfg.aura_color);
                            if ui.color_picker(&mut col).changed() {
                                cfg.aura_color = color_to_rgb(col);
                                aura_dirty = true;
                            }
                        }
                    });

                    if cfg.aura_mode == AuraMode::RyuoSync {
                        ui.horizontal(|ui| {
                            let mut r_idx = AuraRyuoStyle::ALL
                                .iter()
                                .position(|&r| r == cfg.aura_ryuo_style)
                                .unwrap_or(0);
                            let r_labels: Vec<&str> =
                                AuraRyuoStyle::ALL.iter().map(|r| r.label()).collect();
                            if ComboBox::new(&mut r_idx, &r_labels).width(154.0).show(ui) {
                                cfg.aura_ryuo_style = AuraRyuoStyle::ALL[r_idx];
                                aura_dirty = true;
                            }
                            let sync_msg = if cfg.matrix.enabled && cfg.matrix.mode != MatrixMode::Off {
                                format!("Synced: {}", cfg.matrix.mode.label())
                            } else {
                                "RYUO display Off".to_string()
                            };
                            ui.styled_text(
                                &sync_msg,
                                TextStyle::new(ui.ctx.theme.caption_size),
                                if cfg.matrix.enabled && cfg.matrix.mode != MatrixMode::Off {
                                    ROG_CYAN
                                } else {
                                    ROG_AMBER
                                },
                            );
                        });
                    }

                    if labeled_slider_u8(
                        ui,
                        "Brightness",
                        &mut cfg.aura_brightness_pct,
                        0..=100,
                        "%",
                    )
                    .changed()
                    {
                        aura_dirty = true;
                    }

                    if labeled_slider_u8(
                        ui,
                        "Saturation",
                        &mut cfg.aura_saturation_pct,
                        0..=100,
                        "%",
                    )
                    .changed()
                    {
                        aura_dirty = true;
                    }

                    if ui
                        .add(Checkbox::new(
                            &mut cfg.aura_hyper_saturation,
                            "Hyper Saturation (pure-die vivid boost)",
                        ))
                        .changed()
                    {
                        aura_dirty = true;
                    }

                    if aura_dirty {
                        {
                            let mut c = self.ctrl.config.lock();
                            c.aura_mode = cfg.aura_mode;
                            c.aura_speed = cfg.aura_speed;
                            c.aura_color = cfg.aura_color;
                            c.aura_ryuo_style = cfg.aura_ryuo_style;
                            c.aura_brightness_pct = cfg.aura_brightness_pct;
                            c.aura_saturation_pct = cfg.aura_saturation_pct;
                            c.aura_hyper_saturation = cfg.aura_hyper_saturation;
                            let _ = c.save();
                        }
                        if cfg.aura_mode == AuraMode::Off
                            || cfg.aura_mode == AuraMode::Static
                            || cfg.aura_brightness_pct == 0
                        {
                            match self.ctrl.apply_aura() {
                                Ok(()) => self.aura_feedback.clear(),
                                Err(e) => self.aura_feedback = e,
                            }
                        } else {
                            self.aura_feedback.clear();
                        }
                    }

                    if !self.aura_feedback.is_empty() {
                        ui.styled_text(
                            &self.aura_feedback,
                            TextStyle::new(ui.ctx.theme.caption_size),
                            ROG_AMBER,
                        );
                    }
                });
            } else {
                section(ui, "GPU & Display", |ui| {
                    let mode = cfg.active_mode;
                    let mut prof = cfg.profile(mode).clone();
                    let mut gpu_dirty = false;

                    if let Some(ref g) = snap.gpu {
                        ui.horizontal(|ui| {
                            ui.strong(&g.name);
                            if ui.add(Checkbox::new(&mut prof.apply_gpu, "Auto")).changed() {
                                gpu_dirty = true;
                            }
                        });
                        let mut stats = format!(
                            "{:.0}°C  •  {:.1}W / {}W",
                            g.temp_c.unwrap_or(0.0),
                            g.power_w.unwrap_or(0.0),
                            g.power_limit_w
                        );
                        if let (Some(used), Some(tot)) = (g.vram_used_mb, g.vram_total_mb) {
                            stats.push_str(&format!(
                                "  •  {:.1}/{:.0} GB",
                                used as f32 / 1024.0,
                                tot as f32 / 1024.0
                            ));
                        }
                        ui.caption(&stats);

                        let mut lim = prof.gpu_power_watts.clamp(g.min_power_w, g.max_power_w);
                        let resp = labeled_slider_u32(
                            ui,
                            "Power Limit",
                            &mut lim,
                            g.min_power_w..=g.max_power_w,
                            "W",
                        );
                        if resp.changed() {
                            prof.gpu_power_watts = lim;
                            gpu_dirty = true;
                        }
                        if resp.released || (resp.changed() && !resp.held) {
                            match self.ctrl.gpu.set_power_limit_watts(lim) {
                                Ok(w) => ui.ctx.toast(Some(Icon::Flash), format!("GPU Power Limit -> {w}W")),
                                Err(e) => ui.ctx.toast(Some(Icon::Warning), e),
                            }
                        }

                        if gpu_dirty {
                            let mut c = self.ctrl.config.lock();
                            *c.profile_mut(mode) = prof;
                            let _ = c.save();
                        }
                    } else {
                        ui.caption("NVML unavailable on this host.");
                    }

                    ui.separator();

                    if let Some(ref d) = disp {
                        ui.caption(&format!(
                            "{} • {}×{} @ {} Hz",
                            d.friendly_name, d.width, d.height, d.current_hz
                        ));
                        ui.horizontal(|ui| {
                            for &hz in d.available_hz.iter().take(4) {
                                let active = d.current_hz == hz;
                                let lbl = format!("{hz} Hz");
                                let btn = if active {
                                    Button::new(&lbl).small().prominent()
                                } else {
                                    Button::new(&lbl).small()
                                };
                                if ui.add(btn).clicked() {
                                    self.ctrl.set_refresh_rate(hz);
                                    ui.ctx.toast(Some(Icon::Window), format!("Display -> {hz} Hz"));
                                }
                            }
                        });
                    } else {
                        ui.caption("No active display detected.");
                    }
                });

                ui.space(2.0);

                section(ui, "RYUO III Pixel Matrix", |ui| {
                    let mx_info = self.ctrl.matrix.info();
                    ui.horizontal(|ui| {
                        if mx_info.is_ready() {
                            status_pill(ui, "22×16 Ready", ROG_GREEN);
                        } else if mx_info.is_detected() {
                            status_pill(ui, "HID Only", ROG_AMBER);
                        } else {
                            status_pill(ui, "Preview Only", ROG_CYAN);
                        }
                        ui.caption(&format!(
                            "{} • {}°",
                            cfg.matrix.mode.label(),
                            cfg.matrix.rotation_deg
                        ));
                    });

                    let mut en = cfg.matrix.enabled;
                    if ui
                        .add(Toggle::new(&mut en).label("Matrix Display Active").tint(ROG_RED))
                        .changed()
                    {
                        let mut c = self.ctrl.config.lock();
                        c.matrix.enabled = en;
                        let _ = c.save();
                    }

                    ui.space(4.0);
                    if ui
                        .add(
                            Button::new("Configure Pixel Matrix")
                                .icon(Icon::Grid)
                                .prominent(),
                        )
                        .clicked()
                    {
                        self.tab_idx = 2;
                        self.on_tab_changed();
                    }
                });
            }
        });
    }

    fn draw_fans_power_tab(&mut self, ui: &mut Ui) {
        let mode = self.ctrl.config.lock().active_mode;
        let snap = self.ctrl.sensors.lock().clone();
        let clamp_grid = self.ctrl.config.lock().clamp_fan_grid;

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

        ui.grid(2, 12.0, |ui, col| {
            if col == 0 {
                section(ui, "9800X3D PBO Power & Boost", |ui| {
                    let mut prof = self.ctrl.config.lock().profile(mode).clone();
                    let mut changed = false;

                    if ui
                        .add(Toggle::new(&mut prof.apply_power).label("Apply on Mode"))
                        .changed()
                    {
                        changed = true;
                    }
                    ui.grid(2, 10.0, |ui, c_idx| {
                        if c_idx == 0 {
                            if labeled_slider_u32(ui, "PPT Limit", &mut prof.ppt_watts, 30..=200, "W")
                                .changed()
                            {
                                changed = true;
                            }
                        } else if labeled_slider_u32(
                            ui,
                            "TDC Limit",
                            &mut prof.tdc_amps,
                            20..=160,
                            "A",
                        )
                        .changed()
                        {
                            changed = true;
                        }
                    });
                    ui.grid(2, 10.0, |ui, c_idx| {
                        if c_idx == 0 {
                            if labeled_slider_u32(ui, "EDC Limit", &mut prof.edc_amps, 30..=220, "A")
                                .changed()
                            {
                                changed = true;
                            }
                        } else if labeled_slider_u32(
                            ui,
                            "TjMax",
                            &mut prof.tjmax_c,
                            65..=95,
                            "°C",
                        )
                        .changed()
                        {
                            changed = true;
                        }
                    });

                    let mut boost_f = prof.pbo_boost_mhz as f32;
                    ui.horizontal(|ui| {
                        ui.caption("PBO Boost Override");
                        ui.space(8.0);
                        ui.strong(&format!("+{} MHz", prof.pbo_boost_mhz));
                    });
                    if ui
                        .add(Slider::new(&mut boost_f, 0.0..=200.0).step(25.0))
                        .changed()
                    {
                        prof.pbo_boost_mhz = boost_f.round() as u16;
                        changed = true;
                    }

                    ui.grid(2, 10.0, |ui, c_idx| {
                        if c_idx == 0 {
                            let mut scalar = prof.pbo_scalar.clamp(1, 10) as i32;
                            ui.caption(&format!("Scalar: {scalar}x"));
                            if ui.add(Stepper::new(&mut scalar, 1..=10)).changed() {
                                prof.pbo_scalar = scalar as u8;
                                changed = true;
                            }
                        } else {
                            let mut boost_idx = CPU_BOOST_MODES
                                .iter()
                                .position(|&(id, _, _)| id == prof.cpu_boost)
                                .unwrap_or(0);
                            let boost_labels: Vec<&str> =
                                CPU_BOOST_MODES.iter().map(|&(_, lbl, _)| lbl).collect();
                            ui.caption("OS Boost:");
                            let w = ui.available_width().min(168.0);
                            if ComboBox::new(&mut boost_idx, &boost_labels)
                                .width(w)
                                .show(ui)
                            {
                                let id = CPU_BOOST_MODES[boost_idx].0;
                                prof.cpu_boost = id;
                                power::set_cpu_boost(id);
                                changed = true;
                            }
                        }
                    });

                    if changed {
                        let mut c = self.ctrl.config.lock();
                        *c.profile_mut(mode) = prof;
                        let _ = c.save();
                    }

                    ui.horizontal(|ui| {
                        if ui.prominent_button("Apply PBO Now").clicked() {
                            self.ryzen_feedback = self.ctrl.apply_pbo_for(mode);
                        }
                        if ui.button("Reset OC").clicked() {
                            self.ryzen_feedback = self.ctrl.ryzen.reset_oc();
                        }
                    });
                });
            } else {
                section(ui, "Curve Optimizer (9800X3D)", |ui| {
                    let ryzen_st = self.ctrl.ryzen.backend_status();
                    let mut prof = self.ctrl.config.lock().profile(mode).clone();
                    let mut co_dirty = false;

                    ui.horizontal(|ui| {
                        status_pill(
                            ui,
                            ryzen_st.label(),
                            if ryzen_st.is_ready() { ROG_GREEN } else { ROG_AMBER },
                        );
                        if ui
                            .add(Checkbox::new(&mut prof.apply_co, "Auto-Apply"))
                            .changed()
                        {
                            co_dirty = true;
                        }
                    });

                    ui.caption(&self.ctrl.ryzen.info_summary());

                    if ui
                        .add(Toggle::new(&mut prof.co_per_core_enabled).label("Per-Core CO (8 Cores)"))
                        .changed()
                    {
                        co_dirty = true;
                    }

                    if !prof.co_per_core_enabled {
                        if labeled_slider_i32(
                            ui,
                            "All-Core CO",
                            &mut prof.co_all_core,
                            -50..=30,
                            "steps",
                        )
                        .changed()
                        {
                            co_dirty = true;
                        }
                    } else {
                        for row in 0..4 {
                            ui.grid(2, 8.0, |ui, c_idx| {
                                let core = row * 2 + c_idx;
                                if labeled_slider_i32(
                                    ui,
                                    &format!("Core {core}"),
                                    &mut prof.co_per_core[core],
                                    -50..=30,
                                    "",
                                )
                                .changed()
                                {
                                    co_dirty = true;
                                }
                            });
                        }
                    }

                    if co_dirty {
                        let mut c = self.ctrl.config.lock();
                        *c.profile_mut(mode) = prof;
                        let _ = c.save();
                    }

                    ui.horizontal(|ui| {
                        if ui.prominent_button("Apply CO").clicked() {
                            self.ryzen_feedback = self.ctrl.apply_co_for(mode);
                        }
                        if ui.button("Read PM Table").clicked() {
                            match self.ctrl.read_smu_pm_table() {
                                Some(r) => {
                                    self.ryzen_feedback = format!(
                                        "PPT {:.1}W | TDC {:.1}W | EDC {:.1}W | Tctl {:.0}°C",
                                        r.stapm_w, r.slow_w, r.fast_w, r.tctl_temp_c
                                    );
                                }
                                None => {
                                    self.ryzen_feedback =
                                        "PM Table unavailable (requires PawnIO + Admin)".into();
                                }
                            }
                        }
                    });
                    if self.ctrl.ryzen.smu.status() != PawnStatus::Connected
                        && ui.button("Retry Backends").clicked()
                    {
                        self.ctrl.ryzen.retry_backends();
                        self.ctrl.mobo.probe();
                    }

                    if !self.ryzen_feedback.is_empty() {
                        ui.styled_text(
                            &self.ryzen_feedback,
                            TextStyle::new(ui.ctx.theme.caption_size),
                            ROG_CYAN,
                        );
                    }
                });
            }
        });

        section(ui, "Motherboard 8-Point Fan Curves", |ui| {
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut fan_changed = false;

            ui.horizontal(|ui| {
                let fan_labels: Vec<&str> = MoboFan::ALL.iter().map(|f| f.label()).collect();
                ui.add(Segmented::new(&mut self.selected_fan_idx, &fan_labels));
                ui.space(8.0);
                if ui
                    .add(Checkbox::new(&mut prof.apply_fans, "Apply Custom"))
                    .changed()
                {
                    fan_changed = true;
                }
                let mut clamp = clamp_grid;
                if ui.add(Checkbox::new(&mut clamp, "Clamp Grid")).changed() {
                    let mut c = self.ctrl.config.lock();
                    c.clamp_fan_grid = clamp;
                    let _ = c.save();
                }
                if ui.add(Button::new("Factory Defaults").small()).clicked() {
                    self.ctrl.load_factory_fan_curves(mode);
                    ui.ctx.toast(
                        Some(Icon::Sliders),
                        format!("Restored factory fans for {}", mode.label()),
                    );
                    return;
                }
            });

            let (fan_title, curve, rpm, color) = match self.selected_fan() {
                MoboFan::CpuFan => (
                    "CPU Fan",
                    &mut prof.cpu_fan,
                    snap.mobo.cpu_fan_rpm,
                    ROG_CYAN,
                ),
                MoboFan::ChassisFan => (
                    "Chassis Fan",
                    &mut prof.chassis_fan,
                    snap.mobo.chassis_fan_rpm,
                    ROG_GREEN,
                ),
                MoboFan::AioPump => (
                    "AIO Pump",
                    &mut prof.aio_pump,
                    snap.mobo.aio_pump_rpm,
                    ROG_RED,
                ),
            };
            if fan_curve_editor(
                ui,
                "mobo_fan_chart",
                fan_title,
                curve,
                color,
                snap.cpu.temp_c.or(snap.mobo.mobo_temp_c),
                rpm,
                clamp_grid,
            ) {
                fan_changed = true;
            }

            if fan_changed {
                {
                    let mut c = self.ctrl.config.lock();
                    *c.profile_mut(mode) = prof.clone();
                    let _ = c.save();
                }
                if prof.apply_fans {
                    self.ctrl.apply_fan_curves_for(mode);
                }
            }
        });
    }

    fn draw_matrix_tab(&mut self, ui: &mut Ui) {
        let mut m_cfg = self.ctrl.config.lock().matrix.clone();
        let mut dirty = false;
        let info = self.ctrl.matrix.info();
        let preview = self.ctrl.matrix_preview.lock().clone();
        let (media_dims, media_err) = self.ctrl.matrix_media_status.lock().clone();

        // 1. Animation & Effects (Top Selector)
        section(ui, "Animation & Effects", |ui| {
            let cols = 5usize;
            for chunk in MatrixMode::ALL.chunks(cols) {
                ui.grid(cols, 6.0, |ui, c_idx| {
                    if let Some(&mode) = chunk.get(c_idx) {
                        let active = m_cfg.mode == mode;
                        let btn = if active {
                            Button::new(mode.label()).small().prominent()
                        } else {
                            Button::new(mode.label()).small()
                        };
                        if ui.add(btn).clicked() {
                            m_cfg.mode = mode;
                            if mode != MatrixMode::Off {
                                m_cfg.enabled = true;
                            }
                            dirty = true;
                        }
                    }
                });
            }

            match m_cfg.mode {
                MatrixMode::AlignCalibration => {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.caption("Test Pattern:");
                        for pat in CalibrationPattern::ALL {
                            let active = m_cfg.calibration_pattern == pat;
                            let btn = if active {
                                Button::new(pat.label()).small().prominent()
                            } else {
                                Button::new(pat.label()).small()
                            };
                            if ui.add(btn).clicked() {
                                m_cfg.calibration_pattern = pat;
                                dirty = true;
                            }
                        }
                    });
                    let hint = match m_cfg.calibration_pattern {
                        CalibrationPattern::Orientation => "Align ↑: Cyan UP arrow, red bottom bar, green right dot for mounting angle.",
                        CalibrationPattern::Geometry => "Grid & Cross: Circular rim, R/G center crosshairs, and 4 quadrant dots to check bezel clipping.",
                        CalibrationPattern::GammaRamp => "Gamma Ramp: 8 brightness steps (5%–100%) in White (top) and R/G/B bands (bottom).",
                        CalibrationPattern::SparkTest => "Spark Dots: 4 brightness cols (25–100%) × 3 dot sizes (1-LED, 2-LED, cluster) — great for calibrating spark visibility.",
                        CalibrationPattern::ColorBars => "Color Bars: Full-saturation RGBCMY spectrum + bottom white reference bar.",
                    };
                    ui.caption(hint);
                }
                MatrixMode::Fire => {
                    ui.separator();
                    ui.grid(2, 12.0, |ui, c_idx| {
                        if c_idx == 0 {
                            ui.horizontal(|ui| {
                                ui.caption("Fire Style:");
                                let mut pal_idx = FirePalette::ALL
                                    .iter()
                                    .position(|&p| p == m_cfg.fire_palette)
                                    .unwrap_or(0);
                                let pal_labels: Vec<&str> =
                                    FirePalette::ALL.iter().map(|p| p.label()).collect();
                                if ui.add(Segmented::new(&mut pal_idx, &pal_labels)).changed() {
                                    m_cfg.fire_palette = FirePalette::ALL[pal_idx];
                                    dirty = true;
                                }
                            });
                        } else if ui
                            .add(
                                Toggle::new(&mut m_cfg.fire_sparks_enabled)
                                    .label("Shooting Sparks"),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                    });

                    if labeled_slider_u8(
                        ui,
                        "Flame Intensity",
                        &mut m_cfg.fire_intensity_pct,
                        0..=100,
                        "%",
                    )
                    .changed()
                    {
                        dirty = true;
                    }

                    if m_cfg.fire_palette == FirePalette::TwoColor {
                        ui.horizontal(|ui| {
                            ui.caption("Base:");
                            let mut c1 = rgb_to_color(m_cfg.fire_color_base);
                            if ui.color_picker(&mut c1).changed() {
                                m_cfg.fire_color_base = color_to_rgb(c1);
                                dirty = true;
                            }
                            ui.space(8.0);
                            ui.caption("Core / Sparks:");
                            let mut c2 = rgb_to_color(m_cfg.fire_color_tip);
                            if ui.color_picker(&mut c2).changed() {
                                m_cfg.fire_color_tip = color_to_rgb(c2);
                                dirty = true;
                            }
                            ui.space(6.0);
                            if ui.add(Button::new("Swap").small()).clicked() {
                                std::mem::swap(
                                    &mut m_cfg.fire_color_base,
                                    &mut m_cfg.fire_color_tip,
                                );
                                dirty = true;
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.caption("Presets:");
                            for (name, base, tip) in [
                                ("Campfire", [255, 42, 10], [255, 220, 75]),
                                ("Ice Blue", [20, 70, 255], [90, 245, 255]),
                                ("Arcane", [145, 20, 255], [255, 110, 235]),
                                ("Toxic", [15, 190, 65], [200, 255, 80]),
                            ] {
                                if ui.add(Button::new(name).small()).clicked() {
                                    m_cfg.fire_color_base = base;
                                    m_cfg.fire_color_tip = tip;
                                    dirty = true;
                                }
                            }
                        });
                    }
                }
                MatrixMode::GtaViHud => {
                    ui.separator();
                    let bound_port = crate::gta_hud::listener_bound_port()
                        .unwrap_or(m_cfg.gta_hud_port);
                    let pkts = crate::gta_hud::packet_count();
                    ui.horizontal(|ui| {
                        status_pill(
                            ui,
                            &format!("UDP 127.0.0.1:{bound_port} • {pkts} pkts"),
                            ROG_CYAN,
                        );
                        if ui.add(Button::new("Copy Rust Hook").small()).clicked() {
                            let snippet = format!(
                                "use g_helper_x3d::gta_hud::GtaHudClient;\n\
                                 let hud = GtaHudClient::local_default()?;\n\
                                 hud.set_health(85)?;\n\
                                 hud.set_armor(50)?;\n\
                                 hud.set_stamina(90)?;\n\
                                 hud.set_ammo(24, 30, 180)?;\n\
                                 hud.set_wanted(3, true)?;"
                            );
                            ui.ctx.copy_text(snippet);
                            ui.ctx.toast(
                                Some(Icon::Copy),
                                "Copied GtaHudClient Rust snippet",
                            );
                        }
                    });

                    if ui
                        .add(Toggle::new(&mut m_cfg.gta_hud_demo).label("Auto Demo Mode"))
                        .changed()
                    {
                        dirty = true;
                    }

                    if !m_cfg.gta_hud_demo {
                        let mut st = crate::gta_hud::get_state();
                        let mut hud_changed = false;
                        ui.grid(2, 10.0, |ui, c_idx| {
                            if c_idx == 0 {
                                if labeled_slider_u8(ui, "Health", &mut st.health, 0..=100, "%")
                                    .changed()
                                {
                                    hud_changed = true;
                                }
                            } else if labeled_slider_u8(ui, "Armor", &mut st.armor, 0..=100, "%")
                                .changed()
                            {
                                hud_changed = true;
                            }
                        });
                        ui.grid(2, 10.0, |ui, c_idx| {
                            if c_idx == 0 {
                                if labeled_slider_u8(
                                    ui,
                                    "Stamina",
                                    &mut st.stamina,
                                    0..=100,
                                    "%",
                                )
                                .changed()
                                {
                                    hud_changed = true;
                                }
                            } else {
                                let mut clip_u8 = st.ammo_clip.min(60) as u8;
                                if labeled_slider_u8(ui, "Ammo Clip", &mut clip_u8, 0..=60, "")
                                    .changed()
                                {
                                    st.ammo_clip = clip_u8 as u16;
                                    st.ammo_clip_max =
                                        st.ammo_clip_max.max(st.ammo_clip).max(30);
                                    hud_changed = true;
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.caption("Wanted:");
                            for stars in 0..=5u8 {
                                let active = st.wanted_level == stars;
                                let lbl = if stars == 0 {
                                    "0★".to_string()
                                } else {
                                    format!("{stars}★")
                                };
                                let btn = if active {
                                    Button::new(&lbl).small().prominent()
                                } else {
                                    Button::new(&lbl).small()
                                };
                                if ui.add(btn).clicked() {
                                    st.wanted_level = stars;
                                    hud_changed = true;
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui
                                .add(Checkbox::new(&mut st.wanted_flashing, "Police Strobe"))
                                .changed()
                            {
                                hud_changed = true;
                            }
                            if ui
                                .add(Checkbox::new(&mut st.reloading, "Reloading"))
                                .changed()
                            {
                                hud_changed = true;
                            }
                        });
                        if hud_changed {
                            crate::gta_hud::set_state(st);
                        }
                    }
                }
                MatrixMode::Telemetry => {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.caption("Telemetry:");
                        for src in MatrixTelemetrySource::ALL {
                            let active = m_cfg.telemetry_source == src;
                            let btn = if active {
                                Button::new(src.label()).small().prominent()
                            } else {
                                Button::new(src.label()).small()
                            };
                            if ui.add(btn).clicked() {
                                m_cfg.telemetry_source = src;
                                dirty = true;
                            }
                        }
                    });
                }
                MatrixMode::ScrollingText => {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.caption("Banner Text:");
                        if ui
                            .add(TextEdit::new(&mut m_cfg.custom_text).width(280.0))
                            .changed()
                        {
                            dirty = true;
                        }
                    });
                }
                MatrixMode::CustomMedia => {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.caption("GIF / Image:");
                        if ui
                            .add(
                                TextEdit::new(&mut m_cfg.media_path)
                                    .hint("Select or drop a .gif, .png, .jpg, or .bmp...")
                                    .width(320.0),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui.prominent_button("Browse...").clicked() {
                            if let Some(chosen) = pick_media_file_dialog() {
                                m_cfg.media_path = chosen;
                                m_cfg.enabled = true;
                                dirty = true;
                            }
                        }
                    });
                    if let Some((w, h, frames)) = media_dims {
                        ui.styled_text(
                            &format!("Loaded: {w}×{h}, {frames} frame(s)"),
                            TextStyle::new(ui.ctx.theme.caption_size),
                            ROG_GREEN,
                        );
                    } else if let Some(ref err) = media_err {
                        ui.styled_text(err, TextStyle::new(ui.ctx.theme.caption_size), ROG_AMBER);
                    }
                    if !self.matrix_media_presets.is_empty() {
                        ui.caption("Armoury Crate GIFs:");
                        for chunk in self.matrix_media_presets.chunks(3) {
                            ui.horizontal(|ui| {
                                for p in chunk {
                                    let name = p
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("anim.gif");
                                    let p_str = p.to_string_lossy().to_string();
                                    let sel = m_cfg.media_path == p_str;
                                    let btn = if sel {
                                        Button::new(name).small().prominent()
                                    } else {
                                        Button::new(name).small()
                                    };
                                    if ui.add(btn).clicked() {
                                        m_cfg.media_path = p_str;
                                        m_cfg.enabled = true;
                                        dirty = true;
                                    }
                                }
                            });
                        }
                    }
                }
                MatrixMode::ScreenMirror => {
                    ui.separator();
                    let mut thumb_dims: Option<(i32, i32)> = None;
                    {
                        let thumb_guard = self.ctrl.matrix_screen_thumb.lock();
                        if let Some(ref t) = *thumb_guard {
                            thumb_dims = Some((t.screen_w, t.screen_h));
                            if t.generation != self.screen_thumb_gen {
                                if let Some(old) = self.screen_thumb_img.take() {
                                    ui.ctx.remove_image(old);
                                }
                                self.screen_thumb_img = Some(ui.ctx.add_image(
                                    t.width as u32,
                                    t.height as u32,
                                    t.rgba.clone(),
                                ));
                                self.screen_thumb_gen = t.generation;
                            }
                        }
                    }

                    let (sw, sh) = thumb_dims.unwrap_or((3840, 2160));
                    let avail_w = ui.available_width().max(220.0);
                    let aspect = (sh as f32 / sw.max(1) as f32).clamp(0.25, 1.0);
                    let canvas_h = (avail_w * aspect).clamp(110.0, 230.0);
                    let canvas_w = (canvas_h / aspect).min(avail_w);

                    ui.horizontal(|ui| {
                        ui.strong("Circular Screen Region");
                        let cap_px = (m_cfg.screen_radius_pct * sw.min(sh) as f32 * 2.0)
                            .max(32.0)
                            .round() as i32;
                        let cx_px = (m_cfg.screen_center_x * sw as f32).round() as i32;
                        let cy_px = (m_cfg.screen_center_y * sh as f32).round() as i32;
                        ui.caption(&format!("{cap_px}×{cap_px} px @ ({cx_px}, {cy_px})"));
                    });

                    let resp = ui
                        .allocate_response(vec2(canvas_w, canvas_h), Sense::Drag)
                        .on_hover_text(
                            ui,
                            "Click/drag inside to move circle • Drag perimeter or white handle to resize",
                        );
                    let rect = resp.rect;
                    let min_dim = rect.width().min(rect.height());
                    let c_pos = vec2(
                        rect.min.x + m_cfg.screen_center_x * rect.width(),
                        rect.min.y + m_cfg.screen_center_y * rect.height(),
                    );
                    let r_ui = (m_cfg.screen_radius_pct * min_dim).max(8.0);
                    let handle_pos = vec2(c_pos.x + r_ui, c_pos.y);

                    if resp.pressed {
                        if let Some(ptr) = resp.pointer {
                            let dist_c = (ptr - c_pos).length();
                            let dist_h = (ptr - handle_pos).length();
                            self.screen_dragging_radius =
                                dist_h < 16.0 || (dist_c - r_ui).abs() < 9.0;
                        }
                    }
                    if resp.held {
                        ui.ctx.cursor = Cursor::Grab;
                        if let Some(ptr) = resp.pointer {
                            if self.screen_dragging_radius {
                                let dist = (ptr - c_pos).length();
                                m_cfg.screen_radius_pct = (dist / min_dim).clamp(0.03, 0.50);
                            } else {
                                m_cfg.screen_center_x =
                                    ((ptr.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
                                m_cfg.screen_center_y =
                                    ((ptr.y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
                            }
                            dirty = true;
                        }
                    }
                    if resp.released {
                        self.screen_dragging_radius = false;
                    }

                    let placeholder = if self.screen_thumb_img.is_none() {
                        Some(ui.layout_text(
                            "Capturing screen preview...",
                            &TextStyle::new(12.0),
                        ))
                    } else {
                        None
                    };
                    let mut p = ui.painter();
                    p.fill(rect, Corner::Radius(10.0), Color::hex(0x0C0E12));
                    if let Some(id) = self.screen_thumb_img {
                        p.image(
                            rect,
                            Corner::Radius(10.0),
                            id,
                            crate::ui::app::uv_full(),
                            Color::WHITE,
                        );
                    } else if let Some(ref l) = placeholder {
                        p.text_centered(rect, l, Color::gray(0.55), 1.0);
                    }
                    p.stroke(rect, Corner::Radius(10.0), 1.0, Color::hex(0x383E4E));
                    p.arc(c_pos, r_ui, 3.6, 0.0, TAU, Color::black(0.6), Color::black(0.6));
                    p.arc(c_pos, r_ui, 1.8, 0.0, TAU, ROG_CYAN, ROG_CYAN);
                    p.line(
                        vec2(c_pos.x - 5.0, c_pos.y),
                        vec2(c_pos.x + 5.0, c_pos.y),
                        1.4,
                        Color::WHITE,
                    );
                    p.line(
                        vec2(c_pos.x, c_pos.y - 5.0),
                        vec2(c_pos.x, c_pos.y + 5.0),
                        1.4,
                        Color::WHITE,
                    );
                    let handle_rect = Rect::from_center_size(handle_pos, Vec2::splat(10.0));
                    p.fill(handle_rect, Corner::Capsule, Color::WHITE);
                    p.stroke(handle_rect, Corner::Capsule, 1.6, ROG_CYAN);

                    ui.horizontal(|ui| {
                        for (lbl, cx, cy, rad) in [
                            ("Center", 0.50f32, 0.50f32, 0.18f32),
                            ("Top-L", 0.15, 0.20, 0.14),
                            ("Top-R", 0.85, 0.20, 0.14),
                            ("Bot-L", 0.15, 0.80, 0.14),
                            ("Bot-R", 0.85, 0.80, 0.14),
                            ("Full H", 0.50, 0.50, 0.48),
                        ] {
                            if ui.add(Button::new(lbl).small()).clicked() {
                                m_cfg.screen_center_x = cx;
                                m_cfg.screen_center_y = cy;
                                m_cfg.screen_radius_pct = rad;
                                dirty = true;
                            }
                        }
                    });

                    let mut rad_pct =
                        ((m_cfg.screen_radius_pct - 0.03) / 0.47 * 100.0).clamp(0.0, 100.0);
                    if labeled_slider_f32(ui, "Radius", &mut rad_pct, 0.0..=100.0, "%", 0).changed()
                    {
                        m_cfg.screen_radius_pct =
                            (0.03 + (rad_pct / 100.0) * 0.47).clamp(0.03, 0.50);
                        dirty = true;
                    }
                    ui.grid(2, 10.0, |ui, c_idx| {
                        if c_idx == 0 {
                            let mut x_pct = m_cfg.screen_center_x * 100.0;
                            if labeled_slider_f32(ui, "Center X", &mut x_pct, 0.0..=100.0, "%", 0)
                                .changed()
                            {
                                m_cfg.screen_center_x = (x_pct / 100.0).clamp(0.0, 1.0);
                                dirty = true;
                            }
                            let mut sat_pct =
                                ((m_cfg.screen_saturation - 0.5) / 1.5 * 100.0).clamp(0.0, 100.0);
                            if labeled_slider_f32(
                                ui,
                                "Saturation",
                                &mut sat_pct,
                                0.0..=100.0,
                                "%",
                                0,
                            )
                            .changed()
                            {
                                m_cfg.screen_saturation =
                                    (0.5 + (sat_pct / 100.0) * 1.5).clamp(0.5, 2.0);
                                dirty = true;
                            }
                        } else {
                            let mut y_pct = m_cfg.screen_center_y * 100.0;
                            if labeled_slider_f32(ui, "Center Y", &mut y_pct, 0.0..=100.0, "%", 0)
                                .changed()
                            {
                                m_cfg.screen_center_y = (y_pct / 100.0).clamp(0.0, 1.0);
                                dirty = true;
                            }
                            let mut gam_pct =
                                ((m_cfg.screen_gamma - 0.5) / 1.7 * 100.0).clamp(0.0, 100.0);
                            if labeled_slider_f32(
                                ui,
                                "Gamma",
                                &mut gam_pct,
                                0.0..=100.0,
                                "%",
                                0,
                            )
                            .changed()
                            {
                                m_cfg.screen_gamma =
                                    (0.5 + (gam_pct / 100.0) * 1.7).clamp(0.5, 2.2);
                                dirty = true;
                            }
                        }
                    });
                }
                _ => {}
            }
        });

        // 2. Preview & Controls Deck (Balanced 2-Column)
        ui.grid(2, 12.0, |ui, col| {
            if col == 0 {
                section(ui, "Live 22×16 Circular Preview", |ui| {
                    let avail_w = ui.available_width().max(220.0);
                    let preview_h = avail_w.clamp(228.0, 260.0);
                    let rect = ui.allocate(vec2(avail_w, preview_h));
                    let center = rect.center();
                    let radius = (preview_h * 0.455).min(avail_w * 0.455);
                    let halo_d = (radius * 0.118).clamp(10.5, 13.5);
                    let dot_d = (radius * 0.064).clamp(5.8, 7.2);
                    let top_label = ui.layout_text(
                        "TOP ↑",
                        &TextStyle::new(10.0).weight(Weight::Semibold),
                    );
                    let mut p = ui.painter();

                    let bezel = Rect::from_center_size(center, Vec2::splat((radius + 6.0) * 2.0));
                    p.fill(bezel, Corner::Capsule, Color::hex(0x0A0C10));
                    p.stroke(bezel, Corner::Capsule, 1.8, Color::hex(0x383E4E));
                    p.text(
                        vec2(center.x - top_label.size.x * 0.5, center.y - radius + 4.0),
                        &top_label,
                        ROG_CYAN,
                    );

                    for r in 0..MATRIX_ROWS {
                        for c in 0..MATRIX_COLS {
                            if LED_MAP[r][c] == 0 {
                                continue;
                            }
                            let (nx, ny) = physical_led_norm(c, r);
                            let (ux, uy) =
                                rotate_to_upright(nx, ny, m_cfg.rotation_deg, m_cfg.flip_h);
                            let pos = vec2(
                                center.x + ux * (radius * 0.83),
                                center.y + uy * (radius * 0.83),
                            );
                            let rgb = preview.grid[r][c];
                            let is_lit = rgb[0] > 4 || rgb[1] > 4 || rgb[2] > 4;
                            let led_col = if is_lit {
                                rgb_to_color(rgb)
                            } else {
                                Color::hex(0x1C202A)
                            };
                            if is_lit {
                                p.fill(
                                    Rect::from_center_size(pos, Vec2::splat(halo_d)),
                                    Corner::Capsule,
                                    led_col.alpha(0.24),
                                );
                            }
                            p.fill(
                                Rect::from_center_size(pos, Vec2::splat(dot_d)),
                                Corner::Capsule,
                                led_col,
                            );
                        }
                    }

                    ui.horizontal_centered(|ui| {
                        ui.caption(&format!(
                            "{} • {}° • {}% • {} FPS",
                            m_cfg.mode.label(),
                            m_cfg.rotation_deg,
                            m_cfg.brightness_pct,
                            m_cfg.fps
                        ));
                    });
                });
            } else {
                section(ui, "RYUO III Controls", |ui| {
                    if ui
                        .add(Toggle::new(&mut m_cfg.enabled).label("Matrix Enabled").tint(ROG_RED))
                        .changed()
                    {
                        dirty = true;
                    }

                    if info.is_ready() {
                        status_pill(
                            ui,
                            &format!("HID + WinUSB Ready • {} frames", info.frames_sent),
                            ROG_GREEN,
                        );
                    } else if info.is_detected() {
                        status_pill(
                            ui,
                            &format!(
                                "Partial (HID={}, WinUSB={})",
                                info.hid_detected, info.winusb_detected
                            ),
                            ROG_AMBER,
                        );
                    } else {
                        ui.caption("Hardware not detected (preview active)");
                    }

                    if let Some(ref err) = info.last_error {
                        ui.styled_text(err, TextStyle::new(ui.ctx.theme.caption_size), ROG_AMBER);
                        if info.access_denied && ui.add(Button::new("Open Services").small()).clicked()
                        {
                            self.ctrl.refresh_services();
                            self.tab_idx = 6;
                            self.on_tab_changed();
                        }
                    }

                    if labeled_slider_u8(ui, "Brightness", &mut m_cfg.brightness_pct, 0..=100, "%")
                        .changed()
                    {
                        dirty = true;
                    }
                    if labeled_slider_u8(ui, "Speed", &mut m_cfg.speed_pct, 0..=100, "%").changed()
                    {
                        dirty = true;
                    }

                    ui.horizontal(|ui| {
                        ui.caption("FPS:");
                        let fps_vals = [15u8, 20, 30];
                        let mut fps_idx = fps_vals.iter().position(|&f| f == m_cfg.fps).unwrap_or(1);
                        if ui
                            .add(Segmented::new(&mut fps_idx, &["15", "20", "30"]))
                            .changed()
                        {
                            m_cfg.fps = fps_vals[fps_idx];
                            dirty = true;
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.caption("Primary:");
                        let mut c1 = rgb_to_color(m_cfg.color_primary);
                        if ui.color_picker(&mut c1).changed() {
                            m_cfg.color_primary = color_to_rgb(c1);
                            dirty = true;
                        }
                        ui.space(8.0);
                        ui.caption("Secondary:");
                        let mut c2 = rgb_to_color(m_cfg.color_secondary);
                        if ui.color_picker(&mut c2).changed() {
                            m_cfg.color_secondary = color_to_rgb(c2);
                            dirty = true;
                        }
                    });

                    if ui
                        .add(Checkbox::new(
                            &mut m_cfg.edge_fade,
                            "Edge Fade (1.5–2 px outer vignette)",
                        ))
                        .changed()
                    {
                        dirty = true;
                    }
                });
            }
        });

        // 3. Panel Orientation & Calibration (0° - 359°)
        section(ui, "Panel Orientation & Calibration", |ui| {
            let calibrating = self.matrix_calibrating_prev_mode.is_some()
                && m_cfg.mode == MatrixMode::AlignCalibration;
            let differs_from_default = m_cfg.rotation_deg != m_cfg.calibrated_rotation_deg
                || m_cfg.flip_h != m_cfg.calibrated_flip_h;

            ui.horizontal(|ui| {
                // Interactive 108x108 Rotation Dial
                let dial_size = 108.0;
                let dial_resp = ui
                    .allocate_response(Vec2::splat(dial_size), Sense::Drag)
                    .on_hover_text(
                        ui,
                        "Drag dial to set angle • Cyan = Top (↑), Red = Bottom (↓)",
                    );
                let dc = dial_resp.rect.center();
                let dr = dial_size * 0.43;

                if dial_resp.pressed || dial_resp.held {
                    ui.ctx.cursor = Cursor::Grab;
                    if let Some(ptr) = dial_resp.pointer {
                        let d = ptr - dc;
                        if d.length() > 4.0 {
                            let deg = d.x.atan2(-d.y).to_degrees().round() as i32;
                            m_cfg.rotation_deg = deg.rem_euclid(360);
                            dirty = true;
                        }
                    }
                }

                let angle_layout = ui.layout_text(
                    &format!("{}°", m_cfg.rotation_deg),
                    &TextStyle::new(11.5).weight(Weight::Semibold),
                );
                let mut p = ui.painter();
                let dial_circle = Rect::from_center_size(dc, Vec2::splat(dr * 2.0));
                p.fill(dial_circle, Corner::Capsule, Color::hex(0x10131A));
                p.stroke(dial_circle, Corner::Capsule, 1.5, Color::hex(0x40485C));
                for step in 0..8 {
                    let a = (step as f32 * 45.0).to_radians();
                    let p1 = vec2(dc.x + a.sin() * (dr - 5.0), dc.y - a.cos() * (dr - 5.0));
                    let p2 = vec2(dc.x + a.sin() * dr, dc.y - a.cos() * dr);
                    p.line(p1, p2, 1.1, Color::hex(0x505A70));
                }

                let ang_rad = (m_cfg.rotation_deg as f32).to_radians();
                let top_dir = vec2(ang_rad.sin(), -ang_rad.cos());
                let top_pt = dc + top_dir * (dr - 6.0);
                let bot_pt = dc - top_dir * (dr - 6.0);

                p.line(dc, bot_pt, 2.2, ROG_RED);
                p.fill(
                    Rect::from_center_size(bot_pt, Vec2::splat(8.0)),
                    Corner::Capsule,
                    ROG_RED,
                );
                p.line(dc, top_pt, 2.4, ROG_CYAN);
                p.fill(
                    Rect::from_center_size(top_pt, Vec2::splat(9.5)),
                    Corner::Capsule,
                    ROG_CYAN,
                );
                let hub = Rect::from_center_size(dc, Vec2::splat(28.0));
                p.fill(hub, Corner::Capsule, Color::hex(0x181C26));
                p.text_centered(hub, &angle_layout, Color::WHITE, 1.0);

                ui.space(12.0);

                ui.vertical(ui.available_width().max(260.0), |ui| {
                    ui.horizontal(|ui| {
                        ui.caption(&format!("Default: {}°", m_cfg.calibrated_rotation_deg));
                        let align_active =
                            m_cfg.enabled && m_cfg.mode == MatrixMode::AlignCalibration;
                        let cal_btn = if align_active {
                            Button::new("Calibrate Top/Bot").small().tinted(ROG_CYAN)
                        } else {
                            Button::new("Calibrate Top/Bot").small()
                        };
                        if ui.add(cal_btn).clicked() {
                            if m_cfg.mode != MatrixMode::AlignCalibration {
                                self.matrix_calibrating_prev_mode = Some(m_cfg.mode);
                            }
                            m_cfg.enabled = true;
                            m_cfg.mode = MatrixMode::AlignCalibration;
                            dirty = true;
                        }

                        let save_highlight = calibrating || differs_from_default;
                        let save_btn = if save_highlight {
                            Button::new("Save Default").small().tinted(ROG_GREEN)
                        } else {
                            Button::new("Save Default").small()
                        };
                        if ui.add(save_btn).clicked() {
                            m_cfg.calibrated_rotation_deg = m_cfg.rotation_deg;
                            m_cfg.calibrated_flip_h = m_cfg.flip_h;
                            if let Some(prev) = self.matrix_calibrating_prev_mode.take() {
                                m_cfg.mode = prev;
                            }
                            dirty = true;
                            ui.ctx.toast(
                                Some(Icon::Check),
                                format!(
                                    "Saved orientation default: {}°",
                                    m_cfg.calibrated_rotation_deg
                                ),
                            );
                        }
                    });

                    ui.horizontal(|ui| {
                        if ui
                            .add(Button::new("Swap Top/Bot").small())
                            .on_hover_text(ui, "Rotate 180° to swap top and bottom")
                            .clicked()
                        {
                            m_cfg.rotation_deg = (m_cfg.rotation_deg + 180).rem_euclid(360);
                            dirty = true;
                        }
                        if differs_from_default
                            && ui
                                .add(
                                    Button::new(&format!(
                                        "Reset ({}°)",
                                        m_cfg.calibrated_rotation_deg
                                    ))
                                    .small(),
                                )
                                .clicked()
                        {
                            m_cfg.rotation_deg = m_cfg.calibrated_rotation_deg;
                            m_cfg.flip_h = m_cfg.calibrated_flip_h;
                            dirty = true;
                        }
                        if calibrating && ui.add(Button::new("Cancel").small()).clicked() {
                            m_cfg.rotation_deg = m_cfg.calibrated_rotation_deg;
                            m_cfg.flip_h = m_cfg.calibrated_flip_h;
                            if let Some(prev) = self.matrix_calibrating_prev_mode.take() {
                                m_cfg.mode = prev;
                            }
                            dirty = true;
                        }
                        if ui.add(Checkbox::new(&mut m_cfg.flip_h, "Flip H")).changed() {
                            dirty = true;
                        }
                    });

                    if labeled_slider_i32(ui, "Angle", &mut m_cfg.rotation_deg, 0..=359, "°")
                        .changed()
                    {
                        dirty = true;
                    }
                });
            });

            ui.horizontal(|ui| {
                for delta in [-45, -5, -1, 1, 5, 45] {
                    let lbl = if delta > 0 {
                        format!("+{delta}°")
                    } else {
                        format!("{delta}°")
                    };
                    if ui.add(Button::new(&lbl).small()).clicked() {
                        m_cfg.rotation_deg = (m_cfg.rotation_deg + delta).rem_euclid(360);
                        dirty = true;
                    }
                }
            });

            ui.horizontal(|ui| {
                for deg in [0, 45, 90, 135, 180, 225, 270, 315] {
                    let active = m_cfg.rotation_deg == deg;
                    let lbl = format!("{deg}°");
                    let btn = if active {
                        Button::new(&lbl).small().prominent()
                    } else {
                        Button::new(&lbl).small()
                    };
                    if ui.add(btn).clicked() {
                        m_cfg.rotation_deg = deg;
                        dirty = true;
                    }
                }
            });
        });

        if dirty {
            let mut c = self.ctrl.config.lock();
            c.matrix = m_cfg;
            c.ensure_profiles();
            let _ = c.save();
        }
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
                    .add(Stepper::new(&mut slots_i32, min_slots..=MAX_TOTAL_CONTROLLERS as i32))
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
                            let tr_col = match d.transport {
                                ControllerTransport::Bluetooth => ROG_CYAN,
                                ControllerTransport::Usb => ROG_GREEN,
                            };
                            ui.strong(&d.name);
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
                            let (btn_lbl, btn_tip) = match d.transport {
                                ControllerTransport::Usb => (
                                    "Reset USB",
                                    "Cycle / re-enumerate this wired USB controller (unplug cable to fully disconnect)",
                                ),
                                ControllerTransport::Bluetooth => (
                                    "Disconnect",
                                    "Disconnect this Bluetooth controller without unpairing",
                                ),
                            };
                            if ui
                                .add_enabled(!busy, |ui| {
                                    ui.add(Button::new(btn_lbl).small())
                                        .on_hover_text(ui, btn_tip)
                                })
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
        } else if let Some(since) = self.config_dirty_since {
            if !ui.ctx.input.down || since.elapsed() >= Duration::from_millis(300) {
                let _ = self.ctrl.config.lock().save();
                self.config_dirty_since = None;
            }
        }
    }

    fn draw_modules_tab(&mut self, ui: &mut Ui) {
        let mut cfg = self.ctrl.config.lock().clone();
        let st = self.ctrl.ds_bt_mic.status();
        let devices = self.ctrl.ds_bt_mic.devices();

        section(ui, "Modular Components", |ui| {
            ui.caption("Self-contained hardware, audio & power subroutines built directly into G-Helper X3D.");
            for m in REGISTERED_MODULES {
                ui.horizontal(|ui| {
                    status_pill(ui, m.category, ROG_CYAN);
                    ui.strong(m.name);
                    ui.caption(&format!("v{}", m.version));
                });
                ui.caption(m.description);
            }
        });

        section(ui, "Wall Power Estimator (Telemetry + Fuzzy Inference)", |ui| {
            let mut wp_dirty = false;
            let est_opt = self.ctrl.wall_power_est.lock().clone();

            if let Some(ref est) = est_opt {
                let conf_col = match est.confidence {
                    PowerConfidence::ExactTelemetry => ROG_GREEN,
                    PowerConfidence::PartialTelemetry => ROG_CYAN,
                    PowerConfidence::FuzzyInferred => ROG_AMBER,
                };
                let daily_cost = est.daily_kwh * (cfg.wall_power.kwh_cost_cents as f32 / 100.0);
                ui.horizontal(|ui| {
                    status_pill(ui, &format!("{:.1} W Wall", est.wall_w), ROG_GREEN);
                    status_pill(ui, est.confidence.label(), conf_col);
                    status_pill(
                        ui,
                        &format!("PSU {:.0}%", est.psu_efficiency * 100.0),
                        ROG_CYAN,
                    );
                    status_pill(
                        ui,
                        &format!("E2E {:.0}%", est.end_to_end_efficiency * 100.0),
                        ROG_CYAN,
                    );
                    status_pill(ui, &format!("${daily_cost:.2}/day"), ROG_AMBER);
                });

                ui.caption(&format!(
                    "Band: {:.0}-{:.0} W  |  Avg {:.1} W  |  Peak {:.1} W  |  Session {:.2} Wh  |  {:.2} kWh/day",
                    est.wall_low_w,
                    est.wall_high_w,
                    est.avg_wall_w,
                    est.peak_wall_w,
                    est.session_wh,
                    est.daily_kwh
                ));

                ui.grid(3, 8.0, |ui, c_idx| match c_idx {
                    0 => {
                        ui.caption(&format!(
                            "CPU/APU: {:.1} W{}",
                            est.breakdown.apu_w,
                            if est.inferred_apu { " (est)" } else { "" }
                        ));
                        ui.caption(&format!("GPU: {:.1} W", est.breakdown.dgpu_w));
                        ui.caption(&format!("VRM Loss: {:.1} W", est.breakdown.vrm_loss_w));
                    }
                    1 => {
                        ui.caption(&format!("Board+RAM: {:.1} W", est.breakdown.board_and_ram_w));
                        ui.caption(&format!("Fans: {:.1} W", est.breakdown.fans_w));
                        ui.caption(&format!(
                            "Mobo/Cable: {:.1} W",
                            est.breakdown.cable_and_mobo_loss_w
                        ));
                    }
                    _ => {
                        ui.caption(&format!(
                            "Disp+Periph: {:.1} W",
                            est.breakdown.display_w + est.breakdown.peripherals_w
                        ));
                        ui.caption(&format!("PSU Loss: {:.1} W", est.breakdown.psu_loss_w));
                        ui.caption(&format!(
                            "Outlet/Cord: {:.1} W",
                            est.breakdown.outlet_and_cord_loss_w
                        ));
                    }
                });
            } else {
                ui.caption("Waiting for first sensor sample...");
            }

            ui.horizontal(|ui| {
                if ui
                    .add(Checkbox::new(&mut cfg.wall_power.enabled, "Enable Wall Power Tracker"))
                    .changed()
                {
                    wp_dirty = true;
                }
                if ui.add(Button::new("Reset Session").small()).clicked() {
                    self.ctrl.reset_wall_power_session();
                }
            });

            ui.grid(2, 10.0, |ui, c_idx| {
                if c_idx == 0 {
                    ui.horizontal(|ui| {
                        ui.caption("Platform:");
                        let mut p_idx = WallPowerPreset::ALL
                            .iter()
                            .position(|&p| p == cfg.wall_power.preset)
                            .unwrap_or(0);
                        let p_labels: Vec<&str> =
                            WallPowerPreset::ALL.iter().map(|p| p.label()).collect();
                        if ComboBox::new(&mut p_idx, &p_labels).width(175.0).show(ui) {
                            cfg.wall_power.preset = WallPowerPreset::ALL[p_idx];
                            wp_dirty = true;
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.caption("Supply:");
                        let mut s_idx = SupplyMode::ALL
                            .iter()
                            .position(|&s| s == cfg.wall_power.supply)
                            .unwrap_or(0);
                        let s_labels: Vec<&str> =
                            SupplyMode::ALL.iter().map(|s| s.label()).collect();
                        if ComboBox::new(&mut s_idx, &s_labels).width(155.0).show(ui) {
                            cfg.wall_power.supply = SupplyMode::ALL[s_idx];
                            wp_dirty = true;
                        }
                    });
                }
            });

            ui.horizontal(|ui| {
                ui.caption("Wall Path:");
                let mut w_idx = WallPathMode::ALL
                    .iter()
                    .position(|&w| w == cfg.wall_power.wall_path)
                    .unwrap_or(1);
                let w_labels: Vec<&str> = WallPathMode::ALL.iter().map(|w| w.label()).collect();
                if ComboBox::new(&mut w_idx, &w_labels).width(185.0).show(ui) {
                    cfg.wall_power.wall_path = WallPathMode::ALL[w_idx];
                    wp_dirty = true;
                }
            });

            ui.grid(2, 10.0, |ui, c_idx| {
                if c_idx == 0 {
                    if labeled_slider_u8(
                        ui,
                        "Accessories",
                        &mut cfg.wall_power.peripherals_w,
                        0..=60,
                        "W",
                    )
                    .changed()
                    {
                        wp_dirty = true;
                    }
                } else if labeled_slider_u8(
                    ui,
                    "Power Rate",
                    &mut cfg.wall_power.kwh_cost_cents,
                    1..=60,
                    "¢/kWh",
                )
                .changed()
                {
                    wp_dirty = true;
                }
            });

            if wp_dirty {
                {
                    let mut lock = self.ctrl.config.lock();
                    lock.wall_power = cfg.wall_power.clone();
                    let _ = lock.save();
                }
                self.ctrl.sync_wall_power_config();
            }
        });

        section(ui, "DualSense BT Mic Bridge (0x31 / 0x32 Opus -> WASAPI)", |ui| {
            let mut dirty = false;

            ui.horizontal(|ui| {
                let (state_lbl, state_col) = if !st.running {
                    ("Stopped", Color::rgba(0.60, 0.65, 0.72, 1.0))
                } else if st.dsx_preempted {
                    ("DSX Preempted (bit0=0)", ROG_AMBER)
                } else if st.connected && st.packets_per_sec > 0 {
                    ("Live 100 Hz", ROG_GREEN)
                } else if st.connected {
                    ("Connected", ROG_CYAN)
                } else {
                    ("Waiting for BT", ROG_AMBER)
                };
                status_pill(ui, state_lbl, state_col);

                status_pill(
                    ui,
                    if st.opus_loaded { "Opus Ready" } else { "Opus Missing" },
                    if st.opus_loaded { ROG_GREEN } else { ROG_RED },
                );
                if st.connected {
                    if st.mic_muted {
                        status_pill(ui, "Muted (Pad)", ROG_RED);
                    }
                    if st.headset_mic {
                        status_pill(ui, "3.5mm Mic", ROG_CYAN);
                    } else if st.headphones {
                        status_pill(ui, "Headphones", ROG_CYAN);
                    }
                }
            });

            ui.horizontal(|ui| {
                if ui
                    .add(Checkbox::new(
                        &mut cfg.ds_bt_mic.enabled,
                        "Enable DualSense BT Mic Bridge",
                    ))
                    .changed()
                {
                    dirty = true;
                }
                if ui
                    .add(Checkbox::new(
                        &mut cfg.ds_bt_mic.noise_cancellation,
                        "Noise Cancel (bit 3)",
                    ))
                    .changed()
                {
                    dirty = true;
                }
            });

            if labeled_slider_u8(
                ui,
                "Mic Gain",
                &mut cfg.ds_bt_mic.mic_volume_pct,
                0..=100,
                "%",
            )
            .changed()
            {
                dirty = true;
            }

            ui.grid(2, 10.0, |ui, c_idx| {
                if c_idx == 0 {
                    ui.horizontal(|ui| {
                        ui.caption("Source:");
                        let mut s_idx = DsMicInputSource::ALL
                            .iter()
                            .position(|&s| s == cfg.ds_bt_mic.mic_select)
                            .unwrap_or(0);
                        let s_labels: Vec<&str> =
                            DsMicInputSource::ALL.iter().map(|s| s.label()).collect();
                        if ComboBox::new(&mut s_idx, &s_labels).width(185.0).show(ui) {
                            cfg.ds_bt_mic.mic_select = DsMicInputSource::ALL[s_idx];
                            dirty = true;
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.caption("Keepalive:");
                        let ka_vals = [0u64, 1000, 2000, 5000];
                        let ka_labels = ["Off", "1.0s", "2.0s", "5.0s"];
                        let mut k_idx = ka_vals
                            .iter()
                            .position(|&v| v == cfg.ds_bt_mic.keepalive_ms)
                            .unwrap_or(2);
                        if ComboBox::new(&mut k_idx, &ka_labels).width(92.0).show(ui) {
                            cfg.ds_bt_mic.keepalive_ms = ka_vals[k_idx];
                            dirty = true;
                        }
                    });
                }
            });

            ui.horizontal(|ui| {
                ui.caption("WASAPI Render Target:");
                let mut dev_ids: Vec<String> = vec![String::new()];
                let mut dev_labels: Vec<String> = vec!["Auto (CABLE Input / Virtual)".into()];
                for d in &devices {
                    dev_ids.push(d.id.clone());
                    dev_labels.push(if d.is_virtual_cable {
                        format!("[Virtual] {}", d.name)
                    } else {
                        d.name.clone()
                    });
                }
                let mut d_idx = dev_ids
                    .iter()
                    .position(|id| id == &cfg.ds_bt_mic.output_device_id)
                    .unwrap_or(0);
                let label_refs: Vec<&str> = dev_labels.iter().map(|s| s.as_str()).collect();
                if ComboBox::new(&mut d_idx, &label_refs).width(240.0).show(ui) {
                    cfg.ds_bt_mic.output_device_id = dev_ids[d_idx].clone();
                    dirty = true;
                }
                if ui.add(Button::new("Refresh").small()).clicked() {
                    self.ctrl.ds_bt_mic.refresh_devices();
                }
            });

            // Live audio & drift telemetry bar
            let meter = (st.rms_level * 4.2).clamp(0.0, 1.0);
            ui.horizontal(|ui| {
                ui.caption("Level:");
                ui.progress(meter);
                ui.caption(&format!(
                    "{} pkt/s | Ring {:.1} ms | Drift {:.4}x | PLC {}",
                    st.packets_per_sec, st.ring_ms, st.resample_ratio, st.plc_frames
                ));
            });

            if !st.output_device.is_empty() || st.opus_path.is_some() {
                ui.caption(&format!(
                    "Out: {} | Opus: {}",
                    if st.output_device.is_empty() {
                        "-"
                    } else {
                        &st.output_device
                    },
                    st.opus_path.as_deref().unwrap_or("not loaded")
                ));
            }

            ui.horizontal(|ui| {
                if ui.add(Button::new("Register HidHide").small()).clicked() {
                    match self.ctrl.ds_bt_mic.register_hidhide() {
                        Ok(msg) => {
                            self.ds_mic_feedback = msg;
                            ui.ctx.toast(Some(Icon::Check), "HidHide allowlist updated");
                        }
                        Err(e) => self.ds_mic_feedback = e,
                    }
                }
                if ui.add(Button::new("Probe 3s").small()).clicked() {
                    self.ds_mic_feedback = ds_bt_mic::probe_bt_mic(&cfg.ds_bt_mic);
                }
            });

            if let Some(ref err) = st.last_error {
                ui.styled_text(err, TextStyle::new(ui.ctx.theme.caption_size), ROG_AMBER);
            }
            if !self.ds_mic_feedback.is_empty() {
                ui.styled_text(
                    &self.ds_mic_feedback,
                    TextStyle::new(ui.ctx.theme.caption_size),
                    ROG_CYAN,
                );
            }

            if dirty {
                {
                    let mut lock = self.ctrl.config.lock();
                    lock.ds_bt_mic = cfg.ds_bt_mic.clone();
                    let _ = lock.save();
                }
                self.ctrl.ds_bt_mic.update_config(cfg.ds_bt_mic);
            }
        });
    }

    fn draw_update_row(ui: &mut Ui, item: &HardwareUpdateItem) {
        let (dot, col) = match item.status {
            UpdateStatus::UpdateAvailable => ("●", ROG_RED),
            UpdateStatus::UpToDate => ("•", ROG_GREEN),
            UpdateStatus::NotInstalled | UpdateStatus::Hidden => ("○", ui.surface.secondary_color()),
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

        // Smoothly rotate arrow: 0.0 = pointing left (collapsed), 1.0 = pointing down (open)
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

        // Left-pointing chevron when collapsed, smoothly rotating -90 deg to point down when open
        let m = vec2(rect.max.x - 14.0, rect.center().y);
        let a = -t * (TAU / 4.0);
        let rot = |v: Vec2| vec2(v.x * a.cos() - v.y * a.sin(), v.x * a.sin() + v.y * a.cos());
        p.line(m + rot(vec2(2.6, -5.0)), m + rot(vec2(-2.6, 0.0)), 2.0, arrow_col);
        p.line(m + rot(vec2(-2.6, 0.0)), m + rot(vec2(2.6, 5.0)), 2.0, arrow_col);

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

        let (model_short, bios_cur) = if !snap.model_short.is_empty() {
            (snap.model_short.clone(), snap.bios_current.clone())
        } else {
            updates::parse_bios_and_model(
                &self.ctrl.sys_info.bios_version,
                &self.ctrl.sys_info.model,
            )
        };

        let visible_bios: Vec<&HardwareUpdateItem> = snap
            .bios_items
            .iter()
            .filter(|u| u.status != UpdateStatus::Hidden)
            .filter(|u| !self.updates_only_new || u.status == UpdateStatus::UpdateAvailable)
            .collect();

        let visible_drivers: Vec<&HardwareUpdateItem> = snap
            .driver_items
            .iter()
            .filter(|u| u.status != UpdateStatus::Hidden)
            .filter(|u| !self.updates_only_new || u.status == UpdateStatus::UpdateAvailable)
            .collect();

        let mut driver_groups: Vec<(String, Vec<&HardwareUpdateItem>)> = Vec::new();
        for item in visible_drivers {
            let cat = if item.category.is_empty() {
                "Other".to_string()
            } else {
                item.category.clone()
            };
            if let Some(group) = driver_groups.iter_mut().find(|(c, _)| *c == cat) {
                group.1.push(item);
            } else {
                driver_groups.push((cat, vec![item]));
            }
        }

        section(ui, "BIOS & Driver Updates", |ui| {
            ui.horizontal(|ui| {
                ui.caption(&if bios_cur.is_empty() {
                    format!("Model: {model_short}")
                } else {
                    format!("Model: {model_short} • BIOS {bios_cur}")
                });
                ui.add(Checkbox::new(&mut self.updates_only_new, "Updates Only"));
                if ui
                    .add_enabled(!loading, |ui| ui.prominent_button("Refresh"))
                    .clicked()
                {
                    self.ctrl.refresh_updates_async(true);
                }
            });

            if loading {
                ui.horizontal(|ui| {
                    ui.add(Spinner::new().size(16.0));
                    ui.styled_text(
                        "Checking ASUS servers & local drivers...",
                        TextStyle::new(ui.ctx.theme.caption_size),
                        ROG_CYAN,
                    );
                });
            } else if !snap.loaded {
                ui.caption("Click Refresh to check for updates.");
            } else if new_count > 0 {
                ui.styled_text(
                    &format!("{new_count} new update(s) available"),
                    TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold),
                    ROG_RED,
                );
            } else {
                ui.styled_text(
                    "No new updates — everything is up to date",
                    TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold),
                    ROG_GREEN,
                );
            }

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
                ui.caption("Scanning installed Windows PnP drivers, registry & vendor directories...");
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
                    ui.grid(3, 6.0, |ui, c_idx| match c_idx {
                        0 => {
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
                        }
                        1 => {
                            let active = cfg.glass_backdrop_opacity >= 0.01
                                && cfg.glass_backdrop_image.trim().is_empty()
                                && cfg.glass_backdrop == 0;
                            let btn = if active {
                                Button::new(BACKDROPS[0].name).small().prominent()
                            } else {
                                Button::new(BACKDROPS[0].name).small()
                            };
                            if ui.add(btn).clicked() {
                                cfg.glass_backdrop = 0;
                                cfg.glass_backdrop_image.clear();
                                cfg.dark_theme = BACKDROPS[0].dark;
                                if cfg.glass_backdrop_opacity < 0.05 {
                                    cfg.glass_backdrop_opacity = 0.55;
                                }
                                dirty = true;
                            }
                        }
                        _ => {
                            let active = cfg.glass_backdrop_opacity >= 0.01
                                && cfg.glass_backdrop_image.trim().is_empty()
                                && cfg.glass_backdrop == 1;
                            let btn = if active {
                                Button::new(BACKDROPS[1].name).small().prominent()
                            } else {
                                Button::new(BACKDROPS[1].name).small()
                            };
                            if ui.add(btn).clicked() {
                                cfg.glass_backdrop = 1;
                                cfg.glass_backdrop_image.clear();
                                cfg.dark_theme = BACKDROPS[1].dark;
                                if cfg.glass_backdrop_opacity < 0.05 {
                                    cfg.glass_backdrop_opacity = 0.55;
                                }
                                dirty = true;
                            }
                        }
                    });
                    ui.grid(3, 6.0, |ui, c_idx| match c_idx {
                        0 => {
                            let active = cfg.glass_backdrop_opacity >= 0.01
                                && cfg.glass_backdrop_image.trim().is_empty()
                                && cfg.glass_backdrop == 2;
                            let btn = if active {
                                Button::new(BACKDROPS[2].name).small().prominent()
                            } else {
                                Button::new(BACKDROPS[2].name).small()
                            };
                            if ui.add(btn).clicked() {
                                cfg.glass_backdrop = 2;
                                cfg.glass_backdrop_image.clear();
                                cfg.dark_theme = BACKDROPS[2].dark;
                                if cfg.glass_backdrop_opacity < 0.05 {
                                    cfg.glass_backdrop_opacity = 0.55;
                                }
                                dirty = true;
                            }
                        }
                        1 => {
                            let active = cfg.glass_backdrop_opacity >= 0.01
                                && cfg.glass_backdrop_image.trim().is_empty()
                                && cfg.glass_backdrop == 3;
                            let btn = if active {
                                Button::new(BACKDROPS[3].name).small().prominent()
                            } else {
                                Button::new(BACKDROPS[3].name).small()
                            };
                            if ui.add(btn).clicked() {
                                cfg.glass_backdrop = 3;
                                cfg.glass_backdrop_image.clear();
                                cfg.dark_theme = BACKDROPS[3].dark;
                                if cfg.glass_backdrop_opacity < 0.05 {
                                    cfg.glass_backdrop_opacity = 0.55;
                                }
                                dirty = true;
                            }
                        }
                        _ => {
                            if ui
                                .add(Button::new("Custom...").icon(Icon::Photo).small())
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
                        }
                    });

                    if !cfg.glass_backdrop_image.trim().is_empty() {
                        ui.horizontal(|ui| {
                            let name = std::path::Path::new(&cfg.glass_backdrop_image)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("image");
                            ui.caption(name);
                            if ui.add(Button::new("Clear").small()).clicked() {
                                cfg.glass_backdrop_image.clear();
                                dirty = true;
                            }
                        });
                    }
                    if !self.custom_backdrop_err.is_empty() {
                        ui.styled_text(
                            &self.custom_backdrop_err,
                            TextStyle::new(ui.ctx.theme.caption_size),
                            ROG_AMBER,
                        );
                    }

                    ui.grid(2, 10.0, |ui, c_idx| {
                        if c_idx == 0 {
                            let mut bg_pct = cfg.glass_backdrop_opacity * 100.0;
                            if labeled_slider_f32(ui, "Backdrop", &mut bg_pct, 0.0..=100.0, "%", 0)
                                .changed()
                            {
                                cfg.glass_backdrop_opacity = (bg_pct / 100.0).clamp(0.0, 1.0);
                                dirty = true;
                            }
                        } else {
                            let mut veil_pct = cfg.glass_shell_opacity * 100.0;
                            if labeled_slider_f32(
                                ui,
                                "Shell Veil",
                                &mut veil_pct,
                                0.0..=100.0,
                                "%",
                                0,
                            )
                            .changed()
                            {
                                cfg.glass_shell_opacity = (veil_pct / 100.0).clamp(0.0, 1.0);
                                dirty = true;
                            }
                        }
                    });

                    ui.grid(2, 10.0, |ui, c_idx| {
                        if c_idx == 0 {
                            let mut card_pct = cfg.glass_card_opacity * 100.0;
                            if labeled_slider_f32(
                                ui,
                                "Card Opacity",
                                &mut card_pct,
                                0.0..=100.0,
                                "%",
                                0,
                            )
                            .changed()
                            {
                                cfg.glass_card_opacity = (card_pct / 100.0).clamp(0.0, 1.0);
                                dirty = true;
                            }
                        } else {
                            let mut tint_pct = cfg.glass_tint * 100.0;
                            if labeled_slider_f32(
                                ui,
                                "Glass Frost",
                                &mut tint_pct,
                                0.0..=100.0,
                                "%",
                                0,
                            )
                            .changed()
                            {
                                cfg.glass_tint = (tint_pct / 100.0).clamp(0.0, 1.0);
                                dirty = true;
                            }
                        }
                    });

                    let mut liq_pct = cfg.glass_liquidity * 100.0;
                    if labeled_slider_f32(ui, "Liquidity", &mut liq_pct, 0.0..=100.0, "%", 0)
                        .changed()
                    {
                        cfg.glass_liquidity = (liq_pct / 100.0).clamp(0.0, 1.0);
                        dirty = true;
                    }

                    if ui
                        .add(
                            Toggle::new(&mut cfg.glass_liquid_cards)
                                .label("Liquid Glass Cards"),
                        )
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
                    ui.caption("Refracts desktop behind glass (excluded from OS capture).");

                    ui.grid(2, 8.0, |ui, c_idx| {
                        if c_idx == 0 {
                            if ui
                                .add(Checkbox::new(
                                    &mut cfg.glass_reduce_transparency,
                                    "Low Transparency",
                                ))
                                .changed()
                            {
                                dirty = true;
                            }
                        } else if ui
                            .add(Checkbox::new(&mut cfg.glass_reduce_motion, "Reduce Motion"))
                            .changed()
                        {
                            dirty = true;
                        }
                    });
                });
            } else {
                section(ui, "Windows & Startup", |ui| {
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

                ui.space(2.0);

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
                        if ui.add(Button::new("Refresh").small()).clicked() {
                            self.ctrl.refresh_services();
                        }
                    });

                    ui.horizontal(|ui| {
                        if ui.add(Button::new("Stop All").small()).clicked() {
                            match services::stop_all_asus_services(true) {
                                Ok(n) => {
                                    self.service_feedback = format!("Stopped {n} ASUS service(s).");
                                    self.ctrl.refresh_services();
                                }
                                Err(e) => self.service_feedback = e,
                            }
                        }
                        if ui.add(Button::new("Start All").small()).clicked() {
                            match services::start_all_asus_services(true) {
                                Ok(n) => {
                                    self.service_feedback = format!("Started {n} ASUS service(s).");
                                    self.ctrl.refresh_services();
                                }
                                Err(e) => self.service_feedback = e,
                            }
                        }
                        if !self.ctrl.is_admin
                            && ui.add(Button::new("Relaunch Admin").small().prominent()).clicked()
                            && services::relaunch_as_admin()
                        {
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
                if ComboBox::new(&mut m_idx, &m_labels).width(235.0).show(ui) {
                    cfg.tv_wake.method = TvWakeMethod::ALL[m_idx];
                    dirty = true;
                }
            });

            ui.horizontal(|ui| {
                if ui
                    .add(Checkbox::new(
                        &mut cfg.tv_wake.wake_on_screen_wake,
                        "On Screen Wake / Resume",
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

            if matches!(cfg.tv_wake.method, TvWakeMethod::Both | TvWakeMethod::WakeOnLan) {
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

            if matches!(cfg.tv_wake.method, TvWakeMethod::Both | TvWakeMethod::HdmiCec) {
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
                if ui.add(Button::new("Copy All").icon(Icon::Copy).small()).clicked() {
                    let all = logger::recent_lines().join("\n");
                    ui.ctx.copy_text(all);
                    ui.ctx.toast(Some(Icon::Copy), "Copied log to clipboard");
                }
                if ui.add(Button::new("Clear").icon(Icon::Trash).small()).clicked() {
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
        self.ctrl.hide_window();
        false
    }

    fn file_dropped(&mut self, ctx: &mut Context, path: &std::path::Path) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(ext.as_str(), "gif" | "png" | "jpg" | "jpeg" | "bmp") {
            let p_str = path.to_string_lossy().to_string();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image");
            if self.tab() == Tab::System && ext != "gif" {
                {
                    let mut c = self.ctrl.config.lock();
                    c.glass_backdrop_image = p_str;
                    if c.glass_backdrop_opacity < 0.05 {
                        c.glass_backdrop_opacity = 0.55;
                    }
                    let _ = c.save();
                }
                ctx.toast(Some(Icon::Photo), format!("Imposed backdrop: {name}"));
            } else {
                {
                    let mut c = self.ctrl.config.lock();
                    c.matrix.media_path = p_str;
                    c.matrix.mode = MatrixMode::CustomMedia;
                    c.matrix.enabled = true;
                    let _ = c.save();
                }
                self.tab_idx = 2;
                self.on_tab_changed();
                ctx.toast(Some(Icon::Photo), format!("Loaded matrix media: {name}"));
            }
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

        self.ctrl
            .matrix_tab_active
            .store(self.tab() == Tab::Matrix, Ordering::Relaxed);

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
                        Tab::Matrix => self.draw_matrix_tab(ui),
                        Tab::Controllers => self.draw_controllers_tab(ui),
                        Tab::Modules => self.draw_modules_tab(ui),
                        Tab::Updates => self.draw_updates_tab(ui),
                        Tab::System => self.draw_extra_tab(ui),
                        Tab::Logs => self.draw_logs_tab(ui),
                    });
                });
        });

        // 2. Unified Liquid Glass top bar (brand + telemetry + drag + window controls), sidebar & resize handles
        self.draw_unified_top_bar(ctx, top_rect);
        self.draw_sidebar(ctx, side_rect);
        self.draw_resize_handles(ctx);

        let refresh_ms = if matches!(self.tab(), Tab::Matrix | Tab::Modules) {
            50
        } else {
            500
        };
        ctx.request_repaint_after(Duration::from_millis(refresh_ms));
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

fn uv_full() -> Rect {
    rect(0.0, 0.0, 1.0, 1.0)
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
    let resp = ui.add(Slider::new(&mut f, (*range.start() as f32)..=(*range.end() as f32)));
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
    let resp = ui.add(Slider::new(&mut f, (*range.start() as f32)..=(*range.end() as f32)));
    if resp.changed() {
        *value = (f.round() as i32).clamp(*range.start(), *range.end());
    }
    resp
}

fn labeled_slider_u8(
    ui: &mut Ui,
    label: &str,
    value: &mut u8,
    range: std::ops::RangeInclusive<u8>,
    unit: &str,
) -> Response {
    ui.horizontal(|ui| {
        ui.caption(label);
        ui.space(8.0);
        ui.strong(&if unit.is_empty() {
            format!("{value}")
        } else {
            format!("{value}{unit}")
        });
    });
    let mut f = *value as f32;
    let resp = ui.add(Slider::new(&mut f, (*range.start() as f32)..=(*range.end() as f32)));
    if resp.changed() {
        *value = (f.round() as u8).clamp(*range.start(), *range.end());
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

            let shell = ctx.screen.shrink(8.0);
            ctx.background()
                .fill(shell, 20.0, Color::rgba(0.08, 0.10, 0.16, 0.35));

            region(ctx, "test_page", shell.shrink(12.0), |ui| {
                ui.card(|ui| {
                    ui.strong("Transparent UI Visible");
                });
            });
            Panel::new("test_bar", rect(60.0, 48.0, 120.0, 40.0))
                .corner(Corner::Capsule)
                .show(ctx, |ui| {
                    ui.label("Glass");
                });
        }
    }

    #[test]
    fn transparent_window_preserves_alpha_in_present_output() {
        let Ok(mut h) = Headless::new(240, 160, 1.0) else {
            return;
        };
        let mut app = TransparentTestApp;
        h.step(&mut app, 1.0 / 60.0, &[]);
        let px = h.pixels();
        assert_eq!(px.len(), 240 * 160 * 4);
        // Outer corner (0, 0) outside the 8pt-inset rounded shell must stay transparent
        // (at most ~1/255 from the soft 34pt drop shadow of the test Panel).
        assert!(
            px[3] <= 2,
            "corner pixel should remain transparent, got alpha={}",
            px[3]
        );
        // Center pixel inside the glass/card UI must have non-zero visible alpha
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
        // Step twice so Ui::card has remembered content height on the second frame.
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
                // High-contrast vertical cyan & crimson stripes in BGRA8 to verify
                // zero-swap BGRA upload + sub-rect UV reprojection + optical lensing.
                let w = 64u32;
                let h = 64u32;
                let mut bgra = Vec::with_capacity((w * h * 4) as usize);
                for _y in 0..h {
                    for x in 0..w {
                        if (x / 8) % 2 == 0 {
                            // Crimson in BGRA: (B=65, G=35, R=240, A=255)
                            bgra.extend_from_slice(&[65, 35, 240, 255]);
                        } else {
                            // Cyan in BGRA: (B=250, G=210, R=40, A=255)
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
        // Margin outside the glass capsule must remain transparent.
        let corner_idx = (2 * 240 + 2) * 4;
        assert_eq!(
            px[corner_idx + 3],
            0,
            "outer margin (2, 2) must stay alpha=0"
        );
        // Inside the glass capsule, the refracted cyan/crimson stripes must shine through
        // with high color saturation/variation (not flat black/gray).
        let mut max_spread = 0i32;
        for x in 80..160 {
            let idx = (80 * 240 + x) * 4;
            assert!(px[idx + 3] > 200, "glass interior should be opaque over backdrop");
            let r = px[idx] as i32;
            let b = px[idx + 2] as i32;
            max_spread = max_spread.max((r - b).abs());
        }
        assert!(
            max_spread > 40,
            "expected vivid refracted color spread across glass lens, got max_spread={max_spread}"
        );
    }

    #[test]
    #[ignore]
    fn capture_readme_screenshots() {
        use crate::hardware::matrix::{MatrixPreviewFrame, MatrixRenderer};
        use crate::hardware::mobo::MoboSensors;
        use crate::hardware::sensors::SensorSnapshot;

        let ctrl = Controller::new();
        {
            let mut c = ctrl.config.lock();
            c.dark_theme = true;
            c.glass_os_backdrop = OsBackdropMode::Clear;
            c.glass_backdrop_opacity = 0.0;
            c.glass_shell_opacity = 0.12;
            c.glass_card_opacity = 0.48;
            c.glass_tint = 0.16;
            c.glass_liquidity = 0.85;
            c.glass_liquid_cards = true;
            c.glass_desktop_lens = false; // We inject synthetic desktop backdrop directly
            c.active_mode = PerformanceMode::Balanced;
        }
        {
            let mut s = ctrl.sensors.lock();
            if s.cpu.temp_c.is_none() {
                s.cpu.temp_c = Some(54.0);
            }
            if s.cpu.ppt_w.is_none() {
                s.cpu.ppt_w = Some(68.4);
            }
            if s.cpu.tdc_a.is_none() {
                s.cpu.tdc_a = Some(46.0);
            }
            if s.cpu.edc_a.is_none() {
                s.cpu.edc_a = Some(72.0);
            }
            if s.cpu.fmax_mhz.is_none() {
                s.cpu.fmax_mhz = Some(5225);
            }
            if s.cpu.vcore_v.is_none() {
                s.cpu.vcore_v = Some(1.16);
            }
            if s.gpu.is_none() {
                s.gpu = Some(crate::hardware::gpu::GpuTelemetry {
                    name: "NVIDIA GeForce RTX 5070 Ti".into(),
                    temp_c: Some(44.0),
                    fan_percent: Some(32),
                    power_w: Some(48.5),
                    power_limit_w: 280,
                    min_power_w: 250,
                    max_power_w: 300,
                    core_clock_mhz: Some(2610),
                    mem_clock_mhz: Some(14001),
                    vram_used_mb: Some(3240),
                    vram_total_mb: Some(16303),
                    utilization_pct: Some(12),
                });
            }
            if s.mobo.cpu_fan_rpm.is_none() {
                s.mobo = MoboSensors {
                    cpu_fan_rpm: Some(980),
                    chassis_fan_rpm: Some(840),
                    aio_pump_rpm: Some(2350),
                    vrm_fan_rpm: Some(1120),
                    mobo_temp_c: Some(36.0),
                    t_sensor_temp_c: Some(33.0),
                    vrm_temp_c: Some(42.0),
                };
            }
        }
        {
            let m_cfg = ctrl.config.lock().matrix.clone();
            let snap: SensorSnapshot = ctrl.sensors.lock().clone();
            let mut renderer = MatrixRenderer::new();
            let grid = renderer.render_grid(&m_cfg, &snap);
            *ctrl.matrix_preview.lock() = MatrixPreviewFrame { grid };
        }

        let win_w = 1040u32;
        let win_h = 700u32;
        let pad = 44u32;
        let canvas_w = win_w + pad * 2;
        let canvas_h = win_h + pad * 2;

        // Build a rich dark obsidian + crimson/cyan diagonal light wallpaper canvas
        // so curved glass rims & optical lensing show unmistakably.
        let mut canvas = vec![0u8; (canvas_w * canvas_h * 4) as usize];
        for y in 0..canvas_h {
            for x in 0..canvas_w {
                let u = x as f32 / canvas_w as f32;
                let v = y as f32 / canvas_h as f32;
                let d1 = ((u * 1.15 + v * 0.85 - 0.82) * 5.0).powi(2);
                let d2 = (((1.0 - u) * 0.9 + v * 1.1 - 0.95) * 4.5).powi(2);
                let streak1 = (-d1).exp();
                let streak2 = (-d2).exp();
                let wave = (u * 12.0 + v * 7.0).sin() * 0.5 + 0.5;
                let grid = if x % 48 == 0 || y % 48 == 0 { 0.05 } else { 0.0 };
                let r = (12.0 + streak1 * 175.0 + streak2 * 24.0 + wave * 12.0 + grid * 255.0)
                    .clamp(0.0, 255.0) as u8;
                let g = (15.0 + streak1 * 28.0 + streak2 * 145.0 + wave * 16.0 + grid * 255.0)
                    .clamp(0.0, 255.0) as u8;
                let b = (26.0 + streak1 * 58.0 + streak2 * 210.0 + wave * 28.0 + grid * 255.0)
                    .clamp(0.0, 255.0) as u8;
                let idx = ((y * canvas_w + x) * 4) as usize;
                canvas[idx] = r;
                canvas[idx + 1] = g;
                canvas[idx + 2] = b;
                canvas[idx + 3] = 255;
            }
        }

        // Extract exact window-aligned backdrop for GPU refraction compositing
        let mut win_bg = Vec::with_capacity((win_w * win_h * 4) as usize);
        for y in 0..win_h {
            let cy = y + pad;
            let row_start = ((cy * canvas_w + pad) * 4) as usize;
            win_bg.extend_from_slice(&canvas[row_start..row_start + (win_w * 4) as usize]);
        }

        let mut h = Headless::new(win_w, win_h, 1.0).expect("headless wgpu");
        let mut app = GHelperApp::new(ctrl.clone(), false, false);
        let bg_id = h.ctx.add_image(win_w, win_h, win_bg);
        app.desktop_lens_img = Some(bg_id);
        h.ctx.set_refraction_backdrop(Some(bg_id));
        h.ctx.set_refraction_uv([0.0, 0.0, 1.0, 1.0]);

        std::fs::create_dir_all(r"P:\g-helper-X3D\docs\screenshots")
            .expect("create docs/screenshots");

        let shots = [
            (0usize, "control-dashboard.png"),
            (1usize, "fans-power.png"),
            (2usize, "pixel-matrix.png"),
            (6usize, "liquid-glass-system.png"),
        ];

        for (tab, filename) in shots {
            app.tab_idx = tab;
            app.on_tab_changed();
            for _ in 0..18 {
                h.step(&mut app, 1.0 / 60.0, &[]);
                h.ctx.set_refraction_backdrop(Some(bg_id));
                h.ctx.set_refraction_uv([0.0, 0.0, 1.0, 1.0]);
            }
            let fg = h.pixels();
            let mut out = canvas.clone();
            for y in 0..win_h {
                for x in 0..win_w {
                    let f_idx = ((y * win_w + x) * 4) as usize;
                    let c_idx = (((y + pad) * canvas_w + (x + pad)) * 4) as usize;
                    let a = fg[f_idx + 3] as u32;
                    let inv = 255 - a;
                    for ch in 0..3 {
                        let blended = (fg[f_idx + ch] as u32)
                            + ((out[c_idx + ch] as u32 * inv + 127) / 255);
                        out[c_idx + ch] = blended.min(255) as u8;
                    }
                    out[c_idx + 3] = 255;
                }
            }
            let img = image::RgbaImage::from_raw(canvas_w, canvas_h, out)
                .expect("rgba image");
            let path = format!(r"P:\g-helper-X3D\docs\screenshots\{filename}");
            img.save(&path).expect("save screenshot");
        }
    }
}
