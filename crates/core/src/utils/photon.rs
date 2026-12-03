use std::io::Cursor;

use image::{
    DynamicImage, ImageEncoder, ImageFormat, RgbaImage,
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
    imageops::FilterType,
};

/// Raw RGBA image with the operations the image utilities need.
#[derive(Clone, Debug)]
pub struct PhotonImage {
    pixels: RgbaImage,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PhotonError(String);

impl PhotonImage {
    pub fn new_from_byteslice(bytes: &[u8]) -> Result<Self, PhotonError> {
        let decoded =
            image::load_from_memory(bytes).map_err(|error| PhotonError(error.to_string()))?;
        Ok(Self {
            pixels: decoded.to_rgba8(),
        })
    }

    pub fn from_raw_pixels(pixels: Vec<u8>, width: u32, height: u32) -> Option<Self> {
        RgbaImage::from_raw(width, height, pixels).map(|pixels| Self { pixels })
    }

    pub fn width(&self) -> u32 {
        self.pixels.width()
    }

    pub fn height(&self) -> u32 {
        self.pixels.height()
    }

    pub fn raw_pixels(&self) -> &[u8] {
        self.pixels.as_raw()
    }

    /// The image encoded as PNG.
    pub fn get_bytes(&self) -> Result<Vec<u8>, PhotonError> {
        let mut output = Vec::new();
        PngEncoder::new(&mut output)
            .write_image(
                self.pixels.as_raw(),
                self.width(),
                self.height(),
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|error| PhotonError(error.to_string()))?;
        Ok(output)
    }

    pub fn get_bytes_jpeg(&self, quality: u8) -> Result<Vec<u8>, PhotonError> {
        let rgb = DynamicImage::ImageRgba8(self.pixels.clone()).to_rgb8();
        let mut output = Vec::new();
        JpegEncoder::new_with_quality(&mut output, quality)
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|error| PhotonError(error.to_string()))?;
        Ok(output)
    }

    pub fn resize_lanczos3(&self, width: u32, height: u32) -> Self {
        Self {
            pixels: image::imageops::resize(&self.pixels, width, height, FilterType::Lanczos3),
        }
    }

    pub fn fliph(&mut self) {
        image::imageops::flip_horizontal_in_place(&mut self.pixels);
    }

    pub fn flipv(&mut self) {
        image::imageops::flip_vertical_in_place(&mut self.pixels);
    }
}

pub fn decode_dimensions(bytes: &[u8]) -> Option<(u32, u32, ImageFormat)> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    let (width, height) = reader.into_dimensions().ok()?;
    Some((width, height, format))
}
