pub mod ansi_to_html;
pub mod tool_renderer;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use base64::Engine;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value, json};

pub use tool_renderer::{RenderedResultHtml, ToolHtmlRenderer};

use super::{
    session_environment::SessionEnvironment,
    session_manager::{SessionEntry, SessionError, SessionManager, SessionStorage},
};
use crate::{
    config::APP_NAME,
    utils::{
        json::stringify_compact,
        paths::{normalize_path, resolve_path},
    },
};

const TEMPLATE_HTML: &str =
    include_str!("../../../../packages/coding-agent/src/core/export-html/template.html");
const TEMPLATE_CSS: &str =
    include_str!("../../../../packages/coding-agent/src/core/export-html/template.css");
const TEMPLATE_JS: &str = include_str!("export_html/template.js");
const MARKED_JS: &str =
    include_str!("../../../../packages/coding-agent/src/core/export-html/vendor/marked.min.js");
const MARKED_CJK_FRIENDLY_JS: &str = include_str!(
    "../../../../packages/coding-agent/src/core/export-html/vendor/marked-cjk-friendly.min.js"
);
const HIGHLIGHT_JS: &str =
    include_str!("../../../../packages/coding-agent/src/core/export-html/vendor/highlight.min.js");

/// Tool names the embedded HTML template renders itself (`renderToolCall` in `template.js`).
/// Other tool calls are pre-rendered by extension renderers.
pub const TEMPLATE_RENDERED_TOOLS: [&str; 5] = ["bash", "read", "write", "edit", "ls"];

const JS_SPACE: &str = r"[\t\n\x0b\x0c\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}]";

static HEX_COLOR: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the export tests.
    Regex::new(r"^#([0-9a-fA-F]{2})([0-9a-fA-F]{2})([0-9a-fA-F]{2})$")
        .expect("hex color pattern is valid")
});

static RGB_COLOR: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the export tests.
    Regex::new(&format!(
        r"^rgb{JS_SPACE}*\({JS_SPACE}*([0-9]+){JS_SPACE}*,{JS_SPACE}*([0-9]+){JS_SPACE}*,{JS_SPACE}*([0-9]+){JS_SPACE}*\)$"
    ))
    .expect("rgb color pattern is valid")
});

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemeExportColors {
    pub page_bg: Option<String>,
    pub card_bg: Option<String>,
    pub info_bg: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportTheme {
    pub colors: IndexMap<String, String>,
    pub export: ThemeExportColors,
}

pub struct ExportOptions<'a> {
    pub output_path: Option<PathBuf>,
    pub theme: &'a ExportTheme,
    pub tool_renderer: Option<&'a mut dyn ToolHtmlRenderer>,
}

impl<'a> ExportOptions<'a> {
    pub fn new(theme: &'a ExportTheme) -> Self {
        Self {
            output_path: None,
            theme,
            tool_renderer: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExportToolInfo {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Debug, Default)]
pub struct ExportAgentState {
    pub system_prompt: Option<String>,
    pub tools: Option<Vec<ExportToolInfo>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rgb {
    r: f64,
    g: f64,
    b: f64,
}

struct ExportColors {
    page_bg: String,
    card_bg: String,
    info_bg: String,
}

fn parse_color(color: &str) -> Option<Rgb> {
    let number = |text: &str| text.parse::<f64>().ok();
    if let Some(hex) = HEX_COLOR.captures(color) {
        let channel = |index: usize| u8::from_str_radix(&hex[index], 16).ok().map(f64::from);
        return Some(Rgb {
            r: channel(1)?,
            g: channel(2)?,
            b: channel(3)?,
        });
    }
    let rgb = RGB_COLOR.captures(color)?;
    Some(Rgb {
        r: number(&rgb[1])?,
        g: number(&rgb[2])?,
        b: number(&rgb[3])?,
    })
}

fn js_number(value: f64) -> String {
    ryu_js::Buffer::new().format(value).to_owned()
}

fn get_luminance(r: f64, g: f64, b: f64) -> f64 {
    let to_linear = |c: f64| {
        let s = c / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * to_linear(r) + 0.7152 * to_linear(g) + 0.0722 * to_linear(b)
}

fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

fn adjust_brightness(color: &str, factor: f64) -> String {
    let Some(parsed) = parse_color(color) else {
        return color.to_owned();
    };
    let adjust = |c: f64| js_number(js_round(c * factor).clamp(0.0, 255.0));
    format!(
        "rgb({}, {}, {})",
        adjust(parsed.r),
        adjust(parsed.g),
        adjust(parsed.b)
    )
}

fn derive_export_colors(base_color: &str) -> ExportColors {
    let Some(parsed) = parse_color(base_color) else {
        return ExportColors {
            page_bg: "rgb(24, 24, 30)".to_owned(),
            card_bg: "rgb(30, 30, 36)".to_owned(),
            info_bg: "rgb(60, 55, 40)".to_owned(),
        };
    };
    let luminance = get_luminance(parsed.r, parsed.g, parsed.b);
    if luminance > 0.5 {
        return ExportColors {
            page_bg: adjust_brightness(base_color, 0.96),
            card_bg: base_color.to_owned(),
            info_bg: format!(
                "rgb({}, {}, {})",
                js_number((parsed.r + 10.0).min(255.0)),
                js_number((parsed.g + 5.0).min(255.0)),
                js_number((parsed.b - 20.0).max(0.0))
            ),
        };
    }
    ExportColors {
        page_bg: adjust_brightness(base_color, 0.7),
        card_bg: adjust_brightness(base_color, 0.85),
        info_bg: format!(
            "rgb({}, {}, {})",
            js_number((parsed.r + 20.0).min(255.0)),
            js_number((parsed.g + 15.0).min(255.0)),
            js_number(parsed.b)
        ),
    }
}

fn resolved_export_colors(theme: &ExportTheme) -> ExportColors {
    let user_message_bg = theme
        .colors
        .get("userMessageBg")
        .filter(|color| !color.is_empty())
        .map_or("#343541", String::as_str);
    let derived = derive_export_colors(user_message_bg);
    ExportColors {
        page_bg: theme.export.page_bg.clone().unwrap_or(derived.page_bg),
        card_bg: theme.export.card_bg.clone().unwrap_or(derived.card_bg),
        info_bg: theme.export.info_bg.clone().unwrap_or(derived.info_bg),
    }
}

fn generate_theme_vars(theme: &ExportTheme, export: &ExportColors) -> String {
    let mut lines: Vec<String> = theme
        .colors
        .iter()
        .map(|(key, value)| format!("--{key}: {value};"))
        .collect();
    lines.push(format!("--exportPageBg: {};", export.page_bg));
    lines.push(format!("--exportCardBg: {};", export.card_bg));
    lines.push(format!("--exportInfoBg: {};", export.info_bg));
    lines.join("\n      ")
}

fn generate_html(session_data: &Value, theme: &ExportTheme) -> Result<String, ExportError> {
    let export = resolved_export_colors(theme);
    let theme_vars = generate_theme_vars(theme, &export);
    let session_data_base64 = base64::engine::general_purpose::STANDARD
        .encode(stringify_compact(session_data)?.as_bytes());

    let css = TEMPLATE_CSS
        .replacen("{{THEME_VARS}}", &theme_vars, 1)
        .replacen("{{BODY_BG}}", &export.page_bg, 1)
        .replacen("{{CONTAINER_BG}}", &export.card_bg, 1)
        .replacen("{{INFO_BG}}", &export.info_bg, 1);

    let script = TEMPLATE_JS.replacen(
        "{{SIDEBAR_WIDTH_STORAGE_KEY}}",
        pixy_identity::EXPORT_SIDEBAR_WIDTH_STORAGE_KEY,
        1,
    );
    Ok(TEMPLATE_HTML
        .replacen("{{CSS}}", &css, 1)
        .replacen("{{JS}}", &script, 1)
        .replacen("{{SESSION_DATA}}", &session_data_base64, 1)
        .replacen("{{MARKED_JS}}", MARKED_JS, 1)
        .replacen("{{MARKED_CJK_FRIENDLY_JS}}", MARKED_CJK_FRIENDLY_JS, 1)
        .replacen("{{HIGHLIGHT_JS}}", HIGHLIGHT_JS, 1))
}

fn insert_rendered(
    rendered: &mut IndexMap<String, Map<String, Value>>,
    id: &str,
    fields: impl IntoIterator<Item = (&'static str, Option<String>)>,
) {
    let target = rendered.entry(id.to_owned()).or_default();
    for (key, value) in fields {
        match value {
            Some(value) => {
                target.insert(key.to_owned(), Value::String(value));
            }
            None => {
                target.shift_remove(key);
            }
        }
    }
}

fn pre_render_custom_tools(
    entries: &[SessionEntry],
    tool_renderer: &mut dyn ToolHtmlRenderer,
) -> IndexMap<String, Map<String, Value>> {
    let mut rendered_tools: IndexMap<String, Map<String, Value>> = IndexMap::new();

    for entry in entries {
        if entry["type"] != "message" {
            continue;
        }
        let message = &entry["message"];

        if message["role"] == "assistant"
            && let Some(blocks) = message["content"].as_array()
        {
            for block in blocks {
                let Some(name) = block["name"].as_str() else {
                    continue;
                };
                if block["type"] == "toolCall" && !TEMPLATE_RENDERED_TOOLS.contains(&name) {
                    let id = block["id"].as_str().unwrap_or_default();
                    if let Some(call_html) =
                        tool_renderer.render_call(id, name, &block["arguments"])
                    {
                        rendered_tools.insert(id.to_owned(), Map::new());
                        insert_rendered(&mut rendered_tools, id, [("callHtml", Some(call_html))]);
                    }
                }
            }
        }

        if message["role"] == "toolResult"
            && let Some(tool_call_id) = message["toolCallId"].as_str().filter(|id| !id.is_empty())
        {
            let tool_name = message["toolName"].as_str().unwrap_or_default();
            let existing = rendered_tools.contains_key(tool_call_id);
            if existing || !TEMPLATE_RENDERED_TOOLS.contains(&tool_name) {
                let content = message["content"].as_array().map_or(&[][..], Vec::as_slice);
                let rendered = tool_renderer.render_result(
                    tool_call_id,
                    tool_name,
                    content,
                    &message["details"],
                    message["isError"] == true,
                );
                if let Some(rendered) = rendered {
                    insert_rendered(
                        &mut rendered_tools,
                        tool_call_id,
                        [
                            ("resultHtmlCollapsed", rendered.collapsed),
                            ("resultHtmlExpanded", rendered.expanded),
                        ],
                    );
                }
            }
        }
    }

    rendered_tools
}

fn session_data(
    header: Option<&Value>,
    entries: &[SessionEntry],
    leaf_id: Option<&str>,
    state: Option<&ExportAgentState>,
    rendered_tools: Option<IndexMap<String, Map<String, Value>>>,
) -> Value {
    let mut data = Map::new();
    data.insert("header".into(), header.cloned().unwrap_or(Value::Null));
    data.insert(
        "entries".into(),
        Value::Array(entries.iter().map(|entry| (**entry).clone()).collect()),
    );
    data.insert("leafId".into(), json!(leaf_id));
    if let Some(prompt) = state.and_then(|state| state.system_prompt.as_ref()) {
        data.insert("systemPrompt".into(), json!(prompt));
    }
    if let Some(tools) = state.and_then(|state| state.tools.as_ref()) {
        data.insert(
            "tools".into(),
            Value::Array(
                tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        })
                    })
                    .collect(),
            ),
        );
    }
    if let Some(rendered) = rendered_tools {
        data.insert(
            "renderedTools".into(),
            Value::Object(
                rendered
                    .into_iter()
                    .map(|(id, fields)| (id, Value::Object(fields)))
                    .collect(),
            ),
        );
    }
    Value::Object(data)
}

fn output_path_for(
    environment: &SessionEnvironment,
    requested: Option<&Path>,
    source: &Path,
) -> Result<PathBuf, ExportError> {
    let path = match requested {
        Some(path) => normalize_path(path, Some(environment.home_dir()), None)?,
        None => {
            let basename = source
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let basename = basename.strip_suffix(".jsonl").unwrap_or(basename);
            PathBuf::from(format!("{APP_NAME}-session-{basename}.html"))
        }
    };
    Ok(environment.cwd().join(path))
}

pub async fn export_session_to_html<S: SessionStorage + ?Sized>(
    environment: &SessionEnvironment,
    session: &S,
    state: Option<&ExportAgentState>,
    options: ExportOptions<'_>,
) -> Result<PathBuf, ExportError> {
    let session_file = session.get_session_file().ok_or_else(|| {
        ExportError::Message("Cannot export in-memory session to HTML".to_owned())
    })?;
    if !session_file.exists() {
        return Err(ExportError::Message(
            "Nothing to export yet - start a conversation first".to_owned(),
        ));
    }

    let entries = session.get_entries();
    let rendered_tools = match options.tool_renderer {
        Some(renderer) => {
            let rendered = pre_render_custom_tools(&entries, renderer);
            (!rendered.is_empty()).then_some(rendered)
        }
        None => None,
    };

    let header = session.get_header().map(|header| &**header);
    let data = session_data(
        header,
        &entries,
        session.get_leaf_id(),
        state,
        rendered_tools,
    );
    let html = generate_html(&data, options.theme)?;

    let output_path = output_path_for(environment, options.output_path.as_deref(), session_file)?;
    fs::write(&output_path, html)?;
    Ok(output_path)
}

pub async fn export_from_file(
    environment: &SessionEnvironment,
    input_path: &Path,
    options: ExportOptions<'_>,
) -> Result<PathBuf, ExportError> {
    let resolved_input_path = resolve_path(input_path, environment)?;

    if !resolved_input_path.exists() {
        return Err(ExportError::Message(format!(
            "File not found: {}",
            resolved_input_path.display()
        )));
    }

    let session = SessionManager::open(environment, &resolved_input_path, None, None)?;

    let header = session.get_header().map(|header| &**header);
    let data = session_data(
        header,
        &session.get_entries(),
        session.get_leaf_id(),
        None,
        None,
    );
    let html = generate_html(&data, options.theme)?;

    let output_path = output_path_for(
        environment,
        options.output_path.as_deref(),
        &resolved_input_path,
    )?;
    fs::write(&output_path, html)?;
    Ok(output_path)
}
