//! Shared session, input queue, and macOS motion interpolation building blocks
//! reused by both the CLI (`mylink`) and the desktop app (`mylink-app`).

#[cfg(any(target_os = "macos", test))]
pub mod motion;
pub mod queue;
pub mod session;

pub use queue::InputQueue;
