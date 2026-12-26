//! Bidirectional UTF-8 clipboard synchronization with SHA-256 anti-echo tracking.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mylink_protocol::{WireMessage, MAX_CLIPBOARD_TEXT_BYTES};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

/// Shared clipboard synchronization state for a single live connection.
pub struct ClipboardSync {
    last_hash: Arc<Mutex<Option<[u8; 32]>>>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl ClipboardSync {
    /// Starts a lightweight clipboard watcher (400 ms poll) that pushes local UTF-8
    /// clipboard changes into `outgoing`. Returns a handle that also applies remote
    /// clipboard updates without echoing them back.
    pub fn start(
        enabled: Arc<AtomicBool>,
        outgoing: mpsc::Sender<WireMessage>,
    ) -> Self {
        let initially_enabled = enabled.load(Ordering::Acquire);
        let initial_hash = if initially_enabled {
            read_local_text().map(|t| hash_text(&t))
        } else {
            None
        };
        let last_hash = Arc::new(Mutex::new(initial_hash));
        let stop = Arc::new(AtomicBool::new(false));

        let hash_bg = last_hash.clone();
        let enabled_bg = enabled.clone();
        let stop_bg = stop.clone();

        let _ = std::thread::Builder::new()
            .name("mylink-clipboard".into())
            .spawn(move || {
                let mut cb = None;
                let mut was_enabled = initially_enabled;
                let mut last_revision = None;
                while !stop_bg.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(400));
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let now_enabled = enabled_bg.load(Ordering::Acquire);
                    if !now_enabled {
                        was_enabled = false;
                        last_revision = None;
                        cb = None;
                        continue;
                    }
                    // Sample before reading so changes during the read get a second pass.
                    let revision = clipboard_revision();
                    if revision.is_some() && last_revision == revision {
                        continue;
                    }
                    if cb.is_none() {
                        cb = arboard::Clipboard::new().ok();
                    }
                    let Some(board) = cb.as_mut() else {
                        continue;
                    };
                    let text = board.get_text();
                    if text.is_ok() || matches!(text, Err(arboard::Error::ContentNotAvailable)) {
                        last_revision = revision;
                    }
                    if !was_enabled {
                        // Snapshot on re-enable without forwarding copies made while disabled.
                        was_enabled = true;
                        let snap_hash = text.ok()
                            .filter(|t| !t.is_empty() && t.len() <= MAX_CLIPBOARD_TEXT_BYTES)
                            .map(|t| hash_text(&t));
                        *hash_bg.lock().unwrap_or_else(|e| e.into_inner()) = snap_hash;
                        continue;
                    }
                    let Ok(text) = text else {
                        continue;
                    };
                    if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
                        continue;
                    }
                    let h = hash_text(&text);
                    let changed = {
                        let mut guard = hash_bg.lock().unwrap_or_else(|e| e.into_inner());
                        if *guard == Some(h) {
                            false
                        } else {
                            *guard = Some(h);
                            true
                        }
                    };
                    if changed && outgoing.blocking_send(WireMessage::ClipboardText { text }).is_err()
                    {
                        break;
                    }
                }
            });

        Self {
            last_hash,
            enabled,
            stop,
        }
    }

    /// Applies clipboard text received from the remote peer, updating `last_hash`
    /// beforehand so the local watcher never echoes it back.
    pub fn apply_remote(&self, text: String) {
        if !self.enabled.load(Ordering::Acquire)
            || text.is_empty()
            || text.len() > MAX_CLIPBOARD_TEXT_BYTES
        {
            return;
        }
        let h = hash_text(&text);
        {
            let mut guard = self.last_hash.lock().unwrap_or_else(|e| e.into_inner());
            if *guard == Some(h) {
                return;
            }
            *guard = Some(h);
        }
        let _ = std::thread::Builder::new()
            .name("mylink-clip-set".into())
            .spawn(move || {
                for attempt in 0..3 {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        if cb.set_text(text.clone()).is_ok() {
                            break;
                        }
                    }
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            });
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_local_text() -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let text = cb.get_text().ok()?;
    if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        None
    } else {
        Some(text)
    }
}

fn hash_text(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

// No revision information means fall back to the content hash on every poll.
#[cfg(windows)]
fn clipboard_revision() -> Option<u64> {
    // SAFETY: no pointer arguments, zero indicates unavailable clipboard access.
    let n = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    (n != 0).then_some(u64::from(n))
}

#[cfg(target_os = "macos")]
fn clipboard_revision() -> Option<u64> {
    objc2::rc::autoreleasepool(|_| {
        let n = objc2_app_kit::NSPasteboard::generalPasteboard().changeCount();
        u64::try_from(n).ok()
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn clipboard_revision() -> Option<u64> {
    None
}
