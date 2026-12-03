use std::rc::Rc;

use pixy_tui::components::markdown::StyleFn;

pub const BOLD: (&str, &str) = ("1", "22");
pub const DIM: (&str, &str) = ("2", "22");
pub const ITALIC: (&str, &str) = ("3", "23");
pub const UNDERLINE: (&str, &str) = ("4", "24");
pub const STRIKETHROUGH: (&str, &str) = ("9", "29");
pub const BLUE: (&str, &str) = ("34", "39");
pub const CYAN: (&str, &str) = ("36", "39");
pub const GREEN: (&str, &str) = ("32", "39");
pub const YELLOW: (&str, &str) = ("33", "39");
pub const MAGENTA: (&str, &str) = ("35", "39");
pub const GRAY: (&str, &str) = ("90", "39");

pub fn apply(chain: &[(&str, &str)], text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let open_all: String = chain
        .iter()
        .map(|(open, _)| format!("\x1b[{open}m"))
        .collect();
    let close_all: String = chain
        .iter()
        .rev()
        .map(|(_, close)| format!("\x1b[{close}m"))
        .collect();
    let mut string = text.to_owned();
    if string.contains('\x1b') {
        for (open, close) in chain.iter().rev() {
            string = string.replace(
                &format!("\x1b[{close}m"),
                &format!("\x1b[{close}m\x1b[{open}m"),
            );
        }
    }
    if string.contains('\n') {
        let mut out = String::new();
        let mut rest = string.as_str();
        while let Some(index) = rest.find('\n') {
            let (head, tail) = rest.split_at(index);
            let (head, cr) = match head.strip_suffix('\r') {
                Some(stripped) => (stripped, "\r"),
                None => (head, ""),
            };
            out.push_str(head);
            out.push_str(&close_all);
            out.push_str(cr);
            out.push('\n');
            out.push_str(&open_all);
            rest = &tail[1..];
        }
        out.push_str(rest);
        string = out;
    }
    format!("{open_all}{string}{close_all}")
}

pub type Chain = &'static [(&'static str, &'static str)];

pub fn style(chain: Chain) -> StyleFn {
    Rc::new(move |text: &str| apply(chain, text))
}

pub fn default_markdown_theme() -> pixy_tui::components::markdown::MarkdownTheme {
    pixy_tui::components::markdown::MarkdownTheme {
        heading: style(&[BOLD, CYAN]),
        link: style(&[BLUE]),
        link_url: style(&[DIM]),
        code: style(&[YELLOW]),
        code_block: style(&[GREEN]),
        code_block_border: style(&[DIM]),
        quote: style(&[ITALIC]),
        quote_border: style(&[DIM]),
        hr: style(&[DIM]),
        list_bullet: style(&[CYAN]),
        bold: style(&[BOLD]),
        italic: style(&[ITALIC]),
        strikethrough: style(&[STRIKETHROUGH]),
        underline: style(&[UNDERLINE]),
        highlight_code: None,
        code_block_indent: None,
    }
}
