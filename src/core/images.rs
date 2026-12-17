//! Encode new tool images once, before persistence; never rewrite history on model changes.
use super::{config::ImageResize, tools::ToolOutput};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(test)]
use image::ImageFormat;
use image::{
    ImageDecoder, ImageEncoder, ImageReader,
    codecs::{
        jpeg::JpegEncoder,
        png::{CompressionType, FilterType as PngFilterType, PngEncoder},
    },
    imageops::FilterType,
    metadata::Orientation,
};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Write},
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

fn encoded_size(bytes: usize) -> usize {
    bytes.div_ceil(3).saturating_mul(4)
}

struct PreparedImage {
    part: Value,
    hint: Option<String>,
}
fn resize(part: &Value, options: &ImageResize, auto_resize: bool) -> Result<PreparedImage> {
    let url = part["image_url"]["url"]
        .as_str()
        .context("Invalid tool image")?;
    let (prefix, data) = url
        .split_once(";base64,")
        .context("Invalid tool image encoding")?;
    let declared_mime = prefix
        .strip_prefix("data:")
        .context("Invalid tool image URL")?;
    let mime = declared_mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mime = if mime == "image/jpg" {
        "image/jpeg"
    } else {
        &mime
    };
    ensure!(
        ["image/png", "image/jpeg", "image/webp", "image/gif"].contains(&mime),
        "Unsupported tool image format"
    );
    ensure!(
        data.len() <= encoded_size(10 * 1024 * 1024),
        "Tool image exceeds 10 MiB"
    );
    let bytes = STANDARD.decode(data).context("Invalid tool image base64")?;
    let reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let actual_mime = reader
        .format()
        .context("Unknown tool image encoding")?
        .to_mime_type();
    ensure!(
        ["image/png", "image/jpeg", "image/webp", "image/gif"].contains(&actual_mime),
        "Unsupported tool image encoding"
    );
    let mut decoder = reader.into_decoder().context("Cannot decode tool image")?;
    // Unlike ImageReader::decode, from_decoder does not reserve the output buffer.
    let mut limits = image::Limits::default();
    limits
        .reserve(decoder.total_bytes())
        .context("Tool image exceeds decode allocation limit")?;
    decoder.set_limits(limits)?;
    let orientation = decoder.orientation()?;
    let mut image =
        image::DynamicImage::from_decoder(decoder).context("Cannot decode tool image")?;
    image.apply_orientation(orientation);
    let (original_width, original_height) = (image.width(), image.height());
    if !auto_resize
        || (image.width() <= options.max_width
            && image.height() <= options.max_height
            && encoded_size(bytes.len()) <= options.max_bytes)
    {
        let mut part = part.clone();
        if declared_mime != actual_mime {
            part["image_url"]["url"] = json!(format!("data:{actual_mime};base64,{data}"));
        }
        return Ok(PreparedImage {
            part,
            hint: Some(format!(
                "[Image dimensions: original {}x{}, displayed at {}x{}.{}{}]",
                image.width(),
                image.height(),
                image.width(),
                image.height(),
                if orientation == Orientation::NoTransforms {
                    " Coordinates refer to the original image pixels.".into()
                } else {
                    format!(
                        " EXIF orientation was preserved ({orientation:?}); coordinates must account for orientation."
                    )
                },
                if mime != actual_mime {
                    format!(" MIME type corrected to {actual_mime}.")
                } else {
                    String::new()
                }
            )),
        });
    }
    let mut resized = image.resize(
        options.max_width.min(image.width()),
        options.max_height.min(image.height()),
        FilterType::Lanczos3,
    );
    let (mut width, mut height) = (resized.width(), resized.height());
    let mut qualities = vec![options.jpeg_quality];
    for quality in [70, 55, 40] {
        if quality < options.jpeg_quality {
            qualities.push(quality);
        }
    }
    loop {
        let mut png = Vec::new();
        PngEncoder::new_with_quality(&mut png, CompressionType::Best, PngFilterType::Adaptive)
            .write_image(resized.as_bytes(), width, height, resized.color().into())?;
        let mut selected = (png, "image/png");
        if encoded_size(selected.0.len()) > options.max_bytes {
            let rgb = resized.to_rgb8();
            for &quality in &qualities {
                let mut jpeg = Vec::new();
                JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(&rgb)?;
                selected = (jpeg, "image/jpeg");
                if encoded_size(selected.0.len()) <= options.max_bytes {
                    break;
                }
            }
        }
        if encoded_size(selected.0.len()) <= options.max_bytes {
            let (bytes, mime) = selected;
            let hint = Some(format!(
                "[Image: original {original_width}x{original_height}, displayed at {width}x{height}. Multiply x coordinates by {:.4} and y coordinates by {:.4} to map to the original image.{}]",
                original_width as f64 / width as f64,
                original_height as f64 / height as f64,
                if orientation == Orientation::NoTransforms {
                    String::new()
                } else {
                    format!(
                        " Original dimensions and coordinates refer to the orientation-corrected image ({orientation:?})."
                    )
                }
            ));
            return Ok(PreparedImage {
                part: json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{}", STANDARD.encode(bytes))}}),
                hint,
            });
        }
        ensure!(
            width > 1 || height > 1,
            "Cannot fit tool image within maxBytes"
        );
        width = (width.saturating_mul(3) / 4).max(1);
        height = (height.saturating_mul(3) / 4).max(1);
        resized = image.resize_exact(width, height, FilterType::Lanczos3);
    }
}

const USER_IMAGE_MAX_DIMENSION: u32 = 2000;
const USER_IMAGE_MAX_BYTES: usize = 10 * 1024 * 1024;

pub(crate) fn asset_directory(home: &Path) -> PathBuf {
    home.join(".local/share/sparrow/images")
}

pub(crate) fn user_image_mime(extension: &str) -> Option<&'static str> {
    match extension.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn mime_extension(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

pub(crate) fn data_url(bytes: &[u8], mime: &str) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

pub(crate) fn asset_name(url: &str) -> Option<String> {
    let rest = url.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(";base64,")?;
    if payload.is_empty() {
        return None;
    }
    let mime = header.split(';').next()?;
    let extension = mime_extension(mime)?;
    Some(format!("{}.{extension}", super::digest_hex(url.as_bytes())))
}

/// Save a content-addressed user image once. Concurrent identical saves reuse it.
pub(crate) fn write_asset(directory: &Path, url: &str, bytes: &[u8]) -> Result<PathBuf> {
    let name = asset_name(url).context("Invalid image attachment")?;
    let path = directory.join(name);
    if path.is_file() {
        return Ok(path);
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(directory)
        .with_context(|| format!("Cannot create image directory {}", directory.display()))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempfile_in(directory)
        .with_context(|| {
            format!(
                "Cannot create temporary image file in {}",
                directory.display()
            )
        })?;
    temp.write_all(bytes)
        .with_context(|| format!("Cannot save image to {}", path.display()))?;
    match temp.persist_noclobber(&path) {
        Ok(_) => Ok(path),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(path),
        Err(error) => {
            Err(error.error).with_context(|| format!("Cannot save image to {}", path.display()))
        }
    }
}

pub(crate) fn ensure_asset(home: &Path, url: &str) -> Result<Option<PathBuf>> {
    let Some(name) = asset_name(url) else {
        return Ok(None);
    };
    let directory = asset_directory(home);
    let path = directory.join(name);
    if path.is_file() {
        return Ok(Some(path));
    }
    let payload = url
        .split_once(";base64,")
        .map(|(_, payload)| payload)
        .context("Invalid image attachment")?;
    let bytes = STANDARD
        .decode(payload)
        .context("Invalid image attachment base64")?;
    write_asset(&directory, url, &bytes).map(Some)
}

/// Best-effort cache write for images submitted through other transports.
pub(crate) fn ensure_assets(home: &Path, images: &[Value]) {
    for part in images {
        let Some(url) = part["image_url"]["url"].as_str() else {
            continue;
        };
        if let Err(error) = ensure_asset(home, url) {
            crate::logging::log(
                crate::logging::Level::Warn,
                "Cannot cache user image",
                json!({"error": crate::logging::error(&error)}),
            );
        }
    }
}

pub(crate) fn user_image_refs(images: &[Value]) -> Vec<crate::protocol::UserImage> {
    images
        .iter()
        .filter_map(|part| {
            let url = part["image_url"]["url"].as_str()?;
            let placeholder = part["sparrow"]["placeholder"].as_str()?;
            Some(crate::protocol::UserImage {
                file: asset_name(url)?,
                placeholder: placeholder.to_owned(),
            })
        })
        .collect()
}

/// Prepare a pasted image with quality-first limits: keep original bytes when
/// they already fit, otherwise bound the dimensions and only re-encode enough
/// to stay under the hard size cap.
pub(crate) fn prepare_user_image(bytes: Vec<u8>, mime: &str) -> Result<(Vec<u8>, &'static str)> {
    let mime = match mime {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        _ => anyhow::bail!("Unsupported image format"),
    };
    if mime == "image/gif" || mime == "image/webp" {
        ensure!(bytes.len() <= USER_IMAGE_MAX_BYTES, "Image exceeds 10 MiB");
        return Ok((bytes, mime));
    }
    let reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let actual_mime = reader
        .format()
        .context("Unknown image encoding")?
        .to_mime_type();
    ensure!(
        actual_mime == "image/png" || actual_mime == "image/jpeg",
        "Unsupported image encoding"
    );
    let (width, height) = reader
        .into_dimensions()
        .context("Cannot read image dimensions")?;
    if width <= USER_IMAGE_MAX_DIMENSION
        && height <= USER_IMAGE_MAX_DIMENSION
        && bytes.len() <= USER_IMAGE_MAX_BYTES
    {
        return Ok((bytes, actual_mime));
    }
    let reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let mut decoder = reader.into_decoder().context("Cannot decode image")?;
    let mut limits = image::Limits::default();
    limits
        .reserve(decoder.total_bytes())
        .context("Image exceeds decode allocation limit")?;
    decoder.set_limits(limits)?;
    let orientation = decoder.orientation()?;
    let mut image = image::DynamicImage::from_decoder(decoder).context("Cannot decode image")?;
    image.apply_orientation(orientation);
    if image.width() > USER_IMAGE_MAX_DIMENSION || image.height() > USER_IMAGE_MAX_DIMENSION {
        image = image.resize(
            USER_IMAGE_MAX_DIMENSION.min(image.width()),
            USER_IMAGE_MAX_DIMENSION.min(image.height()),
            FilterType::Lanczos3,
        );
    }
    if actual_mime == "image/png" {
        let (width, height) = (image.width(), image.height());
        let mut png = Vec::new();
        PngEncoder::new_with_quality(&mut png, CompressionType::Default, PngFilterType::Adaptive)
            .write_image(image.as_bytes(), width, height, image.color().into())?;
        if png.len() <= USER_IMAGE_MAX_BYTES {
            return Ok((png, "image/png"));
        }
    }
    let rgb = image.to_rgb8();
    for quality in [90, 85, 80, 70] {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(&rgb)?;
        if jpeg.len() <= USER_IMAGE_MAX_BYTES {
            return Ok((jpeg, "image/jpeg"));
        }
    }
    anyhow::bail!("Image exceeds 10 MiB after compression")
}

pub(super) async fn prepare(
    mut output: ToolOutput,
    options: ImageResize,
    auto_resize: bool,
    cancel: CancellationToken,
) -> ToolOutput {
    if output.images.is_empty() {
        return output;
    }
    let images = std::mem::take(&mut output.images);
    let result = tokio::task::spawn_blocking(move || {
        images
            .iter()
            .map(|part| {
                ensure!(!cancel.is_cancelled(), "Image processing cancelled");
                resize(part, &options, auto_resize)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|_| anyhow::anyhow!("Image processing worker failed"));
    let mut notes = Vec::new();
    match result {
        Ok(results) => {
            for result in results {
                match result {
                    Ok(image) => {
                        output.images.push(image.part);
                        if let Some(hint) = image.hint {
                            notes.push(hint);
                        }
                    }
                    Err(error) => notes.push(format!("[Image omitted: {error}.]")),
                }
            }
        }
        Err(error) => notes.push(format!("[Images omitted: {error}.]")),
    }
    // Put image notes first so ordinary tool-output truncation cannot hide coordinate mappings.
    if !notes.is_empty() {
        output.text = format!("{}\n{}", notes.join("\n"), output.text);
    }
    output
}

#[cfg(test)]
mod image_tests;

#[cfg(test)]
mod tests {
    use super::*;
    fn part(width: u32, height: u32) -> Value {
        let image = image::DynamicImage::new_rgb8(width, height);
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png).unwrap();
        json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", STANDARD.encode(bytes.into_inner()))}})
    }
    fn dimensions(part: &Value) -> (u32, u32) {
        let data = part["image_url"]["url"]
            .as_str()
            .unwrap()
            .split_once(";base64,")
            .unwrap()
            .1;
        let image = image::load_from_memory(&STANDARD.decode(data).unwrap()).unwrap();
        (image.width(), image.height())
    }
    #[test]
    fn preserves_small_images_and_resizes_with_aspect_ratio() {
        let original = part(80, 40);
        assert_eq!(
            resize(&original, &ImageResize::default(), true)
                .unwrap()
                .part,
            original
        );
        let resized = resize(
            &original,
            &ImageResize {
                max_width: 20,
                max_height: 20,
                ..ImageResize::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(dimensions(&resized.part), (20, 10));
        assert!(
            resized
                .hint
                .unwrap()
                .contains("Multiply x coordinates by 4.0000")
        );
    }
    #[test]
    fn limits_encoded_bytes_and_rejects_invalid_images() {
        let original = part(100, 100);
        let resized = resize(
            &original,
            &ImageResize {
                max_bytes: 200,
                ..ImageResize::default()
            },
            true,
        )
        .unwrap()
        .part;
        let (width, height) = dimensions(&resized);
        assert!(width <= 100 && height <= 100);
        assert!(
            resized["image_url"]["url"]
                .as_str()
                .unwrap()
                .split_once(";base64,")
                .unwrap()
                .1
                .len()
                <= 200
        );
        assert!(
            resize(
                &original,
                &ImageResize {
                    max_bytes: 1,
                    ..ImageResize::default()
                },
                true,
            )
            .is_err()
        );
        assert!(
            resize(
                &json!({"image_url":{"url":"data:image/png;base64,bad!"}}),
                &ImageResize::default(),
                true,
            )
            .is_err()
        );
    }
    #[tokio::test]
    async fn failed_encoding_is_omitted_without_changing_tool_error_state() {
        let output = ToolOutput {
            structured: None,
            text: "read result".into(),
            is_error: false,
            images: vec![json!({})],
        };
        let result = prepare(
            output,
            ImageResize::default(),
            true,
            CancellationToken::new(),
        )
        .await;
        assert!(!result.is_error);
        assert!(result.images.is_empty());
        assert!(result.text.contains("read result"));
    }

    #[test]
    fn user_images_keep_fitting_bytes_and_resize_only_oversized_dimensions() {
        let small = image::DynamicImage::new_rgb8(4, 4);
        let bytes = {
            let mut cursor = Cursor::new(Vec::new());
            small.write_to(&mut cursor, ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        let (kept, mime) = prepare_user_image(bytes.clone(), "image/png").unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(kept, bytes);

        let large = image::DynamicImage::new_rgb8(2500, 10);
        let bytes = {
            let mut cursor = Cursor::new(Vec::new());
            large.write_to(&mut cursor, ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        let (resized, _) = prepare_user_image(bytes, "image/png").unwrap();
        let decoded = image::load_from_memory(&resized).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2000, 8));

        let large_jpeg = image::DynamicImage::new_rgb8(2500, 10);
        let bytes = {
            let mut cursor = Cursor::new(Vec::new());
            large_jpeg.write_to(&mut cursor, ImageFormat::Jpeg).unwrap();
            cursor.into_inner()
        };
        let (resized, mime) = prepare_user_image(bytes, "image/jpeg").unwrap();
        assert_eq!(mime, "image/jpeg");
        let decoded = image::load_from_memory(&resized).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2000, 8));

        for mime in ["image/gif", "image/webp"] {
            let original = b"GIF89a-or-webp-animation".to_vec();
            let (kept, kept_mime) = prepare_user_image(original.clone(), mime).unwrap();
            assert_eq!(kept, original);
            assert_eq!(kept_mime, mime);
            let oversized = vec![0u8; 10 * 1024 * 1024 + 1];
            assert!(prepare_user_image(oversized, mime).is_err());
        }
    }

    #[test]
    fn user_image_assets_are_content_addressed_private_and_referenced_by_placeholder() {
        let home = tempfile::tempdir().unwrap();
        let url = "data:image/png;base64,iVBORw0KGgo=";
        let bytes = STANDARD
            .decode(url.split_once(";base64,").unwrap().1)
            .unwrap();
        let path = ensure_asset(home.path(), url).unwrap().unwrap();
        assert_eq!(
            path,
            asset_directory(home.path()).join(asset_name(url).unwrap())
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(ensure_asset(home.path(), url).unwrap().unwrap(), path);
        assert_eq!(
            std::fs::read_dir(asset_directory(home.path()))
                .unwrap()
                .count(),
            1
        );
        let part = json!({
            "type": "image_url",
            "image_url": {"url": url},
            "sparrow": {"placeholder": "[image #2]"},
        });
        assert_eq!(
            user_image_refs(&[part]),
            vec![crate::protocol::UserImage {
                file: asset_name(url).unwrap(),
                placeholder: "[image #2]".into(),
            }]
        );
    }
}
