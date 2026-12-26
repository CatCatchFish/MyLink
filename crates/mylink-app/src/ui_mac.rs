//! Soft, flat, quiet UI system inspired by Oink:
//! warm ink-and-neutral flat surfaces, 1px hairlines, large continuous corner radii,
//! a single friendly coral accent, and crisp vector micro-illustrations.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, Vec2,
};

/// Warm ink-and-neutral palette with a single friendly coral accent.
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
                canvas_bg: Color32::from_rgb(24, 23, 22),
                card_bg: Color32::from_rgb(34, 32, 31),
                card_border: Color32::from_rgb(52, 49, 46),
                soft_bg: Color32::from_rgb(42, 40, 38),
                soft_border: Color32::from_rgb(60, 56, 53),
                divider: Color32::from_rgb(48, 45, 43),
                text_primary: Color32::from_rgb(245, 242, 238),
                text_secondary: Color32::from_rgb(164, 158, 150),
                accent: Color32::from_rgb(242, 122, 108),
                accent_soft: Color32::from_rgb(56, 36, 34),
                accent_border: Color32::from_rgb(104, 60, 55),
                green: Color32::from_rgb(68, 204, 138),
                green_soft: Color32::from_rgb(28, 49, 40),
                green_border: Color32::from_rgb(48, 92, 72),
                amber: Color32::from_rgb(236, 162, 74),
                amber_soft: Color32::from_rgb(54, 42, 28),
                amber_border: Color32::from_rgb(102, 76, 44),
                red: Color32::from_rgb(240, 96, 92),
                red_soft: Color32::from_rgb(58, 32, 32),
                red_border: Color32::from_rgb(112, 54, 54),
                seg_track: Color32::from_rgb(28, 27, 26),
                seg_thumb: Color32::from_rgb(52, 49, 46),
                seg_thumb_border: Color32::from_rgb(70, 66, 62),
                switch_off: Color32::from_rgb(68, 64, 60),
                btn_bg: Color32::from_rgb(44, 42, 40),
                btn_bg_hover: Color32::from_rgb(56, 53, 50),
                btn_border: Color32::from_rgb(68, 64, 60),
                input_bg: Color32::from_rgb(26, 25, 24),
                stage_bg: Color32::from_rgb(28, 27, 26),
                stage_border: Color32::from_rgb(52, 49, 46),
                stage_dot: Color32::from_rgb(52, 49, 46),
            }
        } else {
            Self {
                dark: false,
                canvas_bg: Color32::from_rgb(250, 249, 247),
                card_bg: Color32::from_rgb(255, 255, 255),
                card_border: Color32::from_rgb(234, 230, 224),
                soft_bg: Color32::from_rgb(244, 241, 236),
                soft_border: Color32::from_rgb(228, 223, 216),
                divider: Color32::from_rgb(240, 236, 231),
                text_primary: Color32::from_rgb(33, 30, 28),
                text_secondary: Color32::from_rgb(112, 106, 99),
                accent: Color32::from_rgb(234, 107, 94),
                accent_soft: Color32::from_rgb(254, 242, 240),
                accent_border: Color32::from_rgb(247, 212, 206),
                green: Color32::from_rgb(42, 174, 114),
                green_soft: Color32::from_rgb(237, 249, 243),
                green_border: Color32::from_rgb(196, 234, 215),
                amber: Color32::from_rgb(214, 128, 38),
                amber_soft: Color32::from_rgb(254, 246, 235),
                amber_border: Color32::from_rgb(244, 218, 182),
                red: Color32::from_rgb(218, 72, 68),
                red_soft: Color32::from_rgb(254, 242, 242),
                red_border: Color32::from_rgb(246, 206, 204),
                seg_track: Color32::from_rgb(241, 238, 233),
                seg_thumb: Color32::from_rgb(255, 255, 255),
                seg_thumb_border: Color32::from_rgb(226, 221, 214),
                switch_off: Color32::from_rgb(220, 215, 209),
                btn_bg: Color32::from_rgb(255, 255, 255),
                btn_bg_hover: Color32::from_rgb(248, 245, 241),
                btn_border: Color32::from_rgb(226, 221, 214),
                input_bg: Color32::from_rgb(250, 249, 247),
                stage_bg: Color32::from_rgb(246, 244, 240),
                stage_border: Color32::from_rgb(232, 227, 220),
                stage_dot: Color32::from_rgb(220, 214, 206),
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

        ctx.set_visuals(visuals);

        let mut style = (*ctx.global_style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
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

/// Draws a charming flat vector twin-screen illustration reflecting connection state.
pub fn draw_link_companion(
    painter: &egui::Painter,
    rect: Rect,
    theme: &MacTheme,
    mood: LinkMood,
    time_sec: f64,
) {
    let (bg, border, left_col, right_col) = match mood {
        LinkMood::Idle => (
            theme.accent_soft,
            theme.accent_border,
            theme.text_primary,
            theme.accent,
        ),
        LinkMood::Searching => (
            theme.amber_soft,
            theme.amber_border,
            theme.text_primary,
            theme.amber,
        ),
        LinkMood::Connected => (
            theme.green_soft,
            theme.green_border,
            theme.text_primary,
            theme.green,
        ),
        LinkMood::Paused => (
            theme.amber_soft,
            theme.amber_border,
            theme.text_secondary,
            theme.amber,
        ),
    };

    painter.rect(
        rect,
        CornerRadius::same(14),
        bg,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    let cy = rect.center().y - 1.0;
    let left_scr = Rect::from_center_size(Pos2::new(rect.left() + 17.0, cy), Vec2::new(15.0, 12.0));
    let right_scr =
        Rect::from_center_size(Pos2::new(rect.right() - 17.0, cy), Vec2::new(15.0, 12.0));

    // Left screen (local)
    painter.rect_stroke(
        left_scr,
        CornerRadius::same(4),
        Stroke::new(1.6_f32, left_col),
        StrokeKind::Inside,
    );
    painter.line_segment(
        [
            Pos2::new(left_scr.center().x - 3.5, left_scr.bottom() + 2.5),
            Pos2::new(left_scr.center().x + 3.5, left_scr.bottom() + 2.5),
        ],
        Stroke::new(1.5_f32, left_col),
    );
    // Tiny friendly eyes inside left screen
    painter.circle_filled(Pos2::new(left_scr.center().x - 2.4, cy - 0.5), 1.1, left_col);
    painter.circle_filled(Pos2::new(left_scr.center().x + 2.4, cy - 0.5), 1.1, left_col);

    // Right screen (remote)
    match mood {
        LinkMood::Idle => {
            // Soft waiting state
            painter.rect_stroke(
                right_scr,
                CornerRadius::same(4),
                Stroke::new(1.5_f32, right_col),
                StrokeKind::Inside,
            );
            // Sleepy dashes inside waiting screen
            painter.line_segment(
                [Pos2::new(right_scr.center().x - 3.6, cy), Pos2::new(right_scr.center().x - 1.2, cy)],
                Stroke::new(1.3_f32, right_col),
            );
            painter.line_segment(
                [Pos2::new(right_scr.center().x + 1.2, cy), Pos2::new(right_scr.center().x + 3.6, cy)],
                Stroke::new(1.3_f32, right_col),
            );
            // Two quiet waiting dots in the gap
            painter.circle_filled(Pos2::new(rect.center().x - 2.5, cy), 1.3, right_col);
            painter.circle_filled(Pos2::new(rect.center().x + 2.5, cy), 1.3, right_col);
        }
        LinkMood::Searching => {
            painter.rect_stroke(
                right_scr,
                CornerRadius::same(4),
                Stroke::new(1.6_f32, right_col),
                StrokeKind::Inside,
            );
            // Smooth bouncing signal dot between the two screens
            let phase = ((time_sec * 2.8).sin() * 0.5 + 0.5) as f32;
            let dot_x = egui::lerp((left_scr.right() + 3.0)..=(right_scr.left() - 3.0), phase);
            painter.circle_filled(Pos2::new(dot_x, cy), 2.3, right_col);
            painter.circle_filled(Pos2::new(right_scr.center().x - 2.4, cy - 0.5), 1.1, right_col);
            painter.circle_filled(Pos2::new(right_scr.center().x + 2.4, cy - 0.5), 1.1, right_col);
        }
        LinkMood::Connected => {
            painter.rect_filled(right_scr, CornerRadius::same(4), right_col);
            // Happy eyes on connected screen
            painter.circle_filled(Pos2::new(right_scr.center().x - 2.4, cy - 0.5), 1.1, Color32::WHITE);
            painter.circle_filled(Pos2::new(right_scr.center().x + 2.4, cy - 0.5), 1.1, Color32::WHITE);
            // Solid lively bridge line
            painter.line_segment(
                [
                    Pos2::new(left_scr.right() + 2.0, cy),
                    Pos2::new(right_scr.left() - 2.0, cy),
                ],
                Stroke::new(2.2_f32, right_col),
            );
        }
        LinkMood::Paused => {
            painter.rect_stroke(
                right_scr,
                CornerRadius::same(4),
                Stroke::new(1.6_f32, right_col),
                StrokeKind::Inside,
            );
            // Pause bars in center
            painter.line_segment(
                [Pos2::new(rect.center().x - 2.0, cy - 3.5), Pos2::new(rect.center().x - 2.0, cy + 3.5)],
                Stroke::new(1.8_f32, right_col),
            );
            painter.line_segment(
                [Pos2::new(rect.center().x + 2.0, cy - 3.5), Pos2::new(rect.center().x + 2.0, cy + 3.5)],
                Stroke::new(1.8_f32, right_col),
            );
        }
    }
}

/// Renders a clean flat Oink card with large continuous rounded corners and 1px hairline.
pub fn oink_card(
    ui: &mut egui::Ui,
    theme: &MacTheme,
    title: Option<&str>,
    content: impl FnOnce(&mut egui::Ui),
) {
    if let Some(title) = title {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(
                RichText::new(title)
                    .size(13.5)
                    .strong()
                    .color(theme.text_primary),
            );
        });
        ui.add_space(6.0);
    }

    egui::Frame::NONE
        .fill(theme.card_bg)
        .stroke(Stroke::new(1.0_f32, theme.card_border))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(egui::Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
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
            ui.label(
                RichText::new(title)
                    .size(13.5)
                    .color(theme.text_primary),
            );
            if let Some(sub) = subtitle {
                ui.label(
                    RichText::new(sub)
                        .size(12.0)
                        .color(theme.text_secondary),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            control(ui);
        });
    });
}

/// Soft pill toggle switch (`42 × 24 px`, warm coral/mint active track, smooth motion).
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
    let mut max_w = 50.0_f32;
    for (_, label) in options {
        let galley = ui
            .painter()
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
        let seg_rect = Rect::from_min_size(Pos2::new(x, track_rect.top() + 3.0), Vec2::new(w, 26.0));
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
                theme.seg_thumb,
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
                theme.text_primary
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
pub fn oink_soft_button(
    ui: &mut egui::Ui,
    theme: &MacTheme,
    label: &str,
) -> egui::Response {
    let resp = ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(13.0)
                .color(theme.text_primary),
        )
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
pub fn oink_ghost_button(
    ui: &mut egui::Ui,
    label: &str,
    color: Color32,
) -> egui::Response {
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
        shapes.push(Shape::line_segment(
            [a + dir * dist, a + dir * end],
            stroke,
        ));
        dist += dash + gap;
    }
    painter.extend(shapes);
}

/// Draws a dashed rounded-ish rectangle outline (used for the waiting Mac screen when disconnected).
#[allow(dead_code)]
pub fn draw_dashed_rect(
    painter: &egui::Painter,
    rect: Rect,
    dash: f32,
    gap: f32,
    stroke: Stroke,
) {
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
