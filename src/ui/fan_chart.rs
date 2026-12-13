use crate::config::FanCurve;
use egui::{Color32, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};

const MIN_TEMP: f32 = 20.0;
const MAX_TEMP: f32 = 105.0;

/// Interactive draggable 8-point BIOS fan curve widget.
/// Returns `true` if any point was modified by dragging.
pub fn fan_curve_editor(
    ui: &mut Ui,
    id_salt: &str,
    title: &str,
    curve: &mut FanCurve,
    accent: Color32,
    live_temp: Option<f32>,
    live_rpm: Option<u32>,
    clamp_grid: bool,
) -> bool {
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.strong(title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(rpm) = live_rpm {
                ui.colored_label(accent, format!("{rpm} RPM"));
            } else {
                ui.weak("-- RPM");
            }
            if let Some(t) = live_temp {
                ui.label(format!("{t:.0}°C"));
            }
        });
    });

    let desired = Vec2::new(ui.available_width().max(220.0), 145.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    // Inner chart bounds leaving room for axis labels
    let pad_left = 30.0;
    let pad_right = 10.0;
    let pad_top = 10.0;
    let pad_bottom = 20.0;
    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + pad_left, rect.top() + pad_top),
        Pos2::new(rect.right() - pad_right, rect.bottom() - pad_bottom),
    );

    let bg = if ui.visuals().dark_mode {
        Color32::from_rgb(18, 20, 26)
    } else {
        Color32::from_rgb(242, 244, 248)
    };
    let grid_col = if ui.visuals().dark_mode {
        Color32::from_rgba_unmultiplied(255, 255, 255, 18)
    } else {
        Color32::from_rgba_unmultiplied(0, 0, 0, 22)
    };
    let text_col = ui.visuals().weak_text_color();

    painter.rect_filled(rect, 6.0, bg);
    painter.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0_f32, ui.visuals().widgets.noninteractive.bg_stroke.color),
        egui::StrokeKind::Inside,
    );

    let to_screen = |temp: f32, speed: f32| -> Pos2 {
        let tx = ((temp - MIN_TEMP) / (MAX_TEMP - MIN_TEMP)).clamp(0.0, 1.0);
        let ty = (speed / 100.0).clamp(0.0, 1.0);
        Pos2::new(
            plot.left() + tx * plot.width(),
            plot.bottom() - ty * plot.height(),
        )
    };

    let from_screen = |pos: Pos2| -> (u8, u8) {
        let tx = ((pos.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
        let ty = ((plot.bottom() - pos.y) / plot.height()).clamp(0.0, 1.0);
        let temp = (MIN_TEMP + tx * (MAX_TEMP - MIN_TEMP)).round() as u8;
        let speed = (ty * 100.0).round() as u8;
        (temp, speed)
    };

    // Horizontal grid lines (0%, 25%, 50%, 75%, 100%)
    for pct in [0, 25, 50, 75, 100] {
        let p = to_screen(MIN_TEMP, pct as f32);
        painter.line_segment(
            [Pos2::new(plot.left(), p.y), Pos2::new(plot.right(), p.y)],
            Stroke::new(1.0_f32, grid_col),
        );
        painter.text(
            Pos2::new(rect.left() + 4.0, p.y),
            egui::Align2::LEFT_CENTER,
            format!("{pct}%"),
            FontId::proportional(9.5),
            text_col,
        );
    }

    // Vertical grid lines (30..100°C)
    for t in (30..=100).step_by(10) {
        let p = to_screen(t as f32, 0.0);
        painter.line_segment(
            [Pos2::new(p.x, plot.top()), Pos2::new(p.x, plot.bottom())],
            Stroke::new(1.0_f32, grid_col),
        );
        painter.text(
            Pos2::new(p.x, plot.bottom() + 4.0),
            egui::Align2::CENTER_TOP,
            format!("{t}°"),
            FontId::proportional(9.5),
            text_col,
        );
    }

    // Live temperature vertical indicator
    if let Some(t) = live_temp {
        if (MIN_TEMP..=MAX_TEMP).contains(&t) {
            let p = to_screen(t, 0.0);
            painter.line_segment(
                [Pos2::new(p.x, plot.top()), Pos2::new(p.x, plot.bottom())],
                Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 200, 60, 140)),
            );
        }
    }

    // Persistent active dragged point index in egui memory
    let drag_id = ui.make_persistent_id(id_salt);
    let mut active_idx: Option<usize> = ui.data_mut(|d| d.get_temp(drag_id));

    let screen_pts: Vec<Pos2> = (0..8)
        .map(|i| to_screen(curve.temps[i] as f32, curve.speeds[i] as f32))
        .collect();

    if response.drag_started() {
        if let Some(pos) = response.interact_pointer_pos() {
            let mut best = None;
            let mut best_d = 18.0f32;
            for (i, p) in screen_pts.iter().enumerate() {
                let d = p.distance(pos);
                if d < best_d {
                    best_d = d;
                    best = Some(i);
                }
            }
            active_idx = best;
        }
    }

    if response.dragged() {
        if let (Some(idx), Some(pos)) = (active_idx, response.interact_pointer_pos()) {
            let (mut new_t, new_s) = from_screen(pos);
            if clamp_grid {
                let min_x = (30 + (idx as u8) * 10).min(100);
                let max_x = (min_x + 10).min(105);
                new_t = new_t.clamp(min_x, max_x);
            } else {
                let min_x = if idx == 0 {
                    20
                } else {
                    curve.temps[idx - 1].saturating_add(2)
                };
                let max_x = if idx == 7 {
                    105
                } else {
                    curve.temps[idx + 1].saturating_sub(2)
                };
                new_t = new_t.clamp(min_x, max_x.max(min_x));
            }
            if curve.temps[idx] != new_t || curve.speeds[idx] != new_s {
                curve.temps[idx] = new_t;
                curve.speeds[idx] = new_s;
                // Keep speeds monotonically non-decreasing to match BIOS expectations
                for j in (idx + 1)..8 {
                    if curve.speeds[j] < curve.speeds[idx] {
                        curve.speeds[j] = curve.speeds[idx];
                    }
                }
                for j in 0..idx {
                    if curve.speeds[j] > curve.speeds[idx] {
                        curve.speeds[j] = curve.speeds[idx];
                    }
                }
                changed = true;
            }
        }
    }

    if response.drag_stopped() {
        active_idx = None;
    }

    ui.data_mut(|d| {
        if let Some(idx) = active_idx {
            d.insert_temp(drag_id, idx);
        } else {
            d.remove::<usize>(drag_id);
        }
    });

    // Recompute screen points after possible drag edit
    let pts: Vec<Pos2> = (0..8)
        .map(|i| to_screen(curve.temps[i] as f32, curve.speeds[i] as f32))
        .collect();

    // Translucent fill under curve (drawn as quad strips for clean convex polygons)
    let fill = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 36);
    for seg in pts.windows(2) {
        let poly = vec![
            seg[0],
            seg[1],
            Pos2::new(seg[1].x, plot.bottom()),
            Pos2::new(seg[0].x, plot.bottom()),
        ];
        painter.add(Shape::convex_polygon(poly, fill, Stroke::NONE));
    }

    // Curve line
    painter.add(Shape::line(pts.clone(), Stroke::new(2.0_f32, accent)));

    // Draggable control dots
    for (i, p) in pts.iter().enumerate() {
        let is_active = active_idx == Some(i);
        let r = if is_active { 6.0 } else { 4.2 };
        painter.circle_filled(*p, r, accent);
        painter.circle_stroke(*p, r, Stroke::new(1.2_f32, Color32::WHITE));

        if is_active {
            let label = format!("{}°C / {}%", curve.temps[i], curve.speeds[i]);
            painter.text(
                Pos2::new(p.x, (p.y - 12.0).max(plot.top() + 6.0)),
                egui::Align2::CENTER_BOTTOM,
                label,
                FontId::proportional(10.5),
                Color32::WHITE,
            );
        }
    }

    let _: Response = response;
    changed
}
