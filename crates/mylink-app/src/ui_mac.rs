//! Shared desktop palette, surface treatments and controls.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, Vec2,
};

/// Semantic colors shared by the light and dark themes.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct MacTheme {
    pub dark: bool,
    pub canvas_bg: Color32,
    pub card_bg: Color32,
    pub card_border: Color32,
    pub soft_bg: Color32,
    pub soft_border: Color32,
    pub divider: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub accent_border: Color32,
    pub green: Color32,
    pub green_soft: Color32,
    pub green_border: Color32,
    pub amber: Color32,
    pub amber_soft: Color32,
    pub amber_border: Color32,
    pub red: Color32,
    pub red_soft: Color32,
    pub red_border: Color32,
    pub seg_track: Color32,
    pub seg_thumb: Color32,
    pub seg_thumb_border: Color32,
    pub switch_off: Color32,
    pub btn_bg: Color32,
    pub btn_bg_hover: Color32,
    pub btn_border: Color32,
    pub input_bg: Color32,
    pub stage_bg: Color32,
    pub stage_border: Color32,
    pub stage_dot: Color32,
}

impl MacTheme {
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                canvas_bg: Color32::from_rgb(11, 20, 33),
                card_bg: Color32::from_rgb(18, 31, 46),
                card_border: Color32::from_rgb(36, 54, 74),
                soft_bg: Color32::from_rgb(26, 44, 64),
                soft_border: Color32::from_rgb(42, 64, 83),
                divider: Color32::from_rgb(35, 54, 74),
                text_primary: Color32::from_rgb(233, 243, 252),
                text_secondary: Color32::from_rgb(158, 181, 201),
                accent: Color32::from_rgb(0, 136, 126),
                accent_soft: Color32::from_rgb(20, 58, 64),
                accent_border: Color32::from_rgb(36, 89, 88),
                green: Color32::from_rgb(96, 232, 195),
                green_soft: Color32::from_rgb(16, 54, 50),
                green_border: Color32::from_rgb(32, 87, 80),
                amber: Color32::from_rgb(177, 188, 255),
                amber_soft: Color32::from_rgb(38, 50, 83),
                amber_border: Color32::from_rgb(64, 85, 136),
                red: Color32::from_rgb(255, 121, 136),
                red_soft: Color32::from_rgb(61, 35, 52),
                red_border: Color32::from_rgb(98, 46, 64),
                seg_track: Color32::from_rgb(11, 24, 40),
                seg_thumb: Color32::from_rgb(34, 68, 91),
                seg_thumb_border: Color32::from_rgb(49, 84, 108),
                switch_off: Color32::from_rgb(66, 87, 110),
                btn_bg: Color32::from_rgb(27, 49, 70),
                btn_bg_hover: Color32::from_rgb(33, 67, 90),
                btn_border: Color32::from_rgb(48, 73, 94),
                input_bg: Color32::from_rgb(13, 26, 41),
                stage_bg: Color32::from_rgb(12, 25, 41),
                stage_border: Color32::from_rgb(39, 59, 81),
                stage_dot: Color32::from_rgb(35, 58, 80),
            }
        } else {
            Self {
                dark: false,
                canvas_bg: Color32::from_rgb(241, 245, 249),
                card_bg: Color32::from_rgb(255, 255, 255),
                card_border: Color32::from_rgb(220, 229, 237),
                soft_bg: Color32::from_rgb(234, 241, 247),
                soft_border: Color32::from_rgb(215, 227, 237),
                divider: Color32::from_rgb(229, 237, 243),
                text_primary: Color32::from_rgb(16, 39, 61),
                text_secondary: Color32::from_rgb(82, 107, 128),
                accent: Color32::from_rgb(0, 119, 111),
                accent_soft: Color32::from_rgb(227, 247, 244),
                accent_border: Color32::from_rgb(176, 231, 223),
                green: Color32::from_rgb(0, 119, 99),
                green_soft: Color32::from_rgb(222, 247, 239),
                green_border: Color32::from_rgb(165, 230, 214),
                amber: Color32::from_rgb(72, 91, 163),
                amber_soft: Color32::from_rgb(239, 242, 255),
                amber_border: Color32::from_rgb(214, 223, 250),
                red: Color32::from_rgb(186, 51, 77),
                red_soft: Color32::from_rgb(255, 240, 243),
                red_border: Color32::from_rgb(255, 212, 223),
                seg_track: Color32::from_rgb(234, 240, 245),
                seg_thumb: Color32::from_rgb(255, 255, 255),
                seg_thumb_border: Color32::from_rgb(210, 223, 233),
                switch_off: Color32::from_rgb(179, 196, 210),
                btn_bg: Color32::from_rgb(255, 255, 255),
                btn_bg_hover: Color32::from_rgb(234, 248, 248),
                btn_border: Color32::from_rgb(207, 220, 230),
                input_bg: Color32::from_rgb(246, 249, 252),
                stage_bg: Color32::from_rgb(234, 242, 247),
                stage_border: Color32::from_rgb(216, 229, 238),
                stage_dot: Color32::from_rgb(201, 218, 230),
            }
        }
    }

    pub fn apply_egui_visuals(&self, ctx: &egui::Context) {
        let mut visuals = if self.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = self.canvas_bg;
        visuals.window_fill = self.card_bg;
        visuals.extreme_bg_color = self.input_bg;
        visuals.faint_bg_color = self.soft_bg;
        visuals.override_text_color = Some(self.text_primary);
        visuals.selection.bg_fill = self.accent;
        visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

        visuals.widgets.noninteractive.bg_fill = self.card_bg;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.card_border);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, self.text_primary);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(10);

        visuals.widgets.inactive.bg_fill = self.btn_bg;
        visuals.widgets.inactive.weak_bg_fill = self.btn_bg;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, self.btn_border);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, self.text_primary);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

        visuals.widgets.hovered.bg_fill = self.btn_bg_hover;
        visuals.widgets.hovered.weak_bg_fill = self.btn_bg_hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, self.text_primary);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(10);

        visuals.widgets.active.bg_fill = self.accent;
        visuals.widgets.active.weak_bg_fill = self.accent;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
        visuals.widgets.active.corner_radius = CornerRadius::same(10);

        visuals.slider_trailing_fill = true;
        visuals.hyperlink_color = if self.dark { self.green } else { self.accent };

        ctx.set_visuals(visuals);

        let mut style = (*ctx.global_style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 5.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.slider_width = 152.0;
        style.spacing.interact_size.y = 28.0;
        ctx.set_global_style(style);
    }
}

/// Visual mood for the friendly top connection banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkMood {
    Idle,
    Searching,
    Connected,
    Paused,
}

/// Static vector artwork: signal paths and two displays. No animation timer.
pub fn connection_art(p: &egui::Painter, rect: Rect, connected: bool) {
    let mint = Color32::from_rgb(101, 248, 220);
    let end = rect.right() - 6.;
    let mid = rect.center().y;
    let width = (rect.width() * 0.43).min(320.);
    for line in 0..19 {
        let t = line as f32 / 18.;
        let points = (0..=48)
            .map(|n| {
                let x = n as f32 / 48.;
                let wave = (x * 5.6 + t * 2.4).sin();
                Pos2::new(end - width * (1. - x), mid + wave * 22. + (t - 0.5) * 42.)
            })
            .collect();
        p.add(Shape::line(
            points,
            Stroke::new(
                0.85,
                Color32::from_rgba_unmultiplied(71, 226, 222, (18. + t * 56.) as u8),
            ),
        ));
    }
    // Fade the wave into the banner instead of cutting it at the text boundary.
    let left = end - width - 1.;
    let mut fade = egui::Mesh::default();
    for (x, a) in [(left, 255), (left + width * 0.38, 0)] {
        for y in [mid - 46., mid + 46.] {
            fade.colored_vertex(
                Pos2::new(x, y),
                Color32::from_rgba_unmultiplied(14, 43, 66, a),
            );
        }
    }
    fade.add_triangle(0, 1, 2);
    fade.add_triangle(2, 1, 3);
    p.add(Shape::mesh(fade));
    let c = Pos2::new(rect.right() - 88., mid);
    for (offset, size, ink) in [
        (
            Vec2::new(-18., -8.),
            Vec2::new(78., 51.),
            Color32::from_rgb(161, 207, 247),
        ),
        (Vec2::new(21., 10.), Vec2::new(66., 43.), mint),
    ] {
        let display = Rect::from_center_size(c + offset, size);
        p.rect(
            display,
            7,
            Color32::from_rgb(15, 52, 77),
            Stroke::new(1.7, ink),
            StrokeKind::Inside,
        );
        p.rect_filled(
            display.shrink(5.),
            3,
            if connected {
                Color32::from_rgb(19, 100, 111)
            } else {
                Color32::from_rgb(27, 71, 96)
            },
        );
    }
    let tip = c + Vec2::new(11., -1.);
    p.add(Shape::convex_polygon(
        vec![
            tip,
            tip + Vec2::new(22., 10.),
            tip + Vec2::new(9., 12.),
            tip + Vec2::new(6., 23.),
        ],
        Color32::WHITE,
        Stroke::NONE,
    ));
    p.line_segment(
        [tip + Vec2::new(9., 10.), tip + Vec2::new(18., 21.)],
        Stroke::new(4., Color32::WHITE),
    );
}

pub fn oink_card(
    ui: &mut egui::Ui,
    theme: &MacTheme,
    title: Option<&str>,
    content: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::NONE
        .fill(theme.card_bg)
        .stroke(Stroke::new(1., theme.card_border))
        .corner_radius(16)
        .inner_margin(egui::Margin::symmetric(18, 15))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(title) = title {
                ui.horizontal(|ui| {
                    let (bar, _) = ui.allocate_exact_size(Vec2::new(4., 16.), Sense::hover());
                    ui.painter().rect_filled(
                        bar,
                        2,
                        if theme.dark {
                            theme.green
                        } else {
                            theme.accent
                        },
                    );
                    ui.label(
                        RichText::new(title)
                            .size(16.)
                            .strong()
                            .color(theme.text_primary),
                    );
                });
                ui.add_space(6.);
            }
            content(ui);
        });
}

/// Crisp 1px inset divider between rows inside an `oink_card`.
pub fn oink_divider(ui: &mut egui::Ui, theme: &MacTheme) {
    ui.add_space(5.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().line_segment(
        [rect.left_center(), rect.right_center()],
        Stroke::new(1.0_f32, theme.divider),
    );
    ui.add_space(5.0);
}

/// Clean horizontal setting row: left friendly label + optional subtitle, right control.
pub fn oink_row(
    ui: &mut egui::Ui,
    theme: &MacTheme,
    title: &str,
    subtitle: Option<&str>,
    control: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new(title).size(13.5).color(theme.text_primary));
            if let Some(sub) = subtitle {
                ui.label(RichText::new(sub).size(12.0).color(theme.text_secondary));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            control(ui);
        });
    });
}

/// Soft pill toggle switch (`42 × 24 px`, teal active track, smooth motion).
pub fn oink_switch(ui: &mut egui::Ui, theme: &MacTheme, on: &mut bool) -> bool {
    let desired = Vec2::new(42.0, 24.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let how_on = ui.ctx().animate_bool_with_time(resp.id, *on, 0.16);
    let track_color = lerp_color(theme.switch_off, theme.accent, how_on);
    let radius = rect.height() * 0.5;
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius as u8), track_color);

    let knob_r = radius - 3.0;
    let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
    ui.painter()
        .circle_filled(Pos2::new(knob_x, rect.center().y), knob_r, Color32::WHITE);

    resp.changed()
}

/// Soft pill segmented control (flat track + crisp hairline thumb, zero drop shadows).
pub fn oink_segmented<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    theme: &MacTheme,
    current: &mut T,
    options: &[(T, &str)],
) -> bool {
    if options.is_empty() {
        return false;
    }
    let mut changed = false;
    let font = FontId::proportional(13.0);

    let mut seg_widths = Vec::with_capacity(options.len());
    let mut max_w = 46.0_f32;
    for (_, label) in options {
        let galley =
            ui.painter()
                .layout_no_wrap((*label).to_string(), font.clone(), theme.text_primary);
        let w = galley.size().x + 22.0;
        max_w = max_w.max(w);
        seg_widths.push(w);
    }
    let uniform_total = max_w * options.len() as f32 + 6.0;
    let avail = ui.available_width();
    let use_uniform = uniform_total <= avail;
    let total_w = if use_uniform {
        uniform_total
    } else {
        seg_widths.iter().sum::<f32>() + 6.0
    };

    let (track_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 32.0), Sense::hover());
    ui.painter().rect(
        track_rect,
        CornerRadius::same(11),
        theme.seg_track,
        Stroke::new(1.0_f32, theme.card_border),
        StrokeKind::Inside,
    );

    let mut x = track_rect.left() + 3.0;
    for (idx, (val, label)) in options.iter().enumerate() {
        let w = if use_uniform { max_w } else { seg_widths[idx] };
        let seg_rect =
            Rect::from_min_size(Pos2::new(x, track_rect.top() + 3.0), Vec2::new(w, 26.0));
        let seg_resp = ui.interact(
            seg_rect,
            ui.scope_id().with(("oink_seg", idx, *label)),
            Sense::click(),
        );
        let is_selected = *current == *val;

        if is_selected {
            ui.painter().rect(
                seg_rect,
                CornerRadius::same(8),
                if theme.dark {
                    theme.seg_thumb
                } else {
                    theme.accent
                },
                Stroke::new(1.0_f32, theme.seg_thumb_border),
                StrokeKind::Inside,
            );
        } else if seg_resp.hovered() {
            ui.painter().rect_filled(
                seg_rect,
                CornerRadius::same(8),
                if theme.dark {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 10)
                } else {
                    Color32::from_rgba_unmultiplied(0, 0, 0, 8)
                },
            );
        }

        ui.painter().text(
            seg_rect.center(),
            Align2::CENTER_CENTER,
            *label,
            font.clone(),
            if is_selected {
                Color32::WHITE
            } else {
                theme.text_secondary
            },
        );

        if seg_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if seg_resp.clicked() && !is_selected {
            *current = *val;
            changed = true;
        }

        x += w;
    }

    changed
}

/// Primary friendly rounded pill button.
pub fn oink_primary_button(
    ui: &mut egui::Ui,
    label: &str,
    bg: Color32,
    min_width: f32,
) -> egui::Response {
    let resp = ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(13.5)
                .strong()
                .color(Color32::WHITE),
        )
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(11))
        .min_size(Vec2::new(min_width, 34.0)),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Quiet secondary flat button with hairline border.
pub fn oink_soft_button(ui: &mut egui::Ui, theme: &MacTheme, label: &str) -> egui::Response {
    let resp = ui.add(
        egui::Button::new(RichText::new(label).size(13.0).color(theme.text_primary))
            .fill(theme.btn_bg)
            .stroke(Stroke::new(1.0_f32, theme.btn_border))
            .corner_radius(CornerRadius::same(10))
            .min_size(Vec2::new(0.0, 30.0)),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Compact top-bar icon button (sun/moon theme toggle or minimize-to-tray).
pub fn oink_icon_button(
    ui: &mut egui::Ui,
    theme: &MacTheme,
    tooltip: &str,
    draw_icon: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(30.0, 30.0), Sense::click());
    let bg = if resp.hovered() {
        theme.soft_bg
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect(
            rect,
            CornerRadius::same(9),
            bg,
            Stroke::new(1.0_f32, theme.soft_border),
            StrokeKind::Inside,
        );
    }
    draw_icon(
        ui.painter(),
        rect.shrink(7.0),
        if resp.hovered() {
            theme.text_primary
        } else {
            theme.text_secondary
        },
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(tooltip)
}

/// Subtle text button for quiet actions (e.g. Quit).
pub fn oink_ghost_button(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    let resp = ui.add(
        egui::Button::new(RichText::new(label).size(13.0).color(color))
            .frame(false)
            .min_size(Vec2::new(0.0, 28.0)),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Renders an `egui::Slider` cleanly left-to-right even inside a right-to-left row.
pub fn oink_slider(ui: &mut egui::Ui, slider: egui::Slider<'_>) -> egui::Response {
    ui.allocate_ui_with_layout(
        Vec2::new(212.0, 24.0),
        Layout::left_to_right(Align::Center),
        |ui| ui.add(slider),
    )
    .inner
}

/// Draws a dashed line segment for magnetic alignment guides and soft waiting outlines.
#[allow(dead_code)]
pub fn draw_dashed_line(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    dash: f32,
    gap: f32,
    stroke: Stroke,
) {
    let delta = b - a;
    let total = delta.length();
    if total <= 0.5 {
        return;
    }
    let dir = delta / total;
    let mut dist = 0.0_f32;
    let mut shapes = Vec::new();
    while dist < total {
        let end = (dist + dash).min(total);
        shapes.push(Shape::line_segment([a + dir * dist, a + dir * end], stroke));
        dist += dash + gap;
    }
    painter.extend(shapes);
}

/// Draws a dashed rounded-ish rectangle outline (used for the waiting Mac screen when disconnected).
#[allow(dead_code)]
pub fn draw_dashed_rect(painter: &egui::Painter, rect: Rect, dash: f32, gap: f32, stroke: Stroke) {
    let r = 6.0_f32;
    draw_dashed_line(
        painter,
        Pos2::new(rect.left() + r, rect.top()),
        Pos2::new(rect.right() - r, rect.top()),
        dash,
        gap,
        stroke,
    );
    draw_dashed_line(
        painter,
        Pos2::new(rect.left() + r, rect.bottom()),
        Pos2::new(rect.right() - r, rect.bottom()),
        dash,
        gap,
        stroke,
    );
    draw_dashed_line(
        painter,
        Pos2::new(rect.left(), rect.top() + r),
        Pos2::new(rect.left(), rect.bottom() - r),
        dash,
        gap,
        stroke,
    );
    draw_dashed_line(
        painter,
        Pos2::new(rect.right(), rect.top() + r),
        Pos2::new(rect.right(), rect.bottom() - r),
        dash,
        gap,
        stroke,
    );
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round() as u8 };
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}
