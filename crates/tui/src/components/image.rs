use std::cell::RefCell;
use std::rc::Rc;

use crate::terminal_image::{
    ImageDimensions, ImageProtocol, ImageRenderOptions, allocate_image_id, get_image_dimensions,
    get_png_dimensions,
};
use crate::tui::{Component, RenderedLines, TuiEnv, rendered};
use crate::utils::truncate_to_width;

use super::text::StyleFn;

/// Converts base64 image data to base64 PNG data, or returns `None` if it cannot.
/// Called synchronously during rendering.
pub type ImageTranscoder = Rc<dyn Fn(&str, &str) -> Option<String>>;

const PNG_CACHE_LIMIT: usize = 32;

/// Session state shared by images: the terminal environment, the transcoder Kitty needs for
/// non-PNG data, and the source of randomness for Kitty image IDs.
pub struct ImageContext {
    pub env: TuiEnv,
    random: Rc<dyn Fn() -> f64>,
    transcoder: RefCell<Option<ImageTranscoder>>,
    png_cache: RefCell<Vec<(String, Option<String>)>>,
}

impl ImageContext {
    pub fn new(env: TuiEnv, random: Rc<dyn Fn() -> f64>) -> Self {
        Self {
            env,
            random,
            transcoder: RefCell::new(None),
            png_cache: RefCell::new(Vec::new()),
        }
    }

    /// Register the converter used for non-PNG images on Kitty-protocol terminals, which only accept PNG.
    /// Without one, such images render as text fallbacks.
    pub fn set_image_transcoder(&self, transcoder: Option<ImageTranscoder>) {
        *self.transcoder.borrow_mut() = transcoder;
        self.png_cache.borrow_mut().clear();
    }

    fn to_png(&self, base64_data: &str, mime_type: &str) -> Option<String> {
        let transcoder = self.transcoder.borrow().clone()?;
        let cached = {
            let cache = self.png_cache.borrow();
            cache
                .iter()
                .find(|(key, _)| key == base64_data)
                .map(|(_, png)| png.clone())
        };
        let png = match cached {
            Some(png) => png,
            None => transcoder(base64_data, mime_type),
        };
        let mut cache = self.png_cache.borrow_mut();
        cache.retain(|(key, _)| key != base64_data);
        cache.push((base64_data.to_string(), png.clone()));
        if cache.len() > PNG_CACHE_LIMIT {
            cache.remove(0);
        }
        png
    }
}

#[derive(Clone)]
pub struct ImageTheme {
    pub fallback_color: StyleFn,
}

#[derive(Clone, Debug, Default)]
pub struct ImageOptions {
    pub max_width_cells: Option<f64>,
    pub max_height_cells: Option<f64>,
    pub filename: Option<String>,
    /// Kitty image ID. If provided, reuses this ID (for animations/updates).
    pub image_id: Option<u64>,
}

pub struct Image {
    context: Rc<ImageContext>,
    base64_data: String,
    mime_type: String,
    dimensions: ImageDimensions,
    theme: ImageTheme,
    options: ImageOptions,
    image_id: Option<u64>,
    png_data: Option<String>,
    cached_lines: Option<RenderedLines>,
    cached_width: Option<i64>,
}

impl Image {
    pub fn new(
        context: Rc<ImageContext>,
        base64_data: &str,
        mime_type: &str,
        theme: ImageTheme,
        options: ImageOptions,
        dimensions: Option<ImageDimensions>,
    ) -> Self {
        let dimensions = dimensions
            .or_else(|| get_image_dimensions(base64_data, mime_type))
            .unwrap_or(ImageDimensions {
                width_px: 800.0,
                height_px: 600.0,
            });
        Self {
            image_id: options.image_id,
            context,
            base64_data: base64_data.to_string(),
            mime_type: mime_type.to_string(),
            dimensions,
            theme,
            options,
            png_data: None,
            cached_lines: None,
            cached_width: None,
        }
    }

    /// Get the Kitty image ID used by this image (if any).
    pub fn get_image_id(&self) -> Option<u64> {
        self.image_id
    }

    fn fallback_lines(&self, width: i64) -> Vec<String> {
        let fallback = self.context.env.images.borrow_mut().image_fallback(
            &*self.context.env.host,
            &self.mime_type,
            Some(self.dimensions),
            self.options.filename.as_deref(),
        );
        vec![
            truncate_to_width(
                &(self.theme.fallback_color)(&fallback),
                width as f64,
                "...",
                false,
            )
            .unwrap_or_default(),
        ]
    }
}

impl Component for Image {
    fn render(&mut self, width: i64) -> RenderedLines {
        if let Some(lines) = &self.cached_lines
            && self.cached_width == Some(width)
        {
            return Rc::clone(lines);
        }

        let max_width =
            1.0_f64.max(((width - 2) as f64).min(self.options.max_width_cells.unwrap_or(60.0)));
        let cell_dimensions = self.context.env.images.borrow().get_cell_dimensions();
        let default_max_height =
            1.0_f64.max((max_width * cell_dimensions.width_px / cell_dimensions.height_px).ceil());
        let max_height = self.options.max_height_cells.unwrap_or(default_max_height);

        let protocol = self
            .context
            .env
            .images
            .borrow_mut()
            .get_capabilities(&*self.context.env.host)
            .images;
        let mut data: Option<String> = Some(self.base64_data.clone());
        let mut dimensions = self.dimensions;
        if protocol == Some(ImageProtocol::Kitty) && self.mime_type != "image/png" {
            if self.png_data.is_none() {
                self.png_data = self.context.to_png(&self.base64_data, &self.mime_type);
            }
            data.clone_from(&self.png_data);
            if let Some(png) = &data {
                dimensions = get_png_dimensions(png).unwrap_or(dimensions);
            }
        }

        let lines = match (protocol, data) {
            (Some(protocol), Some(data)) => {
                if protocol == ImageProtocol::Kitty && self.image_id.is_none() {
                    self.image_id = Some(allocate_image_id((self.context.random)()));
                }
                let result = self.context.env.images.borrow_mut().render_image(
                    &*self.context.env.host,
                    &data,
                    dimensions,
                    &ImageRenderOptions {
                        max_width_cells: Some(max_width),
                        max_height_cells: Some(max_height),
                        image_id: self.image_id,
                        move_cursor: Some(false),
                        ..ImageRenderOptions::default()
                    },
                );
                match result {
                    Some(result) => {
                        if result.image_id.is_some() {
                            self.image_id = result.image_id;
                        }
                        let blank_rows = (result.rows - 1.0).max(0.0) as usize;
                        if protocol == ImageProtocol::Kitty {
                            let mut lines = vec![result.sequence];
                            lines.extend(std::iter::repeat_n(String::new(), blank_rows));
                            lines
                        } else {
                            let mut lines = vec![String::new(); blank_rows];
                            let move_up = if blank_rows > 0 {
                                format!("\x1b[{blank_rows}A")
                            } else {
                                String::new()
                            };
                            lines.push(format!("{move_up}{}", result.sequence));
                            lines
                        }
                    }
                    None => self.fallback_lines(width),
                }
            }
            _ => self.fallback_lines(width),
        };

        let lines = rendered(lines);
        self.cached_lines = Some(Rc::clone(&lines));
        self.cached_width = Some(width);
        lines
    }

    fn invalidate(&mut self) {
        self.cached_lines = None;
        self.cached_width = None;
    }
}
