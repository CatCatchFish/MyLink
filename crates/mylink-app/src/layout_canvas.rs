//! Interactive drag-and-drop screen arrangement canvas for positioning Mac around Windows.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect as EguiRect, Sense, Stroke, StrokeKind,
    Vec2,
};
use mylink_core::{DisplayInfo, EdgeSide};

use crate::backend::StatusSnapshot;

#[derive(Default)]
pub struct LayoutCanvasState {
    dragging: bool,
    drag_grab_offset: Vec2,
}

/// Draws the interactive Windows + Mac display arrangement editor.
/// Returns `true` whenever `mac_edge` or `edge_offset` changed.
pub fn show_layout_canvas(
    ui: &mut egui::Ui,
    state: &mut LayoutCanvasState,
    snap: &StatusSnapshot,
    mac_edge: &mut EdgeSide,
    edge_offset: &mut f64,
) -> bool {
    let mut changed = false;
    let connected = snap.connected;
    let remote_focus = snap.remote_focus;

    let (win_w_px, win_h_px) = primary_size(&snap.win_displays, (2560.0, 1600.0));
    let (mac_w_px, mac_h_px) = primary_size(&snap.mac_displays, (1440.0, 900.0));

    let desired = Vec2::new(ui.available_width().max(320.0), 235.0);
    let (canvas_rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());
    let painter = ui.painter_at(canvas_rect);

    // Canvas backdrop + subtle dot grid
    painter.rect(
        canvas_rect,
        CornerRadius::same(10),
        Color32::from_rgb(19, 23, 31),
        Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 68)),
        StrokeKind::Inside,
    );
    let dot_color = Color32::from_rgb(34, 41, 54);
    let step = 18.0;
    let mut gx = canvas_rect.left() + 14.0;
    while gx < canvas_rect.right() - 8.0 {
        let mut gy = canvas_rect.top() + 14.0;
        while gy < canvas_rect.bottom() - 8.0 {
            painter.circle_filled(Pos2::new(gx, gy), 1.0, dot_color);
            gy += step;
        }
        gx += step;
    }

    // Visual sizes scaled cleanly so Windows + Mac fit comfortably in all 4 arrangements
    let win_aspect = (win_w_px / win_h_px).clamp(1.0, 2.4) as f32;
    let mac_aspect = (mac_w_px / mac_h_px).clamp(1.0, 2.4) as f32;
    let win_size = Vec2::new(108.0 * (win_aspect / 1.6).sqrt(), 68.0 / (win_aspect / 1.6).sqrt());
    let mac_scale = ((mac_h_px / win_h_px).clamp(0.55, 0.92) as f32).max(0.68);
    let mac_h = win_size.y * mac_scale;
    let mac_size = Vec2::new((mac_h * mac_aspect).clamp(62.0, 118.0), mac_h.clamp(44.0, 74.0));

    let center = canvas_rect.center();
    let win_rect = EguiRect::from_center_size(center, win_size);
    let gap = 5.0;

    let compute_mac_rect = |edge: EdgeSide, offset: f64| -> EguiRect {
        let off = offset.clamp(-0.75, 0.75) as f32;
        let mac_center = match edge {
            EdgeSide::Left => Pos2::new(
                win_rect.left() - gap - mac_size.x * 0.5,
                win_rect.center().y + off * win_size.y,
            ),
            EdgeSide::Right => Pos2::new(
                win_rect.right() + gap + mac_size.x * 0.5,
                win_rect.center().y + off * win_size.y,
            ),
            EdgeSide::Top => Pos2::new(
                win_rect.center().x + off * win_size.x,
                win_rect.top() - gap - mac_size.y * 0.5,
            ),
            EdgeSide::Bottom => Pos2::new(
                win_rect.center().x + off * win_size.x,
                win_rect.bottom() + gap + mac_size.y * 0.5,
            ),
        };
        EguiRect::from_center_size(mac_center, mac_size)
    };

    let mac_rect = compute_mac_rect(*mac_edge, *edge_offset);

    // Handle drag interaction on the Mac display rectangle
    if response.drag_started() {
        if let Some(pos) = response.interact_pointer_pos() {
            if mac_rect.expand(8.0).contains(pos) {
                state.dragging = true;
                state.drag_grab_offset = pos - mac_rect.center();
            }
        }
    }
    if state.dragging {
        if let Some(pos) = response.interact_pointer_pos() {
            let desired_center = pos - state.drag_grab_offset;
            let rel = desired_center - win_rect.center();
            // Choose edge by normalized quadrant angle around Windows rectangle
            let nx = rel.x / (win_size.x * 0.5 + mac_size.x * 0.5).max(1.0);
            let ny = rel.y / (win_size.y * 0.5 + mac_size.y * 0.5).max(1.0);
            let new_edge = if nx.abs() >= ny.abs() {
                if nx < 0.0 {
                    EdgeSide::Left
                } else {
                    EdgeSide::Right
                }
            } else if ny < 0.0 {
                EdgeSide::Top
            } else {
                EdgeSide::Bottom
            };
            let raw_offset = match new_edge {
                EdgeSide::Left | EdgeSide::Right => (rel.y / win_size.y) as f64,
                EdgeSide::Top | EdgeSide::Bottom => (rel.x / win_size.x) as f64,
            }
            .clamp(-0.75, 0.75);
            // Gentle magnetic snap to center (0.0)
            let snapped = if raw_offset.abs() < 0.045 {
                0.0
            } else {
                (raw_offset * 100.0).round() / 100.0
            };
            if *mac_edge != new_edge || (*edge_offset - snapped).abs() > 1e-4 {
                *mac_edge = new_edge;
                *edge_offset = snapped;
                changed = true;
            }
        }
    }
    if response.drag_stopped() {
        state.dragging = false;
    }

    let mac_rect = compute_mac_rect(*mac_edge, *edge_offset);

    // Highlight cursor hover over Mac monitor
    let hovered_mac = response
        .hover_pos()
        .is_some_and(|p| mac_rect.expand(4.0).contains(p));
    if hovered_mac || state.dragging {
        ui.ctx().set_cursor_icon(if state.dragging {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });
    }

    // Draw glowing shared crossing seam between Windows and Mac
    let seam_color = if connected {
        Color32::from_rgb(56, 224, 152)
    } else {
        Color32::from_rgb(90, 145, 220)
    };
    let (seam_a, seam_b) = match *mac_edge {
        EdgeSide::Left => {
            let x = win_rect.left() - gap * 0.5;
            let top = win_rect.top().max(mac_rect.top());
            let bot = win_rect.bottom().min(mac_rect.bottom());
            let (a, b) = if bot > top + 6.0 {
                (top, bot)
            } else {
                (win_rect.top(), win_rect.bottom())
            };
            (Pos2::new(x, a), Pos2::new(x, b))
        }
        EdgeSide::Right => {
            let x = win_rect.right() + gap * 0.5;
            let top = win_rect.top().max(mac_rect.top());
            let bot = win_rect.bottom().min(mac_rect.bottom());
            let (a, b) = if bot > top + 6.0 {
                (top, bot)
            } else {
                (win_rect.top(), win_rect.bottom())
            };
            (Pos2::new(x, a), Pos2::new(x, b))
        }
        EdgeSide::Top => {
            let y = win_rect.top() - gap * 0.5;
            let left = win_rect.left().max(mac_rect.left());
            let right = win_rect.right().min(mac_rect.right());
            let (a, b) = if right > left + 6.0 {
                (left, right)
            } else {
                (win_rect.left(), win_rect.right())
            };
            (Pos2::new(a, y), Pos2::new(b, y))
        }
        EdgeSide::Bottom => {
            let y = win_rect.bottom() + gap * 0.5;
            let left = win_rect.left().max(mac_rect.left());
            let right = win_rect.right().min(mac_rect.right());
            let (a, b) = if right > left + 6.0 {
                (left, right)
            } else {
                (win_rect.left(), win_rect.right())
            };
            (Pos2::new(a, y), Pos2::new(b, y))
        }
    };
    painter.line_segment([seam_a, seam_b], Stroke::new(3.5_f32, seam_color));

    // Draw Windows display card
    let win_fill = if !remote_focus && connected {
        Color32::from_rgb(35, 62, 102)
    } else {
        Color32::from_rgb(31, 41, 58)
    };
    let win_border = if !remote_focus && connected {
        Color32::from_rgb(96, 165, 250)
    } else {
        Color32::from_rgb(76, 94, 124)
    };
    painter.rect(
        win_rect,
        CornerRadius::same(7),
        win_fill,
        Stroke::new(2.0_f32, win_border),
        StrokeKind::Inside,
    );
    painter.text(
        Pos2::new(win_rect.center().x, win_rect.center().y - 8.0),
        Align2::CENTER_CENTER,
        "Windows 主控",
        FontId::proportional(13.0),
        Color32::WHITE,
    );
    painter.text(
        Pos2::new(win_rect.center().x, win_rect.center().y + 10.0),
        Align2::CENTER_CENTER,
        format!("{:.0}×{:.0}", win_w_px, win_h_px),
        FontId::proportional(11.0),
        Color32::from_rgb(175, 194, 224),
    );

    // Draw draggable Mac display card
    let mac_fill = if state.dragging {
        Color32::from_rgb(28, 92, 86)
    } else if remote_focus && connected {
        Color32::from_rgb(24, 96, 78)
    } else if hovered_mac {
        Color32::from_rgb(38, 66, 84)
    } else {
        Color32::from_rgb(33, 52, 68)
    };
    let mac_border = if state.dragging || (remote_focus && connected) {
        Color32::from_rgb(56, 224, 152)
    } else if hovered_mac {
        Color32::from_rgb(120, 210, 195)
    } else {
        Color32::from_rgb(80, 128, 150)
    };
    painter.rect(
        mac_rect,
        CornerRadius::same(7),
        mac_fill,
        Stroke::new(2.0_f32, mac_border),
        StrokeKind::Inside,
    );
    painter.text(
        Pos2::new(mac_rect.center().x, mac_rect.center().y - 7.0),
        Align2::CENTER_CENTER,
        "macOS",
        FontId::proportional(12.5),
        Color32::WHITE,
    );
    painter.text(
        Pos2::new(mac_rect.center().x, mac_rect.center().y + 9.0),
        Align2::CENTER_CENTER,
        format!("{:.0}×{:.0}", mac_w_px, mac_h_px),
        FontId::proportional(10.5),
        Color32::from_rgb(176, 220, 212),
    );

    // Subtle hint at bottom-left of canvas
    painter.text(
        Pos2::new(canvas_rect.left() + 10.0, canvas_rect.bottom() - 10.0),
        Align2::LEFT_BOTTOM,
        "拖动 macOS 屏幕可自由切换四边位置与上下/左右偏移，松手立即生效",
        FontId::proportional(11.0),
        Color32::from_rgb(138, 150, 170),
    );

    ui.add_space(6.0);
    // Quick edge selector + offset fine-tuner
    ui.horizontal_wrapped(|ui| {
        ui.label("快速定位:");
        for (edge, label) in [
            (EdgeSide::Left, "左侧"),
            (EdgeSide::Right, "右侧"),
            (EdgeSide::Top, "上方"),
            (EdgeSide::Bottom, "下方"),
        ] {
            if ui.selectable_label(*mac_edge == edge, label).clicked() && *mac_edge != edge {
                *mac_edge = edge;
                changed = true;
            }
        }
        ui.separator();
        let axis_label = match *mac_edge {
            EdgeSide::Left | EdgeSide::Right => "上下偏移",
            EdgeSide::Top | EdgeSide::Bottom => "左右偏移",
        };
        let mut pct = (*edge_offset * 100.0).round() as i32;
        ui.label(axis_label);
        if ui
            .add(egui::Slider::new(&mut pct, -75..=75).suffix("%"))
            .changed()
        {
            *edge_offset = pct as f64 / 100.0;
            changed = true;
        }
        if ui.button("居中").clicked() && edge_offset.abs() > 1e-4 {
            *edge_offset = 0.0;
            changed = true;
        }
    });

    changed
}

fn primary_size(displays: &[DisplayInfo], fallback: (f64, f64)) -> (f64, f64) {
    displays
        .iter()
        .find(|d| d.is_primary)
        .or_else(|| displays.first())
        .map(|d| (d.bounds.w.max(1.0), d.bounds.h.max(1.0)))
        .unwrap_or(fallback)
}
