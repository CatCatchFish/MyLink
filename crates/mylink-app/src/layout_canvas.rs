//! Oink-inspired soft, flat, friendly drag-and-drop screen arrangement stage.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect as EguiRect, RichText, Sense, Stroke,
    StrokeKind, Vec2,
};
use mylink_core::{DisplayInfo, EdgeSide};

use crate::backend::StatusSnapshot;
use crate::ui_mac::{self, MacTheme};

#[derive(Default)]
pub struct LayoutCanvasState {
    dragging: bool,
    drag_grab_offset: Vec2,
}

/// Draws the warm, flat, approachable Windows + Mac arrangement stage.
/// Returns `true` whenever `mac_edge` or `edge_offset` changed.
pub fn show_layout_canvas(
    ui: &mut egui::Ui,
    theme: &MacTheme,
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

    let desired = Vec2::new(ui.available_width().max(320.0), 216.0);
    let (canvas_rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());
    let painter = ui.painter_at(canvas_rect);

    // Soft, flat Oink stage with 1px hairline and quiet dot field
    painter.rect(
        canvas_rect,
        CornerRadius::same(14),
        theme.stage_bg,
        Stroke::new(1.0_f32, theme.stage_border),
        StrokeKind::Inside,
    );
    let step = 20.0_f32;
    let mut gx = canvas_rect.left() + 16.0;
    while gx < canvas_rect.right() - 10.0 {
        let mut gy = canvas_rect.top() + 16.0;
        while gy < canvas_rect.bottom() - 22.0 {
            painter.circle_filled(Pos2::new(gx, gy), 0.9, theme.stage_dot);
            gy += step;
        }
        gx += step;
    }

    // Friendly proportioned display rectangles
    let win_aspect = (win_w_px / win_h_px).clamp(1.0, 2.2) as f32;
    let mac_aspect = (mac_w_px / mac_h_px).clamp(1.0, 2.2) as f32;
    let win_size = Vec2::new(
        112.0 * (win_aspect / 1.6).sqrt(),
        70.0 / (win_aspect / 1.6).sqrt(),
    );
    let mac_scale = ((mac_h_px / win_h_px).clamp(0.58, 0.92) as f32).max(0.70);
    let mac_h = win_size.y * mac_scale;
    let mac_size = Vec2::new(
        (mac_h * mac_aspect).clamp(72.0, 118.0),
        mac_h.clamp(48.0, 74.0),
    );

    let center = Pos2::new(canvas_rect.center().x, canvas_rect.center().y - 7.0);
    let win_rect = EguiRect::from_center_size(center, win_size);
    let gap = 7.0_f32;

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

    // Drag interaction on the Mac display card
    if response.drag_started() {
        if let Some(pos) = response.interact_pointer_pos() {
            if mac_rect.expand(10.0).contains(pos) {
                state.dragging = true;
                state.drag_grab_offset = pos - mac_rect.center();
            }
        }
    }
    if state.dragging {
        if let Some(pos) = response.interact_pointer_pos() {
            let desired_center = pos - state.drag_grab_offset;
            let rel = desired_center - win_rect.center();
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
            let snapped = if raw_offset.abs() < 0.05 {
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
    let hovered_mac = response
        .hover_pos()
        .is_some_and(|p| mac_rect.expand(5.0).contains(p));
    if hovered_mac || state.dragging {
        ui.ctx().set_cursor_icon(if state.dragging {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });
    }

    // Center magnetic guide while dragging
    if state.dragging && edge_offset.abs() < 1e-4 {
        let guide_color = Color32::from_rgba_unmultiplied(
            theme.accent.r(),
            theme.accent.g(),
            theme.accent.b(),
            135,
        );
        let (ga, gb) = match *mac_edge {
            EdgeSide::Left | EdgeSide::Right => (
                Pos2::new(canvas_rect.left() + 18.0, win_rect.center().y),
                Pos2::new(canvas_rect.right() - 18.0, win_rect.center().y),
            ),
            EdgeSide::Top | EdgeSide::Bottom => (
                Pos2::new(win_rect.center().x, canvas_rect.top() + 14.0),
                Pos2::new(win_rect.center().x, canvas_rect.bottom() - 26.0),
            ),
        };
        ui_mac::draw_dashed_line(&painter, ga, gb, 4.0, 4.0, Stroke::new(1.0_f32, guide_color));
    }

    // Crossing seam indicator between Windows and Mac
    let (seam_a, seam_b) = match *mac_edge {
        EdgeSide::Left => {
            let x = win_rect.left() - gap * 0.5;
            let top = win_rect.top().max(mac_rect.top()) + 4.0;
            let bot = win_rect.bottom().min(mac_rect.bottom()) - 4.0;
            let (a, b) = if bot > top + 8.0 {
                (top, bot)
            } else {
                (win_rect.top() + 6.0, win_rect.bottom() - 6.0)
            };
            (Pos2::new(x, a), Pos2::new(x, b))
        }
        EdgeSide::Right => {
            let x = win_rect.right() + gap * 0.5;
            let top = win_rect.top().max(mac_rect.top()) + 4.0;
            let bot = win_rect.bottom().min(mac_rect.bottom()) - 4.0;
            let (a, b) = if bot > top + 8.0 {
                (top, bot)
            } else {
                (win_rect.top() + 6.0, win_rect.bottom() - 6.0)
            };
            (Pos2::new(x, a), Pos2::new(x, b))
        }
        EdgeSide::Top => {
            let y = win_rect.top() - gap * 0.5;
            let left = win_rect.left().max(mac_rect.left()) + 4.0;
            let right = win_rect.right().min(mac_rect.right()) - 4.0;
            let (a, b) = if right > left + 8.0 {
                (left, right)
            } else {
                (win_rect.left() + 6.0, win_rect.right() - 6.0)
            };
            (Pos2::new(a, y), Pos2::new(b, y))
        }
        EdgeSide::Bottom => {
            let y = win_rect.bottom() + gap * 0.5;
            let left = win_rect.left().max(mac_rect.left()) + 4.0;
            let right = win_rect.right().min(mac_rect.right()) - 4.0;
            let (a, b) = if right > left + 8.0 {
                (left, right)
            } else {
                (win_rect.left() + 6.0, win_rect.right() - 6.0)
            };
            (Pos2::new(a, y), Pos2::new(b, y))
        }
    };
    if connected {
        painter.line_segment([seam_a, seam_b], Stroke::new(3.2_f32, theme.green));
    } else {
        ui_mac::draw_dashed_line(
            &painter,
            seam_a,
            seam_b,
            4.0,
            4.0,
            Stroke::new(2.0_f32, theme.accent_border),
        );
    }

    // Draw Windows monitor (flat warm ink card — zero heavy shadow)
    let win_fill = if theme.dark {
        Color32::from_rgb(56, 62, 74)
    } else {
        Color32::from_rgb(47, 52, 63)
    };
    let win_border = if connected && !remote_focus {
        Stroke::new(2.2_f32, theme.green)
    } else {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 28))
    };
    painter.rect(
        win_rect,
        CornerRadius::same(11),
        win_fill,
        win_border,
        StrokeKind::Inside,
    );
    // Cute tiny pill indicator at bottom center (minimal Windows bar cue)
    let bar = EguiRect::from_center_size(
        Pos2::new(win_rect.center().x, win_rect.bottom() - 7.0),
        Vec2::new(26.0, 3.0),
    );
    painter.rect_filled(
        bar,
        CornerRadius::same(2),
        Color32::from_rgba_unmultiplied(255, 255, 255, 70),
    );
    painter.text(
        Pos2::new(win_rect.center().x, win_rect.center().y - 7.0),
        Align2::CENTER_CENTER,
        "这台 Windows",
        FontId::proportional(13.0),
        Color32::WHITE,
    );
    painter.text(
        Pos2::new(win_rect.center().x, win_rect.center().y + 9.0),
        Align2::CENTER_CENTER,
        format!("{:.0}×{:.0}", win_w_px, win_h_px),
        FontId::proportional(11.0),
        Color32::from_rgba_unmultiplied(235, 238, 245, 190),
    );

    // Draw draggable macOS monitor:
    // - Connected: warm coral-rose card with cute crisp white top notch/bar
    // - Disconnected: soft translucent coral-tinted card with gentle dashed outline ("等待牵手")
    if connected {
        let mac_fill = if state.dragging || remote_focus {
            theme.accent
        } else if hovered_mac {
            Color32::from_rgb(
                theme.accent.r().saturating_add(8),
                theme.accent.g().saturating_add(8),
                theme.accent.b().saturating_add(8),
            )
        } else {
            theme.accent
        };
        let mac_border = if state.dragging || remote_focus {
            Stroke::new(2.2_f32, theme.green)
        } else if hovered_mac {
            Stroke::new(1.8_f32, Color32::WHITE)
        } else {
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 50))
        };
        painter.rect(
            mac_rect,
            CornerRadius::same(11),
            mac_fill,
            mac_border,
            StrokeKind::Inside,
        );
        // Cute macOS top menu bar pill
        let top_bar = EguiRect::from_center_size(
            Pos2::new(mac_rect.center().x, mac_rect.top() + 6.5),
            Vec2::new(mac_rect.width() - 16.0, 3.0),
        );
        painter.rect_filled(
            top_bar,
            CornerRadius::same(2),
            Color32::from_rgba_unmultiplied(255, 255, 255, 195),
        );
        painter.text(
            Pos2::new(mac_rect.center().x, mac_rect.center().y - 4.0),
            Align2::CENTER_CENTER,
            "Mac",
            FontId::proportional(13.5),
            Color32::WHITE,
        );
        painter.text(
            Pos2::new(mac_rect.center().x, mac_rect.center().y + 11.0),
            Align2::CENTER_CENTER,
            format!("{:.0}×{:.0}", mac_w_px, mac_h_px),
            FontId::proportional(11.0),
            Color32::from_rgba_unmultiplied(255, 245, 243, 215),
        );
    } else {
        let fill = if state.dragging || hovered_mac {
            theme.accent_soft
        } else {
            theme.card_bg
        };
        painter.rect_filled(mac_rect, CornerRadius::same(11), fill);
        ui_mac::draw_dashed_rect(
            &painter,
            mac_rect.shrink(1.0),
            5.0,
            4.0,
            Stroke::new(
                1.5_f32,
                if state.dragging || hovered_mac {
                    theme.accent
                } else {
                    theme.accent_border
                },
            ),
        );
        painter.text(
            Pos2::new(mac_rect.center().x, mac_rect.center().y - 5.0),
            Align2::CENTER_CENTER,
            "Mac",
            FontId::proportional(13.0),
            theme.accent,
        );
        painter.text(
            Pos2::new(mac_rect.center().x, mac_rect.center().y + 10.0),
            Align2::CENTER_CENTER,
            "等待连接",
            FontId::proportional(11.0),
            theme.text_secondary,
        );
    }

    // Gentle caption at bottom center of stage
    let stage_hint = if connected {
        "直接拖动 Mac 屏幕可调整摆放位置，松手即刻生效"
    } else {
        "可以先把 Mac 拖到你桌面上对应的方位，连上就能直接滑过去"
    };
    painter.text(
        Pos2::new(canvas_rect.center().x, canvas_rect.bottom() - 9.0),
        Align2::CENTER_BOTTOM,
        stage_hint,
        FontId::proportional(11.5),
        theme.text_secondary,
    );

    ui.add_space(10.0);

    // Compact, friendly bottom controls: 4-side pill segmented selector + center reset
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Mac 放在哪一侧")
                .size(13.5)
                .color(theme.text_primary),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if edge_offset.abs() > 1e-4
                && ui_mac::oink_soft_button(ui, theme, "居中").clicked()
            {
                *edge_offset = 0.0;
                changed = true;
            }
            if ui_mac::oink_segmented(
                ui,
                theme,
                mac_edge,
                &[
                    (EdgeSide::Left, "左"),
                    (EdgeSide::Right, "右"),
                    (EdgeSide::Top, "上"),
                    (EdgeSide::Bottom, "下"),
                ],
            ) {
                changed = true;
            }
        });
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
