use pixy_core::utils::{
    image_convert::{convert_to_png, load_png_transcoder},
    image_resize::{ImageResizeOptions, ResizedImage, format_dimension_note, resize_image},
    image_resize_core::resize_image_in_process,
    photon::PhotonImage,
};

use super::image_fixtures::{
    LARGE_PNG_200X200, MEDIUM_PNG_100X100, TINY_JPEG, TINY_PNG, decode,
    jpeg_with_xmp_before_orientation, png_dimensions,
};
use base64::{Engine, engine::general_purpose::STANDARD};

fn photo_like_jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let mut seed: u64 = 1;
    for y in 0..height {
        for x in 0..width {
            seed = (seed.wrapping_mul(1_103_515_245).wrapping_add(12_345)) & 0x7fff_ffff;
            let noise = (seed % 6) as f64;
            let index = ((y * width + x) * 4) as usize;
            pixels[index] = (f64::from(x) / f64::from(width) * 200.0 + noise) as u8;
            pixels[index + 1] = (f64::from(y) / f64::from(height) * 200.0 + noise) as u8;
            pixels[index + 2] = (128.0 + (f64::from(x) / 30.0).sin() * 60.0 + noise) as u8;
            pixels[index + 3] = 255;
        }
    }
    PhotonImage::from_raw_pixels(pixels, width, height)
        .unwrap()
        .get_bytes_jpeg(85)
        .unwrap()
}

fn limits(max_width: u32, max_height: u32, max_bytes: u64) -> ImageResizeOptions {
    ImageResizeOptions {
        max_width: Some(max_width),
        max_height: Some(max_height),
        max_bytes: Some(max_bytes),
        jpeg_quality: None,
    }
}

#[test]
fn should_return_original_data_for_png_input() {
    let (data, mime_type) = convert_to_png(TINY_PNG, "image/png").unwrap();
    assert_eq!(data, TINY_PNG);
    assert_eq!(mime_type, "image/png");
}

#[test]
fn should_convert_jpeg_to_png() {
    let (data, mime_type) = convert_to_png(TINY_JPEG, "image/jpeg").unwrap();
    assert_eq!(mime_type, "image/png");
    assert_eq!(&decode(&data)[..4], &[0x89, 0x50, 0x4e, 0x47]);
}

#[test]
fn should_apply_exif_orientation_after_an_xmp_app1_segment() {
    let (data, _) = convert_to_png(&jpeg_with_xmp_before_orientation(), "image/jpeg").unwrap();
    assert_eq!(png_dimensions(&decode(&data)), (1, 2));
}

#[test]
fn load_png_transcoder_converts_synchronously_to_oriented_png_data() {
    let transcoder = load_png_transcoder();
    let png = decode(&transcoder(&jpeg_with_xmp_before_orientation()).unwrap());
    assert_eq!(png_dimensions(&png), (1, 2));
    assert_eq!(transcoder(&STANDARD.encode("not an image")), None);
}

#[tokio::test]
async fn should_keep_caller_input_bytes_intact() {
    let input = decode(TINY_PNG);
    let before = input.clone();
    let result = resize_image(
        input.clone(),
        "image/png".into(),
        Some(limits(100, 100, 1024 * 1024)),
    )
    .await;
    assert!(result.is_some());
    assert_eq!(input, before);
}

#[tokio::test]
async fn should_return_original_image_if_within_limits() {
    let result = resize_image(
        decode(TINY_PNG),
        "image/png".into(),
        Some(limits(100, 100, 1024 * 1024)),
    )
    .await
    .unwrap();
    assert!(!result.was_resized);
    assert_eq!(result.data, TINY_PNG);
    assert_eq!(
        (
            result.original_width,
            result.original_height,
            result.width,
            result.height
        ),
        (2, 2, 2, 2)
    );
}

#[tokio::test]
async fn should_resize_image_exceeding_dimension_limits() {
    let result = resize_image(
        decode(MEDIUM_PNG_100X100),
        "image/png".into(),
        Some(limits(50, 50, 1024 * 1024)),
    )
    .await
    .unwrap();
    assert!(result.was_resized);
    assert_eq!((result.original_width, result.original_height), (100, 100));
    assert!(result.width <= 50 && result.height <= 50);
}

#[tokio::test]
async fn should_resize_image_exceeding_byte_limit() {
    let original_size = decode(LARGE_PNG_200X200).len();
    let max_bytes = (LARGE_PNG_200X200.len() as f64 * 0.9).floor() as u64;
    let result = resize_image(
        decode(LARGE_PNG_200X200),
        "image/png".into(),
        Some(limits(2000, 2000, max_bytes)),
    )
    .await
    .unwrap();
    assert!(decode(&result.data).len() < original_size);
    assert!(result.data.len() < LARGE_PNG_200X200.len());
}

#[tokio::test]
async fn should_return_none_when_image_cannot_be_resized_below_max_bytes() {
    let result = resize_image(
        decode(LARGE_PNG_200X200),
        "image/png".into(),
        Some(limits(2000, 2000, 1)),
    )
    .await;
    assert_eq!(result, None);
}

#[test]
fn should_pick_jpeg_over_a_larger_png_when_resizing_a_photo() {
    let input = photo_like_jpeg(1200, 800);
    let options = ImageResizeOptions {
        max_width: Some(1000),
        max_height: Some(1000),
        ..ImageResizeOptions::default()
    };
    let result = resize_image_in_process(&input, "image/jpeg", Some(&options)).unwrap();
    assert!(result.was_resized);
    assert_eq!(result.mime_type, "image/jpeg");
    assert_eq!(result.width, 1000);
    assert!(result.data.len() < (input.len().div_ceil(3)) * 4 * 2);
}

#[tokio::test]
async fn should_handle_jpeg_input() {
    let result = resize_image(
        decode(TINY_JPEG),
        "image/jpeg".into(),
        Some(limits(100, 100, 1024 * 1024)),
    )
    .await
    .unwrap();
    assert!(!result.was_resized);
    assert_eq!((result.original_width, result.original_height), (2, 2));
}

fn resized(original: (u32, u32), shown: (u32, u32), was_resized: bool) -> ResizedImage {
    ResizedImage {
        data: String::new(),
        mime_type: "image/png".into(),
        original_width: original.0,
        original_height: original.1,
        width: shown.0,
        height: shown.1,
        was_resized,
    }
}

#[test]
fn should_return_none_for_non_resized_images() {
    assert_eq!(
        format_dimension_note(&resized((100, 100), (100, 100), false)),
        None
    );
}

#[test]
fn should_return_formatted_note_for_resized_images() {
    let note = format_dimension_note(&resized((2000, 1000), (1000, 500), true)).unwrap();
    assert!(note.contains("original 2000x1000"));
    assert!(note.contains("displayed at 1000x500"));
    assert!(note.contains("2.00"));
}
