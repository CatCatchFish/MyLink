use eframe::egui::{Pos2, Rect, Vec2};
use mylink_core::EdgeSide;

pub fn placement(area: Rect, win: Vec2, mac: Vec2, edge: EdgeSide, offset: f64) -> (Rect, Rect) {
    // Scale and center the union, including the offset. Never clip a display.
    let off = offset.clamp(-0.75, 0.75) as f32;
    let half = (win + mac) * 0.5;
    let delta = match edge {
        EdgeSide::Left => Vec2::new(-half.x - 0.07, off * win.y),
        EdgeSide::Right => Vec2::new(half.x + 0.07, off * win.y),
        EdgeSide::Top => Vec2::new(off * win.x, -half.y - 0.07),
        EdgeSide::Bottom => Vec2::new(off * win.x, half.y + 0.07),
    };
    let bounds =
        Rect::from_center_size(Pos2::ZERO, win).union(Rect::from_center_size(delta.to_pos2(), mac));
    let scale = (area.width() / bounds.width()).min(area.height() / bounds.height());
    let center = area.center() - bounds.center().to_vec2() * scale;
    (
        Rect::from_center_size(center, win * scale),
        Rect::from_center_size(center + delta * scale, mac * scale),
    )
}

#[test]
fn screens_fit_in_all_directions() {
    let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(570., 240.));
    for edge in [
        EdgeSide::Top,
        EdgeSide::Left,
        EdgeSide::Right,
        EdgeSide::Bottom,
    ] {
        for offset in [-0.75, 0., 0.75] {
            let (w, m) = placement(
                area,
                Vec2::new(1.78, 1.),
                Vec2::new(1.2, 0.76),
                edge,
                offset,
            );
            assert!(area.expand(0.01).contains_rect(w.union(m)));
            assert!(!w.intersects(m));
            assert!(w.width() > 200.);
        }
    }
}
