//! One short-lived layered window. No window, polling or frame timer while idle.
use super::*;
use std::{
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{POINT, SIZE},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::*,
};

pub(crate) const SHOW: u32 = WM_APP + 11;
pub(super) fn show(id: usize) {
    // Defer thread creation until the hook has returned to its message loop.
    unsafe {
        PostMessageW(null_mut(), SHOW, id, 0);
    }
}
pub(crate) fn animate(id: usize) {
    let _ = std::thread::Builder::new()
        .name("mylink-locator".into())
        .spawn(move || unsafe { run(id) });
}

fn draw(buf: &mut [u32], width: i32, scale: f64, index: usize, d: Point, radius: f64, alpha: f64) {
    if alpha <= 0. {
        return;
    }
    let x = width as f64 / 2. + d.x;
    let y = width as f64 / 2. + d.y;
    let r = radius * scale;
    let bound = r + 4. * scale + 1.;
    for row in ((y - bound) as i32).max(0)..((y + bound) as i32).min(width) {
        for col in ((x - bound) as i32).max(0)..((x + bound) as i32).min(width) {
            let dx = col as f64 - x;
            let dy = row as f64 - y;
            let dist = (dx * dx + dy * dy).sqrt() - r;
            let signed = if index < DOTS {
                dist
            } else {
                dist.abs() - 1.6 * scale
            };
            let coverage = (0.5 - signed).clamp(0., 1.);
            let shadow = (1. - signed / (scale * 2.)).clamp(0., 1.) * 0.55;
            let a = alpha * (coverage + shadow * (1. - coverage));
            if a <= 0. {
                continue;
            }
            let rgb = if index == DOTS + 1 {
                [255., 255., 255.]
            } else {
                [7., 228., 201.]
            };
            let pixel = &mut buf[(row * width + col) as usize];
            let channel = |shift: u32, light: f64| -> u32 {
                let previous = ((*pixel >> shift) & 255) as f64;
                (light + previous * (1. - a)).round().min(255.) as u32
            };
            let light = alpha * coverage;
            *pixel = channel(24, 255. * a) << 24
                | channel(16, rgb[0] * light) << 16
                | channel(8, rgb[1] * light) << 8
                | channel(0, rgb[2] * light);
        }
    }
}

// The window, DC and bitmap are owned exclusively by this animation thread.
unsafe fn run(id: usize) {
    let mut point: POINT = zeroed();
    if GetCursorPos(&mut point) == 0 {
        return;
    }
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT,
        windows::core::w!("STATIC").0,
        null(),
        WS_POPUP,
        point.x,
        point.y,
        1,
        1,
        null_mut(),
        null_mut(),
        null_mut(),
        null(),
    );
    if hwnd.is_null() {
        return;
    }
    let scale = (windows::Win32::UI::HiDpi::GetDpiForWindow(windows::Win32::Foundation::HWND(hwnd))
        as f64
        / 96.)
        .clamp(1., 2.5);
    let width = 2 * (164. * scale) as i32;
    let mut info: BITMAPINFO = zeroed();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -width;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    let mut bits = null_mut();
    let dc = CreateCompatibleDC(null_mut());
    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if !dc.is_null() && !bitmap.is_null() && !bits.is_null() {
        let old = SelectObject(dc, bitmap);
        let blend = BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE {
            cx: width,
            cy: width,
        };
        let origin = POINT { x: 0, y: 0 };
        let mut trail = Trail::new(id, Point::new(point.x as f64, point.y as f64));
        let mut msg: MSG = zeroed();
        let mut visible = false;
        loop {
            let frame = Instant::now();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            if GetCursorPos(&mut point) == 0 {
                break;
            }
            let dest = POINT {
                x: point.x - width / 2,
                y: point.y - width / 2,
            };
            let buf = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * width) as usize);
            buf.fill(0);
            if !trail.step(Point::new(point.x as f64, point.y as f64), |i, d, r, a| {
                draw(buf, width, scale, i, d, r, a)
            }) {
                break;
            }
            if UpdateLayeredWindow(
                hwnd,
                null_mut(),
                &dest,
                &size,
                dc,
                &origin,
                0,
                &blend,
                ULW_ALPHA,
            ) == 0
            {
                break;
            }
            if !visible {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                visible = true;
            }
            if let Some(rem) = FRAME.checked_sub(frame.elapsed()) {
                std::thread::sleep(rem);
            }
        }
        SelectObject(dc, old);
    }
    if !bitmap.is_null() {
        DeleteObject(bitmap);
    }
    if !dc.is_null() {
        DeleteDC(dc);
    }
    DestroyWindow(hwnd);
}

#[test]
#[ignore = "shows the native cursor locator on an interactive desktop"]
fn native_locator_lifetime() {
    let start = Instant::now();
    unsafe { run(GENERATION.load(Ordering::Relaxed)) };
    assert!(start.elapsed() >= Duration::from_millis(700));
}
