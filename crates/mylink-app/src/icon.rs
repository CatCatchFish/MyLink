//! High-craft, 4x4 supersampled SDF icon renderer for MyLink.
//!
//! Renders a unified Oink-inspired warm coral continuous-squircle icon with plump
//! Windows + Mac displays and a mint cross-screen link bridge, crisp from 16x16 tray
//! icons up to 256x256 Windows Explorer / macOS Dock icons.

use eframe::egui;

pub const WINDOW_ICON_SIZE: u32 = 128;
pub const TRAY_ICON_SIZE: u32 = 64;

/// Renders a square `size x size` RGBA icon with 4x4 supersampled anti-aliasing.
/// `active = true` produces the signature warm coral-peach + mint-bridge brand icon;
/// `active = false` produces the calm warm-stone idle tray icon.
pub fn render_rgba_sized(size: u32, active: bool) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let inv = 1.0 / size as f32;
    // Exact sub-pixel anti-aliasing width scaled to target resolution (razor sharp at every DPI)
    let aa = (0.72 * inv).max(0.0018);
    // 4x4 stratified subpixel offsets
    const SUB: [f32; 4] = [0.125, 0.375, 0.625, 0.875];

    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0f32; 4];
            for &sy in &SUB {
                let v = (py as f32 + sy) * inv;
                for &sx in &SUB {
                    let u = (px as f32 + sx) * inv;
                    let s = sample_icon(u, v, active, aa);
                    // Premultiplied accumulation for clean anti-aliased edges
                    acc[0] += s[0] * s[3];
                    acc[1] += s[1] * s[3];
                    acc[2] += s[2] * s[3];
                    acc[3] += s[3];
                }
            }
            let a = (acc[3] / 16.0).clamp(0.0, 1.0);
            let idx = ((py * size + px) * 4) as usize;
            if a > 1e-5 {
                let inv_a = 1.0 / acc[3];
                rgba[idx] = to_u8(acc[0] * inv_a);
                rgba[idx + 1] = to_u8(acc[1] * inv_a);
                rgba[idx + 2] = to_u8(acc[2] * inv_a);
                rgba[idx + 3] = to_u8(a);
            }
        }
    }
    rgba
}

/// Evaluates the icon at normalized UV `(u, v) in [0, 1]^2`, returning linear-ish sRGBA in `[0, 1]`.
fn sample_icon(u: f32, v: f32, active: bool, aa: f32) -> [f32; 4] {
    let px = u - 0.5;
    let py = v - 0.5;

    // 1. Outer macOS continuous superellipse squircle (n = 4.6)
    let d_sq = sd_squircle(px, py, 0.455, 4.6);
    if d_sq > aa * 2.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let outer_alpha = smooth_cov(d_sq, aa);

    // Background gradient + soft top-left bloom
    let diag = ((u * 0.72 + v * 0.92) - 0.14).clamp(0.0, 1.0);
    let mut bg = if active {
        let base = lerp3([1.00, 0.57, 0.47], [0.86, 0.29, 0.28], diag);
        let bloom = (1.0 - hypot(u - 0.28, v - 0.20) * 1.45).clamp(0.0, 1.0);
        let b2 = bloom * bloom;
        [
            (base[0] + 0.09 * b2).min(1.0),
            (base[1] + 0.08 * b2).min(1.0),
            (base[2] + 0.05 * b2).min(1.0),
        ]
    } else {
        let base = lerp3([0.38, 0.35, 0.33], [0.23, 0.21, 0.20], diag);
        let bloom = (1.0 - hypot(u - 0.30, v - 0.22) * 1.5).clamp(0.0, 1.0);
        let b2 = bloom * bloom;
        [
            (base[0] + 0.05 * b2).min(1.0),
            (base[1] + 0.05 * b2).min(1.0),
            (base[2] + 0.04 * b2).min(1.0),
        ]
    };

    // Crisp Apple-style inner top specular rim & gentle bottom grounding rim
    let inner_rim = smoothstep(-0.018, -0.004, d_sq) * smoothstep(0.002, -0.003, d_sq);
    let top_weight = smoothstep(0.58, 0.06, v);
    let bot_weight = smoothstep(0.58, 0.96, v);
    bg = blend3(
        bg,
        [1.0, 0.97, 0.95],
        inner_rim * top_weight * if active { 0.34 } else { 0.20 },
    );
    bg = blend3(
        bg,
        [0.42, 0.10, 0.10],
        inner_rim * bot_weight * if active { 0.22 } else { 0.18 },
    );

    // 2. Sleek plump twin displays (left: desktop monitor, right: MacBook)
    let d_left = sd_rounded_box(u - 0.306, v - 0.474, 0.166, 0.130, 0.044);
    let d_right = sd_rounded_box(u - 0.696, v - 0.490, 0.152, 0.114, 0.040);
    let d_left_stand = sd_rounded_box(u - 0.306, v - 0.652, 0.062, 0.016, 0.016);
    let d_right_base = sd_rounded_box(u - 0.696, v - 0.652, 0.106, 0.016, 0.016);

    // Soft grounded shadow beneath the two displays
    let d_left_sh = sd_rounded_box(u - 0.306, v - 0.496, 0.166, 0.130, 0.044);
    let d_right_sh = sd_rounded_box(u - 0.696, v - 0.512, 0.152, 0.114, 0.040);
    let sh_cov = (smoothstep(0.032, -0.008, d_left_sh.min(d_right_sh))).powf(1.7);
    let sh_col = if active {
        [0.50, 0.12, 0.12]
    } else {
        [0.09, 0.08, 0.08]
    };
    let mut col = blend3(bg, sh_col, sh_cov * 0.26);

    // Stands / bases
    let stand_cov = smooth_cov(d_left_stand.min(d_right_base), aa);
    let stand_col = if active {
        [1.00, 0.95, 0.93]
    } else {
        [0.86, 0.83, 0.81]
    };
    col = blend3(col, stand_col, stand_cov * 0.90);

    // Left display fill + subtle Windows bottom bar cue
    let left_cov = smooth_cov(d_left, aa);
    if left_cov > 0.0 {
        let t = ((v - 0.34) / 0.26).clamp(0.0, 1.0);
        let mut lcol = if active {
            lerp3([1.00, 0.996, 0.992], [0.97, 0.93, 0.91], t)
        } else {
            lerp3([0.96, 0.95, 0.94], [0.89, 0.87, 0.85], t)
        };
        let d_taskbar = sd_rounded_box(u - 0.306, v - 0.556, 0.072, 0.012, 0.012);
        let tb_cov = smooth_cov(d_taskbar, aa);
        let cue_col = if active {
            [0.92, 0.63, 0.59]
        } else {
            [0.64, 0.60, 0.58]
        };
        lcol = blend3(lcol, cue_col, tb_cov * 0.58);
        col = blend3(col, lcol, left_cov);
    }

    // Right display fill + subtle macOS top menu bar cue
    let right_cov = smooth_cov(d_right, aa);
    if right_cov > 0.0 {
        let t = ((v - 0.37) / 0.23).clamp(0.0, 1.0);
        let mut rcol = if active {
            lerp3([1.00, 0.996, 0.992], [0.97, 0.93, 0.91], t)
        } else {
            lerp3([0.93, 0.91, 0.90], [0.86, 0.84, 0.82], t)
        };
        let d_menubar = sd_rounded_box(u - 0.696, v - 0.414, 0.078, 0.011, 0.011);
        let mb_cov = smooth_cov(d_menubar, aa);
        let cue_col = if active {
            [0.92, 0.63, 0.59]
        } else {
            [0.64, 0.60, 0.58]
        };
        rcol = blend3(rcol, cue_col, mb_cov * 0.58);
        col = blend3(col, rcol, right_cov);
    }

    // 3. Hero center link bridge pill + gliding chevron (active) / quiet dots (idle)
    let d_bridge = sd_capsule(u, v, 0.436, 0.482, 0.564, 0.482, 0.056);

    // Crisp outer knockout rim around bridge so it floats cleanly across both screens
    let d_bridge_ring = d_bridge - 0.018;
    let ring_cov = smooth_cov(d_bridge_ring, aa);
    let ring_col = if active {
        lerp3([0.95, 0.45, 0.39], [0.88, 0.34, 0.32], diag)
    } else {
        lerp3([0.33, 0.30, 0.29], [0.26, 0.24, 0.23], diag)
    };
    col = blend3(col, ring_col, ring_cov);

    // Bridge vibrant fill
    let bridge_cov = smooth_cov(d_bridge, aa);
    if bridge_cov > 0.0 {
        let bt = ((v - 0.425) / 0.115).clamp(0.0, 1.0);
        let mut bcol = if active {
            lerp3([0.36, 0.92, 0.64], [0.15, 0.73, 0.47], bt)
        } else {
            lerp3([0.95, 0.52, 0.45], [0.85, 0.37, 0.34], bt)
        };

        if active {
            // Crisp rounded forward chevron ">" gliding across the bridge
            let d_top_arm = sd_capsule(u, v, 0.484, 0.453, 0.522, 0.482, 0.014);
            let d_bot_arm = sd_capsule(u, v, 0.484, 0.511, 0.522, 0.482, 0.014);
            let chev_cov = smooth_cov(d_top_arm.min(d_bot_arm), aa);
            bcol = blend3(bcol, [1.0, 1.0, 1.0], chev_cov);
        } else {
            // Two quiet waiting dots inside coral bridge
            let d1 = hypot(u - 0.474, v - 0.482) - 0.018;
            let d2 = hypot(u - 0.526, v - 0.482) - 0.018;
            let dot_cov = smooth_cov(d1.min(d2), aa);
            bcol = blend3(bcol, [1.0, 0.96, 0.95], dot_cov);
        }
        col = blend3(col, bcol, bridge_cov);
    }

    [col[0], col[1], col[2], outer_alpha]
}

fn sd_squircle(x: f32, y: f32, r: f32, p: f32) -> f32 {
    let ax = x.abs();
    let ay = y.abs();
    (ax.powf(p) + ay.powf(p)).powf(1.0 / p) - r
}

fn sd_rounded_box(x: f32, y: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = x.abs() - bx + r;
    let qy = y.abs() - by + r;
    let out = hypot(qx.max(0.0), qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

fn sd_capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    hypot(pax - bax * h, pay - bay * h) - r
}

fn hypot(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn smooth_cov(d: f32, aa: f32) -> f32 {
    smoothstep(aa, -aa, d)
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn blend3(dst: [f32; 3], src: [f32; 3], alpha: f32) -> [f32; 3] {
    let a = alpha.clamp(0.0, 1.0);
    lerp3(dst, src, a)
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// High-resolution window / taskbar icon for `eframe`.
pub fn egui_icon(active: bool) -> egui::IconData {
    egui::IconData {
        rgba: render_rgba_sized(WINDOW_ICON_SIZE, active),
        width: WINDOW_ICON_SIZE,
        height: WINDOW_ICON_SIZE,
    }
}

/// Crisp HiDPI system tray / macOS menu bar icon.
pub fn tray_icon(active: bool) -> anyhow::Result<tray_icon::Icon> {
    Ok(tray_icon::Icon::from_rgba(
        render_rgba_sized(TRAY_ICON_SIZE, active),
        TRAY_ICON_SIZE,
        TRAY_ICON_SIZE,
    )?)
}

/// Loads the unified brand icon as an egui texture for the in-app header mark.
pub fn load_brand_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let size = 96usize;
    let rgba = render_rgba_sized(size as u32, true);
    let image = egui::ColorImage::from_rgba_unmultiplied([size, size], &rgba);
    ctx.load_texture("mylink_brand_icon", image, egui::TextureOptions::LINEAR)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to export raw RGBA bitmaps for generating multi-size `.ico` and visual inspection.
    #[test]
    #[ignore = "asset export helper"]
    fn export_icon_assets() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let _ = std::fs::create_dir_all(&dir);
        for &size in &[16u32, 24, 32, 48, 64, 128, 256] {
            let rgba = render_rgba_sized(size, true);
            std::fs::write(dir.join(format!("raw_active_{size}.rgba")), rgba).unwrap();
        }
        let idle = render_rgba_sized(256, false);
        std::fs::write(dir.join("raw_idle_256.rgba"), idle).unwrap();
    }
}
