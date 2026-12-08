use crate::config::{
    AuraMode, AuraSpeed, PerformanceMode, SideButtonAction, TvWakeMethod,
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
use crate::ui::fan_chart::fan_curve_editor;
use egui::{Color32, CornerRadius, FontId, Frame, Margin, RichText, Stroke, Ui, Vec2, ViewportCommand};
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
    Controllers,
    Updates,
    Extra,
    Logs,
}

pub struct GHelperApp {
    ctrl: Arc<Controller>,
    tab: Tab,
    toast: Option<(String, Instant)>,
    smu_feedback: String,
    service_feedback: String,
    updates_only_new: bool,
    theme_applied: Option<bool>,
    snapped_once: bool,
    startup_hide_frames: u8,
}

impl GHelperApp {
    pub fn new(ctrl: Arc<Controller>, start_minimized: bool) -> Self {
        Self {
            ctrl,
            tab: Tab::Control,
            toast: None,
            smu_feedback: String::new(),
            service_feedback: String::new(),
            updates_only_new: false,
            theme_applied: None,
            snapped_once: false,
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
        let acpi_ok = self.ctrl.acpi.is_connected();

        Self::section_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("G-HELPER")
                        .strong()
                        .size(15.0)
                        .color(ROG_RED),
                );
                ui.label(
                    RichText::new("FLOW Z13")
                        .strong()
                        .size(13.0)
                        .color(ui.visuals().text_color()),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (acpi_txt, acpi_col) = if acpi_ok {
                        ("ACPI OK", ROG_GREEN)
                    } else {
                        ("ACPI OFFLINE", ROG_AMBER)
                    };
                    ui.colored_label(acpi_col, RichText::new(acpi_txt).small().strong());

                    if self.ctrl.is_admin {
                        ui.colored_label(ROG_CYAN, RichText::new("ADMIN").small().strong());
                    }
                });
            });

            ui.add_space(4.0);

            // Live Telemetry Strip
            ui.horizontal_wrapped(|ui| {
                let cpu_str = snap
                    .cpu_temp_c
                    .map(|t| format!("APU {t:.0}°C"))
                    .unwrap_or_else(|| "APU --°C".into());
                ui.label(RichText::new(cpu_str).strong().color(ROG_CYAN));

                ui.separator();

                let fan_cpu = snap
                    .cpu_fan_rpm
                    .map(|r| format!("{r}"))
                    .unwrap_or_else(|| "--".into());
                let fan_gpu = snap
                    .gpu_fan_rpm
                    .map(|r| format!("{r}"))
                    .unwrap_or_else(|| "--".into());
                ui.label(format!("Fans: {fan_cpu} / {fan_gpu} RPM"));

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
                    ui.visuals().text_color()
                };
                ui.colored_label(bat_col, bat_str);

                if let Some(src) = snap.power_source {
                    ui.separator();
                    ui.weak(src.label());
                }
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
            let tabs: [(Tab, &str); 6] = [
                (Tab::Control, "Control"),
                (Tab::FansPower, "Fans+Power"),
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
        let cfg = self.ctrl.config.lock().clone();
        let disp = self.ctrl.display.lock().clone();

        // 1. Performance Mode
        Self::section_card(ui, |ui| {
            let prof = cfg.profile(cfg.active_mode);
            ui.horizontal(|ui| {
                ui.strong("Performance Mode");
                if prof.apply_power {
                    ui.colored_label(
                        ROG_AMBER,
                        RichText::new(format!("{}W / {}W", prof.spl_watts, prof.fppt_watts)).small(),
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

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.weak(format!(
                    "Auto: Bat={} | AC={} | USB-C={}",
                    cfg.mode_on_battery.label(),
                    cfg.mode_on_barrel.label(),
                    cfg.mode_on_usbc.label()
                ));
            });
        });

        ui.add_space(6.0);

        // 2. Display Control (Nebula 180Hz / 60Hz + Auto + Overdrive)
        Self::section_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Nebula Display");
                if let Some(ref d) = disp {
                    ui.weak(format!("{}x{} @ {}Hz", d.width, d.height, d.current_hz));
                }
            });
            ui.add_space(4.0);

            let min_hz = disp.as_ref().map(|d| d.min_hz()).unwrap_or(cfg.min_refresh_rate);
            let max_hz = disp.as_ref().map(|d| d.max_hz()).unwrap_or(cfg.max_refresh_rate);
            let cur_hz = disp.as_ref().map(|d| d.current_hz).unwrap_or(max_hz);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let w = (ui.available_width() - 18.0) / 4.0;

                let auto_btn = egui::Button::new(RichText::new("Auto").strong())
                    .fill(if cfg.auto_refresh_rate {
                        ROG_RED
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    })
                    .min_size(Vec2::new(w, 30.0));
                if ui.add(auto_btn).clicked() {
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

                let min_active = !cfg.auto_refresh_rate && cur_hz == min_hz;
                let min_btn = egui::Button::new(format!("{min_hz} Hz"))
                    .fill(if min_active {
                        ROG_CYAN
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    })
                    .min_size(Vec2::new(w, 30.0));
                if ui.add(min_btn).clicked() {
                    {
                        let mut c = self.ctrl.config.lock();
                        c.auto_refresh_rate = false;
                        let _ = c.save();
                    }
                    self.ctrl.set_refresh_rate(min_hz);
                }

                let max_active = !cfg.auto_refresh_rate && cur_hz == max_hz;
                let max_btn = egui::Button::new(format!("{max_hz} Hz"))
                    .fill(if max_active {
                        ROG_CYAN
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    })
                    .min_size(Vec2::new(w, 30.0));
                if ui.add(max_btn).clicked() {
                    {
                        let mut c = self.ctrl.config.lock();
                        c.auto_refresh_rate = false;
                        let _ = c.save();
                    }
                    self.ctrl.set_refresh_rate(max_hz);
                }

                let od_btn = egui::Button::new("Overdrive")
                    .fill(if cfg.overdrive {
                        ROG_GREEN
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    })
                    .min_size(Vec2::new(w, 30.0));
                if ui.add_enabled(self.ctrl.overdrive_supported, od_btn).clicked() {
                    let next = !cfg.overdrive;
                    {
                        let mut c = self.ctrl.config.lock();
                        c.overdrive = next;
                        let _ = c.save();
                    }
                    self.ctrl.acpi.set_overdrive(next);
                }
            });
        });

        ui.add_space(6.0);

        // 3. Keyboard & Rear Window RGB Lighting (Z13 PIDs 0x1A30 + 0x18C6)
        Self::section_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Keyboard & Rear Window RGB");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Brightness 0..=3 pills
                    for lvl in (0..=3u8).rev() {
                        let active = cfg.keyboard_brightness == lvl;
                        let lbl = match lvl {
                            0 => "Off",
                            1 => "Low",
                            2 => "Med",
                            _ => "Max",
                        };
                        if ui
                            .selectable_label(active, RichText::new(lbl).small())
                            .clicked()
                        {
                            self.ctrl.set_keyboard_brightness(lvl);
                        }
                    }
                });
            });

            ui.add_space(4.0);

            let mut kb_mode = cfg.aura_mode;
            let mut speed = cfg.aura_speed;
            let mut c1 = cfg.aura_color1;
            let mut c2 = cfg.aura_color2;
            let mut rear_mode = cfg.rear_mode;
            let mut rc = cfg.rear_color;
            let mut aura_dirty = false;

            ui.horizontal(|ui| {
                ui.label("Keyboard:");
                egui::ComboBox::from_id_salt("kb_aura_mode")
                    .selected_text(kb_mode.label())
                    .width(105.0)
                    .show_ui(ui, |ui| {
                        for m in AuraMode::ALL {
                            if ui.selectable_value(&mut kb_mode, m, m.label()).changed() {
                                aura_dirty = true;
                            }
                        }
                    });

                egui::ComboBox::from_id_salt("aura_speed")
                    .selected_text(speed.label())
                    .width(72.0)
                    .show_ui(ui, |ui| {
                        for s in AuraSpeed::ALL {
                            if ui.selectable_value(&mut speed, s, s.label()).changed() {
                                aura_dirty = true;
                            }
                        }
                    });

                if ui.color_edit_button_srgb(&mut c1).changed() {
                    aura_dirty = true;
                }
                if kb_mode == AuraMode::Breathe && ui.color_edit_button_srgb(&mut c2).changed() {
                    aura_dirty = true;
                }
            });

            ui.horizontal(|ui| {
                ui.label("Rear Window:");
                egui::ComboBox::from_id_salt("rear_aura_mode")
                    .selected_text(rear_mode.label())
                    .width(105.0)
                    .show_ui(ui, |ui| {
                        for m in AuraMode::ALL {
                            if ui.selectable_value(&mut rear_mode, m, m.label()).changed() {
                                aura_dirty = true;
                            }
                        }
                    });
                if ui.color_edit_button_srgb(&mut rc).changed() {
                    aura_dirty = true;
                }
                if ui.small_button("Sync").clicked() {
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

        ui.add_space(6.0);

        // 4. Battery Charge Limit
        Self::section_card(ui, |ui| {
            let mut limit = cfg.charge_limit;
            ui.horizontal(|ui| {
                ui.strong("Battery Charge Limit");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let full_btn = egui::Button::new(
                        RichText::new(if cfg.charge_full_once {
                            "100% Once: ON"
                        } else {
                            "Charge to 100% Once"
                        })
                        .small(),
                    )
                    .fill(if cfg.charge_full_once {
                        ROG_GREEN
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    });
                    if ui.add(full_btn).clicked() {
                        self.ctrl.toggle_charge_full_once();
                    }
                });
            });

            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let slider = egui::Slider::new(&mut limit, 40..=100)
                    .suffix("%")
                    .step_by(5.0);
                let resp = ui.add(slider);
                if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                    self.ctrl.set_charge_limit(limit);
                } else if resp.changed() {
                    self.ctrl.config.lock().charge_limit = limit;
                }
            });
        });
    }

    fn draw_fans_power_tab(&mut self, ui: &mut Ui) {
        let mode = self.ctrl.config.lock().active_mode;
        let snap = self.ctrl.sensors.lock().clone();
        let clamp_grid = self.ctrl.config.lock().clamp_fan_grid;

        // Mode switcher bar inside Fans+Power
        ui.horizontal(|ui| {
            ui.strong("Editing Profile:");
            for m in PerformanceMode::ALL {
                if ui.selectable_label(mode == m, m.label()).clicked() {
                    self.ctrl.set_performance_mode(m, false);
                }
            }
        });

        ui.add_space(4.0);

        // 1. Power Limits (5W–93W GZ302E)
        Self::section_card(ui, |ui| {
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut changed = false;

            ui.horizontal(|ui| {
                ui.strong("APU Power Limits (GZ302E: 5–93W)");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.checkbox(&mut prof.apply_power, "Apply").changed() {
                        changed = true;
                    }
                });
            });

            ui.add_space(2.0);
            if ui
                .add(
                    egui::Slider::new(&mut prof.spl_watts, MIN_WATTS..=MAX_WATTS_GZ302E)
                        .text("SPL (Sustained)")
                        .suffix(" W"),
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
            if ui
                .add(
                    egui::Slider::new(&mut prof.sppt_watts, MIN_WATTS..=MAX_WATTS_GZ302E)
                        .text("sPPT (2 min)")
                        .suffix(" W"),
                )
                .changed()
            {
                if prof.fppt_watts < prof.sppt_watts {
                    prof.fppt_watts = prof.sppt_watts;
                }
                changed = true;
            }
            if ui
                .add(
                    egui::Slider::new(&mut prof.fppt_watts, MIN_WATTS..=MAX_WATTS_GZ302E)
                        .text("fPPT (Fast)")
                        .suffix(" W"),
                )
                .changed()
            {
                changed = true;
            }

            // CPU Boost dropdown with per-item explanatory tooltips
            let (cur_boost_label, cur_boost_tip) = CPU_BOOST_MODES
                .iter()
                .find(|&&(id, _, _)| id == prof.cpu_boost)
                .map(|&(_, lbl, tip)| (lbl, tip))
                .unwrap_or(("Aggressive", ""));
            ui.horizontal(|ui| {
                ui.label("CPU Boost:")
                    .on_hover_text(format!("Current: {cur_boost_label}\n{cur_boost_tip}"));
                let combo = egui::ComboBox::from_id_salt("cpu_boost_combo")
                    .selected_text(cur_boost_label)
                    .width(210.0)
                    .show_ui(ui, |ui| {
                        for &(id, lbl, tip) in CPU_BOOST_MODES {
                            let resp = ui
                                .selectable_value(&mut prof.cpu_boost, id, lbl)
                                .on_hover_text(tip);
                            if resp.changed() {
                                power::set_cpu_boost(id);
                                changed = true;
                            }
                        }
                    });
                combo
                    .response
                    .on_hover_text(format!("{cur_boost_label}: {cur_boost_tip}"));
                if ui.button("Apply Now").clicked() {
                    prof.apply_power = true;
                    changed = true;
                }
            });

            if changed {
                {
                    let mut c = self.ctrl.config.lock();
                    *c.profile_mut(mode) = prof.clone();
                    let _ = c.save();
                }
                if prof.apply_power {
                    self.ctrl.apply_power_limits_for(mode);
                }
            }
        });

        ui.add_space(6.0);

        // 2. Interactive Dual BIOS Fan Curves (CPU + GPU Arc Flow Fans)
        Self::section_card(ui, |ui| {
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut fan_changed = false;

            ui.horizontal(|ui| {
                ui.strong("BIOS Fan Curves");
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

            ui.add_space(4.0);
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

            ui.add_space(6.0);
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

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Hysteresis Up:");
                if ui
                    .add(egui::DragValue::new(&mut prof.hysteresis_up).range(1..=15).suffix("°C"))
                    .changed()
                {
                    fan_changed = true;
                }
                ui.label("Down:");
                if ui
                    .add(egui::DragValue::new(&mut prof.hysteresis_down).range(1..=15).suffix("°C"))
                    .changed()
                {
                    fan_changed = true;
                }
                let mut clamp = clamp_grid;
                if ui.checkbox(&mut clamp, "Clamp Grid").changed() {
                    let mut c = self.ctrl.config.lock();
                    c.clamp_fan_grid = clamp;
                    let _ = c.save();
                }
            });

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

        ui.add_space(6.0);

        // 3. AMD Ryzen AI Max (Strix Halo) SMU via PawnIO
        Self::section_card(ui, |ui| {
            let smu_status = self.ctrl.smu.status();
            let mut prof = self.ctrl.config.lock().profile(mode).clone();
            let mut smu_cfg_dirty = false;

            ui.horizontal(|ui| {
                ui.strong("Ryzen AI Max SMU (PawnIO)");
                let col = if smu_status == PawnStatus::Connected {
                    ROG_GREEN
                } else {
                    ROG_AMBER
                };
                ui.colored_label(col, RichText::new(smu_status.label()).small().strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.checkbox(&mut prof.apply_smu, "Auto-Apply").changed() {
                        smu_cfg_dirty = true;
                    }
                });
            });

            if let Some(info) = self.ctrl.smu.info_summary() {
                ui.weak(info);
            }

            ui.add_space(2.0);
            if ui
                .add(
                    egui::Slider::new(&mut prof.cpu_undervolt, -40..=0)
                        .text("CPU Curve Optimizer")
                        .suffix(" steps"),
                )
                .changed()
            {
                smu_cfg_dirty = true;
            }
            if ui
                .add(
                    egui::Slider::new(&mut prof.igpu_undervolt, -30..=0)
                        .text("iGPU Curve Optimizer")
                        .suffix(" steps"),
                )
                .changed()
            {
                smu_cfg_dirty = true;
            }
            if ui
                .add(
                    egui::Slider::new(&mut prof.cpu_temp_limit, 75..=96)
                        .text("CPU Temp Limit")
                        .suffix(" °C"),
                )
                .changed()
            {
                smu_cfg_dirty = true;
            }

            if smu_cfg_dirty {
                let mut c = self.ctrl.config.lock();
                *c.profile_mut(mode) = prof;
                let _ = c.save();
            }

            ui.horizontal(|ui| {
                if ui.button("Apply Undervolt / Temp").clicked() {
                    self.smu_feedback = self.ctrl.apply_smu_for(mode);
                }
                if ui.button("Read Live PM Table").clicked() {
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
                if smu_status != PawnStatus::Connected && ui.button("Retry PawnIO").clicked() {
                    self.ctrl.smu.try_connect();
                }
            });

            if !self.smu_feedback.is_empty() {
                ui.colored_label(ROG_CYAN, RichText::new(&self.smu_feedback).small());
            }
        });
    }

    fn draw_extra_tab(&mut self, ui: &mut Ui) {
        let mut cfg = self.ctrl.config.lock().clone();
        let mut dirty = false;

        // 1. Unified Memory / APU VRAM Allocation (GZ302E)
        Self::section_card(ui, |ui| {
            ui.strong("Strix Halo Unified VRAM Allocation");
            let vram = self.ctrl.vram.lock().clone();
            match vram {
                Some(v) => {
                    let cur_label = v
                        .options
                        .iter()
                        .find(|(raw, _)| *raw == v.current_raw)
                        .map(|(_, s)| s.as_str())
                        .unwrap_or("Auto");
                    let mut selected = v.current_raw;
                    ui.horizontal(|ui| {
                        ui.label("Dedicated iGPU Memory:");
                        egui::ComboBox::from_id_salt("vram_combo")
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                for (raw, label) in &v.options {
                                    if ui.selectable_value(&mut selected, *raw, label).changed() {
                                        if self.ctrl.set_vram_allocation(selected) {
                                            self.push_toast(format!(
                                                "VRAM set to {label} (reboot required)"
                                            ));
                                        }
                                    }
                                }
                            });
                    });
                    ui.weak("Changes take effect after reboot.");
                }
                None => {
                    ui.weak("VRAM ACPI endpoint unavailable on this host.");
                }
            }
        });

        ui.add_space(6.0);

        // 2. Z13 Hotkeys & Hardware Toggles
        Self::section_card(ui, |ui| {
            ui.strong("Flow Z13 Hotkeys & Hardware");

            ui.horizontal(|ui| {
                ui.label("Z13 Side Button:");
                egui::ComboBox::from_id_salt("side_btn_combo")
                    .selected_text(cfg.side_button_action.label())
                    .width(210.0)
                    .show_ui(ui, |ui| {
                        for act in SideButtonAction::ALL {
                            if ui
                                .selectable_value(&mut cfg.side_button_action, act, act.label())
                                .changed()
                            {
                                dirty = true;
                            }
                        }
                    });
            });

            ui.horizontal_wrapped(|ui| {
                if ui.checkbox(&mut cfg.fn_lock, "Fn-Lock").changed() {
                    self.ctrl.acpi.set_fn_lock(cfg.fn_lock);
                    dirty = true;
                }
                if ui.checkbox(&mut cfg.boot_sound, "Boot Sound").changed() {
                    self.ctrl.acpi.set_boot_sound(cfg.boot_sound);
                    dirty = true;
                }
                if ui.checkbox(&mut cfg.status_led, "Status LEDs").changed() {
                    self.ctrl.acpi.set_status_led(cfg.status_led);
                    dirty = true;
                }
                if ui
                    .checkbox(&mut cfg.separate_usbc_profile, "Separate USB-C Profile")
                    .changed()
                {
                    dirty = true;
                }
            });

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
                    .on_hover_text("Launches G-Helper hidden in the system tray instead of opening the window on startup.")
                    .changed()
                {
                    dirty = true;
                }
                let mut run_startup = self.ctrl.run_at_startup.load(Ordering::Relaxed);
                if ui
                    .checkbox(&mut run_startup, "Run at Startup")
                    .on_hover_text("Starts G-Helper automatically when you sign into Windows (uses a UAC-free elevated Task Scheduler logon task when run as Admin, or Windows Startup otherwise).")
                    .changed()
                {
                    self.ctrl.set_run_at_startup_async(run_startup);
                }
            });
        });

        ui.add_space(6.0);

        // 3. Aura Power States (Keyboard & Rear Window)
        Self::section_card(ui, |ui| {
            ui.strong("Lighting Power States");
            let mut p = cfg.aura_power.clone();
            let mut p_dirty = false;

            egui::Grid::new("aura_power_grid").spacing([12.0, 4.0]).show(ui, |ui| {
                ui.label("");
                ui.weak("Awake");
                ui.weak("Boot");
                ui.weak("Sleep");
                ui.weak("Shutdown");
                ui.end_row();

                ui.label("Keyboard");
                p_dirty |= ui.checkbox(&mut p.keyboard_awake, "").changed();
                p_dirty |= ui.checkbox(&mut p.keyboard_boot, "").changed();
                p_dirty |= ui.checkbox(&mut p.keyboard_sleep, "").changed();
                p_dirty |= ui.checkbox(&mut p.keyboard_shutdown, "").changed();
                ui.end_row();

                ui.label("Rear Window");
                p_dirty |= ui.checkbox(&mut p.rear_awake, "").changed();
                p_dirty |= ui.checkbox(&mut p.rear_boot, "").changed();
                p_dirty |= ui.checkbox(&mut p.rear_sleep, "").changed();
                p_dirty |= ui.checkbox(&mut p.rear_shutdown, "").changed();
                ui.end_row();
            });

            if p_dirty {
                cfg.aura_power = p.clone();
                dirty = true;
                hid::apply_aura_power(&p);
            }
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
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(ROG_RED, RichText::new("● New update").small());
                ui.separator();
                ui.colored_label(ROG_GREEN, RichText::new("• Up to date").small());
                ui.separator();
                ui.weak(RichText::new("○ Not installed / Unknown").small());
            });

            if let Some(ref err) = snap.last_error {
                ui.add_space(3.0);
                ui.colored_label(ROG_AMBER, RichText::new(err).small());
            }
        });

        ui.add_space(6.0);

        // 2. BIOS & Firmware Section
        let visible_bios: Vec<&HardwareUpdateItem> = snap
            .bios_items
            .iter()
            .filter(|u| u.status != UpdateStatus::Hidden)
            .filter(|u| !self.updates_only_new || u.status == UpdateStatus::UpdateAvailable)
            .collect();

        Self::section_card(ui, |ui| {
            ui.strong("BIOS & Firmware");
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
        });

        ui.add_space(6.0);

        // 3. Drivers & Software Section (grouped by ASUS category)
        let visible_drivers: Vec<&HardwareUpdateItem> = snap
            .driver_items
            .iter()
            .filter(|u| u.status != UpdateStatus::Hidden)
            .filter(|u| !self.updates_only_new || u.status == UpdateStatus::UpdateAvailable)
            .collect();

        Self::section_card(ui, |ui| {
            ui.strong("Drivers & Software");
            ui.add_space(2.0);
            if loading && !snap.loaded {
                ui.weak("Scanning installed Windows PnP drivers & ASUS packages...");
            } else if visible_drivers.is_empty() {
                ui.weak(if self.updates_only_new {
                    "All detected drivers are up to date."
                } else {
                    "No driver packages returned for this model."
                });
            } else {
                let mut current_cat = "";
                for item in visible_drivers {
                    if item.category != current_cat && !item.category.is_empty() {
                        if !current_cat.is_empty() {
                            ui.add_space(4.0);
                        }
                        current_cat = &item.category;
                        ui.colored_label(ROG_CYAN, RichText::new(current_cat).small().strong());
                    }
                    Self::draw_update_row(ui, item);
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
        }

        // Intercept window close button to hide to system tray instead of exiting
        if ctx.input(|i| i.viewport().close_requested()) && !self.ctrl.is_quitting() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.ctrl.hide_window();
        }

        self.process_signals(ctx);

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
                    Tab::Controllers => self.draw_controllers_tab(ui),
                    Tab::Updates => self.draw_updates_tab(ui),
                    Tab::Extra => self.draw_extra_tab(ui),
                    Tab::Logs => self.draw_logs_tab(ui),
                });
            });

        // Repaint periodically so live telemetry stays fresh while visible
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}
