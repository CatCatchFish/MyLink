//! Programmatically rendered 32x32 RGBA icon for window titlebar and system tray / menu bar.

pub const ICON_SIZE: u32 = 32;

/// Generates a crisp 32x32 RGBA icon: rounded teal-blue tile with dual linked screens.
/// `active` highlights the link bar in bright emerald green when connected.
pub fn render_rgba(active: bool) -> Vec<u8> {
    let s = ICON_SIZE as i32;
    let mut rgba = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];

    let set_px = |buf: &mut [u8], x: i32, y: i32, c: [u8; 4]| {
        if x >= 0 && x < s && y >= 0 && y < s {
            let i = ((y * s + x) * 4) as usize;
            buf[i..i + 4].copy_from_slice(&c);
        }
    };

    // Rounded background tile (radius 6)
    let r = 6.0f32;
    for y in 0..s {
        for x in 0..s {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let cx = fx.clamp(r, s as f32 - r);
            let cy = fy.clamp(r, s as f32 - r);
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            if dist <= r + 0.4 {
                let alpha = ((r + 0.4 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                let t = (fx + fy) / (2.0 * s as f32);
                let bg = if active {
                    [
                        (18.0 + t * 14.0) as u8,
                        (115.0 + t * 55.0) as u8,
                        (210.0 - t * 25.0) as u8,
                        alpha,
                    ]
                } else {
                    [
                        (38.0 + t * 18.0) as u8,
                        (52.0 + t * 22.0) as u8,
                        (74.0 + t * 24.0) as u8,
                        alpha,
                    ]
                };
                set_px(&mut rgba, x, y, bg);
            }
        }
    }

    // Left monitor silhouette (Mac)
    let screen_fill = [240, 248, 255, 255];
    let screen_inner = if active {
        [30, 90, 145, 255]
    } else {
        [52, 68, 92, 255]
    };
    for y in 9..21 {
        for x in 4..14 {
            let border = x == 4 || x == 13 || y == 9 || y == 20;
            set_px(&mut rgba, x, y, if border { screen_fill } else { screen_inner });
        }
    }
    for x in 7..11 {
        set_px(&mut rgba, x, 22, screen_fill);
    }

    // Right monitor silhouette (Windows)
    for y in 7..22 {
        for x in 17..28 {
            let border = x == 17 || x == 27 || y == 7 || y == 21;
            set_px(&mut rgba, x, y, if border { screen_fill } else { screen_inner });
        }
    }
    for x in 20..25 {
        set_px(&mut rgba, x, 23, screen_fill);
    }

    // Connecting bridge between the two screens
    let link_color = if active {
        [72, 245, 165, 255]
    } else {
        [160, 180, 205, 255]
    };
    for y in 14..16 {
        for x in 12..20 {
            set_px(&mut rgba, x, y, link_color);
        }
    }

    rgba
}

pub fn egui_icon(active: bool) -> eframe::egui::IconData {
    eframe::egui::IconData {
        rgba: render_rgba(active),
        width: ICON_SIZE,
        height: ICON_SIZE,
    }
}

pub fn tray_icon(active: bool) -> anyhow::Result<tray_icon::Icon> {
    Ok(tray_icon::Icon::from_rgba(
        render_rgba(active),
        ICON_SIZE,
        ICON_SIZE,
    )?)
}
