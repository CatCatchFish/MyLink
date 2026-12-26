//! A fitted pair of draggable displays. Textures live only in this window.
use crate::backend::StatusSnapshot;
use crate::ui_mac::{self, MacTheme};
use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, Vec2,
};
use mylink_core::{DisplayInfo, EdgeSide};
use std::sync::{mpsc, Arc};

#[derive(Default)]
pub struct LayoutCanvasState {
    drag: Option<(Rect, Vec2, Vec2)>,
    local: Option<TextureHandle>,
    remote: Option<TextureHandle>,
    pending: Option<mpsc::Receiver<Option<image::RgbImage>>>,
    remote_bytes: Option<Arc<Vec<u8>>>,
    session: Option<std::time::Instant>,
}

fn upload(ctx: &egui::Context, name: &str, img: image::RgbImage) -> TextureHandle {
    let size = [img.width() as usize, img.height() as usize];
    ctx.load_texture(
        name,
        egui::ColorImage::from_rgb(size, img.as_raw()),
        egui::TextureOptions::LINEAR,
    )
}

// A small landscape used for solid-color desktops and non-file live wallpapers.
fn landscape(mac: bool) -> image::RgbImage {
    let colors = if mac {
        [
            [9, 85, 117],
            [143, 247, 220],
            [37, 181, 165],
            [11, 133, 139],
            [12, 69, 99],
        ]
    } else {
        [
            [33, 72, 160],
            [113, 218, 245],
            [54, 148, 222],
            [40, 92, 187],
            [25, 48, 130],
        ]
    };
    image::RgbImage::from_fn(320, 180, |x, y| {
        let u = x as f32 / 320.;
        let v = y as f32 / 180.;
        let mut color = colors[0].map(|c| c as f32);
        let mut blend = |k: usize, t: f32| {
            for (i, c) in color.iter_mut().enumerate() {
                *c += (colors[k][i] as f32 - *c) * t.clamp(0., 1.);
            }
        };
        blend(1, v * 1.5 + 0.22 * u);
        for k in 2..5 {
            let phase = k as f32 * 2.3;
            let ridge = 0.16 * k as f32 + 0.09 * (u * 6. + phase).sin() + 0.13 * u;
            blend(k, (v - ridge) * 130.);
        }
        image::Rgb(color.map(|c| c as u8))
    })
}

impl LayoutCanvasState {
    fn refresh(&mut self, ctx: &egui::Context, snap: &StatusSnapshot) {
        let session = snap.connected_since.filter(|_| snap.connected);
        // A slow wallpaper provider must not spawn overlapping decoders on reconnect.
        if self.pending.is_none() && (self.local.is_none() || self.session != session) {
            self.session = session;
            if self.local.is_none() {
                self.local = Some(upload(ctx, "Windows", landscape(false)));
            }
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(crate::wallpaper::windows_preview());
                ctx.request_repaint();
            });
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(img) => {
                    self.local = Some(upload(
                        ctx,
                        "Windows",
                        img.unwrap_or_else(|| landscape(false)),
                    ));
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let current = snap.mac_preview.as_ref().filter(|_| snap.connected);
        let same = match (current, self.remote_bytes.as_ref()) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same || self.remote.is_none() {
            self.remote_bytes = current.cloned();
            let image = current.and_then(|jpeg| crate::wallpaper::decode_preview(jpeg));
            self.remote = Some(upload(ctx, "Mac", image.unwrap_or_else(|| landscape(true))));
        }
    }
}

use crate::placement::placement;

fn screen(
    ui: &egui::Ui,
    rect: Rect,
    texture: &TextureHandle,
    name: &str,
    resolution: &str,
    border: Color32,
) {
    let p = ui.painter();
    p.rect_filled(
        rect.translate(Vec2::new(0., 3.)),
        10,
        Color32::from_black_alpha(35),
    );
    p.rect_filled(rect, 10, Color32::from_rgb(29, 32, 43));
    let panel = rect.shrink(3.);
    let aspect = panel.aspect_ratio() / texture.aspect_ratio();
    let uv = Rect::from_center_size(
        Pos2::new(0.5, 0.5),
        Vec2::new(aspect.min(1.), (1. / aspect).min(1.)),
    );
    egui::Image::new(texture)
        .uv(uv)
        .corner_radius(7)
        .paint_at(ui, panel);
    p.rect_stroke(rect, 10, Stroke::new(2.0_f32, border), StrokeKind::Inside);
    let wide = panel.width() > 103. && panel.height() > 65.;
    let label = if !wide && name == "Windows" {
        "Win"
    } else {
        name
    };
    let size = Vec2::new(
        (panel.width() - 4.).clamp(20., 102.),
        if wide { 44. } else { 24. },
    );
    let box_rect = Rect::from_center_size(panel.center(), size);
    p.rect_filled(box_rect, 8, Color32::from_rgba_unmultiplied(5, 23, 44, 182));
    p.text(
        box_rect.center() - Vec2::new(0., if wide { 8. } else { 0. }),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(if wide { 14. } else { 11. }),
        Color32::WHITE,
    );
    if wide {
        p.text(
            box_rect.center() + Vec2::new(0., 9.),
            Align2::CENTER_CENTER,
            resolution,
            FontId::proportional(11.),
            Color32::from_gray(235),
        );
    }
}

pub fn show_layout_canvas(
    ui: &mut egui::Ui,
    theme: &MacTheme,
    state: &mut LayoutCanvasState,
    snap: &StatusSnapshot,
    mac_edge: &mut EdgeSide,
    edge_offset: &mut f64,
) -> bool {
    state.refresh(ui.ctx(), snap);
    let (ww, wh) = primary_size(&snap.win_displays, (2560., 1600.));
    let (mw, mh) = primary_size(&snap.mac_displays, (1440., 900.));
    let win = Vec2::new((ww / wh).clamp(0.5, 3.) as f32, 1.);
    let mac = Vec2::new((mw / mh).clamp(0.5, 3.) as f32, 1.) * (mh / wh).clamp(0.76, 1.15) as f32;
    let width = ui.available_width();
    let (rect, r) = ui.allocate_exact_size(
        Vec2::new(width, (width * 0.395).clamp(206., 330.)),
        Sense::click_and_drag(),
    );
    let p = ui.painter_at(rect);
    p.rect(
        rect,
        14,
        theme.stage_bg,
        Stroke::new(1.0_f32, theme.stage_border),
        StrokeKind::Inside,
    );
    let mut x = rect.left() + 16.;
    while x < rect.right() - 8. {
        let mut y = rect.top() + 16.;
        while y < rect.bottom() - 28. {
            p.circle_filled(Pos2::new(x, y), 1., theme.stage_dot);
            y += 18.;
        }
        x += 18.;
    }
    let mut area = rect.shrink(18.);
    area.max.y -= 24.;
    let (wr, mr) = placement(area, win, mac, *mac_edge, *edge_offset);
    let mut changed = false;
    if r.drag_started() {
        if let Some(pos) = ui
            .input(|i| i.pointer.press_origin())
            .filter(|pos| mr.contains(*pos))
        {
            state.drag = Some((wr, mr.size(), pos - mr.center()));
        }
    }
    // Freeze the drag reference until release so re-fitting never feeds back into pointer input.
    if let (Some((anchor, size, grab)), Some(pos)) = (state.drag, r.interact_pointer_pos()) {
        let rel = pos - grab - anchor.center();
        let normalized = rel / (anchor.size() + size);
        let (edge, amount) = if normalized.x.abs() >= normalized.y.abs() {
            (
                if rel.x < 0. {
                    EdgeSide::Left
                } else {
                    EdgeSide::Right
                },
                rel.y / anchor.height(),
            )
        } else {
            (
                if rel.y < 0. {
                    EdgeSide::Top
                } else {
                    EdgeSide::Bottom
                },
                rel.x / anchor.width(),
            )
        };
        let offset = if amount.abs() < 0.055 {
            0.
        } else {
            (amount.clamp(-0.75, 0.75) * 100.).round() as f64 / 100.
        };
        if *mac_edge != edge || (*edge_offset - offset).abs() > 0.0001 {
            *mac_edge = edge;
            *edge_offset = offset;
            changed = true;
        }
    }
    if r.drag_stopped() {
        state.drag = None;
    }
    let (wr, mr) = placement(area, win, mac, *mac_edge, *edge_offset);
    let hover = r.hover_pos().is_some_and(|pos| mr.contains(pos));
    if state.drag.is_some() || hover {
        ui.ctx().set_cursor_icon(if state.drag.is_some() {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });
    }
    let frame = Color32::from_rgb(47, 48, 57);
    screen(
        ui,
        wr,
        state.local.as_ref().unwrap(),
        "Windows",
        &format!("{ww:.0} × {wh:.0}"),
        if snap.connected && !snap.remote_focus {
            theme.green
        } else {
            frame
        },
    );
    screen(
        ui,
        mr,
        state.remote.as_ref().unwrap(),
        "Mac",
        &if snap.connected {
            format!("{mw:.0} × {mh:.0}")
        } else {
            "等待连接".into()
        },
        if state.drag.is_some() || hover {
            theme.accent
        } else if snap.connected && snap.remote_focus {
            theme.green
        } else {
            frame
        },
    );
    p.text(
        rect.center_bottom() - Vec2::new(0., 10.),
        Align2::CENTER_BOTTOM,
        "拖动 Mac 屏幕调整位置，靠近中线自动对齐",
        FontId::proportional(12.),
        theme.text_secondary,
    );
    ui.add_space(6.);
    ui.horizontal(|ui| {
        ui.label("Mac 位置");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if edge_offset.abs() > 0.0001 && ui_mac::oink_soft_button(ui, theme, "居中").clicked()
            {
                *edge_offset = 0.;
                changed = true;
            }
            changed |= ui_mac::oink_segmented(
                ui,
                theme,
                mac_edge,
                &[
                    (EdgeSide::Left, "左"),
                    (EdgeSide::Right, "右"),
                    (EdgeSide::Top, "上"),
                    (EdgeSide::Bottom, "下"),
                ],
            );
        });
    });
    changed
}

fn primary_size(displays: &[DisplayInfo], fallback: (f64, f64)) -> (f64, f64) {
    displays
        .iter()
        .find(|d| d.is_primary)
        .or_else(|| displays.first())
        .map(|d| (d.bounds.w.max(1.), d.bounds.h.max(1.)))
        .unwrap_or(fallback)
}
