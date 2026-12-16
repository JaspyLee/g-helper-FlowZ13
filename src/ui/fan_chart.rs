use crate::config::FanCurve;
use rust_glass::context::Cursor;
use rust_glass::prelude::*;

const MIN_TEMP: f32 = 20.0;
const MAX_TEMP: f32 = 105.0;

#[derive(Clone, Copy, Default)]
struct ActiveNode(Option<usize>);

/// Interactive draggable 8-point BIOS fan curve widget rendered on `rust-glass`.
/// Returns `true` if any point was modified by dragging.
#[allow(clippy::too_many_arguments)]
pub fn fan_curve_editor(
    ui: &mut Ui,
    id_salt: &str,
    title: &str,
    curve: &mut FanCurve,
    accent: Color,
    live_temp: Option<f32>,
    live_rpm: Option<u32>,
    clamp_grid: bool,
) -> bool {
    let mut changed = false;
    let dark = ui.surface.darkness() > 0.5;

    ui.horizontal(|ui| {
        ui.strong(title);
        ui.space(12.0);
        if let Some(t) = live_temp {
            ui.caption(&format!("{t:.0}°C"));
        }
        if let Some(rpm) = live_rpm {
            let st = TextStyle::new(ui.ctx.theme.caption_size).weight(Weight::Semibold);
            ui.styled_text(&format!("{rpm} RPM"), st, accent);
        } else {
            ui.caption("-- RPM");
        }
    });

    let avail_w = ui.available_width().max(260.0);
    let resp = ui.allocate_response(vec2(avail_w, 188.0), Sense::Drag);
    let rect = resp.rect;

    let pad_left = 34.0;
    let pad_right = 14.0;
    let pad_top = 14.0;
    let pad_bottom = 24.0;
    let plot = Rect {
        min: vec2(rect.min.x + pad_left, rect.min.y + pad_top),
        max: vec2(rect.max.x - pad_right, rect.max.y - pad_bottom),
    };

    let bg = if dark {
        Color::rgba(0.06, 0.07, 0.10, 0.72)
    } else {
        Color::rgba(0.95, 0.96, 0.98, 0.78)
    };
    let border = if dark {
        Color::white(0.12)
    } else {
        Color::black(0.10)
    };
    let grid_col = if dark {
        Color::white(0.07)
    } else {
        Color::black(0.08)
    };
    let axis_col = ui.surface.secondary_color();

    let to_screen = |temp: f32, speed: f32| -> Vec2 {
        let tx = ((temp - MIN_TEMP) / (MAX_TEMP - MIN_TEMP)).clamp(0.0, 1.0);
        let ty = (speed / 100.0).clamp(0.0, 1.0);
        vec2(
            plot.min.x + tx * plot.width(),
            plot.max.y - ty * plot.height(),
        )
    };

    let from_screen = |pos: Vec2| -> (u8, u8) {
        let tx = ((pos.x - plot.min.x) / plot.width().max(1.0)).clamp(0.0, 1.0);
        let ty = ((plot.max.y - pos.y) / plot.height().max(1.0)).clamp(0.0, 1.0);
        let temp = (MIN_TEMP + tx * (MAX_TEMP - MIN_TEMP)).round() as u8;
        let speed = (ty * 100.0).round() as u8;
        (temp, speed)
    };

    let drag_id = ui.make_id(id_salt);
    let mut active_idx = ui.ctx.get::<ActiveNode>(drag_id).0;

    let screen_pts: Vec<Vec2> = (0..8)
        .map(|i| to_screen(curve.temps[i] as f32, curve.speeds[i] as f32))
        .collect();

    if resp.pressed {
        if let Some(pos) = resp.pointer {
            let mut best = None;
            let mut best_d = 20.0f32;
            for (i, p) in screen_pts.iter().enumerate() {
                let d = (*p - pos).length();
                if d < best_d {
                    best_d = d;
                    best = Some(i);
                }
            }
            active_idx = best;
        }
    }

    if resp.held {
        if let (Some(idx), Some(pos)) = (active_idx, resp.pointer) {
            ui.ctx.cursor = Cursor::Grab;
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
    } else if resp.hovered {
        if let Some(pos) = resp.pointer {
            if screen_pts.iter().any(|p| (*p - pos).length() < 16.0) {
                ui.ctx.cursor = Cursor::Grab;
            }
        }
    }

    if resp.released {
        active_idx = None;
    }
    ui.ctx.set(drag_id, ActiveNode(active_idx));

    let pts: Vec<Vec2> = (0..8)
        .map(|i| to_screen(curve.temps[i] as f32, curve.speeds[i] as f32))
        .collect();

    // Pre-layout axis labels and optional active badge before borrowing painter
    let label_st = TextStyle::new(10.0);
    let y_labels: Vec<_> = [0, 25, 50, 75, 100]
        .iter()
        .map(|pct| (*pct, ui.layout_text(&format!("{pct}%"), &label_st)))
        .collect();
    let x_labels: Vec<_> = (30..=100)
        .step_by(10)
        .map(|t| (t, ui.layout_text(&format!("{t}°"), &label_st)))
        .collect();
    let active_badge = active_idx.map(|i| {
        let text = format!("{}°C • {}%", curve.temps[i], curve.speeds[i]);
        let st = TextStyle::new(11.0).weight(Weight::Semibold);
        (i, ui.layout_text(&text, &st))
    });

    let mut p = ui.painter();
    p.fill(rect, Corner::Radius(14.0), bg);
    p.stroke(rect, Corner::Radius(14.0), 1.0, border);

    // Horizontal grid
    for (pct, layout) in &y_labels {
        let pt = to_screen(MIN_TEMP, *pct as f32);
        p.line(vec2(plot.min.x, pt.y), vec2(plot.max.x, pt.y), 1.0, grid_col);
        p.text(
            vec2(rect.min.x + 6.0, pt.y - layout.size.y * 0.5),
            layout,
            axis_col,
        );
    }

    // Vertical grid
    for (t, layout) in &x_labels {
        let pt = to_screen(*t as f32, 0.0);
        p.line(vec2(pt.x, plot.min.y), vec2(pt.x, plot.max.y), 1.0, grid_col);
        p.text(
            vec2(pt.x - layout.size.x * 0.5, plot.max.y + 5.0),
            layout,
            axis_col,
        );
    }

    // Live temperature indicator
    if let Some(t) = live_temp {
        if (MIN_TEMP..=MAX_TEMP).contains(&t) {
            let pt = to_screen(t, 0.0);
            p.line(
                vec2(pt.x, plot.min.y),
                vec2(pt.x, plot.max.y),
                1.4,
                Color::hex(0xFBBF24).alpha(0.75),
            );
        }
    }

    // Smooth translucent fill under the piecewise curve using vertical gradient strips
    for seg in pts.windows(2) {
        let (a, b) = (seg[0], seg[1]);
        let dx = (b.x - a.x).max(0.0);
        let steps = (dx / 3.0).ceil().max(1.0) as usize;
        let strip_w = dx / steps as f32;
        for s in 0..steps {
            let u = (s as f32 + 0.5) / steps as f32;
            let y_top = a.y + (b.y - a.y) * u;
            let h = (plot.max.y - y_top).max(0.0);
            if h > 0.5 {
                let col_rect = Rect::from_min_size(
                    vec2(a.x + s as f32 * strip_w, y_top),
                    vec2(strip_w + 0.6, h),
                );
                p.gradient(
                    col_rect,
                    0.0,
                    accent.alpha(0.24),
                    accent.alpha(0.02),
                    vec2(0.0, 1.0),
                );
            }
        }
    }

    // Curve segments
    for seg in pts.windows(2) {
        p.line(seg[0], seg[1], 2.4, accent);
    }

    // Draggable control dots
    for (i, pt) in pts.iter().enumerate() {
        let is_active = active_idx == Some(i);
        let r = if is_active { 6.5 } else { 4.6 };
        if is_active {
            let glow = Rect::from_center_size(*pt, Vec2::splat(22.0));
            p.fill(glow, Corner::Capsule, accent.alpha(0.28));
        }
        let dot = Rect::from_center_size(*pt, Vec2::splat(r * 2.0));
        p.fill(dot, Corner::Capsule, accent);
        p.stroke(dot, Corner::Capsule, 1.4, Color::WHITE);
    }

    // Floating value pill above active dot
    if let Some((i, layout)) = active_badge {
        let pt = pts[i];
        let pill_size = layout.size + vec2(12.0, 6.0);
        let pill_center = vec2(
            pt.x.clamp(plot.min.x + pill_size.x * 0.5, plot.max.x - pill_size.x * 0.5),
            (pt.y - 18.0).max(plot.min.y + pill_size.y * 0.5 + 2.0),
        );
        let pill_rect = Rect::from_center_size(pill_center, pill_size);
        p.fill(pill_rect, Corner::Capsule, Color::rgba(0.08, 0.10, 0.14, 0.92));
        p.stroke(pill_rect, Corner::Capsule, 1.0, accent.alpha(0.8));
        p.text_centered(pill_rect, &layout, Color::WHITE, 1.0);
    }

    changed
}
