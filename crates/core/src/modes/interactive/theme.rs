use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use indexmap::IndexMap;
use pixy_tui::{
    colors::{
        Color, TerminalColorMode, background_ansi, color_to_hex, color_to_oklch, foreground_ansi,
        indexed_color, parse_color,
    },
    components::markdown::MarkdownTheme,
    native_platform::{NativePlatformHelper, Platform},
    terminal_host::{LocalTime, TerminalHost},
    terminal_image::detect_capabilities_with,
};
use serde_json::Value;

use crate::{
    config::get_custom_themes_dir,
    core::{
        export_html::ExportTheme, session_environment::SessionEnvironment, source_info::SourceInfo,
    },
    utils::{
        syntax_highlight::{HighlightEngine, HighlightOptions, HighlightTheme, highlight},
        text::strip_bom,
    },
};

mod schema;
mod tokens;

pub use schema::validate_theme_json;
pub use tokens::THEME_TOKENS;

struct EnvironmentHost<'a>(&'a SessionEnvironment);

impl TerminalHost for EnvironmentHost<'_> {
    fn env(&self, name: &str) -> Option<String> {
        self.0.env(name)
    }

    fn platform(&self) -> Platform {
        Platform::current()
    }

    fn home_dir(&self) -> Option<String> {
        Some(self.0.home_dir().to_string_lossy().into_owned())
    }

    fn pid(&self) -> u32 {
        std::process::id()
    }

    fn local_time(&self) -> LocalTime {
        LocalTime::default()
    }

    fn tmux_client_termfeatures(&self) -> Option<String> {
        None
    }

    fn is_directory(&self, _path: &str) -> bool {
        false
    }

    fn append_file(&self, _path: &str, _data: &str) -> Result<(), String> {
        Err("not supported".to_owned())
    }

    fn write_stdout(&self, _data: &str) {}

    fn write_stdout_sync(&self, _data: &str) -> Result<(), String> {
        Ok(())
    }

    fn stdout_columns(&self) -> Option<f64> {
        None
    }

    fn stdout_rows(&self) -> Option<f64> {
        None
    }

    fn stdin_is_raw(&self) -> bool {
        false
    }

    fn set_stdin_raw_mode(&self, _raw: bool) {}

    fn stdin_resume(&self) {}

    fn stdin_pause(&self) {}

    fn send_sigwinch_to_self(&self) -> Result<(), String> {
        Ok(())
    }

    fn native_platform_helper(&self) -> Option<Rc<dyn NativePlatformHelper>> {
        None
    }
}

/// The color mode themes are built in: the environment's capabilities, unless the settings force true color on or off.
pub fn terminal_color_mode(
    environment: &SessionEnvironment,
    true_color_override: Option<bool>,
) -> TerminalColorMode {
    let detected = detect_capabilities_with(&EnvironmentHost(environment), &mut || false);
    if true_color_override.unwrap_or(detected.true_color) {
        TerminalColorMode::Truecolor
    } else {
        TerminalColorMode::Ansi256
    }
}

pub const SYSTEM_THEME_NAME: &str = "system";

const DARK_THEME_JSON: &str =
    include_str!("../../../../../packages/coding-agent/src/modes/interactive/theme/dark.json");
const LIGHT_THEME_JSON: &str =
    include_str!("../../../../../packages/coding-agent/src/modes/interactive/theme/light.json");

const SYSTEM_THEME_COLORS: &[(&str, &str)] = &[
    ("accent", "#800080"),
    ("borderAccent", "#800080"),
    ("customMessageLabel", "#800080"),
    ("mdCode", "#800080"),
    ("mdListBullet", "#800080"),
    ("syntaxType", "#800080"),
    ("border", "#000080"),
    ("mdLink", "#000080"),
    ("syntaxKeyword", "#000080"),
    ("syntaxVariable", "#008080"),
    ("success", "#008000"),
    ("mdCodeBlock", "#008000"),
    ("toolDiffAdded", "#008000"),
    ("bashMode", "#008000"),
    ("syntaxNumber", "#800080"),
    ("error", "#800000"),
    ("toolDiffRemoved", "#800000"),
    ("warning", "#808000"),
    ("mdHeading", "#808000"),
    ("syntaxFunction", "#808000"),
    ("syntaxString", "#008000"),
    ("thinkingMinimal", "#000080"),
    ("thinkingLow", "#000080"),
    ("thinkingMedium", "#008080"),
    ("thinkingHigh", "#800080"),
    ("thinkingXhigh", "#ff00ff"),
    ("thinkingMax", "#800000"),
    ("text", "#e5e5e7"),
    ("userMessageText", "#e5e5e7"),
    ("customMessageText", "#727273"),
    ("toolTitle", "#e5e5e7"),
    ("syntaxOperator", "#727273"),
    ("syntaxPunctuation", "#727273"),
    ("muted", "#727273"),
    ("dim", "#727273"),
    ("thinkingText", "#727273"),
    ("toolOutput", "#727273"),
    ("mdLinkUrl", "#727273"),
    ("mdQuote", "#727273"),
    ("mdQuoteBorder", "#727273"),
    ("mdHr", "#727273"),
    ("mdCodeBlockBorder", "#727273"),
    ("toolDiffContext", "#727273"),
    ("syntaxComment", "#727273"),
    ("scrollbarTrack", "#727273"),
    ("scrollbarThumb", "#727273"),
    ("searchMatchText", "#727273"),
    ("borderMuted", "#727273"),
    ("thinkingOff", "#727273"),
    ("selectedBg", "#000000"),
    ("searchMatchBg", "#000000"),
    ("userMessageBg", "#000000"),
    ("customMessageBg", "#000000"),
    ("toolPendingBg", "#000000"),
    ("toolSuccessBg", "#000000"),
    ("toolErrorBg", "#000000"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Slot {
    Foreground,
    Background,
}

#[derive(Clone, Copy, Debug)]
pub struct TokenDescriptor {
    pub name: &'static str,
    pub slot: Slot,
    pub fallback: Option<&'static str>,
}

fn token(name: &str) -> Option<&'static TokenDescriptor> {
    THEME_TOKENS.iter().find(|token| token.name == name)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeAppearance {
    Dark,
    Light,
}

impl ThemeAppearance {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum ColorValue {
    Text(String),
    Index(f64),
}

impl ColorValue {
    fn from_json(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) => Some(Self::Text(text.clone())),
            Value::Number(number) => number.as_f64().map(Self::Index),
            _ => None,
        }
    }

    fn to_color(&self) -> Result<Color, String> {
        match self {
            Self::Text(text) => parse_color(text),
            Self::Index(index) => indexed_color(*index),
        }
    }
}

fn is_literal_color(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.is_empty()
        || text.starts_with('#')
        || lower.starts_with("oklch(")
        || lower.starts_with("okhsl(")
}

fn resolve_var_refs(
    value: &ColorValue,
    vars: &IndexMap<String, ColorValue>,
    visited: &mut HashSet<String>,
) -> Result<ColorValue, String> {
    let ColorValue::Text(text) = value else {
        return Ok(value.clone());
    };
    if is_literal_color(text) {
        return Ok(value.clone());
    }
    if visited.contains(text) {
        return Err(format!("Circular variable reference detected: {text}"));
    }
    let Some(target) = vars.get(text) else {
        return Err(format!("Variable reference not found: {text}"));
    };
    visited.insert(text.clone());
    resolve_var_refs(target, vars, visited)
}

#[derive(Clone, Debug)]
pub struct ThemeJson {
    pub name: String,
    pub appearance: Option<ThemeAppearance>,
    vars: IndexMap<String, ColorValue>,
    colors: IndexMap<String, ColorValue>,
    export: IndexMap<String, ColorValue>,
}

fn color_map(label: &str, value: Option<&Value>) -> Result<IndexMap<String, ColorValue>, String> {
    let mut map = IndexMap::new();
    if let Some(object) = value.and_then(Value::as_object) {
        for (key, value) in object {
            let color = ColorValue::from_json(value)
                .ok_or_else(|| format!("Invalid theme color value for {label} \"{key}\""))?;
            map.insert(key.clone(), color);
        }
    }
    Ok(map)
}

impl ThemeJson {
    fn from_value(value: &Value) -> Result<Self, String> {
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "Invalid theme: \"name\" must be a string".to_owned())?
            .to_owned();
        Ok(Self {
            name,
            appearance: value
                .get("appearance")
                .and_then(Value::as_str)
                .and_then(ThemeAppearance::parse),
            vars: color_map("variable", value.get("vars"))?,
            colors: color_map("token", value.get("colors"))?,
            export: color_map("export color", value.get("export"))?,
        })
    }
}

pub type ThemeJsonValidator = fn(&str, &Value) -> Result<(), String>;

fn parse_theme_json(
    label: &str,
    content: &str,
    validator: Option<ThemeJsonValidator>,
) -> Result<ThemeJson, String> {
    let json: Value = serde_json::from_str(strip_bom(content))
        .map_err(|error| format!("Failed to parse theme {label}: {error}"))?;
    match validator {
        Some(validate) => validate(label, &json)?,
        None => {
            if !json.get("colors").is_some_and(Value::is_object) {
                return Err(format!(
                    "Invalid theme \"{label}\": expected an object with a \"colors\" map."
                ));
            }
        }
    }
    ThemeJson::from_value(&json)
}

fn resolve_theme_colors(
    colors: &IndexMap<String, ColorValue>,
    vars: &IndexMap<String, ColorValue>,
) -> Result<IndexMap<String, ColorValue>, String> {
    let mut resolved = IndexMap::new();
    for (key, value) in colors {
        resolved.insert(
            key.clone(),
            resolve_var_refs(value, vars, &mut HashSet::new())?,
        );
    }
    Ok(resolved)
}

fn with_token_fallbacks(
    mut values: IndexMap<String, ColorValue>,
) -> Result<IndexMap<String, ColorValue>, String> {
    for descriptor in THEME_TOKENS {
        let Some(fallback) = descriptor.fallback else {
            continue;
        };
        if values.contains_key(descriptor.name) {
            continue;
        }
        let fallback_value = values.get(fallback).cloned().ok_or_else(|| {
            format!(
                "Theme token {} has unresolved fallback {fallback}",
                descriptor.name
            )
        })?;
        values.insert(descriptor.name.to_owned(), fallback_value);
    }
    Ok(values)
}

fn average_lightness(colors: &[Color]) -> Option<f64> {
    let fixed: Vec<&Color> = colors
        .iter()
        .filter(|color| !matches!(color, Color::Indexed(index) if *index < 16.0))
        .collect();
    if fixed.is_empty() {
        return None;
    }
    Some(
        fixed
            .iter()
            .map(|color| color_to_oklch(**color).l)
            .sum::<f64>()
            / fixed.len() as f64,
    )
}

fn detect_appearance(foregrounds: &[Color], backgrounds: &[Color]) -> Option<ThemeAppearance> {
    let dark_when = |condition: bool| {
        if condition {
            ThemeAppearance::Dark
        } else {
            ThemeAppearance::Light
        }
    };
    match (
        average_lightness(foregrounds),
        average_lightness(backgrounds),
    ) {
        (Some(fg), Some(bg)) => Some(dark_when(bg < fg)),
        (None, Some(bg)) => Some(dark_when(bg < 0.5)),
        (Some(fg), None) => Some(dark_when(fg > 0.5)),
        (None, None) => None,
    }
}

fn guessed_defaults(appearance: ThemeAppearance) -> (&'static str, &'static str) {
    match appearance {
        ThemeAppearance::Dark => ("#e5e5e7", "#000000"),
        ThemeAppearance::Light => ("#000000", "#ffffff"),
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: String,
    pub source_path: Option<PathBuf>,
    pub source_info: Option<SourceInfo>,
    mode: TerminalColorMode,
    fg_ansi: HashMap<String, String>,
    bg_ansi: HashMap<String, String>,
    concrete_colors: IndexMap<String, Color>,
    default_foreground_tokens: Vec<String>,
    default_background_tokens: Vec<String>,
    own_appearance: Option<ThemeAppearance>,
}

impl Theme {
    fn new(
        colors: IndexMap<String, ColorValue>,
        mode: TerminalColorMode,
        name: &str,
        source_path: Option<PathBuf>,
        appearance: Option<ThemeAppearance>,
    ) -> Result<Self, String> {
        let colors = with_token_fallbacks(colors)?;
        let mut theme = Self {
            name: name.to_owned(),
            source_path,
            source_info: None,
            mode,
            fg_ansi: HashMap::new(),
            bg_ansi: HashMap::new(),
            concrete_colors: IndexMap::new(),
            default_foreground_tokens: Vec::new(),
            default_background_tokens: Vec::new(),
            own_appearance: None,
        };
        let mut concrete_foregrounds = Vec::new();
        let mut concrete_backgrounds = Vec::new();
        for (key, value) in &colors {
            let descriptor = token(key).ok_or_else(|| format!("Unknown theme token: {key}"))?;
            let is_background = descriptor.slot == Slot::Background;
            let ansi = if matches!(value, ColorValue::Text(text) if text.is_empty()) {
                if is_background {
                    theme.default_background_tokens.push(key.clone());
                    "\x1b[49m".to_owned()
                } else {
                    theme.default_foreground_tokens.push(key.clone());
                    "\x1b[39m".to_owned()
                }
            } else {
                let color = value.to_color()?;
                theme.concrete_colors.insert(key.clone(), color);
                if is_background {
                    concrete_backgrounds.push(color);
                    background_ansi(color, mode)
                } else {
                    concrete_foregrounds.push(color);
                    foreground_ansi(color, mode)
                }
            };
            if is_background {
                theme.bg_ansi.insert(key.clone(), ansi);
            } else {
                theme.fg_ansi.insert(key.clone(), ansi);
            }
        }
        theme.own_appearance =
            appearance.or_else(|| detect_appearance(&concrete_foregrounds, &concrete_backgrounds));
        Ok(theme)
    }

    pub fn appearance(&self) -> ThemeAppearance {
        self.own_appearance.unwrap_or(ThemeAppearance::Dark)
    }

    pub fn color_mode(&self) -> TerminalColorMode {
        self.mode
    }

    /// Concrete colors for every token. Tokens set to "" take the guessed default colors of the theme's appearance.
    pub fn colors(&self) -> IndexMap<String, Color> {
        let (foreground, background) = guessed_defaults(self.appearance());
        let parse = |hex: &str| parse_color(hex).ok();
        let mut colors = self.concrete_colors.clone();
        if let Some(foreground) = parse(foreground) {
            for name in &self.default_foreground_tokens {
                colors.insert(name.clone(), foreground);
            }
        }
        if let Some(background) = parse(background) {
            for name in &self.default_background_tokens {
                colors.insert(name.clone(), background);
            }
        }
        colors
    }

    pub fn get_fg_ansi(&self, color: &str) -> Result<String, String> {
        self.fg_ansi
            .get(color)
            .cloned()
            .ok_or_else(|| format!("Unknown theme color: {color}"))
    }

    pub fn get_bg_ansi(&self, color: &str) -> Result<String, String> {
        self.bg_ansi
            .get(color)
            .cloned()
            .ok_or_else(|| format!("Unknown theme color: {color}"))
    }

    pub fn fg(&self, color: &str, text: &str) -> Result<String, String> {
        Ok(format!("{}{text}\x1b[39m", self.get_fg_ansi(color)?))
    }

    pub fn bg(&self, color: &str, text: &str) -> Result<String, String> {
        Ok(format!("{}{text}\x1b[49m", self.get_bg_ansi(color)?))
    }

    pub fn bold(&self, text: &str) -> String {
        format!("\x1b[1m{text}\x1b[22m")
    }

    pub fn italic(&self, text: &str) -> String {
        format!("\x1b[3m{text}\x1b[23m")
    }

    pub fn underline(&self, text: &str) -> String {
        format!("\x1b[4m{text}\x1b[24m")
    }

    pub fn inverse(&self, text: &str) -> String {
        format!("\x1b[7m{text}\x1b[27m")
    }

    pub fn strikethrough(&self, text: &str) -> String {
        format!("\x1b[9m{text}\x1b[29m")
    }

    fn fg_or_plain(&self, color: &str, text: &str) -> String {
        self.fg(color, text).unwrap_or_else(|_| text.to_owned())
    }
}

fn create_theme(
    theme_json: &ThemeJson,
    mode: TerminalColorMode,
    source_path: Option<PathBuf>,
) -> Result<Theme, String> {
    let resolved = resolve_theme_colors(&theme_json.colors, &theme_json.vars)?;
    Theme::new(
        resolved,
        mode,
        &theme_json.name,
        source_path,
        theme_json.appearance,
    )
}

pub fn load_theme_from_path(
    theme_path: &Path,
    mode: TerminalColorMode,
    validator: Option<ThemeJsonValidator>,
) -> Result<Theme, String> {
    let bytes = fs::read(theme_path).map_err(|error| error.to_string())?;
    let content = String::from_utf8_lossy(&bytes);
    let label = theme_path.to_string_lossy();
    let theme_json = parse_theme_json(&label, &content, validator)?;
    create_theme(&theme_json, mode, Some(theme_path.to_owned()))
}

fn load_theme_json(
    name: &str,
    environment: &SessionEnvironment,
    validator: Option<ThemeJsonValidator>,
) -> Result<ThemeJson, String> {
    match name {
        "dark" => return parse_theme_json("dark", DARK_THEME_JSON, None),
        "light" => return parse_theme_json("light", LIGHT_THEME_JSON, None),
        _ => {}
    }
    let theme_path = get_custom_themes_dir(environment)
        .map_err(|error| error.to_string())?
        .join(format!("{name}.json"));
    let content = fs::read_to_string(&theme_path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("Theme not found: {name}"),
        _ => error.to_string(),
    })?;
    parse_theme_json(name, &content, validator)
}

/// The system theme the original builds from the terminal's reported colors, in the state it has before any are reported.
pub fn system_export_theme() -> ExportTheme {
    ExportTheme {
        colors: SYSTEM_THEME_COLORS
            .iter()
            .map(|(name, color)| ((*name).to_owned(), (*color).to_owned()))
            .collect(),
        export: Default::default(),
    }
}

pub fn get_theme_by_name(
    name: &str,
    mode: TerminalColorMode,
    environment: &SessionEnvironment,
) -> Option<Theme> {
    let theme_json = load_theme_json(name, environment, None).ok()?;
    create_theme(&theme_json, mode, None).ok()
}

pub fn theme_exists(name: &str, environment: &SessionEnvironment) -> bool {
    name == SYSTEM_THEME_NAME
        || get_theme_by_name(name, TerminalColorMode::Truecolor, environment).is_some()
}

fn export_color(value: &ColorValue, vars: &IndexMap<String, ColorValue>) -> Option<String> {
    let resolved = resolve_var_refs(value, vars, &mut HashSet::new()).ok()?;
    match resolved {
        ColorValue::Index(index) => indexed_color(index).ok().map(color_to_hex),
        ColorValue::Text(text) if text.is_empty() => None,
        ColorValue::Text(text) if text.to_ascii_lowercase().starts_with("okhsl(") => {
            parse_color(&text).ok().map(color_to_hex)
        }
        ColorValue::Text(text) => Some(text),
    }
}

/// The theme's resolved colors and explicit export colors, as the HTML export consumes them.
pub fn get_export_theme(
    name: Option<&str>,
    environment: &SessionEnvironment,
) -> Result<ExportTheme, String> {
    let name = name.unwrap_or(SYSTEM_THEME_NAME);
    if name == SYSTEM_THEME_NAME {
        return Ok(system_export_theme());
    }
    let theme_json = load_theme_json(name, environment, None)?;
    let theme = create_theme(&theme_json, TerminalColorMode::Truecolor, None)?;
    let colors = theme
        .colors()
        .into_iter()
        .map(|(token, color)| (token, color_to_hex(color)))
        .collect();
    let export = |key: &str| {
        theme_json
            .export
            .get(key)
            .and_then(|value| export_color(value, &theme_json.vars))
    };
    Ok(ExportTheme {
        colors,
        export: crate::core::export_html::ThemeExportColors {
            page_bg: export("pageBg"),
            card_bg: export("cardBg"),
            info_bg: export("infoBg"),
        },
    })
}

pub fn is_light_theme(name: Option<&str>, environment: &SessionEnvironment) -> bool {
    let name = name.unwrap_or(SYSTEM_THEME_NAME);
    load_theme_json(name, environment, None)
        .ok()
        .and_then(|theme_json| create_theme(&theme_json, TerminalColorMode::Truecolor, None).ok())
        .is_some_and(|theme| theme.appearance() == ThemeAppearance::Light)
}

const CLI_HIGHLIGHT_SCOPES: &[(&str, &str)] = &[
    ("default", "text"),
    ("keyword", "syntaxKeyword"),
    ("built_in", "syntaxType"),
    ("literal", "syntaxNumber"),
    ("number", "syntaxNumber"),
    ("regexp", "syntaxString"),
    ("string", "syntaxString"),
    ("subst", "text"),
    ("comment", "syntaxComment"),
    ("doctag", "syntaxComment"),
    ("meta", "muted"),
    ("function", "syntaxFunction"),
    ("title", "syntaxFunction"),
    ("class", "syntaxType"),
    ("type", "syntaxType"),
    ("tag", "syntaxPunctuation"),
    ("name", "syntaxKeyword"),
    ("attr", "syntaxVariable"),
    ("variable", "syntaxVariable"),
    ("params", "syntaxVariable"),
    ("operator", "syntaxOperator"),
    ("punctuation", "syntaxPunctuation"),
    ("addition", "toolDiffAdded"),
    ("deletion", "toolDiffRemoved"),
];

fn build_cli_highlight_theme(theme: &Arc<Theme>) -> HighlightTheme {
    let mut highlight_theme = HighlightTheme::new();
    for (scope, color) in CLI_HIGHLIGHT_SCOPES {
        let theme = Arc::clone(theme);
        highlight_theme = highlight_theme.with(scope, move |text| theme.fg_or_plain(color, text));
    }
    let emphasis = Arc::clone(theme);
    let strong = Arc::clone(theme);
    let link = Arc::clone(theme);
    highlight_theme
        .with("emphasis", move |text| emphasis.italic(text))
        .with("strong", move |text| strong.bold(text))
        .with("link", move |text| link.underline(text))
}

/// Highlights code with syntax colors by language and returns the highlighted lines.
pub fn highlight_code(
    engine: &dyn HighlightEngine,
    theme: &Arc<Theme>,
    code: &str,
    lang: Option<&str>,
) -> Vec<String> {
    let plain = || {
        code.split('\n')
            .map(|line| theme.fg_or_plain("mdCodeBlock", line))
            .collect()
    };
    let Some(language) = lang.filter(|lang| !lang.is_empty() && engine.supports_language(lang))
    else {
        return plain();
    };
    let options = HighlightOptions {
        language: Some(language.to_owned()),
        ignore_illegals: true,
        language_subset: None,
        theme: build_cli_highlight_theme(theme),
    };
    match highlight(engine, code, &options) {
        Ok(highlighted) => highlighted.split('\n').map(str::to_owned).collect(),
        Err(_) => plain(),
    }
}

pub fn get_language_from_path(file_path: &str) -> Option<&'static str> {
    let ext = file_path.rsplit('.').next()?.to_lowercase();
    Some(match ext.as_str() {
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "rb" => "ruby",
        "rs" => "rust",
        "go" => "go",
        "java" => "java",
        "kt" => "kotlin",
        "swift" => "swift",
        "dart" => "dart",
        "groovy" | "gradle" => "groovy",
        "nix" => "nix",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        "cs" => "csharp",
        "php" => "php",
        "sh" | "bash" | "zsh" => "bash",
        "fish" => "fish",
        "ps1" => "powershell",
        "sql" => "sql",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" => "scss",
        "sass" => "sass",
        "less" => "less",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "xml" => "xml",
        "md" | "markdown" => "markdown",
        "dockerfile" => "dockerfile",
        "makefile" => "makefile",
        "cmake" => "cmake",
        "lua" => "lua",
        "perl" => "perl",
        "r" => "r",
        "scala" => "scala",
        "clj" => "clojure",
        "ex" | "exs" => "elixir",
        "erl" => "erlang",
        "hs" => "haskell",
        "ml" => "ocaml",
        "vim" => "vim",
        "graphql" => "graphql",
        "proto" => "protobuf",
        "tf" | "hcl" => "hcl",
        _ => return None,
    })
}

pub fn get_markdown_theme(theme: &Arc<Theme>, engine: &Rc<dyn HighlightEngine>) -> MarkdownTheme {
    let fg = |color: &'static str| -> Rc<dyn Fn(&str) -> String> {
        let theme = Arc::clone(theme);
        Rc::new(move |text: &str| theme.fg_or_plain(color, text))
    };
    let style = |apply: fn(&Theme, &str) -> String| -> Rc<dyn Fn(&str) -> String> {
        let theme = Arc::clone(theme);
        Rc::new(move |text: &str| apply(&theme, text))
    };
    let highlight_theme = Arc::clone(theme);
    let highlight_engine = Rc::clone(engine);
    MarkdownTheme {
        heading: fg("mdHeading"),
        link: fg("mdLink"),
        link_url: fg("mdLinkUrl"),
        code: fg("mdCode"),
        code_block: fg("mdCodeBlock"),
        code_block_border: fg("mdCodeBlockBorder"),
        quote: fg("mdQuote"),
        quote_border: fg("mdQuoteBorder"),
        hr: fg("mdHr"),
        list_bullet: fg("mdListBullet"),
        bold: style(Theme::bold),
        italic: style(Theme::italic),
        strikethrough: style(Theme::strikethrough),
        underline: style(Theme::underline),
        highlight_code: Some(Rc::new(move |code: &str, lang: Option<&str>| {
            highlight_code(&*highlight_engine, &highlight_theme, code, lang)
        })),
        code_block_indent: None,
    }
}
