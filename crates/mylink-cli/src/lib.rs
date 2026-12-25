//! Shared session, input queue, clipboard sync, and macOS motion interpolation
//! reused by both the CLI (`mylink`) and the desktop app (`mylink-app`).

pub mod clipboard;
#[cfg(any(target_os = "macos", test))]
pub mod motion;
pub mod queue;
pub mod session;

pub use clipboard::ClipboardSync;
pub use queue::InputQueue;
