//! Wallpaper files only. Never sample the screen, windows or clipboard.
use image::{DynamicImage, ImageReader, Limits};
use std::path::Path;

fn read_image(path: &Path) -> Option<DynamicImage> {
    if !path.is_file() || path.metadata().ok()?.len() > 64 * 1024 * 1024 {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(10_240);
    limits.max_image_height = Some(10_240);
    limits.max_alloc = Some(160 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

#[cfg(target_os = "macos")]
pub fn primary_path() -> Option<std::path::PathBuf> {
    use objc2_app_kit::{NSScreen, NSWorkspace};
    let screen = NSScreen::screens(objc2::MainThreadMarker::new()?).firstObject()?;
    let url = NSWorkspace::sharedWorkspace().desktopImageURLForScreen(&screen)?;
    if !url.isFileURL() {
        return None;
    }
    Some(url.path()?.to_string().into())
}

#[cfg(target_os = "macos")]
pub fn thumbnail(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::DirBuilderExt;
    // Let ImageIO handle HEIC and orientation. Re-encode pixels only to strip
    // source metadata, embedded full-size thumbnails and local file names.
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("mylink-preview-{:032x}", rand::random::<u128>()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let file = dir.join("small.png");
    let result = std::process::Command::new("/usr/bin/sips")
        .args(["-Z", "400", "-s", "format", "png"])
        .arg(path)
        .arg("--out")
        .arg(&file)
        .output();
    let image = result
        .ok()
        .filter(|r| r.status.success())
        .and_then(|_| read_image(&file));
    let _ = std::fs::remove_file(file);
    let _ = std::fs::remove_dir(dir);
    let rgb = image?.to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 76)
        .encode_image(&rgb)
        .ok()?;
    (jpeg.len() <= mylink_protocol::MAX_WALLPAPER_BYTES).then_some(jpeg)
}

#[cfg(windows)]
pub fn windows_preview() -> Option<image::RgbImage> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETDESKWALLPAPER,
    };
    let mut buf = [0u16; 32768];
    // SAFETY: SPI_GETDESKWALLPAPER accepts a writable buffer of uiParam WCHARs.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            buf.as_mut_ptr().cast(),
            0,
        )
    };
    if ok != 0 {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let path = std::ffi::OsString::from_wide(&buf[..n]);
        if let Some(img) = read_image(Path::new(&path)) {
            return Some(img.thumbnail(480, 480).to_rgb8());
        }
    }
    None
}

#[cfg(any(windows, test))]
pub fn decode_preview(bytes: &[u8]) -> Option<image::RgbImage> {
    if bytes.len() > mylink_protocol::MAX_WALLPAPER_BYTES {
        return None;
    }
    let mut reader =
        ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg);
    let mut limits = Limits::default();
    limits.max_image_width = Some(400);
    limits.max_image_height = Some(400);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    Some(reader.decode().ok()?.to_rgb8())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn preview_is_bounded_and_decodable() {
    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mylink-icon.png");
    let bytes = thumbnail(&input).unwrap();
    let img = decode_preview(&bytes).unwrap();
    assert!(img.width() <= 400 && img.height() <= 400);
    assert!(decode_preview(&vec![0; 65537]).is_none());
    assert!(decode_preview(b"not a jpeg").is_none());
}
