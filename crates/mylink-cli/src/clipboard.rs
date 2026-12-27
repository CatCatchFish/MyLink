//! Bidirectional clipboard synchronization (UTF-8 text & PNG images)
//! with revision-aware polling, native Windows/macOS image format support,
//! single image-file fallback, chunked streaming, and dual anti-echo protection.

use std::borrow::Cow;
use std::path::Path;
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

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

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
    /// Starts a lightweight, revision-aware clipboard watcher (300 ms poll) that streams
    /// local UTF-8 text and PNG image copies into `outgoing`.
    pub fn start(enabled: Arc<AtomicBool>, outgoing: mpsc::Sender<WireMessage>) -> Self {
        let initially_enabled = enabled.load(Ordering::Acquire);
        // Never read/encode the current clipboard on the TLS session task.
        // A revision is enough to skip the pre-connection clipboard entirely.
        let last_hash = Arc::new(Mutex::new(None));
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
                let mut last_revision = initially_enabled.then(clipboard_revision).flatten();
                if initially_enabled && last_revision.is_none() {
                    cb = arboard::Clipboard::new().ok();
                    let snapshot = snapshot_local_hash(cb.as_mut());
                    // An inbound copy may already have updated the anti-echo hash.
                    let mut hash = hash_bg.lock().unwrap_or_else(|e| e.into_inner());
                    if hash.is_none() {
                        *hash = snapshot;
                    }
                }

                while !stop_bg.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(300));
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
            tracing::warn!(
                "Clipboard image size mismatch: got {} expected {}",
                incoming.data.len(),
                incoming.total_bytes
            );
            return;
        }
        let actual: [u8; 32] = Sha256::digest(&incoming.data).into();
        if actual != incoming.expected_sha256 {
            tracing::warn!("Clipboard image SHA-256 verification failed");
            return;
        }
        let last_hash = self.last_hash.clone();
        let ignored = self.ignored_revision.clone();
        let data = incoming.data;
        let _ = std::thread::Builder::new()
            .name("mylink-clip-img".into())
            .spawn(move || {
                write_remote_png(&data, &last_hash, &ignored);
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

#[cfg(target_os = "macos")]
fn write_remote_png(
    data: &[u8],
    last_hash: &Arc<Mutex<Option<[u8; 32]>>>,
    ignored: &Arc<Mutex<Option<u64>>>,
) {
    // Write native `public.png` directly so every macOS app (WeChat, Notes, Preview,
    // Chrome, Finder, Slack, etc.) can paste immediately without RGBA/TIFF re-encoding.
    *last_hash.lock().unwrap_or_else(|e| e.into_inner()) = Some(hash_png(data));
    let wrote_native = objc2::rc::autoreleasepool(|_| {
        let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
        pb.clearContents();
        let ns_data = objc2_foundation::NSData::with_bytes(data);
        // SAFETY: `NSPasteboardTypePNG` is an immutable AppKit string constant.
        let png_type = unsafe { objc2_app_kit::NSPasteboardTypePNG };
        pb.setData_forType(Some(&ns_data), png_type)
    });
    if wrote_native {
        record_ignored_revision(ignored);
        return;
    }

    tracing::warn!("macOS NSPasteboardTypePNG write failed; falling back to arboard");
    write_remote_png_via_arboard(data, last_hash, ignored);
}

#[cfg(not(target_os = "macos"))]
fn write_remote_png(
    data: &[u8],
    last_hash: &Arc<Mutex<Option<[u8; 32]>>>,
    ignored: &Arc<Mutex<Option<u64>>>,
) {
    write_remote_png_via_arboard(data, last_hash, ignored);
}

fn write_remote_png_via_arboard(
    data: &[u8],
    last_hash: &Arc<Mutex<Option<[u8; 32]>>>,
    ignored: &Arc<Mutex<Option<u64>>>,
) {
    let img = match image::load_from_memory_with_format(data, ImageFormat::Png) {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!("Failed to decode incoming clipboard PNG: {e}");
            return;
        }
    };
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    let raw = rgba.into_raw();
    *last_hash.lock().unwrap_or_else(|e| e.into_inner()) = Some(hash_rgba(w, h, &raw));

    for attempt in 0..3 {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            let img_data = arboard::ImageData {
                width: w,
                height: h,
                bytes: Cow::Borrowed(&raw),
            };
            if cb.set_image(img_data).is_ok() {
                record_ignored_revision(ignored);
                return;
            }
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    tracing::warn!("Failed to write incoming image to local clipboard after 3 attempts");
}

fn snapshot_local_hash(cb: Option<&mut arboard::Clipboard>) -> Option<[u8; 32]> {
    read_local_payload(cb).map(|p| p.hash())
}

/// Reads local clipboard content in priority order:
/// 1. Native PNG bytes (`PNG` / `image/png` on Windows, `NSPasteboardTypePNG` on macOS)
/// 2. Bitmap image via `arboard` (or Win32 `CF_DIB` fallback for Snipaste / Qt apps)
/// 3. Single copied image file (`.png` / `.jpg` / `.jpeg` / `.bmp`) via `file_list`
/// 4. UTF-8 text
fn read_local_payload(cb: Option<&mut arboard::Clipboard>) -> Option<LocalPayload> {
    if let Some(png) = read_native_png() {
        let hash = hash_png(&png);
        return Some(LocalPayload::Image { hash, png });
    }

    if let Some(board) = cb {
        if let Ok(img) = board.get_image() {
            if !img.bytes.is_empty() && img.width > 0 && img.height > 0 {
                let mut raw = img.bytes.into_owned();
                fix_all_zero_alpha(&mut raw);
                let hash = hash_rgba(img.width, img.height, &raw);
                if let Some(png) = encode_rgba_png(img.width, img.height, &raw) {
                    if png.len() <= MAX_CLIPBOARD_IMAGE_BYTES {
                        return Some(LocalPayload::Image { hash, png });
                    }
                }
            }
        }

        #[cfg(windows)]
        if let Some((w, h, mut raw)) = read_windows_cf_dib() {
            fix_all_zero_alpha(&mut raw);
            let hash = hash_rgba(w, h, &raw);
            if let Some(png) = encode_rgba_png(w, h, &raw) {
                if png.len() <= MAX_CLIPBOARD_IMAGE_BYTES {
                    return Some(LocalPayload::Image { hash, png });
                }
            }
        }

        if let Ok(files) = board.get().file_list() {
            if let Some(payload) = read_single_image_file(&files) {
                return Some(payload);
            }
        }

        if let Ok(text) = board.get_text() {
            if !text.is_empty() && text.len() <= MAX_CLIPBOARD_TEXT_BYTES {
                return Some(LocalPayload::Text {
                    hash: hash_text(&text),
                    text,
                });
            }
        }
    }

    None
}

fn is_valid_png_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= PNG_SIGNATURE.len()
        && bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        && &bytes[..PNG_SIGNATURE.len()] == PNG_SIGNATURE
}

/// Some Windows apps (including Qt5/Snipaste 32-bit `CF_DIB` RGBX captures) leave every
/// pixel's alpha byte as 0. Normalize fully-transparent bitmaps to opaque so screenshots
/// never turn invisible on macOS.
fn fix_all_zero_alpha(rgba: &mut [u8]) {
    if rgba.len() >= 4
        && rgba.len() % 4 == 0
        && rgba.iter().skip(3).step_by(4).all(|&a| a == 0)
    {
        for a in rgba.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
}

fn read_single_image_file(files: &[std::path::PathBuf]) -> Option<LocalPayload> {
    if files.len() != 1 {
        return None;
    }
    let path = &files[0];
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    let format = match ext.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "bmp" => ImageFormat::Bmp,
        _ => return None,
    };

    load_image_file_as_png(path, format)
}

fn load_image_file_as_png(path: &Path, format: ImageFormat) -> Option<LocalPayload> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CLIPBOARD_IMAGE_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if format == ImageFormat::Png && is_valid_png_bytes(&bytes) {
        let hash = hash_png(&bytes);
        return Some(LocalPayload::Image { hash, png: bytes });
    }
    let img = image::load_from_memory_with_format(&bytes, format)
        .or_else(|_| image::load_from_memory(&bytes))
        .ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    let raw = rgba.into_raw();
    let png = encode_rgba_png(w, h, &raw)?;
    if png.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return None;
    }
    let hash = hash_png(&png);
    Some(LocalPayload::Image { hash, png })
}

#[cfg(windows)]
fn read_native_png() -> Option<Vec<u8>> {
    // Check common Windows PNG clipboard format names used by Snipaste/Qt, Chromium, Office, etc.
    const FORMATS: [&[u16]; 2] = [
        &[b'P' as u16, b'N' as u16, b'G' as u16, 0],
        &[
            b'i' as u16,
            b'm' as u16,
            b'a' as u16,
            b'g' as u16,
            b'e' as u16,
            b'/' as u16,
            b'p' as u16,
            b'n' as u16,
            b'g' as u16,
            0,
        ],
    ];

    use windows_sys::Win32::System::DataExchange::{
        IsClipboardFormatAvailable, RegisterClipboardFormatW,
    };

    let _guard = WinClipboardGuard::open()?;
    for name in FORMATS {
        // SAFETY: `name` is a valid NUL-terminated UTF-16 string.
        let fmt = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
        if fmt != 0 && unsafe { IsClipboardFormatAvailable(fmt) } != 0 {
            if let Some(bytes) = read_win_clipboard_format_bytes(fmt) {
                if is_valid_png_bytes(&bytes) {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

#[cfg(windows)]
fn read_windows_cf_dib() -> Option<(usize, usize, Vec<u8>)> {
    use image::codecs::bmp::BmpDecoder;
    use image::{DynamicImage, ImageDecoder};
    use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;
    use windows_sys::Win32::System::Ole::CF_DIB;

    let _guard = WinClipboardGuard::open()?;
    if unsafe { IsClipboardFormatAvailable(CF_DIB as u32) } == 0 {
        return None;
    }
    let bytes = read_win_clipboard_format_bytes(CF_DIB as u32)?;
    let decoder = BmpDecoder::new_without_file_header(std::io::Cursor::new(&bytes)).ok()?;
    let (w, h) = decoder.dimensions();
    let rgba = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    Some((w as usize, h as usize, rgba.into_raw()))
}

#[cfg(windows)]
struct WinClipboardGuard;

#[cfg(windows)]
impl WinClipboardGuard {
    fn open() -> Option<Self> {
        use windows_sys::Win32::System::DataExchange::OpenClipboard;
        for attempt in 0..5 {
            // SAFETY: null HWND associates the open clipboard with the current task.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Self);
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        None
    }
}

#[cfg(windows)]
impl Drop for WinClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: Only constructed after `OpenClipboard` succeeded.
        unsafe {
            windows_sys::Win32::System::DataExchange::CloseClipboard();
        }
    }
}

#[cfg(windows)]
fn read_win_clipboard_format_bytes(format: u32) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::DataExchange::GetClipboardData;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    // SAFETY: Caller holds `WinClipboardGuard`. `GetClipboardData` returns an HGLOBAL
    // owned by the system; we copy out its contents while locked and immediately unlock.
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        if size == 0 || size > MAX_CLIPBOARD_IMAGE_BYTES * 4 {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u8>();
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, size);
        let out = slice.to_vec();
        let _ = GlobalUnlock(handle);
        Some(out)
    }
}

#[cfg(target_os = "macos")]
fn read_native_png() -> Option<Vec<u8>> {
    objc2::rc::autoreleasepool(|_| {
        let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
        // SAFETY: `NSPasteboardTypePNG` is an immutable AppKit string constant.
        let png_type = unsafe { objc2_app_kit::NSPasteboardTypePNG };
        let data = pb.dataForType(png_type)?;
        let bytes = data.to_vec();
        is_valid_png_bytes(&bytes).then_some(bytes)
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_native_png() -> Option<Vec<u8>> {
    None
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

fn hash_png(png: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"png:");
    h.update(png);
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
    fn fixes_all_zero_alpha_rgbx_bitmaps_only() {
        let mut rgbx = vec![10, 20, 30, 0, 40, 50, 60, 0];
        fix_all_zero_alpha(&mut rgbx);
        assert_eq!(rgbx, vec![10, 20, 30, 255, 40, 50, 60, 255]);

        let mut real_alpha = vec![10, 20, 30, 0, 40, 50, 60, 128];
        fix_all_zero_alpha(&mut real_alpha);
        assert_eq!(real_alpha, vec![10, 20, 30, 0, 40, 50, 60, 128]);
    }

    #[test]
    fn loads_single_jpg_file_as_valid_png_payload() {
        let tmp = std::env::temp_dir().join(format!(
            "mylink-clip-test-{}.jpg",
            std::process::id()
        ));
        let img = image::RgbImage::from_pixel(4, 3, image::Rgb([120, 60, 200]));
        img.save_with_format(&tmp, ImageFormat::Jpeg)
            .expect("save temp jpg");

        let payload = read_single_image_file(std::slice::from_ref(&tmp))
            .expect("single jpg should convert to png");
        let _ = std::fs::remove_file(&tmp);

        match payload {
            LocalPayload::Image { png, .. } => {
                assert!(is_valid_png_bytes(&png));
                let decoded = image::load_from_memory_with_format(&png, ImageFormat::Png)
                    .expect("valid png");
                assert_eq!(decoded.width(), 4);
                assert_eq!(decoded.height(), 3);
            }
            LocalPayload::Text { .. } => panic!("expected image payload"),
        }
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
