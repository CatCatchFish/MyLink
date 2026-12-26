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
    // Full-size fallback is reserved for small files when the OS has no thumbnail.
    limits.max_alloc = Some(16 * 1024 * 1024);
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
    let rgb = image?.into_rgb8();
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
        let path = Path::new(&path);
        if let Some(img) = shell_thumbnail(path).or_else(|| read_image(path)) {
            return Some(if img.width().max(img.height()) > 480 {
                img.thumbnail(480, 480).into_rgb8()
            } else {
                img.into_rgb8()
            });
        }
    }
    None
}

// Called on the wallpaper worker. Ask Windows for a small encoded image
// instead of allocating a full 4K/8K pixel buffer in the desktop process.
#[cfg(windows)]
fn shell_thumbnail(path: &Path) -> Option<DynamicImage> {
    use windows::core::HSTRING;
    use windows::Storage::{
        FileProperties::{ThumbnailMode, ThumbnailOptions, ThumbnailType},
        StorageFile,
        Streams::DataReader,
    };
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: paired with successful initialization on this worker.
            unsafe { RoUninitialize() };
        }
    }
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    // SAFETY: this dedicated std::thread has no existing apartment.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ok()?;
    let _apartment = Apartment;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))
        .ok()?
        .get()
        .ok()?;
    let thumb = file
        .GetThumbnailAsync(
            ThumbnailMode::PicturesView,
            480,
            ThumbnailOptions::ResizeThumbnail,
        )
        .ok()?
        .get()
        .ok()?;
    let len = thumb.Size().ok()?;
    if thumb.Type().ok()? != ThumbnailType::Image || !(1..=2_097_152).contains(&len) {
        return None;
    }
    let stream = thumb.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    if reader.LoadAsync(len as u32).ok()?.get().ok()? != len as u32 {
        return None;
    }
    let mut bytes = vec![0; len as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    let mut decoder = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(6 * 1024 * 1024);
    decoder.limits(limits);
    decoder.decode().ok()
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
    Some(reader.decode().ok()?.into_rgb8())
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
