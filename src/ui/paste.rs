use anyhow::{Context, Result, bail};
use clipboard_rs::{Clipboard, ClipboardContext};
use rand::{
    SeedableRng,
    distr::{Alphanumeric, SampleString},
    rngs::StdRng,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, process::Command};

pub(crate) const CLIPBOARD_HELPER_ARG: &str = "--internal-read-clipboard";
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const HELPER_RESPONSE_PREFIX: &str = "sparrow-clipboard:";

/// Normalize pasted line breaks to `\n`.
///
/// Terminals rewrite line breaks instead of forwarding the clipboard bytes:
/// Windows Terminal replaces every `\n`, `\r\n`, and `\r` with a bare `\r`
/// before sending a paste, while others keep `\r\n` or `\n`. Treating only
/// `\r\n` as a break, or stripping `\r` outright, would join pasted lines.
pub(super) fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum Paste {
    Text(String),
    UnsupportedImage,
}

/// Run before logging/core/terminal initialization. Frame the JSON response because
/// the native clipboard library can also print diagnostics to stdout.
pub(crate) fn run_clipboard_helper() -> ExitCode {
    let result = read_clipboard().map_err(|error| format!("{error:#}"));
    let written = (|| -> Result<()> {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(HELPER_RESPONSE_PREFIX.as_bytes())?;
        serde_json::to_writer(&mut stdout, &result)?;
        writeln!(stdout)?;
        Ok(())
    })();
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Cannot return clipboard contents: {error}");
            ExitCode::FAILURE
        }
    }
}

/// A separate process can be killed even when a native clipboard call never returns.
/// Dropping this future (including on TUI exit) kills the child, not just its waiter.
pub(crate) async fn read() -> Result<Paste> {
    let executable = std::env::current_exe().context("Cannot locate clipboard helper")?;
    let mut command = Command::new(executable);
    command.arg(CLIPBOARD_HELPER_ARG);
    read_command(command, READ_TIMEOUT).await
}

async fn read_command(mut command: Command, limit: Duration) -> Result<Paste> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Cannot start clipboard helper")?;
    let mut stdout = child
        .stdout
        .take()
        .context("Missing clipboard helper stdout")?;
    let mut stderr = child
        .stderr
        .take()
        .context("Missing clipboard helper stderr")?;
    let mut output = Vec::new();
    let mut errors = Vec::new();
    // Drain both pipes while waiting, so large clipboard data or diagnostics cannot
    // deadlock the helper. Keep ownership of child to kill AND reap it on timeout.
    let result = tokio::time::timeout(limit, async {
        let (status, _, _) = tokio::try_join!(
            child.wait(),
            stdout.read_to_end(&mut output),
            stderr.read_to_end(&mut errors),
        )?;
        Ok::<_, std::io::Error>(status)
    })
    .await;
    let status = match result {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            child.kill().await.context("Cannot stop clipboard helper")?;
            return Err(error).context("Cannot read clipboard helper response");
        }
        Err(_) => {
            child
                .kill()
                .await
                .context("Cannot stop timed-out clipboard helper")?;
            bail!(
                "Clipboard read timed out after {:.1} seconds",
                limit.as_secs_f64()
            );
        }
    };
    if !status.success() {
        bail!(
            "Clipboard helper exited with {status}: {}",
            String::from_utf8_lossy(&errors).trim()
        );
    }
    let response = output
        .split(|byte| *byte == b'\n')
        .find_map(|line| line.strip_prefix(HELPER_RESPONSE_PREFIX.as_bytes()))
        .context("Missing clipboard helper response")?;
    let result: std::result::Result<Paste, String> =
        serde_json::from_slice(response).context("Invalid clipboard helper response")?;
    result.map_err(anyhow::Error::msg)
}

/// Preserve encoded clipboard images, including metadata/animation. Windows
/// screenshots may offer only native bitmaps; convert those to PNG as a fallback.
fn read_clipboard() -> Result<Paste> {
    let clipboard = ClipboardContext::new()
        .map_err(anyhow::Error::from_boxed)
        .context("Cannot open the system clipboard")?;
    let formats = clipboard
        .available_formats()
        .map_err(anyhow::Error::from_boxed)
        .context("Cannot list clipboard formats")?;
    // clipboard-rs registers names in get_buffer(), which cannot read predefined
    // CF_DIB/CF_DIBV5 identifiers. Read native formats by their numeric IDs.
    #[cfg(windows)]
    if !formats
        .iter()
        .any(|format| format_extension(format).is_some())
        && let Some(paste) = read_bitmap(&std::env::temp_dir())?
    {
        return Ok(paste);
    }
    contents(
        &formats,
        |format| {
            clipboard
                .get_buffer(format)
                .map_err(anyhow::Error::from_boxed)
        },
        || clipboard.get_text().map_err(anyhow::Error::from_boxed),
        &std::env::temp_dir(),
    )
}

#[cfg(windows)]
fn read_bitmap(directory: &Path) -> Result<Option<Paste>> {
    use clipboard_win::{formats, get_clipboard, is_format_avail};
    for format in [formats::CF_DIBV5, formats::CF_DIB] {
        if is_format_avail(format) {
            let dib: Vec<u8> = get_clipboard(formats::RawData(format))
                .map_err(|error| anyhow::anyhow!("{error}"))
                .context("Cannot read native clipboard bitmap")?;
            return save_dib(&dib, directory).map(Some);
        }
    }
    // Windows normally synthesizes DIB from CF_BITMAP, but keep an explicit
    // GDI bitmap fallback for clipboard owners that expose only a bitmap handle.
    if is_format_avail(formats::CF_BITMAP) {
        let bmp: Vec<u8> = get_clipboard(formats::Bitmap)
            .map_err(|error| anyhow::anyhow!("{error}"))
            .context("Cannot read clipboard bitmap handle")?;
        let image = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp)
            .context("Cannot decode clipboard bitmap")?;
        return save_bitmap(&image, directory).map(Some);
    }
    Ok(None)
}

#[cfg(windows)]
fn save_dib(bytes: &[u8], directory: &Path) -> Result<Paste> {
    // Supply an explicit BMP pixel offset: image's headerless decoder skips
    // twelve extra bytes for V4/V5 bitfields, whose masks are inside the header.
    let u32_at = |offset: usize| -> Result<u32> {
        let field = bytes
            .get(offset..offset + 4)
            .context("Truncated clipboard DIB header")?;
        Ok(u32::from_le_bytes(field.try_into()?))
    };
    let header = u32_at(0)? as usize;
    if !matches!(header, 40 | 52 | 56 | 108 | 124) || bytes.len() < header {
        bail!("Unsupported or truncated clipboard DIB header");
    }
    let bpp = u16::from_le_bytes(bytes[14..16].try_into()?);
    let compression = u32_at(16)?;
    let colors = match u32_at(32)? {
        0 if bpp <= 8 => 1usize << bpp,
        count => count as usize,
    };
    let masks = if header == 40 {
        match compression {
            3 => 12,
            6 => 16,
            _ => 0,
        }
    } else {
        0
    };
    let offset = colors
        .checked_mul(4)
        .and_then(|palette| header.checked_add(masks)?.checked_add(palette))
        .filter(|offset| *offset <= bytes.len())
        .context("Invalid clipboard DIB pixel offset")?;
    let length = u32::try_from(
        bytes
            .len()
            .checked_add(14)
            .context("Clipboard DIB is too large")?,
    )?;
    let mut bmp = Vec::with_capacity(length as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&length.to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&u32::try_from(offset + 14)?.to_le_bytes());
    bmp.extend_from_slice(bytes);
    let image = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp)
        .context("Cannot decode clipboard bitmap pixels")?;
    save_bitmap(&image, directory)
}

#[cfg(windows)]
fn save_bitmap(image: &image::DynamicImage, directory: &Path) -> Result<Paste> {
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .context("Cannot encode clipboard bitmap as PNG")?;
    save_image(png.get_ref(), "png", directory)
        .map(|path| Paste::Text(path.to_string_lossy().into_owned()))
}

fn format_extension(format: &str) -> Option<&'static str> {
    // Linux uses MIME types; macOS advertises pasteboard UTIs; Windows registers format names.
    match format {
        "image/png" | "public.png" | "PNG" | "png" => Some("png"),
        "image/jpeg" | "image/jpg" | "public.jpeg" | "JFIF" | "jfif" | "JPEG" | "jpeg" | "JPG"
        | "jpg" => Some("jpg"),
        "image/gif" | "com.compuserve.gif" | "GIF" | "gif" => Some("gif"),
        "image/webp" | "org.webmproject.webp" | "WEBP" | "webp" => Some("webp"),
        "image/bmp" | "image/x-bmp" | "image/x-ms-bmp" | "com.microsoft.bmp" => Some("bmp"),
        _ => {
            if format.eq_ignore_ascii_case("image/png")
                || format.eq_ignore_ascii_case("public.png")
                || format.eq_ignore_ascii_case("png")
            {
                Some("png")
            } else if format.eq_ignore_ascii_case("image/jpeg")
                || format.eq_ignore_ascii_case("image/jpg")
                || format.eq_ignore_ascii_case("public.jpeg")
                || format.eq_ignore_ascii_case("jfif")
                || format.eq_ignore_ascii_case("jpeg")
                || format.eq_ignore_ascii_case("jpg")
            {
                Some("jpg")
            } else if format.eq_ignore_ascii_case("image/gif")
                || format.eq_ignore_ascii_case("com.compuserve.gif")
                || format.eq_ignore_ascii_case("gif")
            {
                Some("gif")
            } else if format.eq_ignore_ascii_case("image/webp")
                || format.eq_ignore_ascii_case("org.webmproject.webp")
                || format.eq_ignore_ascii_case("webp")
            {
                Some("webp")
            } else if format.eq_ignore_ascii_case("image/bmp")
                || format.eq_ignore_ascii_case("image/x-bmp")
                || format.eq_ignore_ascii_case("image/x-ms-bmp")
                || format.eq_ignore_ascii_case("com.microsoft.bmp")
            {
                Some("bmp")
            } else {
                None
            }
        }
    }
}

fn is_image_format(format: &str) -> bool {
    format
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
        || format_extension(format).is_some()
        || matches!(
            format,
            "public.image"
                | "public.tiff"
                | "public.heic"
                | "public.heics"
                | "public.heif"
                | "public.heifs"
                | "public.avif"
                | "public.jpeg-2000"
                | "public.svg-image"
                | "public.camera-raw-image"
                | "public.xbitmap-image"
                | "com.apple.icns"
                | "com.apple.pict"
                | "com.microsoft.ico"
                | "com.truevision.tga-image"
                | "com.ilm.openexr-image"
                | "com.adobe.photoshop-image"
                | "CF_DIB"
                | "CF_DIBV5"
                | "CF_BITMAP"
                | "CF_TIFF"
                | "CF_ENHMETAFILE"
                | "CF_METAFILEPICT"
                | "DeviceIndependentBitmap"
                | "Bitmap"
                | "DIB"
        )
        || format.eq_ignore_ascii_case("cf_dib")
        || format.eq_ignore_ascii_case("cf_dibv5")
        || format.eq_ignore_ascii_case("cf_bitmap")
        || format.eq_ignore_ascii_case("cf_tiff")
        || format.eq_ignore_ascii_case("cf_enhmetafile")
        || format.eq_ignore_ascii_case("cf_metafilepict")
        || format.eq_ignore_ascii_case("deviceindependentbitmap")
        || format.eq_ignore_ascii_case("bitmap")
        || format.eq_ignore_ascii_case("dib")
}

fn contents(
    formats: &[String],
    buffer: impl FnOnce(&str) -> Result<Vec<u8>>,
    text: impl FnOnce() -> Result<String>,
    directory: &Path,
) -> Result<Paste> {
    if let Some(format) = formats
        .iter()
        .find(|format| format_extension(format).is_some())
    {
        let bytes = buffer(format).context("Cannot read clipboard image")?;
        // Determine the extension from the actual bytes, not a possibly wrong MIME label.
        let extension = infer::get(&bytes).and_then(|kind| format_extension(kind.mime_type()));
        return match extension {
            Some(extension) => Ok(Paste::Text(
                save_image(&bytes, extension, directory)?
                    .to_string_lossy()
                    .into_owned(),
            )),
            None => Ok(Paste::UnsupportedImage),
        };
    }
    if formats.iter().any(|format| is_image_format(format)) {
        return Ok(Paste::UnsupportedImage);
    }
    text()
        .map(Paste::Text)
        .context("Cannot read clipboard text")
}

fn cleanup_failed_image(path: &Path, extension: &str) {
    #[cfg(unix)]
    {
        if let Ok(home) = crate::paths::home() {
            let trash = home.join(".local/share/Trash/files");
            if std::fs::create_dir_all(&trash).is_ok() {
                let destination = trash.join(format!(
                    "sparrow-image-{}.{extension}",
                    uuid::Uuid::new_v4()
                ));
                if std::fs::rename(path, &destination).is_ok() {
                    return;
                }
                // /tmp and home can be on different filesystems.
                if std::process::Command::new("mv")
                    .arg("-n")
                    .arg(path)
                    .arg(&destination)
                    .status()
                    .is_ok_and(|status| status.success())
                {
                    return;
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = extension;
    let _ = std::fs::remove_file(path);
}

fn save_image(bytes: &[u8], extension: &str, directory: &Path) -> Result<PathBuf> {
    let seed = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64;
    let mut random = StdRng::seed_from_u64(seed);
    loop {
        let name = format!(
            "image-{}.{extension}",
            Alphanumeric.sample_string(&mut random, 64)
        );
        let path = directory.join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                let written = file.write_all(bytes);
                drop(file);
                if written.is_err() {
                    cleanup_failed_image(&path, extension);
                }
                written.with_context(|| {
                    format!("Cannot save clipboard image to {}", path.display())
                })?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("Cannot create clipboard image file"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(result: Result<Paste>) -> String {
        match result.unwrap() {
            Paste::Text(text) => text,
            Paste::UnsupportedImage => panic!("unexpected unsupported format"),
        }
    }

    #[test]
    fn pasted_line_endings_normalize_to_newlines_from_every_terminal() {
        for (input, expected) in [
            ("one\ntwo", "one\ntwo"),
            ("one\r\ntwo", "one\ntwo"),
            // Windows Terminal sends a bare carriage return for every break.
            ("one\rtwo", "one\ntwo"),
            ("one\r\ntwo\rthree\nfour", "one\ntwo\nthree\nfour"),
            ("no breaks", "no breaks"),
            ("", ""),
        ] {
            assert_eq!(normalize_newlines(input), expected, "{input:?}");
        }
    }

    #[test]
    fn supported_images_keep_original_bytes_and_format_with_random_names() {
        let directory = tempfile::tempdir().unwrap();
        // Representative encoded headers plus an opaque payload: no decoder or
        // encoder should touch any byte (including metadata and animation data).
        for (format, extension, header) in [
            ("image/png", "png", b"\x89PNG\r\n\x1a\n".as_slice()),
            ("image/jpeg", "jpg", b"\xff\xd8\xff\xdb".as_slice()),
            ("image/gif", "gif", b"GIF89a".as_slice()),
            ("image/webp", "webp", b"RIFF\x24\x00\x00\x00WEBP".as_slice()),
            ("image/bmp", "bmp", b"BM".as_slice()),
        ] {
            let bytes = [header, b"original metadata and image payload"].concat();
            let mut paths = Vec::new();
            for _ in 0..2 {
                let path = PathBuf::from(text(contents(
                    &[format.into()],
                    |requested| {
                        assert_eq!(requested, format);
                        Ok(bytes.clone())
                    },
                    || panic!("image takes priority"),
                    directory.path(),
                )));
                assert_eq!(path.parent(), Some(directory.path()));
                assert_eq!(path.extension().unwrap(), extension);
                let name = path
                    .file_stem()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .strip_prefix("image-")
                    .unwrap();
                assert_eq!(name.len(), 64);
                assert!(name.bytes().all(|byte| byte.is_ascii_alphanumeric()));
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
                }
                paths.push(path);
            }
            assert_ne!(paths[0], paths[1]);
        }
    }

    #[test]
    fn unsupported_images_never_fall_back_to_text_or_create_files() {
        let directory = tempfile::tempdir().unwrap();
        for format in [
            "image/tiff",
            "image/svg+xml",
            "image/avif",
            "public.tiff",
            "public.heic",
            "public.jpeg-2000",
            "com.microsoft.ico",
        ] {
            assert!(matches!(
                contents(
                    &[format.into(), "text/plain".into()],
                    |_| panic!("do not fetch unsupported formats"),
                    || panic!("do not paste alternate text"),
                    directory.path()
                )
                .unwrap(),
                Paste::UnsupportedImage
            ));
        }
        for bytes in [
            b"".as_slice(),
            b"not an image",
            b"II\x2a\x00\x08\x00\x00\x00",
        ] {
            assert!(matches!(
                contents(
                    &["image/png".into()],
                    |_| Ok(bytes.to_vec()),
                    || panic!("do not paste alternate text"),
                    directory.path()
                )
                .unwrap(),
                Paste::UnsupportedImage
            ));
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn macos_uti_formats_and_mislabeled_buffers_keep_actual_encoding() {
        let directory = tempfile::tempdir().unwrap();
        for format in ["public.jpeg", "image/png"] {
            let bytes = b"\xff\xd8\xff\xdboriginal JPEG bytes";
            let path = text(contents(
                &[format.into()],
                |_| Ok(bytes.to_vec()),
                || panic!("image takes priority"),
                directory.path(),
            ));
            assert_eq!(Path::new(&path).extension().unwrap(), "jpg");
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn text_fallback_and_clipboard_or_write_failures() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            text(contents(
                &["text/plain".into()],
                |_| panic!("not an image"),
                || Ok("hello\nworld".into()),
                directory.path()
            )),
            "hello\nworld"
        );
        assert!(
            contents(
                &[],
                |_| panic!("not an image"),
                || Err(anyhow::anyhow!("empty")),
                directory.path()
            )
            .is_err()
        );
        assert!(
            contents(
                &["image/png".into()],
                |_| Err(anyhow::anyhow!("clipboard unavailable")),
                || panic!("do not hide image failures"),
                directory.path()
            )
            .is_err()
        );
        assert!(save_image(b"data", "png", &directory.path().join("missing")).is_err());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn native_bitmap_is_saved_as_png_with_pixels_and_alpha_intact() {
        let directory = tempfile::tempdir().unwrap();
        let pixels =
            image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 128, 255, 64]).unwrap();
        let bitmap = image::DynamicImage::ImageRgba8(pixels.clone());
        let path = text(save_bitmap(&bitmap, directory.path()));
        assert_eq!(Path::new(&path).extension().unwrap(), "png");
        let encoded = std::fs::read(path).unwrap();
        assert!(encoded.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(
            image::load_from_memory(&encoded).unwrap().to_rgba8(),
            pixels
        );
        assert!(save_bitmap(&bitmap, &directory.path().join("missing")).is_err());
        // Exercise the same headerless DIB decoder used for native CF_DIBV5.
        let mut bmp = std::io::Cursor::new(Vec::new());
        bitmap.write_to(&mut bmp, image::ImageFormat::Bmp).unwrap();
        let path = text(save_dib(&bmp.get_ref()[14..], directory.path()));
        assert_eq!(
            image::load_from_memory(&std::fs::read(path).unwrap())
                .unwrap()
                .to_rgba8(),
            pixels
        );
        assert!(save_dib(b"not a DIB", directory.path()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn native_24_bit_dib_decodes_bottom_up_rows_and_padding() {
        let directory = tempfile::tempdir().unwrap();
        // BITMAPINFOHEADER: width=1, height=2, planes=1, bpp=24, BI_RGB.
        // Each three-byte BGR row has one padding byte; bottom row comes first.
        let mut dib = vec![0u8; 40];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&2i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&[255, 0, 0, 0, 0, 0, 255, 0]);
        let path = text(save_dib(&dib, directory.path()));
        let png = image::load_from_memory(&std::fs::read(path).unwrap())
            .unwrap()
            .to_rgba8();
        assert_eq!(png.dimensions(), (1, 2));
        assert_eq!(png.into_raw(), [255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn windows_registered_image_formats_are_recognized() {
        let directory = tempfile::tempdir().unwrap();
        for (format, extension, header) in [
            ("PNG", "png", b"\x89PNG\r\n\x1a\n".as_slice()),
            ("png", "png", b"\x89PNG\r\n\x1a\n".as_slice()),
            ("JFIF", "jpg", b"\xff\xd8\xff\xdb".as_slice()),
            ("jfif", "jpg", b"\xff\xd8\xff\xdb".as_slice()),
            ("JPEG", "jpg", b"\xff\xd8\xff\xdb".as_slice()),
            ("JPG", "jpg", b"\xff\xd8\xff\xdb".as_slice()),
            ("GIF", "gif", b"GIF89a".as_slice()),
            ("gif", "gif", b"GIF89a".as_slice()),
            ("WEBP", "webp", b"RIFF\x24\x00\x00\x00WEBP".as_slice()),
            ("webp", "webp", b"RIFF\x24\x00\x00\x00WEBP".as_slice()),
        ] {
            let bytes = [header, b"windows registered image payload".as_slice()].concat();
            let path = PathBuf::from(text(contents(
                &[format.into()],
                |requested| {
                    assert_eq!(requested, format);
                    Ok(bytes.clone())
                },
                || panic!("image takes priority"),
                directory.path(),
            )));
            assert_eq!(path.extension().unwrap(), extension);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn raw_dib_and_cf_bitmap_are_not_treated_as_bmp() {
        let directory = tempfile::tempdir().unwrap();

        // 1. Raw DIB and CF_BITMAP formats alone return UnsupportedImage, never falling back to text
        for raw_format in [
            "CF_DIB",
            "CF_DIBV5",
            "CF_BITMAP",
            "DeviceIndependentBitmap",
            "Bitmap",
            "DIB",
            "cf_dib",
            "cf_bitmap",
        ] {
            assert!(matches!(
                contents(
                    &[raw_format.into(), "CF_UNICODETEXT".into()],
                    |_| panic!("raw DIB/CF_BITMAP buffers must not be fetched as encoded image"),
                    || panic!("unsupported raw image formats must not fall back to text"),
                    directory.path(),
                )
                .unwrap(),
                Paste::UnsupportedImage
            ));
        }

        // 2. When CF_DIB comes before PNG in formats, PNG is selected and saved
        let png_bytes = [
            b"\x89PNG\r\n\x1a\n".as_slice(),
            b"valid png bytes".as_slice(),
        ]
        .concat();
        let path = PathBuf::from(text(contents(
            &["CF_DIB".into(), "CF_BITMAP".into(), "PNG".into()],
            |requested| {
                assert_eq!(requested, "PNG");
                Ok(png_bytes.clone())
            },
            || panic!("image takes priority"),
            directory.path(),
        )));
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(std::fs::read(&path).unwrap(), png_bytes);

        // 3. Raw DIB bytes provided under an image format fail infer (no BM header) and return UnsupportedImage
        let raw_dib = [
            &[
                0x28u8, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00,
            ][..],
            &[0x01, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00][..],
            &[0u8; 64][..],
        ]
        .concat();
        assert!(matches!(
            contents(
                &["image/bmp".into()],
                |_| Ok(raw_dib),
                || panic!("do not fall back to text"),
                directory.path(),
            )
            .unwrap(),
            Paste::UnsupportedImage
        ));

        // 4. format_extension directly rejects DIB / CF_BITMAP formats, but is_image_format recognizes them
        for raw_format in [
            "CF_DIB",
            "CF_DIBV5",
            "CF_BITMAP",
            "DeviceIndependentBitmap",
            "Bitmap",
            "DIB",
            "cf_dib",
            "cf_bitmap",
        ] {
            assert_eq!(format_extension(raw_format), None);
            assert!(is_image_format(raw_format));
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn windows_text_clipboard_formats_paste_text() {
        let directory = tempfile::tempdir().unwrap();
        for text_format in ["CF_UNICODETEXT", "CF_TEXT", "CF_OEMTEXT"] {
            let result = contents(
                &[text_format.into(), "CF_LOCALE".into()],
                |_| panic!("not an image"),
                || Ok("windows pasted text".into()),
                directory.path(),
            );
            assert_eq!(text(result), "windows pasted text");
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn contents_saves_supported_image_to_native_temp_dir() {
        let temp_dir = std::env::temp_dir();
        let bytes = b"\x89PNG\r\n\x1a\nvalid png payload".to_vec();
        let result = contents(
            &["PNG".into()],
            |_| Ok(bytes.clone()),
            || panic!("text should not be called"),
            &temp_dir,
        );
        let path_str = text(result);
        let path = PathBuf::from(&path_str);
        assert!(path.exists());
        assert_eq!(path.parent(), Some(temp_dir.as_path()));
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("png"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn failed_image_cleanup_removes_file_without_deleting_unrelated_files() {
        let directory = tempfile::tempdir().unwrap();
        let unrelated = directory.path().join("unrelated.txt");
        std::fs::write(&unrelated, b"do not delete").unwrap();

        let failed_file = directory.path().join("image-failed-temp.png");
        std::fs::write(&failed_file, b"incomplete bytes").unwrap();
        assert!(failed_file.exists());

        cleanup_failed_image(&failed_file, "png");

        assert!(!failed_file.exists());
        assert!(unrelated.exists());
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"do not delete");
    }

    #[cfg(unix)]
    mod process {
        use super::*;

        fn response_command(response: &str) -> Command {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "printf 'native clipboard diagnostic\\n'; printf '%s\\n' \"$1\"; printf 'another diagnostic\\n'",
                "clipboard-test",
                &format!("{HELPER_RESPONSE_PREFIX}{response}"),
            ]);
            command
        }

        fn blocked_command(pid_file: &Path) -> Command {
            let mut command = Command::new("sh");
            command
                .args([
                    "-c",
                    "printf '%s' \"$$\" > \"$1\"; exec sleep 30",
                    "clipboard-test",
                ])
                .arg(pid_file);
            command
        }

        async fn wait_for_pid(path: &Path) -> i32 {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Ok(contents) = std::fs::read_to_string(path)
                        && let Ok(pid) = contents.parse()
                    {
                        return pid;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("helper did not start")
        }

        async fn assert_process_stopped(pid: i32) {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    // Signal 0 checks existence without sending a signal.
                    if unsafe { libc::kill(pid, 0) } == -1
                        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("clipboard helper is still alive or has not been reaped");
        }

        #[tokio::test]
        async fn helper_responses_preserve_text_paths_unsupported_images_and_errors() {
            for value in ["hello\r\nworld", "/tmp/image-test.png", ""] {
                let response =
                    serde_json::to_string(&Ok::<_, String>(Paste::Text(value.into()))).unwrap();
                assert_eq!(
                    text(read_command(response_command(&response), Duration::from_secs(2)).await),
                    value
                );
            }
            let response =
                serde_json::to_string(&Ok::<_, String>(Paste::UnsupportedImage)).unwrap();
            assert!(matches!(
                read_command(response_command(&response), Duration::from_secs(2))
                    .await
                    .unwrap(),
                Paste::UnsupportedImage
            ));
            let response =
                serde_json::to_string(&Err::<Paste, _>("clipboard unavailable")).unwrap();
            let error = read_command(response_command(&response), Duration::from_secs(2))
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "clipboard unavailable");
        }

        #[tokio::test]
        async fn helper_failures_are_reported_and_large_pipes_do_not_deadlock() {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "i=0; while [ \"$i\" -lt 10000 ]; do printf 'diagnostic output\\n' >&2; i=$((i+1)); done; printf '%s\\n' 'sparrow-clipboard:{\"Ok\":{\"Text\":\"done\"}}'",
            ]);
            assert_eq!(
                text(read_command(command, Duration::from_secs(5)).await),
                "done"
            );
            // Send a large response in chunks rather than exceeding the OS argument limit.
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "printf '%s' 'sparrow-clipboard:{\"Ok\":{\"Text\":\"'; i=0; while [ \"$i\" -lt 2000 ]; do printf '%s' \"$1\"; i=$((i+1)); done; printf '%s\\n' '\"}}'",
                "clipboard-test",
                &"x".repeat(100),
            ]);
            assert_eq!(
                text(read_command(command, Duration::from_secs(5)).await).len(),
                200_000
            );
            let error = read_command(response_command("not JSON"), Duration::from_secs(2))
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Invalid clipboard helper response")
            );
            let mut command = Command::new("sh");
            command.args(["-c", "printf 'diagnostic without a response\\n'"]);
            let error = read_command(command, Duration::from_secs(2))
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Missing clipboard helper response")
            );
            let mut command = Command::new("sh");
            command.args(["-c", "printf 'helper failed' >&2; exit 7"]);
            let error = read_command(command, Duration::from_secs(2))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("helper failed"));
            let directory = tempfile::tempdir().unwrap();
            let error = read_command(
                Command::new(directory.path().join("missing-helper")),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("Cannot start clipboard helper"));
        }

        #[tokio::test]
        async fn timeout_kills_and_reaps_a_stalled_helper() {
            let directory = tempfile::tempdir().unwrap();
            let pid_file = directory.path().join("pid");
            let error = read_command(blocked_command(&pid_file), Duration::from_millis(500))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("Clipboard read timed out"));
            assert_process_stopped(wait_for_pid(&pid_file).await).await;
            let mut app = crate::ui::render_test::app();
            app.editor.insert_str("keep draft");
            app.request_clipboard_paste();
            app.finish_clipboard_paste(Err(error));
            assert!(!app.input_pending());
            assert_eq!(app.editor.lines().join("\n"), "keep draft");
            assert!(
                app.diagnostics
                    .last()
                    .unwrap()
                    .item
                    .text
                    .contains("timed out")
            );
        }

        #[tokio::test]
        async fn dropping_the_read_future_kills_and_reaps_the_helper_on_exit() {
            let directory = tempfile::tempdir().unwrap();
            let pid_file = directory.path().join("pid");
            let mut read = Box::pin(read_command(
                blocked_command(&pid_file),
                Duration::from_secs(30),
            ));
            let pid = tokio::select! {
                pid = wait_for_pid(&pid_file) => pid,
                result = &mut read => panic!("stalled helper completed unexpectedly: {result:?}"),
            };
            drop(read);
            assert_process_stopped(pid).await;
        }
    }
}
