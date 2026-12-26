//! MyLink mark. Two open links share one diagonal stroke.

use eframe::egui;

pub const WINDOW_ICON_SIZE: u32 = 128;
pub const TRAY_ICON_SIZE: u32 = 64;

/// Renders a square `size x size` RGBA icon with 4x4 supersampled anti-aliasing.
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

    let edge = sd_squircle(px, py, 0.465, 4.5);
    if edge > aa {
        return [0.; 4];
    }
    let depth = (0.30 * u + 0.85 * v - 0.065).clamp(0., 1.);
    let mut bg = if active {
        lerp3([0.025, 0.80, 0.72], [0.035, 0.18, 0.43], depth)
    } else {
        lerp3([0.42, 0.53, 0.65], [0.10, 0.17, 0.29], depth)
    };
    let light = (1. - hypot(u - 0.15, v - 0.16) * 2.).max(0.);
    bg = blend3(bg, [0.47, 1., 0.91], light * light * 0.42);
    // In the local coordinates the link axis is horizontal.
    let x = 0.8 * px - 0.6 * py;
    let y = 0.6 * px + 0.8 * py;
    let link = (hypot((x.abs() - 0.192).max(0.), y) - 0.133).abs() - 0.043;
    let cap = hypot(x.abs() - 0.066, y.abs() - 0.133) - 0.043;
    let stroke = link.max(0.066 - x.abs()).min(cap);
    let bridge = sd_capsule(x, y, -0.145, 0., 0.145, 0., 0.042);
    let mint = if active {
        [0.53, 1., 0.89]
    } else {
        [0.82, 0.90, 0.99]
    };
    let ink = if x < 0. { mint } else { [1.; 3] };
    bg = blend3(bg, ink, smooth_cov(stroke, aa));
    bg = blend3(bg, [1.; 3], smooth_cov(bridge, aa));
    [bg[0], bg[1], bg[2], smooth_cov(edge, aa)]
}

fn sd_squircle(x: f32, y: f32, r: f32, p: f32) -> f32 {
    let ax = x.abs();
    let ay = y.abs();
    (ax.powf(p) + ay.powf(p)).powf(1.0 / p) - r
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
        use std::io::Cursor;
        let sizes = [16u32, 24, 32, 48, 64, 128, 256];
        let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        let mut pixels = Vec::new();
        for size in sizes {
            let image =
                image::RgbaImage::from_raw(size, size, render_rgba_sized(size, true)).unwrap();
            let mut buf = Cursor::new(Vec::new());
            image.write_to(&mut buf, image::ImageFormat::Png).unwrap();
            let png = buf.into_inner();
            if size == 256 {
                std::fs::write(dir.join("mylink-icon.png"), &png).unwrap();
            }
            ico.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
            ico.extend((png.len() as u32).to_le_bytes());
            ico.extend(((6 + sizes.len() * 16 + pixels.len()) as u32).to_le_bytes());
            pixels.extend(png);
        }
        ico.extend(pixels);
        std::fs::write(dir.join("mylink.ico"), ico).unwrap();
    }
}
