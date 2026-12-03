//! Terminal capability detection and inline image encoding for the Kitty graphics protocol and
//! iTerm2's inline images, plus OSC 8 hyperlinks.
//!
//! The original keeps the capability cache, overrides, cell size, and Kitty image registry in
//! module globals. Here they live in [`TerminalImages`], so each caller owns its own state.

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::colors::TerminalColorMode;
use crate::js;
use crate::native_platform::Platform;
use crate::terminal_host::TerminalHost;
use crate::utils::visible_width;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageProtocol {
    Kitty,
    Iterm2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalCapabilities {
    pub images: Option<ImageProtocol>,
    pub true_color: bool,
    pub hyperlinks: bool,
}

/// Partial capabilities. `images: Some(None)` forces images off; `None` leaves detection alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapabilityOverrides {
    pub images: Option<Option<ImageProtocol>>,
    pub true_color: Option<bool>,
    pub hyperlinks: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellDimensions {
    pub width_px: f64,
    pub height_px: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageDimensions {
    pub width_px: f64,
    pub height_px: f64,
}

const DEFAULT_CELL_DIMENSIONS: CellDimensions = CellDimensions {
    width_px: 9.0,
    height_px: 18.0,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageRenderOptions {
    pub max_width_cells: Option<f64>,
    pub max_height_cells: Option<f64>,
    pub preserve_aspect_ratio: Option<bool>,
    /// Kitty image ID. If provided, reuses/replaces existing image with this ID.
    pub image_id: Option<u64>,
    /// Whether Kitty should apply its default cursor movement after placement.
    pub move_cursor: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderedImage {
    pub sequence: String,
    pub columns: f64,
    pub rows: f64,
    pub image_id: Option<u64>,
}

fn env_set(host: &dyn TerminalHost, name: &str) -> bool {
    host.env(name).is_some_and(|value| !value.is_empty())
}

fn env_lower(host: &dyn TerminalHost, name: &str) -> String {
    host.env(name).unwrap_or_default().to_lowercase()
}

/// Checks whether the attached tmux client forwards OSC 8 hyperlinks to the outer terminal.
/// On any error falls back to `false`.
pub fn probe_tmux_hyperlinks(host: &dyn TerminalHost) -> bool {
    host.tmux_client_termfeatures().is_some_and(|features| {
        features
            .split(',')
            .any(|feature| feature.trim() == "hyperlinks")
    })
}

fn detect_capabilities_from_environment(
    host: &dyn TerminalHost,
    tmux_forwards_hyperlink: &mut dyn FnMut() -> bool,
) -> TerminalCapabilities {
    let term_program = env_lower(host, "TERM_PROGRAM");
    let terminal_emulator = env_lower(host, "TERMINAL_EMULATOR");
    let term = env_lower(host, "TERM");
    let color_term = env_lower(host, "COLORTERM");
    let has_true_color_hint =
        color_term == "truecolor" || color_term == "24bit" || term.ends_with("-direct");
    let is_windows_console = host.platform() == Platform::Win32;
    let caps = |images, true_color, hyperlinks| TerminalCapabilities {
        images,
        true_color,
        hyperlinks,
    };
    let kitty = Some(ImageProtocol::Kitty);

    if env_set(host, "TMUX") || term.starts_with("tmux") {
        return caps(None, has_true_color_hint, tmux_forwards_hyperlink());
    }

    if term.starts_with("screen") {
        return caps(None, term.ends_with("-direct"), false);
    }

    if term_program == "herdr" {
        return caps(kitty, has_true_color_hint, true);
    }

    if term_program == "rex" {
        return caps(kitty, true, true);
    }

    if term_program == "orca"
        && host
            .env("ORCA_IMAGE_PROTOCOL")
            .is_some_and(|value| value == "kitty")
    {
        return caps(kitty, true, true);
    }

    if env_set(host, "KITTY_WINDOW_ID") || term_program == "kitty" {
        return caps(kitty, true, true);
    }

    if term_program == "ghostty"
        || term.contains("ghostty")
        || env_set(host, "GHOSTTY_RESOURCES_DIR")
    {
        return caps(kitty, true, true);
    }

    if env_set(host, "WEZTERM_PANE") || term_program == "wezterm" {
        return caps(kitty, true, true);
    }

    if term_program == "warpterminal"
        || env_set(host, "WARP_SESSION_ID")
        || env_set(host, "WARP_TERMINAL_SESSION_UUID")
    {
        return caps(kitty, true, true);
    }

    if env_set(host, "ITERM_SESSION_ID") || term_program == "iterm.app" {
        return caps(Some(ImageProtocol::Iterm2), true, true);
    }

    if env_set(host, "WT_SESSION") {
        return caps(None, true, true);
    }

    let is_alacritty = term_program == "alacritty"
        || term.starts_with("alacritty")
        || env_set(host, "ALACRITTY_WINDOW_ID");
    if is_alacritty || term_program == "vscode" || term_program == "zed" {
        return caps(None, true, true);
    }

    if terminal_emulator == "jetbrains-jediterm" {
        return caps(None, true, false);
    }

    if is_windows_console {
        return caps(None, true, false);
    }

    caps(None, has_true_color_hint, false)
}

fn parse_boolean_capability_override(value: Option<&str>) -> Option<bool> {
    match value {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

/// Detect capabilities, probing tmux through the host when the terminal runs under tmux.
pub fn detect_capabilities(host: &dyn TerminalHost) -> TerminalCapabilities {
    detect_capabilities_with(host, &mut || probe_tmux_hyperlinks(host))
}

pub fn detect_capabilities_with(
    host: &dyn TerminalHost,
    tmux_forwards_hyperlink: &mut dyn FnMut() -> bool,
) -> TerminalCapabilities {
    let hyperlinks = parse_boolean_capability_override(host.env("PI_HYPERLINKS").as_deref());
    let mut detected = match hyperlinks {
        None => detect_capabilities_from_environment(host, tmux_forwards_hyperlink),
        Some(forced) => detect_capabilities_from_environment(host, &mut || forced),
    };
    match host
        .env("PI_IMAGE_PROTOCOL")
        .map(|value| value.to_lowercase())
        .as_deref()
    {
        Some("kitty") => detected.images = Some(ImageProtocol::Kitty),
        Some("iterm2") => detected.images = Some(ImageProtocol::Iterm2),
        Some("none" | "0") => detected.images = None,
        _ => {}
    }
    if let Some(true_color) =
        parse_boolean_capability_override(host.env("PI_TRUE_COLOR").as_deref())
    {
        detected.true_color = true_color;
    }
    if let Some(hyperlinks) = hyperlinks {
        detected.hyperlinks = hyperlinks;
    }
    detected
}

const KITTY_PREFIX: &str = "\x1b_G";
const ITERM2_PREFIX: &str = "\x1b]1337;File=";
const KITTY_CHUNK_SIZE: usize = 4096;

pub fn is_image_line(line: &str) -> bool {
    line.starts_with(KITTY_PREFIX)
        || line.starts_with(ITERM2_PREFIX)
        || line.contains(KITTY_PREFIX)
        || line.contains(ITERM2_PREFIX)
}

/// Cells covered by the image placement on an image line. Rows are relative to the line; columns
/// are absolute, with `end_col` exclusive and infinite when the image width cannot be read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageLineExtent {
    pub first_row: f64,
    pub last_row: f64,
    pub start_col: f64,
    pub end_col: f64,
}

fn replace_matches_with_empty(regex: &regress::Regex, text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut last = 0;
    for found in regex.find_iter(text) {
        let range = found.range();
        output.push_str(&text[last..range.start]);
        last = range.end;
    }
    output.push_str(&text[last..]);
    output
}

/// Remove Kitty and iTerm2 image sequences, including iTerm2's cursor-up prefix, keeping the text.
pub fn strip_image_sequences(line: &str) -> String {
    let without_kitty = replace_matches_with_empty(js::regex!(r"\x1b_G[^\x1b]*\x1b\\", ""), line);
    replace_matches_with_empty(
        js::regex!(r"(?:\x1b\[\d+A)?\x1b\]1337;File=[^\x07]*\x07", ""),
        &without_kitty,
    )
}

/// Generate an image ID in `[1, 0x7fffffff]` for the Kitty graphics protocol from a random value in
/// `[0, 1)`.
pub fn allocate_image_id(random: f64) -> u64 {
    (random * f64::from(0x7fff_ffff_u32)).floor() as u64 + 1
}

fn is_truthy_number(value: Option<f64>) -> Option<f64> {
    value.filter(|value| *value != 0.0 && !value.is_nan())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KittyEncodeOptions {
    pub columns: Option<f64>,
    pub rows: Option<f64>,
    pub image_id: Option<u64>,
    /// Whether Kitty should apply its default cursor movement after placement. Default: true.
    pub move_cursor: Option<bool>,
}

pub fn encode_kitty(base64_data: &str, options: &KittyEncodeOptions) -> String {
    let mut params: Vec<String> = vec!["a=T".into(), "f=100".into(), "q=2".into()];

    if options.move_cursor == Some(false) {
        params.push("C=1".into());
    }
    if let Some(columns) = is_truthy_number(options.columns) {
        params.push(format!("c={}", js::number_string(columns)));
    }
    if let Some(rows) = is_truthy_number(options.rows) {
        params.push(format!("r={}", js::number_string(rows)));
    }
    if let Some(image_id) = options.image_id.filter(|id| *id != 0) {
        params.push(format!("i={image_id}"));
    }
    let params = params.join(",");

    let chars: Vec<char> = base64_data.chars().collect();
    if chars.len() <= KITTY_CHUNK_SIZE {
        return format!("\x1b_G{params};{base64_data}\x1b\\");
    }

    let mut chunks = String::new();
    let mut offset = 0;
    let mut is_first = true;
    while offset < chars.len() {
        let end = (offset + KITTY_CHUNK_SIZE).min(chars.len());
        let chunk: String = chars[offset..end].iter().collect();
        let is_last = offset + KITTY_CHUNK_SIZE >= chars.len();
        if is_first {
            chunks.push_str(&format!("\x1b_G{params},m=1;{chunk}\x1b\\"));
            is_first = false;
        } else if is_last {
            chunks.push_str(&format!("\x1b_Gm=0;{chunk}\x1b\\"));
        } else {
            chunks.push_str(&format!("\x1b_Gm=1;{chunk}\x1b\\"));
        }
        offset += KITTY_CHUNK_SIZE;
    }
    chunks
}

/// Delete a Kitty graphics image by ID. Uses uppercase `I` to also free the image data.
pub fn delete_kitty_image(image_id: u64) -> String {
    format!("\x1b_Ga=d,d=I,i={image_id},q=2\x1b\\")
}

/// Delete all visible Kitty graphics images. Uses uppercase `A` to also free the image data.
pub fn delete_all_kitty_images() -> String {
    "\x1b_Ga=d,d=A,q=2\x1b\\".into()
}

/// Delete all visible Kitty placements while retaining their uploaded image data.
pub fn delete_all_kitty_placements() -> String {
    "\x1b_Ga=d,d=a,q=2\x1b\\".into()
}

#[derive(Clone, Debug, PartialEq)]
pub enum ITerm2Size {
    Cells(f64),
    Text(String),
}

impl ITerm2Size {
    fn text(&self) -> String {
        match self {
            Self::Cells(value) => js::number_string(*value),
            Self::Text(value) => value.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ITerm2EncodeOptions {
    pub width: Option<ITerm2Size>,
    pub height: Option<ITerm2Size>,
    pub name: Option<String>,
    pub preserve_aspect_ratio: Option<bool>,
    pub inline: Option<bool>,
}

fn base64_decoded_length(base64_data: &str) -> usize {
    let chars: Vec<char> = base64_data.chars().collect();
    let mut len = chars.len();
    if chars.last() == Some(&'=') {
        len -= 1;
    }
    if len > 1 && chars[len - 1] == '=' {
        len -= 1;
    }
    (len * 3) >> 2
}

pub fn encode_iterm2(base64_data: &str, options: &ITerm2EncodeOptions) -> String {
    let mut params: Vec<String> = vec![
        format!("inline={}", u8::from(options.inline != Some(false))),
        format!("size={}", base64_decoded_length(base64_data)),
    ];

    if let Some(width) = &options.width {
        params.push(format!("width={}", width.text()));
    }
    if let Some(height) = &options.height {
        params.push(format!("height={}", height.text()));
    }
    if let Some(name) = options.name.as_deref().filter(|name| !name.is_empty()) {
        params.push(format!("name={}", STANDARD.encode(name)));
    }
    if options.preserve_aspect_ratio == Some(false) {
        params.push("preserveAspectRatio=0".into());
    }

    format!("\x1b]1337;File={}:{base64_data}\x07", params.join(";"))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageCellSize {
    pub columns: f64,
    pub rows: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KittyImageMetadata {
    pub image_id: u64,
    pub columns: f64,
    pub rows: f64,
    pub width_px: f64,
    pub height_px: f64,
}

#[derive(Clone, Copy, Debug)]
struct RegisteredKittyImageMetadata {
    metadata: KittyImageMetadata,
    transmission_generation: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KittyImagePlacement {
    pub image_id: u64,
    pub transmission_generation: u64,
    pub transmission_bytes: f64,
    pub estimated_decoded_bytes: f64,
    pub rows: f64,
    pub sequence: String,
    pub replacement_line: String,
}

const KITTY_PLACEMENT_CONTROL_KEYS: [&str; 17] = [
    "i", "p", "x", "y", "w", "h", "X", "Y", "c", "r", "C", "U", "z", "P", "Q", "H", "V",
];

const MAX_KITTY_IMAGE_METADATA: usize = 1000;

struct KittyCommand<'a> {
    start: usize,
    controls: &'a str,
    end: usize,
}

fn find_kitty_command(line: &str) -> Option<KittyCommand<'_>> {
    let start = line.find(KITTY_PREFIX)?;
    let controls_start = start + KITTY_PREFIX.len();
    let semicolon = line[controls_start..].find(';')?;
    Some(KittyCommand {
        start,
        controls: &line[controls_start..controls_start + semicolon],
        end: controls_start + semicolon + 1,
    })
}

fn control_digits<'a>(controls: &'a str, key: &str) -> Option<&'a str> {
    controls.split(',').find_map(|control| {
        let digits = control.strip_prefix(key)?.strip_prefix('=')?;
        (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(digits)
    })
}

fn has_control(controls: &str, control: &str) -> bool {
    controls.split(',').any(|candidate| candidate == control)
}

fn explicit_kitty_image_rows(controls: &str) -> Option<f64> {
    let rows = control_digits(controls, "r")?.parse::<f64>().ok()?;
    (rows > 0.0).then_some(rows)
}

fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

fn choose_less_distorted_cell_count(upper_count: f64, ideal_count: f64) -> f64 {
    if upper_count <= 1.0 {
        return upper_count;
    }

    let lower_count = upper_count - 1.0;
    let upper_distortion = js_max(upper_count / ideal_count, ideal_count / upper_count);
    let lower_distortion = js_max(lower_count / ideal_count, ideal_count / lower_count);
    if lower_distortion < upper_distortion {
        lower_count
    } else {
        upper_count
    }
}

pub fn calculate_image_cell_size(
    image_dimensions: ImageDimensions,
    max_width_cells: f64,
    max_height_cells: Option<f64>,
    cell_dimensions: CellDimensions,
    optimize_aspect_ratio: bool,
) -> ImageCellSize {
    let max_width = js_max(1.0, max_width_cells.floor());
    let max_height = max_height_cells.map(|cells| js_max(1.0, cells.floor()));
    let image_width = js_max(1.0, image_dimensions.width_px);
    let image_height = js_max(1.0, image_dimensions.height_px);

    let width_scale = (max_width * cell_dimensions.width_px) / image_width;
    let height_scale = match max_height {
        None => width_scale,
        Some(max_height) => (max_height * cell_dimensions.height_px) / image_height,
    };
    let scale = js_min(width_scale, height_scale);

    let scaled_width_px = image_width * scale;
    let scaled_height_px = image_height * scale;
    let mut columns = js_max(
        1.0,
        js_min(
            max_width,
            (scaled_width_px / cell_dimensions.width_px).ceil(),
        ),
    );
    let height_rows = scaled_height_px / cell_dimensions.height_px;
    let mut rows = js_max(1.0, height_rows.ceil());
    if let Some(max_height) = max_height {
        rows = js_min(max_height, rows);
    }

    if !optimize_aspect_ratio {
        return ImageCellSize { columns, rows };
    }

    if width_scale <= height_scale {
        let ideal_rows = (columns * cell_dimensions.width_px * image_height)
            / (image_width * cell_dimensions.height_px);
        rows = choose_less_distorted_cell_count(rows, ideal_rows);
    } else {
        let ideal_columns = (rows * cell_dimensions.height_px * image_width)
            / (image_height * cell_dimensions.width_px);
        columns = choose_less_distorted_cell_count(columns, ideal_columns);
    }

    ImageCellSize { columns, rows }
}

pub fn calculate_image_rows(
    image_dimensions: ImageDimensions,
    target_width_cells: f64,
    cell_dimensions: CellDimensions,
) -> f64 {
    calculate_image_cell_size(
        image_dimensions,
        target_width_cells,
        None,
        cell_dimensions,
        false,
    )
    .rows
}

fn decode_base64(base64_data: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(base64_data.len() * 3 / 4);
    let mut accumulator: u32 = 0;
    let mut bits = 0;
    for ch in base64_data.chars() {
        let value = match ch {
            'A'..='Z' => ch as u32 - 'A' as u32,
            'a'..='z' => ch as u32 - 'a' as u32 + 26,
            '0'..='9' => ch as u32 - '0' as u32 + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            '=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((accumulator >> bits) & 0xff) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    bytes
}

fn read_u16_be(buffer: &[u8], offset: usize) -> f64 {
    f64::from(u16::from_be_bytes([buffer[offset], buffer[offset + 1]]))
}

fn read_u16_le(buffer: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buffer[offset], buffer[offset + 1]])
}

fn read_u32_le(buffer: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buffer[offset],
        buffer[offset + 1],
        buffer[offset + 2],
        buffer[offset + 3],
    ])
}

fn dimensions(width: f64, height: f64) -> ImageDimensions {
    ImageDimensions {
        width_px: width,
        height_px: height,
    }
}

pub fn get_png_dimensions(base64_data: &str) -> Option<ImageDimensions> {
    let buffer = decode_base64(base64_data);
    if buffer.len() < 24 {
        return None;
    }
    if buffer[..4] != [0x89, 0x50, 0x4e, 0x47] {
        return None;
    }
    let read = |offset: usize| {
        f64::from(u32::from_be_bytes([
            buffer[offset],
            buffer[offset + 1],
            buffer[offset + 2],
            buffer[offset + 3],
        ]))
    };
    Some(dimensions(read(16), read(20)))
}

pub fn get_jpeg_dimensions(base64_data: &str) -> Option<ImageDimensions> {
    let buffer = decode_base64(base64_data);
    if buffer.len() < 2 {
        return None;
    }
    if buffer[0] != 0xff || buffer[1] != 0xd8 {
        return None;
    }

    let mut offset = 2;
    while offset + 9 < buffer.len() {
        if buffer[offset] != 0xff {
            offset += 1;
            continue;
        }

        let marker = buffer[offset + 1];
        if (0xc0..=0xc2).contains(&marker) {
            let height = read_u16_be(&buffer, offset + 5);
            let width = read_u16_be(&buffer, offset + 7);
            return Some(dimensions(width, height));
        }

        if offset + 3 >= buffer.len() {
            return None;
        }
        let length = read_u16_be(&buffer, offset + 2) as usize;
        if length < 2 {
            return None;
        }
        offset += 2 + length;
    }
    None
}

pub fn get_gif_dimensions(base64_data: &str) -> Option<ImageDimensions> {
    let buffer = decode_base64(base64_data);
    if buffer.len() < 10 {
        return None;
    }
    let signature = &buffer[..6];
    if signature != b"GIF87a" && signature != b"GIF89a" {
        return None;
    }
    Some(dimensions(
        f64::from(read_u16_le(&buffer, 6)),
        f64::from(read_u16_le(&buffer, 8)),
    ))
}

pub fn get_webp_dimensions(base64_data: &str) -> Option<ImageDimensions> {
    let buffer = decode_base64(base64_data);
    if buffer.len() < 30 {
        return None;
    }
    if &buffer[..4] != b"RIFF" || &buffer[8..12] != b"WEBP" {
        return None;
    }

    match &buffer[12..16] {
        b"VP8 " => {
            let width = read_u16_le(&buffer, 26) & 0x3fff;
            let height = read_u16_le(&buffer, 28) & 0x3fff;
            Some(dimensions(f64::from(width), f64::from(height)))
        }
        b"VP8L" => {
            let bits = read_u32_le(&buffer, 21);
            let width = (bits & 0x3fff) + 1;
            let height = ((bits >> 14) & 0x3fff) + 1;
            Some(dimensions(f64::from(width), f64::from(height)))
        }
        b"VP8X" => {
            let channel = |offset: usize| {
                u32::from(buffer[offset])
                    | (u32::from(buffer[offset + 1]) << 8)
                    | (u32::from(buffer[offset + 2]) << 16)
            };
            Some(dimensions(
                f64::from(channel(24) + 1),
                f64::from(channel(27) + 1),
            ))
        }
        _ => None,
    }
}

pub fn get_image_dimensions(base64_data: &str, mime_type: &str) -> Option<ImageDimensions> {
    match mime_type {
        "image/png" => get_png_dimensions(base64_data),
        "image/jpeg" => get_jpeg_dimensions(base64_data),
        "image/gif" => get_gif_dimensions(base64_data),
        "image/webp" => get_webp_dimensions(base64_data),
        _ => None,
    }
}

/// Longest URL that [`hyperlink`] wraps in an OSC 8 sequence. Real links are far shorter.
const MAX_HYPERLINK_URL_LENGTH: usize = 8192;

/// Wrap text in an OSC 8 hyperlink sequence.
///
/// URLs longer than 8192 UTF-16 units are not linked: wrapping re-opens the link on every line
/// with the full URL, so a multi-megabyte URL would grow memory quadratically.
pub fn hyperlink(text: &str, url: &str) -> String {
    if js::utf16_len(url) > MAX_HYPERLINK_URL_LENGTH {
        return text.to_string();
    }
    format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
}

fn shorten_image_path(host: &dyn TerminalHost, filename: &str) -> String {
    if let Some(home) = host.home_dir().filter(|home| !home.is_empty())
        && (filename == home
            || filename.starts_with(&format!("{home}/"))
            || filename.starts_with(&format!("{home}\\")))
    {
        return format!("~{}", &filename[home.len()..]);
    }
    filename.to_string()
}

fn percent_encode_path_byte(byte: u8, output: &mut String) {
    if byte.is_ascii_alphanumeric() || b"!$&'()*+,-.:;=@_".contains(&byte) {
        output.push(char::from(byte));
    } else {
        output.push_str(&format!("%{byte:02X}"));
    }
}

fn resolve_segments(path: &str, separators: &[char]) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for part in path.split(separators) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part.to_string()),
        }
    }
    parts
}

fn encode_segments(segments: &[String], keep_trailing_slash: bool) -> String {
    let mut output = String::new();
    for segment in segments {
        output.push('/');
        for byte in segment.bytes() {
            percent_encode_path_byte(byte, &mut output);
        }
    }
    if keep_trailing_slash {
        output.push('/');
    }
    output
}

/// The `href` of `url.pathToFileURL(path)` for an absolute path.
pub fn path_to_file_url(platform: Platform, path: &str) -> String {
    let trailing = path.ends_with('/') || (platform == Platform::Win32 && path.ends_with('\\'));
    if platform == Platform::Win32 {
        let unc = path
            .strip_prefix("\\\\")
            .or_else(|| path.strip_prefix("//"));
        if let Some(rest) = unc {
            let (host, tail) = rest.split_once(['\\', '/']).unwrap_or((rest, ""));
            let segments = resolve_segments(tail, &['\\', '/']);
            return format!(
                "file://{}{}",
                host.to_lowercase(),
                encode_segments(&segments, trailing && !segments.is_empty())
            );
        }
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let segments = resolve_segments(&path[2..], &['\\', '/']);
            let drive = char::from(bytes[0]);
            return format!(
                "file:///{drive}:{}",
                if segments.is_empty() {
                    "/".to_string()
                } else {
                    encode_segments(&segments, trailing)
                }
            );
        }
    }
    let segments = resolve_segments(path, &['/']);
    if segments.is_empty() {
        return "file:///".into();
    }
    format!("file://{}", encode_segments(&segments, trailing))
}

fn is_absolute_path(platform: Platform, path: &str) -> bool {
    if path.starts_with('/') {
        return true;
    }
    if platform != Platform::Win32 {
        return false;
    }
    let bytes = path.as_bytes();
    path.starts_with('\\')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

#[derive(Debug)]
pub struct TerminalImages {
    cached_capabilities: Option<TerminalCapabilities>,
    capability_overrides: CapabilityOverrides,
    cell_dimensions: CellDimensions,
    kitty_image_metadata: HashMap<u64, RegisteredKittyImageMetadata>,
    kitty_transmission_generation: u64,
    max_kitty_image_rows: f64,
}

impl Default for TerminalImages {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalImages {
    pub fn new() -> Self {
        Self {
            cached_capabilities: None,
            capability_overrides: CapabilityOverrides::default(),
            cell_dimensions: DEFAULT_CELL_DIMENSIONS,
            kitty_image_metadata: HashMap::new(),
            kitty_transmission_generation: 0,
            max_kitty_image_rows: 0.0,
        }
    }

    pub fn get_cell_dimensions(&self) -> CellDimensions {
        self.cell_dimensions
    }

    /// Update the cell size, for example when the terminal answers a cell-size query.
    pub fn set_cell_dimensions(&mut self, dimensions: CellDimensions) {
        self.cell_dimensions = dimensions;
    }

    pub fn get_capabilities(&mut self, host: &dyn TerminalHost) -> TerminalCapabilities {
        if let Some(cached) = self.cached_capabilities {
            return cached;
        }
        let overrides = self.capability_overrides;
        let mut capabilities = match overrides.hyperlinks {
            None => detect_capabilities(host),
            Some(forced) => detect_capabilities_with(host, &mut || forced),
        };
        if let Some(images) = overrides.images {
            capabilities.images = images;
        }
        if let Some(true_color) = overrides.true_color {
            capabilities.true_color = true_color;
        }
        if let Some(hyperlinks) = overrides.hyperlinks {
            capabilities.hyperlinks = hyperlinks;
        }
        self.cached_capabilities = Some(capabilities);
        capabilities
    }

    pub fn get_terminal_color_mode(&self, capabilities: TerminalCapabilities) -> TerminalColorMode {
        if capabilities.true_color {
            TerminalColorMode::Truecolor
        } else {
            TerminalColorMode::Ansi256
        }
    }

    pub fn reset_capabilities_cache(&mut self) {
        self.cached_capabilities = None;
    }

    /// Override selected auto-detected capabilities.
    pub fn set_capability_overrides(&mut self, overrides: CapabilityOverrides) {
        if self.capability_overrides == overrides {
            return;
        }
        self.capability_overrides = overrides;
        self.cached_capabilities = None;
    }

    /// Override the cached capabilities. Useful in tests to exercise both code paths.
    pub fn set_capabilities(&mut self, capabilities: TerminalCapabilities) {
        self.cached_capabilities = Some(capabilities);
    }

    pub fn register_kitty_image_metadata(&mut self, metadata: KittyImageMetadata) {
        self.kitty_transmission_generation += 1;
        self.max_kitty_image_rows = js_max(self.max_kitty_image_rows, metadata.rows);
        self.kitty_image_metadata.insert(
            metadata.image_id,
            RegisteredKittyImageMetadata {
                metadata,
                transmission_generation: self.kitty_transmission_generation,
            },
        );
        if self.kitty_image_metadata.len() > MAX_KITTY_IMAGE_METADATA
            && let Some(oldest) = self
                .kitty_image_metadata
                .iter()
                .min_by_key(|(_, registered)| registered.transmission_generation)
                .map(|(image_id, _)| *image_id)
        {
            self.kitty_image_metadata.remove(&oldest);
        }
    }

    /// Return the row height of the tallest Kitty image registered so far.
    pub fn get_max_kitty_image_rows(&self) -> f64 {
        self.max_kitty_image_rows
    }

    fn registered_from_controls(&self, controls: &str) -> Option<RegisteredKittyImageMetadata> {
        let image_id = control_digits(controls, "i")?.parse::<u64>().ok()?;
        self.kitty_image_metadata.get(&image_id).copied()
    }

    pub fn get_kitty_image_metadata(&self, line: &str) -> Option<KittyImageMetadata> {
        let command = find_kitty_command(line)?;
        self.registered_from_controls(command.controls)
            .map(|registered| registered.metadata)
    }

    /// Read the number of rows covered by an image placement without scanning its payload.
    pub fn get_kitty_image_placement_rows(&self, line: &str) -> Option<f64> {
        let command = find_kitty_command(line)?;
        if let Some(rows) = explicit_kitty_image_rows(command.controls) {
            return Some(rows);
        }
        self.registered_from_controls(command.controls)
            .map(|registered| registered.metadata.rows)
    }

    /// Return the cells an image line draws over. Kitty places the image at the line and extends
    /// it downward; iTerm2 lines move the cursor up before drawing, so the image ends at the line.
    pub fn get_image_line_extent(&self, line: &str) -> Option<ImageLineExtent> {
        if let Some(kitty_start) = line.find(KITTY_PREFIX) {
            let controls = find_kitty_command(line)
                .map(|command| command.controls)
                .unwrap_or("");
            let columns = match control_digits(controls, "c") {
                Some(value) => value.parse::<f64>().ok(),
                None => self
                    .registered_from_controls(controls)
                    .map(|registered| registered.metadata.columns),
            };
            let start_col = visible_width(&line[..kitty_start]);
            let rows = self.get_kitty_image_placement_rows(line).unwrap_or(1.0);
            return Some(ImageLineExtent {
                first_row: 0.0,
                last_row: rows - 1.0,
                start_col,
                end_col: start_col + columns.unwrap_or(f64::INFINITY),
            });
        }
        let iterm2_start = line.find(ITERM2_PREFIX)?;
        let before = &line[..iterm2_start];
        let move_up = js::regex!(r"\x1b\[(\d+)A$", "").find(before);
        let column_value = js::regex!(r"[;=]width=(\d+)[;:]", "")
            .find(&line[iterm2_start..])
            .and_then(|found| found.group(1))
            .and_then(|range| line[iterm2_start..][range].parse::<f64>().ok());
        let start_col = visible_width(match &move_up {
            Some(found) => &before[..found.range().start],
            None => before,
        });
        let first_row = move_up
            .as_ref()
            .and_then(|found| found.group(1))
            .and_then(|range| before[range].parse::<f64>().ok())
            .map_or(0.0, |rows| -rows);
        Some(ImageLineExtent {
            first_row,
            last_row: 0.0,
            start_col,
            end_col: start_col + column_value.unwrap_or(f64::INFINITY),
        })
    }

    /// Build a placement-only command for an image line emitted by [`Self::render_image`].
    pub fn get_kitty_image_placement(&self, line: &str) -> Option<KittyImagePlacement> {
        let first = find_kitty_command(line)?;
        let registered = self.registered_from_controls(first.controls)?;
        let metadata = registered.metadata;
        let match_index = first.start;
        let match_controls = first.controls;

        let mut command_start = first.start;
        let mut command_controls = first.controls;
        let transmission_end;
        loop {
            let terminator = line[command_start + KITTY_PREFIX.len()..].find("\x1b\\")?
                + command_start
                + KITTY_PREFIX.len();
            let end = terminator + 2;
            if !has_control(command_controls, "m=1") {
                transmission_end = end;
                break;
            }
            command_start = end;
            if !line[command_start..].starts_with(KITTY_PREFIX) {
                return None;
            }
            let controls_end = line[command_start + KITTY_PREFIX.len()..].find(';')?
                + command_start
                + KITTY_PREFIX.len();
            command_controls = &line[command_start + KITTY_PREFIX.len()..controls_end];
        }

        let controls: Vec<&str> = match_controls
            .split(',')
            .filter(|control| {
                KITTY_PLACEMENT_CONTROL_KEYS
                    .contains(&control.split('=').next().unwrap_or_default())
            })
            .collect();
        let sequence = format!("\x1b_Ga=p,q=2,{}\x1b\\", controls.join(","));
        Some(KittyImagePlacement {
            image_id: metadata.image_id,
            transmission_generation: registered.transmission_generation,
            transmission_bytes: js::utf16_len(&line[match_index..transmission_end]) as f64,
            estimated_decoded_bytes: metadata.width_px * metadata.height_px * 4.0,
            rows: explicit_kitty_image_rows(match_controls).unwrap_or(metadata.rows),
            replacement_line: format!(
                "{}{sequence}{}",
                &line[..match_index],
                &line[transmission_end..]
            ),
            sequence,
        })
    }

    pub fn crop_kitty_image_line(&self, line: &str, hidden_rows: f64, visible_rows: f64) -> String {
        let Some(metadata) = self.get_kitty_image_metadata(line) else {
            return line.to_string();
        };
        let Some(command) = find_kitty_command(line) else {
            return line.to_string();
        };
        if hidden_rows < 0.0 || hidden_rows >= metadata.rows || visible_rows <= 0.0 {
            return line.to_string();
        }
        let cropped_rows = js_min(visible_rows, metadata.rows - hidden_rows);
        if hidden_rows == 0.0 && cropped_rows == metadata.rows {
            return line.to_string();
        }
        let source_y = ((metadata.height_px * hidden_rows) / metadata.rows).floor();
        let source_end =
            ((metadata.height_px * (hidden_rows + cropped_rows)) / metadata.rows).ceil();
        let source_height = js_max(1.0, js_min(metadata.height_px, source_end) - source_y);
        let mut controls: Vec<String> = command
            .controls
            .split(',')
            .filter(|control| {
                !(control.starts_with("y=")
                    || control.starts_with("h=")
                    || control.starts_with("r="))
            })
            .map(str::to_string)
            .collect();
        controls.push(format!("y={}", js::number_string(source_y)));
        controls.push(format!("h={}", js::number_string(source_height)));
        controls.push(format!("r={}", js::number_string(cropped_rows)));
        format!(
            "{}\x1b_G{};{}",
            &line[..command.start],
            controls.join(","),
            &line[command.end..]
        )
    }

    pub fn render_image(
        &mut self,
        host: &dyn TerminalHost,
        base64_data: &str,
        image_dimensions: ImageDimensions,
        options: &ImageRenderOptions,
    ) -> Option<RenderedImage> {
        let protocol = self.get_capabilities(host).images?;

        let max_width = options.max_width_cells.unwrap_or(80.0);
        let size = calculate_image_cell_size(
            image_dimensions,
            max_width,
            options.max_height_cells,
            self.cell_dimensions,
            protocol == ImageProtocol::Kitty,
        );

        match protocol {
            ImageProtocol::Kitty => {
                if let Some(image_id) = options.image_id {
                    self.register_kitty_image_metadata(KittyImageMetadata {
                        image_id,
                        columns: size.columns,
                        rows: size.rows,
                        width_px: image_dimensions.width_px,
                        height_px: image_dimensions.height_px,
                    });
                }
                let sequence = encode_kitty(
                    base64_data,
                    &KittyEncodeOptions {
                        columns: Some(size.columns),
                        rows: Some(size.rows),
                        image_id: options.image_id,
                        move_cursor: options.move_cursor,
                    },
                );
                Some(RenderedImage {
                    sequence,
                    columns: size.columns,
                    rows: size.rows,
                    image_id: options.image_id,
                })
            }
            ImageProtocol::Iterm2 => {
                let sequence = encode_iterm2(
                    base64_data,
                    &ITerm2EncodeOptions {
                        width: Some(ITerm2Size::Cells(size.columns)),
                        height: Some(ITerm2Size::Text("auto".into())),
                        preserve_aspect_ratio: Some(options.preserve_aspect_ratio.unwrap_or(true)),
                        ..ITerm2EncodeOptions::default()
                    },
                );
                Some(RenderedImage {
                    sequence,
                    columns: size.columns,
                    rows: size.rows,
                    image_id: None,
                })
            }
        }
    }

    /// Text fallback when the terminal cannot render inline images. Absolute paths are shown
    /// shortened (`~/...`) and, when OSC 8 hyperlinks are available, linked to `file://`.
    pub fn image_fallback(
        &mut self,
        host: &dyn TerminalHost,
        mime_type: &str,
        dimensions: Option<ImageDimensions>,
        filename: Option<&str>,
    ) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(filename) = filename.filter(|filename| !filename.is_empty()) {
            let display = shorten_image_path(host, filename);
            let platform = host.platform();
            if self.get_capabilities(host).hyperlinks && is_absolute_path(platform, filename) {
                parts.push(hyperlink(&display, &path_to_file_url(platform, filename)));
            } else {
                parts.push(display);
            }
        }
        parts.push(format!("[{mime_type}]"));
        if let Some(dimensions) = dimensions {
            parts.push(format!(
                "{}x{}",
                js::number_string(dimensions.width_px),
                js::number_string(dimensions.height_px)
            ));
        }
        format!("[Image: {}]", parts.join(" "))
    }
}
