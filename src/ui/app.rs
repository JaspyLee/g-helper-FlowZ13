use crate::config::{AuraMode, AuraSpeed, MatrixMode, MatrixTelemetrySource, PerformanceMode, TvWakeMethod};
use crate::controller::{Controller, UiSignal};
use crate::hardware::controllers::{
    ControllerKind, ControllerTransport, MAX_BT_CONTROLLERS, MAX_TOTAL_CONTROLLERS,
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
use crate::ui::fan_chart::fan_curve_editor;
use egui::{Color32, CornerRadius, FontId, Frame, Margin, Pos2, RichText, Shape, Stroke, Ui, Vec2, ViewportCommand};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ROG_RED: Color32 = Color32::from_rgb(235, 38, 60);
const ROG_CYAN: Color32 = Color32::from_rgb(56, 189, 248);
const ROG_GREEN: Color32 = Color32::from_rgb(52, 211, 153);
const ROG_AMBER: Color32 = Color32::from_rgb(251, 191, 36);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Control,
    FansPower,
    Matrix,
    Controllers,
    Updates,
    Extra,
    Logs,
}

pub struct GHelperApp {
    ctrl: Arc<Controller>,
    tab: Tab,
    selected_fan: MoboFan,
    toast: Option<(String, Instant)>,
    ryzen_feedback: String,
    aura_feedback: String,
    service_feedback: String,
    updates_only_new: bool,
    update_section_open: HashMap<String, bool>,
    matrix_media_presets: Vec<PathBuf>,
    matrix_calibrating_prev_mode: Option<MatrixMode>,
    screen_thumb_tex: Option<egui::TextureHandle>,
    screen_thumb_gen: u64,
    screen_dragging_radius: bool,
    theme_applied: Option<bool>,
    snapped_once: bool,
    relaunch_pending: bool,
    startup_hide_frames: u8,
}

impl GHelperApp {
    pub fn new(ctrl: Arc<Controller>, start_minimized: bool, is_relaunch: bool) -> Self {
        Self {
            ctrl,
            tab: Tab::Control,
            selected_fan: MoboFan::CpuFan,
            toast: None,
            ryzen_feedback: String::new(),
            aura_feedback: String::new(),
            service_feedback: String::new(),
            updates_only_new: false,
            update_section_open: HashMap::new(),
            matrix_media_presets: discover_armoury_crate_gifs(),
            matrix_calibrating_prev_mode: None,
            screen_thumb_tex: None,
            screen_thumb_gen: 0,
            screen_dragging_radius: false,
            theme_applied: None,
            snapped_once: false,
            relaunch_pending: is_relaunch,
            startup_hide_frames: if start_minimized { 2 } else { 0 },
        }
    }

    fn push_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn apply_theme(&mut self, ctx: &egui::Context, dark: bool) {
        if self.theme_applied == Some(dark) {
            return;
        }
        self.theme_applied = Some(dark);

        let mut visuals = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };

        if dark {
            visuals.panel_fill = Color32::from_rgb(20, 22, 28);
            visuals.window_fill = Color32::from_rgb(20, 22, 28);
            visuals.faint_bg_color = Color32::from_rgb(28, 31, 40);
            visuals.extreme_bg_color = Color32::from_rgb(14, 16, 21);
            visuals.selection.bg_fill = ROG_RED;
            visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
            visuals.widgets.inactive.bg_fill = Color32::from_rgb(34, 38, 48);
            visuals.widgets.hovered.bg_fill = Color32::from_rgb(46, 51, 64);
            visuals.widgets.active.bg_fill = ROG_RED;
        } else {
            visuals.selection.bg_fill = ROG_RED;
        }

        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        visuals.widgets.active.corner_radius = CornerRadius::same(6);

        ctx.set_visuals(visuals);
        ctx.style_mut(|style| {
            // Floating overlay scrollbar prevents cards inside ScrollArea from shrinking
            // narrower than the header and tab bar above them.
            style.spacing.scroll = egui::style::ScrollStyle::floating();
        });
    }

    fn process_signals(&mut self, ctx: &egui::Context) {
        while let Ok(sig) = self.ctrl.ui_rx.try_recv() {
            match sig {
                UiSignal::Toast(msg) => {
                    self.push_toast(msg);
                }
                UiSignal::OpenControllersTab => {
                    self.tab = Tab::Controllers;
                }
                UiSignal::Quit => {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn section_frame(ui: &Ui) -> Frame {
        let fill = if ui.visuals().dark_mode {
            Color32::from_rgb(28, 31, 40)
        } else {
            Color32::from_rgb(246, 247, 250)
        };
        Frame::new()
            .fill(fill)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .stroke(Stroke::new(
                1.0_f32,
                if ui.visuals().dark_mode {
                    Color32::from_rgb(44, 48, 62)
                } else {
                    Color32::from_rgb(218, 222, 232)
                },
            ))
    }

    fn section_card<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
        Self::section_frame(ui)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add_contents(ui)
            })
            .inner
    }

    fn draw_header(&mut self, ui: &mut Ui) {
        let snap = self.ctrl.sensors.lock().clone();
        let ryzen_st = self.ctrl.ryzen.backend_status();
        let mobo_st = self.ctrl.mobo.status();
        let nvml_ok = self.ctrl.gpu.is_connected();

        Self::section_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("G-HELPER")
                        .strong()
                        .size(15.0)
                        .color(ROG_RED),
                );
                ui.label(
                    RichText::new("9800X3D")
                        .strong()
                        .size(13.0)
                        .color(ui.visuals().text_color()),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.colored_label(
                        if nvml_ok { ROG_GREEN } else { ROG_AMBER },
                        RichText::new(if nvml_ok { "NVML" } else { "NO GPU" })
                            .small()
                            .strong(),
                    );
                    ui.colored_label(
                        if mobo_st == MoboWmiStatus::Connected {
                            ROG_GREEN
                        } else {
                            ROG_AMBER
                        },
                        RichText::new(mobo_st.label()).small().strong(),
                    );
                    ui.colored_label(
                        if ryzen_st.is_ready() {
                            ROG_CYAN
                        } else {
                            ROG_AMBER
                        },
                        RichText::new(ryzen_st.label()).small().strong(),
                    );
                    if self.ctrl.is_admin {
                        ui.colored_label(ROG_GREEN, RichText::new("ADMIN").small().strong());
                    }
                });
            });

            ui.add_space(4.0);

            // Live Desktop Telemetry Strip
            ui.horizontal_wrapped(|ui| {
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
                ui.label(
                    RichText::new(format!("CPU {cpu_t} {cpu_w} {cpu_clk}").trim().to_string())
                        .strong()
                        .color(ROG_CYAN),
                );

                ui.separator();

                if let Some(ref g) = snap.gpu {
                    let gt = g.temp_c.map(|t| format!("{t:.0}°C")).unwrap_or_else(|| "--°C".into());
                    let gw = g.power_w.map(|w| format!("{w:.0}W")).unwrap_or_else(|| "--W".into());
                    let gf = g.fan_percent.map(|f| format!("{f}%")).unwrap_or_else(|| "--%".into());
                    ui.label(
                        RichText::new(format!("GPU {gt} {gw} {gf}"))
                            .strong()
                            .color(ROG_GREEN),
                    );
                } else {
                    ui.weak("GPU --");
                }

                ui.separator();

                let f_cpu = snap.mobo.cpu_fan_rpm.map(|r| r.to_string()).unwrap_or_else(|| "--".into());
                let f_cha = snap.mobo.chassis_fan_rpm.map(|r| r.to_string()).unwrap_or_else(|| "--".into());
                let f_aio = snap.mobo.aio_pump_rpm.map(|r| r.to_string()).unwrap_or_else(|| "--".into());
                ui.label(format!("Fans: {f_cpu} / {f_cha} / {f_aio} RPM"));
            });
        });
    }

    fn draw_tabs(&mut self, ui: &mut Ui) {
        let new_updates = self.ctrl.updates_snapshot.lock().new_updates_count();
        let updates_label = if new_updates > 0 {
            format!("Updates ({new_updates})")
        } else {
            "Updates".to_string()
        };

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let tabs: [(Tab, &str); 7] = [
                (Tab::Control, "Control"),
                (Tab::FansPower, "Fans+Power"),
                (Tab::Matrix, "Matrix"),
                (Tab::Controllers, "Controllers"),
                (Tab::Updates, &updates_label),
                (Tab::Extra, "Extra"),
                (Tab::Logs, "Logs"),
            ];
            let spacing = 4.0 * (tabs.len() - 1) as f32;
            let btn_w = ((ui.available_width() - spacing) / tabs.len() as f32).max(54.0);
            for (t, label) in tabs {
                let selected = self.tab == t;
                let text_col = if selected {
                    Color32::WHITE
                } else if t == Tab::Updates && new_updates > 0 {
                    ROG_RED
                } else {
                    ui.visuals().text_color()
                };
                let btn = egui::Button::new(
                    RichText::new(label).small().strong().color(text_col),
                )
                .fill(if selected {
                    ROG_RED
                } else {
                    ui.visuals().widgets.inactive.bg_fill
                })
                .min_size(Vec2::new(btn_w, 28.0));

                if ui.add(btn).clicked() {
                    self.tab = t;
                    if t == Tab::Extra {
                        self.ctrl.refresh_services();
                    } else if t == Tab::Updates {
                        let loaded = self.ctrl.updates_snapshot.lock().loaded;
                        if !loaded {
                            self.ctrl.refresh_updates_async(false);
                        }
                    }
                }
            }
        });
    }

    fn draw_control_tab(&mut self, ui: &mut Ui) {
        let mut cfg = self.ctrl.config.lock().clone();
        let disp = self.ctrl.display.lock().clone();
        let snap = self.ctrl.sensors.lock().clone();

        // 1. Performance Mode & 9800X3D Eco Presets
        Self::section_card(ui, |ui| {
            let prof = cfg.profile(cfg.active_mode);
            ui.horizontal(|ui| {
                ui.strong("Performance Mode");
                if prof.apply_power {
                    ui.colored_label(
                        ROG_AMBER,
                        RichText::new(format!("{}W / +{}MHz", prof.ppt_watts, prof.pbo_boost_mhz)).small(),
                    );
                }
                if prof.apply_fans {
                    ui.colored_label(ROG_CYAN, RichText::new("+Custom Fans").small());
                }
            });
            ui.add_space(4.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let w = (ui.available_width() - 12.0) / 3.0;
                for mode in PerformanceMode::ALL {
                    let active = cfg.active_mode == mode;
                    let accent = match mode {
                        PerformanceMode::Silent => ROG_GREEN,
                        PerformanceMode::Balanced => ROG_CYAN,
                        PerformanceMode::Turbo => ROG_RED,
                    };
                    let btn = egui::Button::new(
                        RichText::new(mode.label())
                            .strong()
                            .color(if active {
                                Color32::from_rgb(14, 16, 20)
                            } else {
                                ui.visuals().text_color()
                            }),
                    )
                    .fill(if active {
                        accent
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    })
                    .min_size(Vec2::new(w, 34.0));

                    if ui.add(btn).clicked() {
                        self.ctrl.set_performance_mode(mode, true);
                    }
                }
            });

            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.weak("9800X3D PPT Preset:");
                for &(label, ppt, tdc, edc) in &[
                    ("65W Eco", 65u32, 45u32, 75u32),
                    ("88W Eco", 88, 75, 120),
                    ("120W", 120, 90, 140),
                    ("162W Max", 162, 120, 180),
                ] {
                    let active = prof.ppt_watts == ppt;
                    if ui.selectable_label(active, RichText::new(label).small()).clicked() {
                        self.ryzen_feedback = self.ctrl.apply_eco_preset(ppt, tdc, edc);
                    }
                }
            });
        });

        ui.add_space(6.0);

        // 2. RTX 5070 Ti GPU Control & Telemetry (NVML)
        Self::section_card(ui, |ui| {
            let mode = cfg.active_mode;
            let mut prof = cfg.profile(mode).clone();
            let mut gpu_dirty = false;

            if let Some(ref g) = snap.gpu {
                ui.horizontal(|ui| {
                    ui.strong(&g.name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.checkbox(&mut prof.apply_gpu, "Apply on Mode").changed() {
                            gpu_dirty = true;
                        }
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(
                        ROG_GREEN,
                        format!(
                            "{:.0}°C  |  {:.1}W / {}W",
                            g.temp_c.unwrap_or(0.0),
                            g.power_w.unwrap_or(0.0),
                            g.power_limit_w
                        ),
                    );
                    if let (Some(c), Some(m)) = (g.core_clock_mhz, g.mem_clock_mhz) {
                        ui.separator();
                        ui.weak(format!("Core {c} MHz | Mem {m} MHz"));
                    }
                    if let (Some(used), Some(tot)) = (g.vram_used_mb, g.vram_total_mb) {
                        ui.separator();
                        ui.weak(format!("VRAM {:.1}/{:.0} GB", used as f32 / 1024.0, tot as f32 / 1024.0));
                    }
                });

                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    let mut lim = prof.gpu_power_watts.clamp(g.min_power_w, g.max_power_w);
                    let resp = ui.add(
                        egui::Slider::new(&mut lim, g.min_power_w..=g.max_power_w)
                            .text("Power Limit")
                            .suffix(" W"),
                    );
                    if resp.changed() {
                        prof.gpu_power_watts = lim;
                        gpu_dirty = true;
                    }
                    if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                        match self.ctrl.gpu.set_power_limit_watts(lim) {
                            Ok(w) => self.push_toast(format!("GPU Power Limit -> {w}W")),
                            Err(e) => self.push_toast(e),
                        }
                    }
                });

                if gpu_dirty {
                    let mut c = self.ctrl.config.lock();
                    *c.profile_mut(mode) = prof;
                    let _ = c.save();
                }
            } else {
                ui.strong("NVIDIA GPU (NVML)");
                ui.weak("NVML unavailable on this host.");
            }
        });

        ui.add_space(6.0);

        // 3. Display Refresh Rate (LG C1 / Primary Display)
        Self::section_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Display");
                if let Some(ref d) = disp {
                    ui.weak(format!(
                        "{} • {}x{} @ {}Hz",
                        d.friendly_name, d.width, d.height, d.current_hz
                    ));
                }
            });
            ui.add_space(4.0);

            if let Some(ref d) = disp {
                ui.horizontal_wrapped(|ui| {
                    for &hz in &d.available_hz {
                        let active = d.current_hz == hz;
                        let btn = egui::Button::new(format!("{hz} Hz")).fill(if active {
                            ROG_CYAN
                        } else {
                            ui.visuals().widgets.inactive.bg_fill
                        });
                        if ui.add(btn).clicked() {
                            self.ctrl.set_refresh_rate(hz);
                            self.push_toast(format!("Display -> {hz} Hz"));
                        }
                    }
                });
            } else {
                ui.weak("No active display detected.");
            }
        });

        ui.add_space(6.0);

        // 4. Motherboard Aura RGB (0B05:19AF) & ROG RYUO III AIO (0B05:1A51)
        Self::section_card(ui, |ui| {
            let aura_ok = self.ctrl.aura.is_connected();
            ui.horizontal(|ui| {
                ui.strong("Motherboard Aura RGB");
                ui.colored_label(
                    if aura_ok { ROG_GREEN } else { ROG_AMBER },
                    RichText::new(if aura_ok { "0B05:19AF" } else { "Offline" }).small(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .checkbox(&mut cfg.windows_dynamic_lighting, "Win Dynamic Lighting")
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
                                            self.push_toast("Windows Dynamic Lighting -> OFF (Aura active)");
                                        }
                                        Err(e) => self.aura_feedback = e,
                                    }
                                } else {
                                    self.aura_feedback.clear();
                                    self.push_toast("Windows Dynamic Lighting -> ON");
                                }
                            }
                            Err(e) => {
                                self.aura_feedback = e;
                            }
                        }
                    }
                });
            });

            ui.add_space(3.0);
            let mut aura_dirty = false;
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("mb_aura_mode")
                    .selected_text(cfg.aura_mode.label())
                    .width(105.0)
                    .show_ui(ui, |ui| {
                        for m in AuraMode::ALL {
                            if ui.selectable_value(&mut cfg.aura_mode, m, m.label()).changed() {
                                aura_dirty = true;
                            }
                        }
                    });
                egui::ComboBox::from_id_salt("mb_aura_speed")
                    .selected_text(cfg.aura_speed.label())
                    .width(72.0)
                    .show_ui(ui, |ui| {
                        for s in AuraSpeed::ALL {
                            if ui.selectable_value(&mut cfg.aura_speed, s, s.label()).changed() {
                                aura_dirty = true;
                            }
                        }
                    });
                if ui.color_edit_button_srgb(&mut cfg.aura_color).changed() {
                    aura_dirty = true;
                }
                let br_resp = ui.add(
                    egui::Slider::new(&mut cfg.aura_brightness_pct, 0..=100)
                        .suffix("%")
                        .show_value(true),
                );
                if br_resp.changed() {
                    aura_dirty = true;
                }
            });

            if aura_dirty {
                {
                    let mut c = self.ctrl.config.lock();
                    c.aura_mode = cfg.aura_mode;
                    c.aura_speed = cfg.aura_speed;
                    c.aura_color = cfg.aura_color;
                    c.aura_brightness_pct = cfg.aura_brightness_pct;
                    let _ = c.save();
                }
                match self.ctrl.apply_aura() {
                    Ok(()) => self.aura_feedback.clear(),
                    Err(e) => self.aura_feedback = e,
                }
            }

            if !self.aura_feedback.is_empty() {
                ui.colored_label(ROG_AMBER, RichText::new(&self.aura_feedback).small());
            }

            ui.separator();
            let mx_info = self.ctrl.matrix.info();
            ui.horizontal(|ui| {
                ui.strong("RYUO III Pixel Matrix:");
                if mx_info.is_ready() {
                    ui.colored_label(ROG_GREEN, RichText::new("22×16 Ready").small());
                } else if mx_info.is_detected() {
                    ui.colored_label(ROG_AMBER, RichText::new("HID Only").small());
                } else {
                    ui.weak("Not detected");
                }
                ui.weak(format!(
                    "{} • {}°",
                    cfg.matrix.mode.label(),
                    cfg.matrix.rotation_deg
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Matrix ->").clicked() {
                        self.tab = Tab::Matrix;
                    }
                    let mut en = cfg.matrix.enabled;
                    if ui.checkbox(&mut en, "On").changed() {
                        let mut c = self.ctrl.config.lock();
                        c.matrix.enabled = en;
                        let _ = c.save();
                    }
                });
            });
        });
    }

    fn draw_matrix_tab(&mut self, ui: &mut Ui) {
        let mut m_cfg = self.ctrl.config.lock().matrix.clone();
        let mut dirty = false;
        let info = self.ctrl.matrix.info();
        let preview = self.ctrl.matrix_preview.lock().clone();
        let (media_dims, media_err) = self.ctrl.matrix_media_status.lock().clone();

        // 1. Live Circular 22x16 LED Preview & Power/Status
        Self::section_card(ui, |ui| {
            ui.horizontal(|ui| {
                // Left: Circular bezel preview rotated into upright case orientation
                let size = 166.0;
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                let center = rect.center();
                let radius = size * 0.46;

                painter.circle_filled(center, radius + 4.0, Color32::from_rgb(10, 12, 16));
                painter.circle_stroke(
                    center,
                    radius + 4.0,
                    Stroke::new(1.5_f32, Color32::from_rgb(56, 62, 78)),
                );
                painter.text(
                    Pos2::new(center.x, rect.top() + 8.0),
                    egui::Align2::CENTER_TOP,
                    "TOP ↑",
                    FontId::proportional(9.5),
                    ROG_CYAN,
                );

                for r in 0..MATRIX_ROWS {
                    for c in 0..MATRIX_COLS {
                        if LED_MAP[r][c] == 0 {
                            continue;
                        }
                        let (nx, ny) = physical_led_norm(c, r);
                        let (ux, uy) = rotate_to_upright(nx, ny, m_cfg.rotation_deg, m_cfg.flip_h);
                        let pos = Pos2::new(center.x + ux * (radius * 0.84), center.y + uy * (radius * 0.84));
                        let rgb = preview.grid[r][c];
                        let is_lit = rgb[0] > 4 || rgb[1] > 4 || rgb[2] > 4;
                        let col = if is_lit {
                            Color32::from_rgb(rgb[0], rgb[1], rgb[2])
                        } else {
                            Color32::from_rgb(28, 32, 42)
                        };
                        if is_lit {
                            painter.circle_filled(
                                pos,
                                4.4,
                                Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], 55),
                            );
                        }
                        painter.circle_filled(pos, 2.5, col);
                    }
                }

                ui.add_space(8.0);

                // Right: Status & Master Controls
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.strong("RYUO III Pixel Matrix");
                        if ui.checkbox(&mut m_cfg.enabled, "Enabled").changed() {
                            dirty = true;
                        }
                    });
                    if info.is_ready() {
                        ui.colored_label(
                            ROG_GREEN,
                            RichText::new(format!(
                                "HID + WinUSB Ready (0B05:1A51) • {} frames",
                                info.frames_sent
                            ))
                            .small(),
                        );
                    } else if info.is_detected() {
                        ui.colored_label(
                            ROG_AMBER,
                            RichText::new(format!(
                                "Partial (HID={}, WinUSB={})",
                                info.hid_detected, info.winusb_detected
                            ))
                            .small(),
                        );
                    } else {
                        ui.weak("Hardware not detected (preview active)");
                    }

                    if let Some(ref err) = info.last_error {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(ROG_AMBER, RichText::new(err).small());
                            if info.access_denied && ui.small_button("Services ->").clicked() {
                                self.ctrl.refresh_services();
                                self.tab = Tab::Extra;
                            }
                        });
                    }

                    ui.add_space(4.0);
                    if ui
                        .add(
                            egui::Slider::new(&mut m_cfg.brightness_pct, 0..=100)
                                .text("Brightness")
                                .suffix("%"),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    if ui
                        .add(
                            egui::Slider::new(&mut m_cfg.speed_pct, 10..=200)
                                .text("Speed")
                                .suffix("%"),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.horizontal(|ui| {
                        ui.label("FPS:");
                        for &fps in &[15u8, 20, 30] {
                            if ui.selectable_label(m_cfg.fps == fps, format!("{fps}")).clicked() {
                                m_cfg.fps = fps;
                                dirty = true;
                            }
                        }
                    });
                });
            });
        });

        ui.add_space(6.0);

        // 2. Mounting Angle Calibration (0° - 359°)
        Self::section_card(ui, |ui| {
            let calibrating =
                self.matrix_calibrating_prev_mode.is_some() && m_cfg.mode == MatrixMode::AlignCalibration;
            let differs_from_default = m_cfg.rotation_deg != m_cfg.calibrated_rotation_deg
                || m_cfg.flip_h != m_cfg.calibrated_flip_h;

            ui.horizontal(|ui| {
                // Left: Interactive 88x88 Rotation Dial (Cyan = Top ↑, Red = Bottom ↓)
                let dial_size = 88.0;
                let (dial_rect, dial_resp) =
                    ui.allocate_exact_size(Vec2::splat(dial_size), egui::Sense::click_and_drag());
                let painter = ui.painter_at(dial_rect);
                let dc = dial_rect.center();
                let dr = dial_size * 0.43;

                if dial_resp.clicked() || dial_resp.dragged() {
                    if let Some(ptr) = dial_resp.interact_pointer_pos() {
                        let dx = ptr.x - dc.x;
                        let dy = ptr.y - dc.y;
                        if dx * dx + dy * dy > 16.0 {
                            // 12 o'clock = 0°, clockwise = +angle
                            let deg = dx.atan2(-dy).to_degrees().round() as i32;
                            m_cfg.rotation_deg = deg.rem_euclid(360);
                            dirty = true;
                        }
                    }
                }

                painter.circle_filled(dc, dr, Color32::from_rgb(16, 19, 26));
                painter.circle_stroke(dc, dr, Stroke::new(1.5_f32, Color32::from_rgb(64, 72, 92)));
                for step in 0..8 {
                    let a = (step as f32 * 45.0).to_radians();
                    let p1 = Pos2::new(dc.x + a.sin() * (dr - 4.0), dc.y - a.cos() * (dr - 4.0));
                    let p2 = Pos2::new(dc.x + a.sin() * dr, dc.y - a.cos() * dr);
                    painter.line_segment([p1, p2], Stroke::new(1.0_f32, Color32::from_rgb(80, 90, 112)));
                }

                let ang_rad = (m_cfg.rotation_deg as f32).to_radians();
                let top_dir = Vec2::new(ang_rad.sin(), -ang_rad.cos());
                let top_pt = dc + top_dir * (dr - 5.0);
                let bot_pt = dc - top_dir * (dr - 5.0);

                // Bottom (Red) & Top (Cyan) spokes + dots
                painter.line_segment([dc, bot_pt], Stroke::new(2.0_f32, ROG_RED));
                painter.circle_filled(bot_pt, 3.8, ROG_RED);
                painter.line_segment([dc, top_pt], Stroke::new(2.2_f32, ROG_CYAN));
                painter.circle_filled(top_pt, 4.5, ROG_CYAN);
                painter.circle_filled(dc, 12.5, Color32::from_rgb(24, 28, 38));
                painter.text(
                    dc,
                    egui::Align2::CENTER_CENTER,
                    format!("{}°", m_cfg.rotation_deg),
                    FontId::proportional(10.5),
                    Color32::WHITE,
                );
                let _ = dial_resp.on_hover_text(
                    "Drag dial to set angle • Cyan = Top (↑), Red = Bottom (↓)",
                );

                ui.add_space(6.0);

                // Right: Calibration header, buttons & presets
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.strong("Panel Orientation");
                        ui.weak(format!("Default: {}°", m_cfg.calibrated_rotation_deg));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let align_active = m_cfg.enabled && m_cfg.mode == MatrixMode::AlignCalibration;
                            let cal_btn = egui::Button::new(
                                RichText::new("Calibrate Top/Bot")
                                    .small()
                                    .color(if align_active {
                                        Color32::WHITE
                                    } else {
                                        ui.visuals().text_color()
                                    }),
                            )
                            .fill(if align_active {
                                ROG_CYAN
                            } else {
                                ui.visuals().widgets.inactive.bg_fill
                            });
                            if ui.add(cal_btn).clicked() {
                                if m_cfg.mode != MatrixMode::AlignCalibration {
                                    self.matrix_calibrating_prev_mode = Some(m_cfg.mode);
                                }
                                m_cfg.enabled = true;
                                m_cfg.mode = MatrixMode::AlignCalibration;
                                dirty = true;
                            }
                        });
                    });

                    ui.horizontal_wrapped(|ui| {
                        let save_highlight = calibrating || differs_from_default;
                        let save_btn = egui::Button::new(
                            RichText::new("Save Default")
                                .small()
                                .strong()
                                .color(if save_highlight {
                                    Color32::BLACK
                                } else {
                                    ui.visuals().text_color()
                                }),
                        )
                        .fill(if save_highlight {
                            ROG_GREEN
                        } else {
                            ui.visuals().widgets.inactive.bg_fill
                        });
                        if ui.add(save_btn).clicked() {
                            m_cfg.calibrated_rotation_deg = m_cfg.rotation_deg;
                            m_cfg.calibrated_flip_h = m_cfg.flip_h;
                            if let Some(prev) = self.matrix_calibrating_prev_mode.take() {
                                m_cfg.mode = prev;
                            }
                            dirty = true;
                            self.push_toast(format!(
                                "Saved orientation default: {}°",
                                m_cfg.calibrated_rotation_deg
                            ));
                        }

                        if ui
                            .small_button("Swap Top/Bot")
                            .on_hover_text("Rotate 180° to swap top and bottom")
                            .clicked()
                        {
                            m_cfg.rotation_deg = (m_cfg.rotation_deg + 180).rem_euclid(360);
                            dirty = true;
                        }

                        if differs_from_default
                            && ui
                                .small_button(format!("Reset ({}°)", m_cfg.calibrated_rotation_deg))
                                .clicked()
                        {
                            m_cfg.rotation_deg = m_cfg.calibrated_rotation_deg;
                            m_cfg.flip_h = m_cfg.calibrated_flip_h;
                            dirty = true;
                        }

                        if calibrating && ui.small_button("Cancel").clicked() {
                            m_cfg.rotation_deg = m_cfg.calibrated_rotation_deg;
                            m_cfg.flip_h = m_cfg.calibrated_flip_h;
                            if let Some(prev) = self.matrix_calibrating_prev_mode.take() {
                                m_cfg.mode = prev;
                            }
                            dirty = true;
                        }
                    });

                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Slider::new(&mut m_cfg.rotation_deg, 0..=359)
                                    .text("Angle")
                                    .suffix("°"),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui.checkbox(&mut m_cfg.flip_h, "Flip H").changed() {
                            dirty = true;
                        }
                    });
                });
            });

            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                for delta in [-45, -5, -1, 1, 5, 45] {
                    let lbl = if delta > 0 {
                        format!("+{delta}°")
                    } else {
                        format!("{delta}°")
                    };
                    if ui.small_button(lbl).clicked() {
                        m_cfg.rotation_deg = (m_cfg.rotation_deg + delta).rem_euclid(360);
                        dirty = true;
                    }
                }
                ui.separator();
                for deg in [0, 45, 90, 135, 180, 225, 270, 315] {
                    if ui
                        .selectable_label(m_cfg.rotation_deg == deg, format!("{deg}°"))
                        .clicked()
                    {
                        m_cfg.rotation_deg = deg;
                        dirty = true;
                    }
                }
            });
        });

        ui.add_space(6.0);

        // 3. Effects & Custom Animations
        Self::section_card(ui, |ui| {
            ui.strong("Animation & Effects");
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for mode in MatrixMode::ALL {
                    let active = m_cfg.mode == mode;
                    if ui.selectable_label(active, mode.label()).clicked() {
                        m_cfg.mode = mode;
                        if mode != MatrixMode::Off {
                            m_cfg.enabled = true;
                        }
                        dirty = true;
                    }
                }
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Primary:");
                if ui.color_edit_button_srgb(&mut m_cfg.color_primary).changed() {
                    dirty = true;
                }
                ui.add_space(10.0);
                ui.label("Secondary:");
                if ui.color_edit_button_srgb(&mut m_cfg.color_secondary).changed() {
                    dirty = true;
                }
            });

            match m_cfg.mode {
                MatrixMode::Telemetry => {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Telemetry:");
                        for src in MatrixTelemetrySource::ALL {
                            if ui
                                .selectable_label(m_cfg.telemetry_source == src, src.label())
                                .clicked()
                            {
                                m_cfg.telemetry_source = src;
                                dirty = true;
                            }
                        }
                    });
                }
                MatrixMode::ScrollingText => {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Banner Text:");
                        if ui
                            .add(egui::TextEdit::singleline(&mut m_cfg.custom_text).desired_width(220.0))
                            .changed()
                        {
                            dirty = true;
                        }
                    });
                }
                MatrixMode::CustomMedia => {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("GIF / Image:");
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut m_cfg.media_path)
                                    .desired_width(240.0)
                                    .hint_text("Select a .gif, .png, .jpg, or .bmp..."),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui.button("Browse...").clicked() {
                            if let Some(chosen) = pick_media_file_dialog() {
                                m_cfg.media_path = chosen;
                                m_cfg.enabled = true;
                                dirty = true;
                            }
                        }
                    });
                    if let Some((w, h, frames)) = media_dims {
                        ui.colored_label(
                            ROG_GREEN,
                            RichText::new(format!("Loaded: {w}×{h}, {frames} frame(s)")).small(),
                        );
                    } else if let Some(ref err) = media_err {
                        ui.colored_label(ROG_AMBER, RichText::new(err).small());
                    }
                    if !self.matrix_media_presets.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.weak("Armoury Crate GIFs:");
                            for p in &self.matrix_media_presets {
                                let name = p
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("anim.gif");
                                let p_str = p.to_string_lossy().to_string();
                                let sel = m_cfg.media_path == p_str;
                                if ui.selectable_label(sel, name).clicked() {
                                    m_cfg.media_path = p_str;
                                    m_cfg.enabled = true;
                                    dirty = true;
                                }
                            }
                        });
                    }
                }
                MatrixMode::ScreenMirror => {
                    ui.add_space(6.0);
                    let mut thumb_dims: Option<(i32, i32)> = None;
                    {
                        let thumb_guard = self.ctrl.matrix_screen_thumb.lock();
                        if let Some(ref t) = *thumb_guard {
                            thumb_dims = Some((t.screen_w, t.screen_h));
                            if t.generation != self.screen_thumb_gen {
                                let img = egui::ColorImage::from_rgba_unmultiplied(
                                    [t.width, t.height],
                                    &t.rgba,
                                );
                                self.screen_thumb_tex = Some(ui.ctx().load_texture(
                                    "matrix_screen_thumb",
                                    img,
                                    egui::TextureOptions::LINEAR,
                                ));
                                self.screen_thumb_gen = t.generation;
                            }
                        }
                    }

                    let (sw, sh) = thumb_dims.unwrap_or((3840, 2160));
                    let avail_w = ui.available_width().max(180.0);
                    let aspect = (sh as f32 / sw.max(1) as f32).clamp(0.25, 1.0);
                    let canvas_h = (avail_w * aspect).clamp(90.0, 200.0);
                    let canvas_w = (canvas_h / aspect).min(avail_w);

                    ui.horizontal(|ui| {
                        ui.strong("Circular Screen Region");
                        let cap_px = (m_cfg.screen_radius_pct * sw.min(sh) as f32 * 2.0)
                            .max(32.0)
                            .round() as i32;
                        let cx_px = (m_cfg.screen_center_x * sw as f32).round() as i32;
                        let cy_px = (m_cfg.screen_center_y * sh as f32).round() as i32;
                        ui.weak(format!("{cap_px}×{cap_px} px @ ({cx_px}, {cy_px})"));
                    });

                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(canvas_w, canvas_h),
                        egui::Sense::click_and_drag(),
                    );
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(12, 14, 18));

                    if let Some(ref tex) = self.screen_thumb_tex {
                        painter.image(
                            tex.id(),
                            rect,
                            egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "Capturing screen preview...",
                            FontId::proportional(12.0),
                            Color32::GRAY,
                        );
                    }

                    let min_dim = rect.width().min(rect.height());
                    let c_pos = Pos2::new(
                        rect.left() + m_cfg.screen_center_x * rect.width(),
                        rect.top() + m_cfg.screen_center_y * rect.height(),
                    );
                    let r_ui = (m_cfg.screen_radius_pct * min_dim).max(6.0);
                    let handle_pos = Pos2::new(c_pos.x + r_ui, c_pos.y);

                    if resp.drag_started() {
                        if let Some(ptr) = resp.interact_pointer_pos() {
                            let dist_c = ptr.distance(c_pos);
                            let dist_h = ptr.distance(handle_pos);
                            self.screen_dragging_radius =
                                dist_h < 14.0 || (dist_c - r_ui).abs() < 8.0;
                        }
                    }
                    if resp.clicked() || resp.dragged() {
                        if let Some(ptr) = resp.interact_pointer_pos() {
                            if self.screen_dragging_radius {
                                let dist = ptr.distance(c_pos);
                                m_cfg.screen_radius_pct = (dist / min_dim).clamp(0.03, 0.50);
                            } else {
                                m_cfg.screen_center_x =
                                    ((ptr.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                                m_cfg.screen_center_y =
                                    ((ptr.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
                            }
                            dirty = true;
                        }
                    }
                    if resp.drag_stopped() {
                        self.screen_dragging_radius = false;
                    }

                    // Draw circle overlay, dark contrast halo, crosshair, and resize handle
                    painter.rect_stroke(
                        rect,
                        CornerRadius::same(4),
                        Stroke::new(1.0_f32, Color32::from_rgb(56, 62, 78)),
                        egui::StrokeKind::Inside,
                    );
                    painter.circle_stroke(
                        c_pos,
                        r_ui,
                        Stroke::new(3.5_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 150)),
                    );
                    painter.circle_stroke(c_pos, r_ui, Stroke::new(1.8_f32, ROG_CYAN));
                    painter.line_segment(
                        [Pos2::new(c_pos.x - 5.0, c_pos.y), Pos2::new(c_pos.x + 5.0, c_pos.y)],
                        Stroke::new(1.2_f32, Color32::WHITE),
                    );
                    painter.line_segment(
                        [Pos2::new(c_pos.x, c_pos.y - 5.0), Pos2::new(c_pos.x, c_pos.y + 5.0)],
                        Stroke::new(1.2_f32, Color32::WHITE),
                    );
                    painter.circle_filled(handle_pos, 4.5, Color32::WHITE);
                    painter.circle_stroke(handle_pos, 4.5, Stroke::new(1.5_f32, ROG_CYAN));

                    let _ = resp.on_hover_text(
                        "Click/drag inside to move circle • Drag perimeter or white handle to resize",
                    );

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.weak("Quick Region:");
                        for (lbl, cx, cy, rad) in [
                            ("Center", 0.50f32, 0.50f32, 0.18f32),
                            ("Top-Left", 0.15, 0.20, 0.14),
                            ("Top-Right", 0.85, 0.20, 0.14),
                            ("Bot-Left", 0.15, 0.80, 0.14),
                            ("Bot-Right", 0.85, 0.80, 0.14),
                            ("Full Height", 0.50, 0.50, 0.48),
                        ] {
                            if ui.small_button(lbl).clicked() {
                                m_cfg.screen_center_x = cx;
                                m_cfg.screen_center_y = cy;
                                m_cfg.screen_radius_pct = rad;
                                dirty = true;
                            }
                        }
                    });

                    let mut rad_pct = m_cfg.screen_radius_pct * 100.0;
                    if ui
                        .add(
                            egui::Slider::new(&mut rad_pct, 3.0..=50.0)
                                .text("Radius")
                                .suffix("%")
                                .max_decimals(1),
                        )
                        .changed()
                    {
                        m_cfg.screen_radius_pct = (rad_pct / 100.0).clamp(0.03, 0.50);
                        dirty = true;
                    }
                    ui.horizontal(|ui| {
                        let mut x_pct = m_cfg.screen_center_x * 100.0;
                        let mut y_pct = m_cfg.screen_center_y * 100.0;
                        if ui
                            .add(
                                egui::Slider::new(&mut x_pct, 0.0..=100.0)
                                    .text("X")
                                    .suffix("%")
                                    .max_decimals(0),
                            )
                            .changed()
                        {
                            m_cfg.screen_center_x = (x_pct / 100.0).clamp(0.0, 1.0);
                            dirty = true;
                        }
                        if ui
                            .add(
                                egui::Slider::new(&mut y_pct, 0.0..=100.0)
                                    .text("Y")
                                    .suffix("%")
                                    .max_decimals(0),
                            )
                            .changed()
                        {
                            m_cfg.screen_center_y = (y_pct / 100.0).clamp(0.0, 1.0);
                            dirty = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Slider::new(&mut m_cfg.screen_saturation, 0.5..=2.0)
                                    .text("Saturation")
                                    .max_decimals(2),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui
                            .add(
                                egui::Slider::new(&mut m_cfg.screen_gamma, 0.5..=2.2)
                                    .text("Gamma")
                                    .max_decimals(2),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                    });
                }
                _ => {}
            }
        });

        if dirty {
            let mut c = self.ctrl.config.lock();
            c.matrix = m_cfg;
            c.ensure_profiles();
            let _ = c.save();
        }
    }

    fn draw_fans_power_tab(&mut self, ui: &mut Ui) {
        let mode = self.ctrl.config.lock().active_mode;
        let snap = self.ctrl.sensors.lock().clone();
        let clamp_grid = self.ctrl.config.lock().clamp_fan_grid;

        ui.horizontal(|ui| {
            ui.strong("Editing Profile:");
            for m in PerformanceMode::ALL {
                if ui.selectable_label(mode == m, m.label()).clicked() {
                    self.ctrl.set_performance_mode(m, false);
                }
            }
        });

        ui.add_space(4.0);

        // 1. Ryzen 7 9800X3D PBO Power & Thermal Limits
        Self::section_card(ui, |ui| {
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut changed = false;

            ui.horizontal(|ui| {
                ui.strong("9800X3D PBO Power & Boost");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.checkbox(&mut prof.apply_power, "Apply on Mode").changed() {
                        changed = true;
                    }
                });
            });

            ui.add_space(2.0);
            if ui
                .add(egui::Slider::new(&mut prof.ppt_watts, 30..=200).text("PPT Limit").suffix(" W"))
                .changed()
            {
                changed = true;
            }
            if ui
                .add(egui::Slider::new(&mut prof.tdc_amps, 20..=160).text("TDC Limit").suffix(" A"))
                .changed()
            {
                changed = true;
            }
            if ui
                .add(egui::Slider::new(&mut prof.edc_amps, 30..=220).text("EDC Limit").suffix(" A"))
                .changed()
            {
                changed = true;
            }
            if ui
                .add(egui::Slider::new(&mut prof.tjmax_c, 65..=95).text("TjMax Thermal").suffix(" °C"))
                .changed()
            {
                changed = true;
            }
            if ui
                .add(
                    egui::Slider::new(&mut prof.pbo_boost_mhz, 0..=200)
                        .text("PBO Boost Override")
                        .suffix(" MHz")
                        .step_by(25.0),
                )
                .changed()
            {
                changed = true;
            }

            ui.horizontal(|ui| {
                let mut scalar = prof.pbo_scalar.clamp(1, 10);
                ui.label("PBO Scalar:");
                if ui
                    .add(egui::DragValue::new(&mut scalar).range(1..=10).suffix("x"))
                    .changed()
                {
                    prof.pbo_scalar = scalar;
                    changed = true;
                }

                let (cur_boost_label, cur_boost_tip) = CPU_BOOST_MODES
                    .iter()
                    .find(|&&(id, _, _)| id == prof.cpu_boost)
                    .map(|&(_, lbl, tip)| (lbl, tip))
                    .unwrap_or(("Aggressive", ""));
                ui.label("OS Boost:").on_hover_text(cur_boost_tip);
                egui::ComboBox::from_id_salt("cpu_boost_combo")
                    .selected_text(cur_boost_label)
                    .width(145.0)
                    .show_ui(ui, |ui| {
                        for &(id, lbl, tip) in CPU_BOOST_MODES {
                            if ui
                                .selectable_value(&mut prof.cpu_boost, id, lbl)
                                .on_hover_text(tip)
                                .changed()
                            {
                                power::set_cpu_boost(id);
                                changed = true;
                            }
                        }
                    });
            });

            if changed {
                let mut c = self.ctrl.config.lock();
                *c.profile_mut(mode) = prof.clone();
                let _ = c.save();
            }

            ui.horizontal(|ui| {
                if ui.button("Apply PBO Now").clicked() {
                    self.ryzen_feedback = self.ctrl.apply_pbo_for(mode);
                }
                if ui.button("Reset OC").clicked() {
                    self.ryzen_feedback = self.ctrl.ryzen.reset_oc();
                }
            });
        });

        ui.add_space(6.0);

        // 2. Curve Optimizer (All-Core & Per-Core 0..7)
        Self::section_card(ui, |ui| {
            let ryzen_st = self.ctrl.ryzen.backend_status();
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut co_dirty = false;

            ui.horizontal(|ui| {
                ui.strong("Curve Optimizer (9800X3D)");
                ui.colored_label(
                    if ryzen_st.is_ready() { ROG_GREEN } else { ROG_AMBER },
                    RichText::new(ryzen_st.label()).small(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.checkbox(&mut prof.apply_co, "Auto-Apply").changed() {
                        co_dirty = true;
                    }
                });
            });

            ui.weak(self.ctrl.ryzen.info_summary());

            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut prof.co_per_core_enabled, "Per-Core CO (8 Cores)")
                    .changed()
                {
                    co_dirty = true;
                }
            });

            if !prof.co_per_core_enabled {
                if ui
                    .add(
                        egui::Slider::new(&mut prof.co_all_core, -50..=30)
                            .text("All-Core CO")
                            .suffix(" steps"),
                    )
                    .changed()
                {
                    co_dirty = true;
                }
            } else {
                for core in 0..8usize {
                    if ui
                        .add(
                            egui::Slider::new(&mut prof.co_per_core[core], -50..=30)
                                .text(format!("Core {core}"))
                                .suffix(" steps"),
                        )
                        .changed()
                    {
                        co_dirty = true;
                    }
                }
            }

            if co_dirty {
                let mut c = self.ctrl.config.lock();
                *c.profile_mut(mode) = prof;
                let _ = c.save();
            }

            ui.horizontal(|ui| {
                if ui.button("Apply Curve Optimizer").clicked() {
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
                if self.ctrl.ryzen.smu.status() != PawnStatus::Connected
                    && ui.button("Retry Backends").clicked()
                {
                    self.ctrl.ryzen.retry_backends();
                    self.ctrl.mobo.probe();
                }
            });

            if !self.ryzen_feedback.is_empty() {
                ui.colored_label(ROG_CYAN, RichText::new(&self.ryzen_feedback).small());
            }
        });

        ui.add_space(6.0);

        // 3. Interactive Motherboard 8-Point Fan Curves (ASUSManagement WMI)
        Self::section_card(ui, |ui| {
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut fan_changed = false;

            ui.horizontal(|ui| {
                ui.strong("Motherboard Fan Curves");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Factory Defaults").clicked() {
                        self.ctrl.load_factory_fan_curves(mode);
                        self.push_toast(format!("Restored factory fans for {}", mode.label()));
                        return;
                    }
                    if ui.checkbox(&mut prof.apply_fans, "Apply Custom").changed() {
                        fan_changed = true;
                    }
                });
            });

            ui.horizontal(|ui| {
                for fan in MoboFan::ALL {
                    if ui
                        .selectable_label(self.selected_fan == fan, fan.label())
                        .clicked()
                    {
                        self.selected_fan = fan;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut clamp = clamp_grid;
                    if ui.checkbox(&mut clamp, "Clamp Grid").changed() {
                        let mut c = self.ctrl.config.lock();
                        c.clamp_fan_grid = clamp;
                        let _ = c.save();
                    }
                });
            });

            ui.add_space(4.0);
            let (fan_title, curve, rpm, color) = match self.selected_fan {
                MoboFan::CpuFan => ("CPU Fan", &mut prof.cpu_fan, snap.mobo.cpu_fan_rpm, ROG_CYAN),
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

    fn draw_extra_tab(&mut self, ui: &mut Ui) {
        let mut cfg = self.ctrl.config.lock().clone();
        let mut dirty = false;

        // 1. System & App Settings
        Self::section_card(ui, |ui| {
            ui.strong("System & App Settings");

            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut cfg.disable_aspm, "Disable PCIe ASPM")
                    .changed()
                {
                    power::set_pcie_aspm(cfg.disable_aspm);
                    dirty = true;
                }
                if ui
                    .checkbox(&mut cfg.disable_standby_net, "Disable Standby Networking")
                    .changed()
                {
                    power::set_standby_networking(cfg.disable_standby_net);
                    dirty = true;
                }
            });

            ui.horizontal_wrapped(|ui| {
                if ui.checkbox(&mut cfg.dark_theme, "Dark Theme").changed() {
                    dirty = true;
                }
                if ui
                    .checkbox(&mut cfg.always_on_top, "Always On Top")
                    .changed()
                {
                    dirty = true;
                }
                if ui
                    .checkbox(&mut cfg.start_minimized, "Start Minimized to Tray")
                    .on_hover_text("Launches G-Helper X3D hidden in the system tray instead of opening on startup.")
                    .changed()
                {
                    dirty = true;
                }
                let mut run_startup = self.ctrl.run_at_startup.load(Ordering::Relaxed);
                if ui
                    .checkbox(&mut run_startup, "Run at Startup")
                    .on_hover_text("Starts G-Helper X3D automatically when you sign into Windows (uses a UAC-free elevated Task Scheduler logon task when run as Admin).")
                    .changed()
                {
                    self.ctrl.set_run_at_startup_async(run_startup);
                }
            });
        });

        ui.add_space(6.0);

        // 3.5 LG C1 TV Auto-Wake (Wake-on-LAN + Pulse-Eight HDMI-CEC)
        Self::section_card(ui, |ui| {
            let ds_connected = self.ctrl.dualsense_connected.load(Ordering::Relaxed);
            let cec_found = tv_wake::resolve_cec_client(&cfg.tv_wake.cec_client_path).is_some();

            ui.horizontal(|ui| {
                ui.strong("LG C1 TV Auto-Wake");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.checkbox(&mut cfg.tv_wake.enabled, "Enabled").changed() {
                        dirty = true;
                    }
                    let (ds_txt, ds_col) = if ds_connected {
                        ("DualSense ON", ROG_GREEN)
                    } else {
                        ("DualSense Off", ui.visuals().weak_text_color())
                    };
                    ui.colored_label(ds_col, RichText::new(ds_txt).small());
                });
            });

            if !cfg.tv_wake.enabled {
                ui.colored_label(
                    ROG_AMBER,
                    RichText::new("Auto-Wake is OFF — check 'Enabled' above to wake on Screen Wake / DualSense.")
                        .small(),
                );
            }

            ui.add_space(3.0);

            ui.horizontal(|ui| {
                ui.label("Method:");
                egui::ComboBox::from_id_salt("tv_wake_method")
                    .selected_text(cfg.tv_wake.method.label())
                    .width(210.0)
                    .show_ui(ui, |ui| {
                        for m in TvWakeMethod::ALL {
                            if ui
                                .selectable_value(&mut cfg.tv_wake.method, m, m.label())
                                .changed()
                            {
                                dirty = true;
                            }
                        }
                    });
            });

            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut cfg.tv_wake.wake_on_screen_wake, "On Screen Wake / Resume")
                    .on_hover_text("Wakes the LG C1 when the Windows display turns back on or the Z13 resumes from sleep.")
                    .changed()
                {
                    dirty = true;
                }
                if ui
                    .checkbox(&mut cfg.tv_wake.wake_on_dualsense, "On DualSense Connect")
                    .on_hover_text("Wakes the LG C1 when a Sony DualSense / Edge controller connects over USB or Bluetooth.")
                    .changed()
                {
                    dirty = true;
                }
            });

            if matches!(cfg.tv_wake.method, TvWakeMethod::Both | TvWakeMethod::WakeOnLan) {
                ui.horizontal(|ui| {
                    ui.label("LG C1 MAC:");
                    let mac_resp = ui.add(
                        egui::TextEdit::singleline(&mut cfg.tv_wake.mac_address)
                            .hint_text("AA:BB:CC:DD:EE:FF")
                            .desired_width(140.0),
                    );
                    if mac_resp.changed() {
                        dirty = true;
                    }
                    if !cfg.tv_wake.mac_address.trim().is_empty() {
                        let valid = tv_wake::parse_mac(&cfg.tv_wake.mac_address).is_some();
                        ui.colored_label(
                            if valid { ROG_GREEN } else { ROG_RED },
                            RichText::new(if valid { "OK" } else { "Invalid" }).small(),
                        );
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Extra Target IP:");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut cfg.tv_wake.broadcast_ip)
                                .hint_text("Auto (all LAN subnets)")
                                .desired_width(140.0),
                        )
                        .on_hover_text("Leave 'Auto' to auto-broadcast on every physical LAN/Wi-Fi subnet (skips Tailscale/VPNs). Optionally enter your LG C1's IP or subnet broadcast.")
                        .changed()
                    {
                        dirty = true;
                    }
                });
            }

            if matches!(cfg.tv_wake.method, TvWakeMethod::Both | TvWakeMethod::HdmiCec) {
                ui.horizontal(|ui| {
                    ui.label("cec-client:");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut cfg.tv_wake.cec_client_path)
                                .hint_text("Auto-detect Pulse-Eight cec-client.exe")
                                .desired_width(190.0),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.colored_label(
                        if cec_found { ROG_GREEN } else { ROG_AMBER },
                        RichText::new(if cec_found { "Found" } else { "Missing" }).small(),
                    );
                });
            }

            // Target HDMI input selector (shared by both LG webOS LAN and HDMI-CEC)
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut cfg.tv_wake.cec_active_source, "Switch HDMI Input:")
                    .on_hover_text("Switches the LG C1 to the selected HDMI input after wake (via LG webOS LAN and/or HDMI-CEC 'tx 4F:82:<port>0:00').")
                    .changed()
                {
                    dirty = true;
                }
                let port_label = |p: u8| match p {
                    1..=4 => format!("HDMI {p}"),
                    _ => "Auto (as)".to_string(),
                };
                egui::ComboBox::from_id_salt("cec_hdmi_port")
                    .selected_text(port_label(cfg.tv_wake.cec_hdmi_port))
                    .width(92.0)
                    .show_ui(ui, |ui| {
                        for p in [4u8, 3, 2, 1, 0] {
                            if ui
                                .selectable_value(&mut cfg.tv_wake.cec_hdmi_port, p, port_label(p))
                                .changed()
                            {
                                dirty = true;
                            }
                        }
                    });
            });

            // LG webOS LAN Input Switch (works without a USB-CEC adapter!)
            if cfg.tv_wake.cec_active_source {
                let paired = !cfg.tv_wake.webos_client_key.trim().is_empty();
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut cfg.tv_wake.webos_enabled, "LG webOS LAN Switch")
                        .on_hover_text("Switches to the selected HDMI input directly over Ethernet/Wi-Fi using LG webOS SSAP (port 3001) — no USB-CEC adapter required.")
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.colored_label(
                        if paired { ROG_GREEN } else { ROG_AMBER },
                        RichText::new(if paired { "Paired" } else { "Not Paired" })
                            .small()
                            .strong(),
                    );
                });

                if cfg.tv_wake.webos_enabled {
                    ui.horizontal(|ui| {
                        ui.label("LG C1 IP:");
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut cfg.tv_wake.tv_ip)
                                    .hint_text("192.168.0.x (or Auto-Find)")
                                    .desired_width(135.0),
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui
                            .small_button("Auto-Find")
                            .on_hover_text("Look up the LG C1's IP from the Windows ARP table using its MAC address (TV must be powered on).")
                            .clicked()
                        {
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
                            .small_button(if paired { "Re-Pair" } else { "Pair LG C1" })
                            .on_hover_text("Triggers a one-time 'Allow' prompt on the LG C1 screen so G-Helper can switch HDMI inputs automatically.")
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

            ui.add_space(4.0);
            let silenced_now = tv_wake::is_quiet_hours_active_now(&cfg.tv_wake);
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut cfg.tv_wake.quiet_hours_enabled, "Wake Silencer (Quiet Hours)")
                    .on_hover_text("Automatically blocks TV wakes between the chosen start and end times (supports overnight ranges like 23:00 to 08:00). Manual tests still work.")
                    .changed()
                {
                    dirty = true;
                }
                if silenced_now {
                    ui.colored_label(ROG_AMBER, RichText::new("SILENCED NOW").small().strong());
                }
            });

            if cfg.tv_wake.quiet_hours_enabled {
                ui.horizontal(|ui| {
                    ui.label("From:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.tv_wake.quiet_start_hour)
                                .range(0..=23)
                                .custom_formatter(|n, _| format!("{:02}", n as u8)),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.label(":");
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.tv_wake.quiet_start_minute)
                                .range(0..=59)
                                .custom_formatter(|n, _| format!("{:02}", n as u8)),
                        )
                        .changed()
                    {
                        dirty = true;
                    }

                    ui.label(" To:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.tv_wake.quiet_end_hour)
                                .range(0..=23)
                                .custom_formatter(|n, _| format!("{:02}", n as u8)),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    ui.label(":");
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.tv_wake.quiet_end_minute)
                                .range(0..=59)
                                .custom_formatter(|n, _| format!("{:02}", n as u8)),
                        )
                        .changed()
                    {
                        dirty = true;
                    }

                    ui.weak(format!(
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
                    .checkbox(
                        &mut cfg.tv_wake.quiet_allow_dualsense,
                        "Still allow DualSense during quiet hours",
                    )
                    .on_hover_text("Blocks accidental overnight screen/Windows-update wakes while still allowing an intentional DualSense controller connection to turn on the TV.")
                    .changed()
                {
                    dirty = true;
                }
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Test Wake LG C1").clicked() {
                    // Persist any edited MAC/path immediately before testing
                    {
                        let mut lock = self.ctrl.config.lock();
                        lock.tv_wake = cfg.tv_wake.clone();
                        let _ = lock.save();
                    }
                    self.ctrl.trigger_tv_wake_async(TvWakeTrigger::Manual);
                }
                ui.label("Cooldown:");
                if ui
                    .add(
                        egui::DragValue::new(&mut cfg.tv_wake.cooldown_secs)
                            .range(2..=120)
                            .suffix("s"),
                    )
                    .changed()
                {
                    dirty = true;
                }
            });

            let tv_status = self.ctrl.tv_wake_status.lock().clone();
            if !tv_status.is_empty() {
                ui.colored_label(ROG_CYAN, RichText::new(tv_status).small());
            }
        });

        ui.add_space(6.0);

        // 4. ASUS Background Services Manager
        Self::section_card(ui, |ui| {
            let svcs = self.ctrl.services_cache.lock().clone();
            let running = svcs.iter().filter(|s| s.running).count();
            let installed = svcs.iter().filter(|s| s.installed).count();

            ui.horizontal(|ui| {
                ui.strong("ASUS Background Services");
                let col = if running == 0 { ROG_GREEN } else { ROG_AMBER };
                ui.colored_label(
                    col,
                    RichText::new(format!("{running} running / {installed} installed")).small(),
                );
            });

            ui.horizontal(|ui| {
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
                if !self.ctrl.is_admin && ui.button("Relaunch as Admin").clicked() {
                    if services::relaunch_as_admin() {
                        self.ctrl.request_quit();
                    }
                }
            });

            if !self.service_feedback.is_empty() {
                ui.colored_label(ROG_AMBER, RichText::new(&self.service_feedback).small());
            }
        });

        if dirty {
            let mut lock = self.ctrl.config.lock();
            *lock = cfg;
            let _ = lock.save();
        }
    }

    fn draw_controllers_tab(&mut self, ui: &mut Ui) {
        let roster = self.ctrl.controller_roster.lock().clone();
        let busy = self.ctrl.controller_busy.load(Ordering::Relaxed);
        let mut cfg = self.ctrl.config.lock().clone();
        cfg.visible_controller_slots = cfg.visible_controller_slots.clamp(2, MAX_TOTAL_CONTROLLERS);
        let mut dirty = false;

        // Auto-expand visible slots if more controllers are connected than currently shown
        let effective_slots = cfg
            .visible_controller_slots
            .max(roster.total_count())
            .clamp(2, MAX_TOTAL_CONTROLLERS);

        // 1. Core Controller Roster Header & Slot Expander (Up to 8 slots: max 7 BT + any wired USB)
        Self::section_card(ui, |ui| {
            let total = roster.total_count();
            let bt = roster.bt_count();
            let usb = roster.usb_count();

            ui.horizontal(|ui| {
                ui.strong("Controller Roster");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let bt_col = if bt >= MAX_BT_CONTROLLERS {
                        ROG_AMBER
                    } else {
                        ROG_CYAN
                    };
                    ui.colored_label(
                        bt_col,
                        RichText::new(format!("BT {bt}/{MAX_BT_CONTROLLERS}")).small().strong(),
                    );
                    ui.separator();
                    ui.colored_label(
                        ROG_GREEN,
                        RichText::new(format!("USB {usb}")).small().strong(),
                    );
                    ui.separator();
                    ui.label(
                        RichText::new(format!("{total}/{MAX_TOTAL_CONTROLLERS} Active"))
                            .small()
                            .strong(),
                    );
                });
            });

            if bt >= MAX_BT_CONTROLLERS || roster.bt_overflow_dropped > 0 {
                ui.colored_label(
                    ROG_AMBER,
                    RichText::new(format!(
                        "Bluetooth limit ({MAX_BT_CONTROLLERS}/{MAX_BT_CONTROLLERS}) reached — plug additional controllers in via USB (up to {MAX_TOTAL_CONTROLLERS} total)."
                    ))
                    .small(),
                );
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("Slots:");
                if ui
                    .add_enabled(
                        cfg.visible_controller_slots > 2.max(roster.total_count()),
                        egui::Button::new(RichText::new(" - ").strong()),
                    )
                    .on_hover_text("Collapse empty controller slots")
                    .clicked()
                {
                    cfg.visible_controller_slots =
                        cfg.visible_controller_slots.saturating_sub(1).max(2);
                    dirty = true;
                }
                ui.strong(format!("{effective_slots} / {MAX_TOTAL_CONTROLLERS}"));
                if ui
                    .add_enabled(
                        cfg.visible_controller_slots < MAX_TOTAL_CONTROLLERS,
                        egui::Button::new(RichText::new(" + ").strong()),
                    )
                    .on_hover_text("Expand controller list (up to 8 slots: max 7 Bluetooth + any wired USB mix)")
                    .clicked()
                {
                    cfg.visible_controller_slots =
                        (effective_slots + 1).min(MAX_TOTAL_CONTROLLERS);
                    dirty = true;
                }

                ui.separator();

                if total > 0
                    && ui
                        .button("Test All Rumble")
                        .on_hover_text("Fires native haptic/rumble pulses simultaneously across all connected controllers that support haptics (DualSense, Xbox + impulse triggers, DualShock 4, Switch Pro).")
                        .clicked()
                {
                    self.ctrl.test_all_controllers_rumble_async();
                }

                if total > 0
                    && ui
                        .add_enabled(!busy, egui::Button::new("Disconnect All"))
                        .on_hover_text("Ends the Windows Bluetooth connection (or resets USB) for all active controllers without unpairing them.")
                        .clicked()
                {
                    self.ctrl.disconnect_all_controllers_async();
                }
            });

            let ctrl_fb = self.ctrl.controller_feedback.lock().clone();
            if !ctrl_fb.is_empty() {
                ui.add_space(2.0);
                ui.colored_label(ROG_CYAN, RichText::new(ctrl_fb).small());
            }
        });

        ui.add_space(6.0);

        // 2. Expandable Controller Slot List (1..=effective_slots, max 8)
        for slot_num in 1..=effective_slots {
            let dev = roster.devices.iter().find(|d| d.slot_index == slot_num);

            Self::section_card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(format!("#{slot_num}"));

                    if let Some(d) = dev {
                        let kind_col = match d.kind {
                            ControllerKind::DualSense | ControllerKind::DualSenseEdge => ROG_CYAN,
                            ControllerKind::Xbox => ROG_GREEN,
                            _ => ui.visuals().text_color(),
                        };
                        ui.colored_label(kind_col, RichText::new(&d.name).strong());

                        let tr_col = match d.transport {
                            ControllerTransport::Bluetooth => ROG_CYAN,
                            ControllerTransport::Usb => ROG_GREEN,
                        };
                        ui.colored_label(
                            tr_col,
                            RichText::new(format!("[{}]", d.transport.label())).small().strong(),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !busy,
                                    egui::Button::new(RichText::new("Disconnect").small()),
                                )
                                .on_hover_text("Ends this controller's Windows Bluetooth link without unpairing (press its home button to reconnect anytime).")
                                .clicked()
                            {
                                self.ctrl.disconnect_controller_slot_async(slot_num);
                            }

                            if haptics::supports_haptics(d.kind)
                                && ui
                                    .button(RichText::new("Rumble").small())
                                    .on_hover_text(haptics::haptics_tooltip(d.kind))
                                    .clicked()
                            {
                                self.ctrl.test_controller_rumble_slot_async(slot_num);
                            }
                        });
                    } else {
                        let slot_hint = if slot_num == MAX_TOTAL_CONTROLLERS
                            && roster.bt_count() >= MAX_BT_CONTROLLERS
                        {
                            "Empty Slot (USB Wired Only — BT 7/7 Full)"
                        } else {
                            "Empty Slot (BT or USB)"
                        };
                        ui.weak(slot_hint);
                    }
                });

                if let Some(d) = dev {
                    ui.weak(format!(
                        "{} • {:04X}:{:04X}",
                        d.kind.badge(),
                        d.vid,
                        d.pid
                    ));
                }
            });
            ui.add_space(6.0);
        }

        if dirty {
            let mut lock = self.ctrl.config.lock();
            *lock = cfg;
            let _ = lock.save();
        }
    }

    fn draw_update_row(ui: &mut Ui, item: &HardwareUpdateItem) {
        let (dot, col) = match item.status {
            UpdateStatus::UpdateAvailable => ("●", ROG_RED),
            UpdateStatus::UpToDate => ("•", ROG_GREEN),
            UpdateStatus::NotInstalled | UpdateStatus::Hidden => {
                ("○", ui.visuals().weak_text_color())
            }
        };

        ui.horizontal(|ui| {
            ui.colored_label(col, RichText::new(dot).strong());

            let title_text = if item.status == UpdateStatus::UpdateAvailable {
                RichText::new(&item.title).strong()
            } else {
                RichText::new(&item.title)
            };
            ui.add(egui::Label::new(title_text).truncate())
                .on_hover_text(&item.tip);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ver_text = if item.version.is_empty() {
                    "Download"
                } else {
                    item.version.as_str()
                };
                let ver_btn = egui::Button::new(
                    RichText::new(ver_text)
                        .small()
                        .strong()
                        .color(col),
                )
                .frame(false);
                if ui
                    .add_enabled(!item.download_url.is_empty(), ver_btn)
                    .on_hover_text(format!("{}\nClick to open ASUS download link", item.tip))
                    .clicked()
                {
                    updates::open_download_url(&item.download_url);
                }

                if !item.date.is_empty() {
                    ui.weak(RichText::new(&item.date).small());
                }
            });
        });
    }

    fn draw_collapsible_subheading(
        ui: &mut Ui,
        id_key: &str,
        title: &str,
        count: usize,
        new_count: usize,
        accent: Color32,
        default_open: bool,
        state: &mut HashMap<String, bool>,
    ) -> bool {
        let mut open = *state.entry(id_key.to_string()).or_insert(default_open);

        let desired_w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(desired_w, 22.0), egui::Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);

        if resp.hovered() {
            let hover_bg = if ui.visuals().dark_mode {
                Color32::from_rgb(38, 42, 54)
            } else {
                Color32::from_rgb(232, 236, 244)
            };
            ui.painter().rect_filled(rect, CornerRadius::same(4), hover_bg);
        }

        // Left-pointing triangle (◀) when collapsed, down-pointing triangle (▼) when open
        let arrow_col = if resp.hovered() { accent } else { ui.visuals().text_color() };
        let cx = rect.right() - 11.0;
        let cy = rect.center().y;
        let pts = if open {
            // ▼ pointing down
            vec![
                Pos2::new(cx - 4.5, cy - 2.5),
                Pos2::new(cx + 4.5, cy - 2.5),
                Pos2::new(cx, cy + 3.5),
            ]
        } else {
            // ◀ pointing left
            vec![
                Pos2::new(cx - 3.5, cy),
                Pos2::new(cx + 2.5, cy - 4.5),
                Pos2::new(cx + 2.5, cy + 4.5),
            ]
        };
        ui.painter().add(Shape::convex_polygon(pts, arrow_col, Stroke::NONE));

        let label = format!("{title} ({count})");
        let title_galley = ui.painter().layout_no_wrap(
            label,
            FontId::proportional(12.5),
            accent,
        );
        let text_pos = Pos2::new(rect.left() + 4.0, rect.center().y - title_galley.size().y * 0.5);
        let title_w = title_galley.size().x;
        ui.painter().galley(text_pos, title_galley, accent);

        if new_count > 0 {
            let badge_galley = ui.painter().layout_no_wrap(
                format!("{new_count} new"),
                FontId::proportional(11.0),
                ROG_RED,
            );
            let badge_pos = Pos2::new(
                text_pos.x + title_w + 8.0,
                rect.center().y - badge_galley.size().y * 0.5,
            );
            ui.painter().galley(badge_pos, badge_galley, ROG_RED);
        }

        if resp.clicked() {
            open = !open;
            state.insert(id_key.to_string(), open);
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

        // 1. Hardware Updates Header & Legend
        Self::section_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("BIOS & Driver Updates");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!loading, egui::Button::new("Refresh"))
                        .on_hover_text("Re-check ASUS servers and local installed driver versions.")
                        .clicked()
                    {
                        self.ctrl.refresh_updates_async(true);
                    }
                    ui.checkbox(&mut self.updates_only_new, "Updates Only");
                });
            });

            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                if bios_cur.is_empty() {
                    ui.weak(format!("Model: {model_short}"));
                } else {
                    ui.weak(format!("Model: {model_short} • BIOS {bios_cur}"));
                }
                ui.separator();
                if loading {
                    ui.colored_label(
                        ROG_CYAN,
                        RichText::new("Checking ASUS servers & local drivers...").small().strong(),
                    );
                } else if !snap.loaded {
                    ui.weak("Click Refresh to check for updates.");
                } else if new_count > 0 {
                    ui.colored_label(
                        ROG_RED,
                        RichText::new(format!("{new_count} new update(s) available"))
                            .small()
                            .strong(),
                    );
                } else {
                    ui.colored_label(
                        ROG_GREEN,
                        RichText::new("No new updates — everything is up to date")
                            .small()
                            .strong(),
                    );
                }
            });

            ui.add_space(3.0);
            ui.horizontal(|ui| {
                ui.colored_label(ROG_RED, RichText::new("● New update").small());
                ui.separator();
                ui.colored_label(ROG_GREEN, RichText::new("• Up to date").small());
                ui.separator();
                ui.weak(RichText::new("○ Unknown").small());

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Collapse All").clicked() {
                        self.update_section_open.insert("__bios__".into(), false);
                        for (cat, _) in &driver_groups {
                            self.update_section_open.insert(cat.clone(), false);
                        }
                    }
                    if ui.small_button("Expand All").clicked() {
                        self.update_section_open.insert("__bios__".into(), true);
                        for (cat, _) in &driver_groups {
                            self.update_section_open.insert(cat.clone(), true);
                        }
                    }
                });
            });

            if let Some(ref err) = snap.last_error {
                ui.add_space(3.0);
                ui.colored_label(ROG_AMBER, RichText::new(err).small());
            }
        });

        ui.add_space(6.0);

        // 2. BIOS & Firmware Section (collapsible)
        Self::section_card(ui, |ui| {
            let bios_new = visible_bios
                .iter()
                .filter(|u| u.status == UpdateStatus::UpdateAvailable)
                .count();
            let bios_open = Self::draw_collapsible_subheading(
                ui,
                "__bios__",
                "BIOS & Firmware",
                visible_bios.len(),
                bios_new,
                ui.visuals().strong_text_color(),
                bios_new > 0 || !snap.loaded,
                &mut self.update_section_open,
            );
            if bios_open {
                ui.add_space(2.0);
                if loading && !snap.loaded {
                    ui.weak("Loading BIOS releases from ASUS...");
                } else if visible_bios.is_empty() {
                    ui.weak(if self.updates_only_new {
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

        ui.add_space(6.0);

        // 3. Drivers & Software Section (collapsible per category subheading)
        Self::section_card(ui, |ui| {
            ui.strong("Drivers & Software");
            ui.add_space(2.0);
            if loading && !snap.loaded {
                ui.weak("Scanning installed Windows PnP drivers, registry & vendor directories...");
            } else if driver_groups.is_empty() {
                ui.weak(if self.updates_only_new {
                    "All detected drivers are up to date."
                } else {
                    "No driver packages returned for this model."
                });
            } else {
                for (i, (cat, items)) in driver_groups.iter().enumerate() {
                    if i > 0 {
                        ui.add_space(2.0);
                    }
                    let cat_new = items
                        .iter()
                        .filter(|u| u.status == UpdateStatus::UpdateAvailable)
                        .count();
                    let open = Self::draw_collapsible_subheading(
                        ui,
                        cat,
                        cat,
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

    fn draw_logs_tab(&mut self, ui: &mut Ui) {
        Self::section_card(ui, |ui| {
            ui.strong("System Info");
            ui.label(format!("Model: {}", self.ctrl.sys_info.model));
            ui.label(format!("BIOS: {}", self.ctrl.sys_info.bios_version));
            ui.label(format!("CPU: {}", self.ctrl.sys_info.cpu_name));
            ui.weak(format!(
                "Config: {}",
                crate::config::AppConfig::config_path().display()
            ));
        });

        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.strong("Event Log");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Clear").clicked() {
                    logger::clear();
                }
                if ui.small_button("Copy All").clicked() {
                    let all = logger::recent_lines().join("\n");
                    ui.ctx().copy_text(all);
                    self.push_toast("Copied log to clipboard");
                }
            });
        });

        let lines = logger::recent_lines();
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .max_height(320.0)
            .show(ui, |ui| {
                for line in &lines {
                    ui.label(
                        RichText::new(line)
                            .font(FontId::monospace(10.5))
                            .color(ui.visuals().weak_text_color()),
                    );
                }
            });
    }
}

impl eframe::App for GHelperApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Handle Start Minimized (overrides eframe's automatic frame-1 unhide) or initial snap
        if self.startup_hide_frames > 0 && !self.ctrl.was_user_opened() {
            self.startup_hide_frames -= 1;
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.ctrl.hide_window();
            self.snapped_once = true;
        } else if let Some(hwnd) = self.ctrl.resolve_hwnd() {
            if !self.snapped_once {
                self.ctrl.snap_window_bottom_right(hwnd);
                self.snapped_once = true;
            }
            if self.relaunch_pending {
                self.relaunch_pending = false;
                self.ctrl.show_window();
            }
        }

        // Intercept window close button to hide to system tray instead of exiting
        if ctx.input(|i| i.viewport().close_requested()) && !self.ctrl.is_quitting() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.ctrl.hide_window();
        }

        self.process_signals(ctx);
        self.ctrl
            .matrix_tab_active
            .store(self.tab == Tab::Matrix, Ordering::Relaxed);

        let (dark, topmost) = {
            let c = self.ctrl.config.lock();
            (c.dark_theme, c.always_on_top)
        };
        self.apply_theme(ctx, dark);
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if topmost {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        }));

        // Clear expired toast after 3 seconds
        if let Some((_, at)) = self.toast {
            if at.elapsed() > Duration::from_secs(3) {
                self.toast = None;
            }
        }

        egui::TopBottomPanel::bottom("footer_panel")
            .frame(Frame::new().inner_margin(Margin::symmetric(10, 6)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some((ref msg, _)) = self.toast {
                        ui.colored_label(ROG_AMBER, RichText::new(msg).small().strong());
                    } else {
                        let mut run_startup = self.ctrl.run_at_startup.load(Ordering::Relaxed);
                        if ui
                            .checkbox(&mut run_startup, "Run at Startup")
                            .on_hover_text("Launch G-Helper automatically when signing into Windows.")
                            .changed()
                        {
                            self.ctrl.set_run_at_startup_async(run_startup);
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Quit").clicked() {
                            self.ctrl.request_quit();
                        }
                        if ui.small_button("Hide to Tray").clicked() {
                            self.ctrl.hide_window();
                        }
                        let mut start_min = self.ctrl.config.lock().start_minimized;
                        if ui
                            .checkbox(&mut start_min, "Start Minimized")
                            .on_hover_text("Launch G-Helper minimized to the system tray.")
                            .changed()
                        {
                            let mut c = self.ctrl.config.lock();
                            c.start_minimized = start_min;
                            let _ = c.save();
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(Margin::same(10)),
            )
            .show(ctx, |ui| {
                self.draw_header(ui);
                ui.add_space(6.0);
                self.draw_tabs(ui);
                ui.add_space(6.0);

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                    Tab::Control => self.draw_control_tab(ui),
                    Tab::FansPower => self.draw_fans_power_tab(ui),
                    Tab::Matrix => self.draw_matrix_tab(ui),
                    Tab::Controllers => self.draw_controllers_tab(ui),
                    Tab::Updates => self.draw_updates_tab(ui),
                    Tab::Extra => self.draw_extra_tab(ui),
                    Tab::Logs => self.draw_logs_tab(ui),
                });
            });

        // Repaint smoothly on Matrix tab for live circular LED preview; 500ms elsewhere
        let refresh_ms = if self.tab == Tab::Matrix { 50 } else { 500 };
        ctx.request_repaint_after(Duration::from_millis(refresh_ms));
    }
}
