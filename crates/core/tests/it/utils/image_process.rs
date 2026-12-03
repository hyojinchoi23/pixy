use pixy_core::utils::{
    image_process::{ProcessImageOptions, ProcessImageResult, process_image},
    mime::detect_supported_image_mime_type,
};

use super::image_fixtures::{decode, expect_png_magic, tiny_bmp_1x1_red_24bpp};

#[test]
fn detects_the_complete_gif_signatures() {
    for signature in ["GIF87a", "GIF89a"] {
        assert_eq!(
            detect_supported_image_mime_type(signature.as_bytes()),
            Some("image/gif")
        );
    }
}

#[test]
fn detects_bmp_files_from_magic_bytes() {
    assert_eq!(
        detect_supported_image_mime_type(&tiny_bmp_1x1_red_24bpp()),
        Some("image/bmp")
    );
}

async fn processed(options: Option<ProcessImageOptions>) -> (String, Vec<String>, Vec<u8>) {
    let result = process_image(&tiny_bmp_1x1_red_24bpp(), "image/bmp", options.as_ref()).await;
    let ProcessImageResult::Ok {
        data,
        mime_type,
        hints,
    } = result
    else {
        panic!("conversion should succeed: {result:?}");
    };
    (mime_type, hints, decode(&data))
}

#[tokio::test]
async fn converts_bmp_files_to_png_attachments_when_auto_resize_is_disabled() {
    let options = ProcessImageOptions {
        auto_resize_images: Some(false),
        ..ProcessImageOptions::default()
    };
    let (mime_type, hints, bytes) = processed(Some(options)).await;
    assert_eq!(mime_type, "image/png");
    assert!(hints.contains(&"[Image converted from image/bmp to image/png.]".to_owned()));
    expect_png_magic(&bytes);
}

#[tokio::test]
async fn converts_bmp_files_before_auto_resizing() {
    let (mime_type, hints, bytes) = processed(None).await;
    assert_eq!(mime_type, "image/png");
    assert!(hints.contains(&"[Image converted from image/bmp to image/png.]".to_owned()));
    expect_png_magic(&bytes);
}
