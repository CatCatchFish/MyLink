#![cfg(windows)]

use mylink_core::{CaptureMode, Disposition, Point};
use mylink_input::{windows::WinHostCapture, HostCapture};
use std::{
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::POINT,
    UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos},
};

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.unwrap();
    p
}

struct Restore(POINT);
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = unsafe { SetCursorPos(self.0.x, self.0.y) };
    }
}

fn await_position(target: Point) {
    let start = Instant::now();
    loop {
        let p = cursor();
        if p.x == target.x.round() as i32 && p.y == target.y.round() as i32 {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "expected {target:?}, got {},{}",
            p.x,
            p.y
        );
        sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "Moves the Windows desktop cursor. Run with the desktop host stopped."]
fn return_to_left_edge() {
    mylink_input::windows::ensure_dpi_awareness();
    let _restore = Restore(cursor());
    let host = WinHostCapture::start(Arc::new(|_| Disposition::Pass)).unwrap();
    let screen = host.displays().unwrap().primary_bounds();
    for i in 1..=12 {
        let edge = Point::new(screen.x, screen.y + screen.h * i as f64 / 13.);
        host.set_mode(CaptureMode::Remote, None).unwrap();
        await_position(screen.center());
        host.set_mode(CaptureMode::Local, Some(edge)).unwrap();
        await_position(edge);
        sleep(Duration::from_millis(30));
        let actual = cursor();
        assert_eq!(
            (actual.x, actual.y),
            (edge.x.round() as i32, edge.y.round() as i32)
        );
    }
}
