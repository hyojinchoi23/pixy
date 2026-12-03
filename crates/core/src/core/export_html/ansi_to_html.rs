use std::sync::LazyLock;

use regex::Regex;

use crate::utils::text::trim_js;

const ANSI_COLORS: [&str; 16] = [
    "#000000", "#800000", "#008000", "#808000", "#000080", "#800080", "#008080", "#c0c0c0",
    "#808080", "#ff0000", "#00ff00", "#ffff00", "#0000ff", "#ff00ff", "#00ffff", "#ffffff",
];

static ANSI_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the ANSI conversion tests.
    Regex::new(
        r"\x1b\[([0-9;]*)m|\x1b\[[0-?]*[ -/]*[@-~]|\x1b\]([^\x07\x1b]*)(?:\x07|\x1b\\)|\x1b_[^\x07\x1b]*(?:\x07|\x1b\\)",
    )
    .expect("ANSI escape pattern is valid")
});

static OSC8_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the ANSI conversion tests.
    Regex::new(r"(?s)^8;[^;]*;(.*)$").expect("OSC 8 pattern is valid")
});

fn color256_to_hex(index: i64) -> String {
    if index < 16 {
        return ANSI_COLORS[usize::try_from(index.max(0)).unwrap_or(0)].to_owned();
    }
    if index < 232 {
        let cube_index = index - 16;
        let r = cube_index / 36;
        let g = (cube_index % 36) / 6;
        let b = cube_index % 6;
        let component = |n: i64| if n == 0 { 0 } else { 55 + n * 40 };
        return format!(
            "#{:02x}{:02x}{:02x}",
            component(r),
            component(g),
            component(b)
        );
    }
    let gray = 8 + (index - 232) * 10;
    format!("#{gray:02x}{gray:02x}{gray:02x}")
}

fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#039;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[derive(Default)]
struct TextStyle {
    fg: Option<String>,
    bg: Option<String>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
}

impl TextStyle {
    fn to_inline_css(&self) -> String {
        let mut parts = Vec::new();
        if let Some(fg) = &self.fg {
            parts.push(format!("color:{fg}"));
        }
        if let Some(bg) = &self.bg {
            parts.push(format!("background-color:{bg}"));
        }
        if self.bold {
            parts.push("font-weight:bold".to_owned());
        }
        if self.dim {
            parts.push("opacity:0.6".to_owned());
        }
        if self.italic {
            parts.push("font-style:italic".to_owned());
        }
        if self.underline {
            parts.push("text-decoration:underline".to_owned());
        }
        parts.join(";")
    }

    fn has_style(&self) -> bool {
        self.fg.is_some()
            || self.bg.is_some()
            || self.bold
            || self.dim
            || self.italic
            || self.underline
    }
}

fn extended_color(params: &[i64], i: &mut usize) -> Option<String> {
    if params.get(*i + 1) == Some(&5) && params.len() > *i + 2 {
        let color = color256_to_hex(params[*i + 2]);
        *i += 2;
        Some(color)
    } else if params.get(*i + 1) == Some(&2) && params.len() > *i + 4 {
        let color = format!(
            "rgb({},{},{})",
            params[*i + 2],
            params[*i + 3],
            params[*i + 4]
        );
        *i += 4;
        Some(color)
    } else {
        None
    }
}

fn apply_sgr_code(params: &[i64], style: &mut TextStyle) {
    let mut i = 0;
    while i < params.len() {
        let code = params[i];
        match code {
            0 => *style = TextStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            30..=37 => style.fg = Some(ANSI_COLORS[(code - 30) as usize].to_owned()),
            38 => {
                if let Some(color) = extended_color(params, &mut i) {
                    style.fg = Some(color);
                }
            }
            39 => style.fg = None,
            40..=47 => style.bg = Some(ANSI_COLORS[(code - 40) as usize].to_owned()),
            48 => {
                if let Some(color) = extended_color(params, &mut i) {
                    style.bg = Some(color);
                }
            }
            49 => style.bg = None,
            90..=97 => style.fg = Some(ANSI_COLORS[(code - 90 + 8) as usize].to_owned()),
            100..=107 => style.bg = Some(ANSI_COLORS[(code - 100 + 8) as usize].to_owned()),
            _ => {}
        }
        i += 1;
    }
}

fn parse_sgr_param(param: &str) -> i64 {
    if param.is_empty() {
        return 0;
    }
    param.parse::<i64>().unwrap_or(i64::MAX)
}

fn is_safe_link(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http:") || lower.starts_with("https:") || lower.starts_with("mailto:")
}

pub fn strip_ansi_escapes(text: &str) -> String {
    ANSI_REGEX.replace_all(text, "").replace('\x1b', "")
}

pub fn ansi_to_html(text: &str) -> String {
    let mut style = TextStyle::default();
    let mut result = String::new();
    let mut last_index = 0;
    let mut in_span = false;
    let mut in_link = false;

    fn close_span(result: &mut String, in_span: &mut bool) {
        if *in_span {
            result.push_str("</span>");
            *in_span = false;
        }
    }
    fn open_span(result: &mut String, in_span: &mut bool, style: &TextStyle) {
        if style.has_style() {
            result.push_str(&format!("<span style=\"{}\">", style.to_inline_css()));
            *in_span = true;
        }
    }

    for captures in ANSI_REGEX.captures_iter(text) {
        // INFALLIBLE: Group 0 is the whole match, which every capture set has.
        let whole = captures.get(0).expect("a match has group 0");
        let before_text = &text[last_index..whole.start()];
        if !before_text.is_empty() {
            result.push_str(&escape_html(&before_text.replace('\x1b', "")));
        }

        if let Some(sgr) = captures.get(1) {
            let params: Vec<i64> = if sgr.as_str().is_empty() {
                vec![0]
            } else {
                sgr.as_str().split(';').map(parse_sgr_param).collect()
            };
            close_span(&mut result, &mut in_span);
            apply_sgr_code(&params, &mut style);
            open_span(&mut result, &mut in_span, &style);
        } else if let Some(osc) = captures.get(2)
            && let Some(hyperlink) = OSC8_REGEX.captures(osc.as_str())
        {
            let url: String = trim_js(&hyperlink[1])
                .chars()
                .filter(|ch| !matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}'))
                .collect();
            close_span(&mut result, &mut in_span);
            if in_link {
                result.push_str("</a>");
                in_link = false;
            }
            if !url.is_empty() && is_safe_link(&url) {
                result.push_str(&format!("<a href=\"{}\">", escape_html(&url)));
                in_link = true;
            }
            open_span(&mut result, &mut in_span, &style);
        }

        last_index = whole.end();
    }

    let remaining_text = &text[last_index..];
    if !remaining_text.is_empty() {
        result.push_str(&escape_html(&remaining_text.replace('\x1b', "")));
    }

    close_span(&mut result, &mut in_span);
    if in_link {
        result.push_str("</a>");
    }
    result
}

pub fn ansi_lines_to_html<S: AsRef<str>>(lines: &[S]) -> String {
    lines
        .iter()
        .map(|line| {
            let html = ansi_to_html(line.as_ref());
            let html = if html.is_empty() { "&nbsp;" } else { &html };
            format!("<div class=\"ansi-line\">{html}</div>")
        })
        .collect()
}
