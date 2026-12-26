//! Bidirectional clipboard synchronization (UTF-8 text & PNG images)
//! with revision-aware polling, chunked streaming, and dual anti-echo protection.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, ImageFormat};
use mylink_protocol::{
    WireMessage, CLIPBOARD_CHUNK_BYTES, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

/// Shared clipboard synchronization state for a single live connection.
pub struct ClipboardSync {
    last_hash: Arc<Mutex<Option<[u8; 32]>>>,
    ignored_revision: Arc<Mutex<Option<u64>>>,
    incoming: Mutex<Option<IncomingImage>>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

enum LocalPayload {
    Text { hash: [u8; 32], text: String },
    Image { hash: [u8; 32], png: Vec<u8> },
}

struct IncomingImage {
    transfer_id: u64,
    total_bytes: usize,
    expected_sha256: [u8; 32],
    data: Vec<u8>,
}

impl ClipboardSync {
    /// Starts a lightweight, revision-aware clipboard watcher (400 ms poll) that streams
    /// local UTF-8 text and PNG image copies into `outgoing`.
    pub fn start(enabled: Arc<AtomicBool>, outgoing: mpsc::Sender<WireMessage>) -> Self {
        let initially_enabled = enabled.load(Ordering::Acquire);
        let initial_revision = clipboard_revision();
        let initial_hash = if initially_enabled {
            let mut cb = arboard::Clipboard::new().ok();
            snapshot_local_hash(cb.as_mut())
        } else {
            None
        };

        let last_hash = Arc::new(Mutex::new(initial_hash));
        let ignored_revision = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));

        let hash_bg = last_hash.clone();
        let ignored_bg = ignored_revision.clone();
        let enabled_bg = enabled.clone();
        let stop_bg = stop.clone();

        let _ = std::thread::Builder::new()
            .name("mylink-clipboard".into())
            .spawn(move || {
                let mut cb: Option<arboard::Clipboard> = None;
                let mut was_enabled = initially_enabled;
                let mut last_revision = if initially_enabled {
                    initial_revision
                } else {
                    None
                };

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

                    // Sample before reading so changes during a slow read trigger a follow-up pass.
                    let revision = clipboard_revision();
                    if let Some(rev) = revision {
                        if last_revision == Some(rev) {
                            continue;
                        }
                        if *ignored_bg.lock().unwrap_or_else(|e| e.into_inner()) == Some(rev) {
                            last_revision = Some(rev);
                            continue;
                        }
                    }

                    if cb.is_none() {
                        cb = arboard::Clipboard::new().ok();
                    }

                    if !was_enabled {
                        // Snapshot on re-enable without forwarding items copied while disabled.
                        was_enabled = true;
                        last_revision = revision;
                        let snap = snapshot_local_hash(cb.as_mut());
                        *hash_bg.lock().unwrap_or_else(|e| e.into_inner()) = snap;
                        continue;
                    }

                    let payload = read_local_payload(cb.as_mut());
                    if revision.is_some() {
                        last_revision = revision;
                    }
                    let Some(payload) = payload else {
                        continue;
                    };

                    let h = payload.hash();
                    let changed = {
                        let mut guard = hash_bg.lock().unwrap_or_else(|e| e.into_inner());
                        if *guard == Some(h) {
                            false
                        } else {
                            *guard = Some(h);
                            true
                        }
                    };
                    if !changed {
                        continue;
                    }

                    if !stream_local_payload(payload, &outgoing, &stop_bg, &enabled_bg) {
                        break;
                    }
                }
            });

        Self {
            last_hash,
            ignored_revision,
            incoming: Mutex::new(None),
            enabled,
            stop,
        }
    }

    /// Handles any incoming clipboard protocol frame (text or chunked PNG image).
    pub fn handle_remote(&self, msg: WireMessage) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        match msg {
            WireMessage::ClipboardText { text } => self.apply_remote_text(text),
            WireMessage::ClipboardImageStart {
                transfer_id,
                total_bytes,
                sha256,
            } => {
                let total = total_bytes as usize;
                if total == 0 || total > MAX_CLIPBOARD_IMAGE_BYTES {
                    return;
                }
                let mut guard = self.incoming.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(IncomingImage {
                    transfer_id,
                    total_bytes: total,
                    expected_sha256: sha256,
                    data: Vec::with_capacity(total.min(512 * 1024)),
                });
            }
            WireMessage::ClipboardChunk { transfer_id, data } => {
                if data.len() > CLIPBOARD_CHUNK_BYTES {
                    return;
                }
                let mut guard = self.incoming.lock().unwrap_or_else(|e| e.into_inner());
                let mut overflow = false;
                if let Some(active) = guard.as_mut() {
                    if active.transfer_id == transfer_id {
                        if active.data.len().saturating_add(data.len()) <= active.total_bytes {
                            active.data.extend_from_slice(&data);
                        } else {
                            overflow = true;
                        }
                    }
                }
                if overflow {
                    *guard = None;
                }
            }
            WireMessage::ClipboardFinish { transfer_id } => {
                let finished = {
                    let mut guard = self.incoming.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.as_ref().is_some_and(|a| a.transfer_id == transfer_id) {
                        guard.take()
                    } else {
                        None
                    }
                };
                if let Some(img) = finished {
                    self.apply_remote_image(img);
                }
            }
            _ => {}
        }
    }

    /// Applies clipboard text received from the remote peer, updating `last_hash`
    /// and `ignored_revision` so the local watcher never echoes it back.
    pub fn apply_remote_text(&self, text: String) {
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
        let ignored = self.ignored_revision.clone();
        let _ = std::thread::Builder::new()
            .name("mylink-clip-set".into())
            .spawn(move || {
                for attempt in 0..3 {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        if cb.set_text(text.clone()).is_ok() {
                            record_ignored_revision(&ignored);
                            break;
                        }
                    }
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            });
    }

    fn apply_remote_image(&self, incoming: IncomingImage) {
        if incoming.data.len() != incoming.total_bytes {
            return;
        }
        let actual: [u8; 32] = Sha256::digest(&incoming.data).into();
        if actual != incoming.expected_sha256 {
            return;
        }
        let last_hash = self.last_hash.clone();
        let ignored = self.ignored_revision.clone();
        let data = incoming.data;
        let _ = std::thread::Builder::new()
            .name("mylink-clip-img".into())
            .spawn(move || {
                let Ok(img) = image::load_from_memory_with_format(&data, ImageFormat::Png) else {
                    return;
                };
                let rgba = img.to_rgba8();
                let (w, h) = (rgba.width() as usize, rgba.height() as usize);
                let raw = rgba.into_raw();
                let img_hash = hash_rgba(w, h, &raw);
                *last_hash.lock().unwrap_or_else(|e| e.into_inner()) = Some(img_hash);

                for attempt in 0..3 {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let img_data = arboard::ImageData {
                            width: w,
                            height: h,
                            bytes: Cow::Borrowed(&raw),
                        };
                        if cb.set_image(img_data).is_ok() {
                            record_ignored_revision(&ignored);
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

impl LocalPayload {
    fn hash(&self) -> [u8; 32] {
        match self {
            Self::Text { hash, .. } | Self::Image { hash, .. } => *hash,
        }
    }
}

fn record_ignored_revision(slot: &Arc<Mutex<Option<u64>>>) {
    if let Some(rev) = clipboard_revision() {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(rev);
    }
}

fn snapshot_local_hash(cb: Option<&mut arboard::Clipboard>) -> Option<[u8; 32]> {
    let board = cb?;
    if let Ok(text) = board.get_text() {
        if !text.is_empty() && text.len() <= MAX_CLIPBOARD_TEXT_BYTES {
            return Some(hash_text(&text));
        }
    }
    if let Ok(img) = board.get_image() {
        if !img.bytes.is_empty() && img.width > 0 && img.height > 0 {
            return Some(hash_rgba(img.width, img.height, &img.bytes));
        }
    }
    None
}

/// Reads local clipboard content: Image -> Text (checked in this order so copied images
/// that also carry an HTML/URL alt-text still sync as the actual image).
fn read_local_payload(cb: Option<&mut arboard::Clipboard>) -> Option<LocalPayload> {
    let board = cb?;
    if let Ok(img) = board.get_image() {
        if !img.bytes.is_empty() && img.width > 0 && img.height > 0 {
            let hash = hash_rgba(img.width, img.height, &img.bytes);
            if let Some(png) = encode_rgba_png(img.width, img.height, &img.bytes) {
                if png.len() <= MAX_CLIPBOARD_IMAGE_BYTES {
                    return Some(LocalPayload::Image { hash, png });
                }
            }
            return None;
        }
    }

    let text = board.get_text().ok()?;
    if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return None;
    }
    Some(LocalPayload::Text {
        hash: hash_text(&text),
        text,
    })
}

fn stream_local_payload(
    payload: LocalPayload,
    outgoing: &mpsc::Sender<WireMessage>,
    stop: &AtomicBool,
    enabled: &AtomicBool,
) -> bool {
    match payload {
        LocalPayload::Text { text, .. } => outgoing
            .blocking_send(WireMessage::ClipboardText { text })
            .is_ok(),
        LocalPayload::Image { png, .. } => {
            let transfer_id = NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed);
            let sha256: [u8; 32] = Sha256::digest(&png).into();
            if outgoing
                .blocking_send(WireMessage::ClipboardImageStart {
                    transfer_id,
                    total_bytes: png.len() as u32,
                    sha256,
                })
                .is_err()
            {
                return false;
            }
            for chunk in png.chunks(CLIPBOARD_CHUNK_BYTES) {
                if stop.load(Ordering::Acquire) || !enabled.load(Ordering::Acquire) {
                    return true;
                }
                if outgoing
                    .blocking_send(WireMessage::ClipboardChunk {
                        transfer_id,
                        data: chunk.to_vec(),
                    })
                    .is_err()
                {
                    return false;
                }
            }
            outgoing
                .blocking_send(WireMessage::ClipboardFinish { transfer_id })
                .is_ok()
        }
    }
}

fn encode_rgba_png(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    let expected = width.checked_mul(height)?.checked_mul(4)?;
    if rgba.len() != expected || width > u32::MAX as usize || height > u32::MAX as usize {
        return None;
    }
    let mut out = Vec::new();
    let enc = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub);
    enc.write_image(rgba, width as u32, height as u32, ExtendedColorType::Rgba8)
        .ok()?;
    Some(out)
}

fn hash_text(text: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"text:");
    h.update(text.as_bytes());
    h.finalize().into()
}

fn hash_rgba(width: usize, height: usize, rgba: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"img:");
    h.update((width as u64).to_be_bytes());
    h.update((height as u64).to_be_bytes());
    h.update(rgba);
    h.finalize().into()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_rgba_png_roundtrip() {
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
        ];
        let png = encode_rgba_png(2, 2, &rgba).expect("png encode");
        let decoded = image::load_from_memory_with_format(&png, ImageFormat::Png)
            .expect("png decode")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.as_raw(), &rgba);
    }

    #[test]
    fn streams_large_png_in_bounded_chunks() {
        let png = vec![0x42u8; CLIPBOARD_CHUNK_BYTES * 2 + 512];
        let hash = [0x11u8; 32];
        let (tx, mut rx) = mpsc::channel(16);
        let stop = AtomicBool::new(false);
        let enabled = AtomicBool::new(true);
        assert!(stream_local_payload(
            LocalPayload::Image {
                hash,
                png: png.clone(),
            },
            &tx,
            &stop,
            &enabled,
        ));
        drop(tx);

        let mut frames = Vec::new();
        while let Ok(m) = rx.try_recv() {
            frames.push(m);
        }
        assert_eq!(frames.len(), 5); // Start + 3 Chunks + Finish
        assert!(matches!(frames[0], WireMessage::ClipboardImageStart { total_bytes, .. } if total_bytes as usize == png.len()));
        assert!(matches!(frames[1], WireMessage::ClipboardChunk { ref data, .. } if data.len() == CLIPBOARD_CHUNK_BYTES));
        assert!(matches!(frames[2], WireMessage::ClipboardChunk { ref data, .. } if data.len() == CLIPBOARD_CHUNK_BYTES));
        assert!(matches!(frames[3], WireMessage::ClipboardChunk { ref data, .. } if data.len() == 512));
        assert!(matches!(frames[4], WireMessage::ClipboardFinish { .. }));
    }
}
