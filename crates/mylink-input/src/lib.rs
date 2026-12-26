//! Platform-specific input capture (Windows Host) and input injection (macOS Receiver),
//! plus shared USB HID keymap tables.

pub mod keymap;
pub mod locator;

#[cfg(any(windows, test))]
mod park;

#[cfg(any(target_os = "macos", test))]
mod visibility;

#[cfg(windows)]
pub mod windows;

#[cfg(target_os = "macos")]
pub mod macos;

use mylink_core::{CaptureMode, CapturedEvent, DesktopGeometry, Disposition, Point};
use std::sync::Arc;

/// Synchronous callback invoked on the OS capture thread for every input event.
pub type CaptureCallback = Arc<dyn Fn(&CapturedEvent) -> Disposition + Send + Sync>;

/// Windows Host capture handle.
pub trait HostCapture: Send + Sync {
    fn displays(&self) -> anyhow::Result<DesktopGeometry>;
    fn set_mode(&self, mode: CaptureMode, warp_to: Option<Point>) -> anyhow::Result<()>;
    fn stop(&self);
}
