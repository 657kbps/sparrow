use super::*;

fn part(bytes: Vec<u8>, mime: &str) -> Value {
    json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{}", STANDARD.encode(bytes))}})
}
fn png(image: &image::DynamicImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).unwrap();
    bytes.into_inner()
}
fn oversized_gif() -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut bytes, ImageFormat::Gif)
        .unwrap();
    let mut bytes = bytes.into_inner();
    // The frame remains 1x1, but the logical screen would need nearly 16 GiB.
    bytes[6..8].copy_from_slice(&u16::MAX.to_le_bytes());
    bytes[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
    bytes
}
#[test]
fn oversized_gif_canvas_is_rejected_before_pixel_allocation() {
    let bytes = oversized_gif();
    assert!(bytes.len() < 1024);
    let decoder = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .unwrap()
        .into_decoder()
        .unwrap();
    assert_eq!(decoder.dimensions(), (65535, 65535));
    drop(decoder);
    let original = part(bytes, "image/gif");
    for auto_resize in [true, false] {
        let error = resize(&original, &ImageResize::default(), auto_resize)
            .err()
            .expect("An oversized canvas must be rejected before allocating pixels");
        assert_eq!(
            error.to_string(),
            "Tool image exceeds decode allocation limit"
        );
    }
}
#[tokio::test]
async fn oversized_image_is_omitted_without_discarding_other_results() {
    let good = part(png(&image::DynamicImage::new_rgb8(4, 4)), "image/png");
    for auto_resize in [true, false] {
        let result = prepare(
            ToolOutput {
                structured: None,
                line_ranges: vec![],
                file_preview: None,
                text: "useful text".into(),
                images: vec![part(oversized_gif(), "image/gif"), good.clone()],
                is_error: true,
            },
            ImageResize::default(),
            auto_resize,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(result.images, vec![good.clone()]);
        assert!(result.is_error);
        assert!(result.text.contains("useful text"));
        assert!(
            result
                .text
                .contains("Image omitted: Tool image exceeds decode allocation limit")
        );
    }
}
#[test]
fn png_is_preferred_even_when_a_smaller_jpeg_fits() {
    let original = part(png(&image::DynamicImage::new_rgb8(80, 40)), "image/png");
    let resized = resize(
        &original,
        &ImageResize {
            max_width: 40,
            ..ImageResize::default()
        },
        true,
    )
    .unwrap();
    assert!(
        resized.part["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;")
    );
}
#[test]
fn first_fitting_jpeg_preserves_the_configured_quality() {
    // Deterministic noise is incompressible as PNG but compresses as JPEG.
    let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(80, 80, |x, y| {
        let hash = sha2::Sha256::digest(format!("{x},{y}").as_bytes());
        image::Rgb([hash[0], hash[1], hash[2]])
    }));
    let png = png(&image);
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode_image(&image.to_rgb8())
        .unwrap();
    let mut low = Vec::new();
    JpegEncoder::new_with_quality(&mut low, 40)
        .encode_image(&image.to_rgb8())
        .unwrap();
    assert!(jpeg.len() < png.len() && low.len() < jpeg.len());
    let resized = resize(
        &part(png, "image/png"),
        &ImageResize {
            max_bytes: encoded_size(jpeg.len()),
            ..ImageResize::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(resized.part, part(jpeg, "image/jpeg"));
}
#[tokio::test]
async fn a_failed_image_does_not_discard_other_images_or_text() {
    let good = part(png(&image::DynamicImage::new_rgb8(4, 4)), "image/png");
    let result = prepare(
        ToolOutput {
            structured: None,
            line_ranges: vec![],
            file_preview: None,
            text: "useful text".into(),
            images: vec![json!({}), good.clone()],
            is_error: false,
        },
        ImageResize::default(),
        true,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(result.images, vec![good]);
    assert!(result.text.contains("useful text") && result.text.contains("Image omitted"));
    assert!(!result.is_error);
}
#[tokio::test]
async fn disabling_resize_keeps_original_encoding_and_preserves_errors() {
    let original = part(png(&image::DynamicImage::new_rgb8(80, 40)), "image/png");
    let result = prepare(
        ToolOutput {
            structured: None,
            line_ranges: vec![],
            file_preview: None,
            text: "already failed".into(),
            images: vec![original.clone()],
            is_error: true,
        },
        ImageResize {
            max_width: 1,
            max_height: 1,
            max_bytes: 1,
            ..ImageResize::default()
        },
        false,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(result.images, vec![original]);
    assert!(result.text.contains("already failed") && result.text.contains("displayed at 80x40"));
    assert!(result.is_error);
}
#[test]
fn lossless_png_compression_is_tried_before_quality_or_dimension_loss() {
    let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(150, 150, |x, y| {
        image::Rgb([x as u8, y as u8, (x + y) as u8])
    }));
    let fast = png(&image);
    let mut best = Vec::new();
    PngEncoder::new_with_quality(&mut best, CompressionType::Best, PngFilterType::Adaptive)
        .write_image(image.as_bytes(), 150, 150, image.color().into())
        .unwrap();
    assert!(best.len() < fast.len());
    let prepared = resize(
        &part(fast, "image/png"),
        &ImageResize {
            max_bytes: encoded_size(best.len()),
            ..ImageResize::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(prepared.part, part(best, "image/png"));
}
#[test]
fn mime_aliases_and_incorrect_labels_are_normalized_without_reencoding() {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 80)
        .encode_image(&image::DynamicImage::new_rgb8(4, 4))
        .unwrap();
    for mime in ["IMAGE/JPG", "image/png"] {
        let prepared = resize(&part(bytes.clone(), mime), &ImageResize::default(), false).unwrap();
        assert_eq!(prepared.part, part(bytes.clone(), "image/jpeg"));
        assert!(prepared.hint.unwrap().contains("displayed at 4x4"));
    }
}
#[tokio::test]
async fn cancelled_image_processing_preserves_text_and_original_error_state() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = prepare(
        ToolOutput {
            structured: None,
            line_ranges: vec![],
            file_preview: None,
            text: "operation completed".into(),
            images: vec![part(png(&image::DynamicImage::new_rgb8(4, 4)), "image/png")],
            is_error: false,
        },
        ImageResize::default(),
        true,
        cancel,
    )
    .await;
    assert!(result.images.is_empty());
    assert!(!result.is_error);
    assert!(
        result.text.contains("operation completed")
            && result.text.contains("Image processing cancelled")
    );
}
use sha2::Digest;
