//! Ported from `marked` 18.0.11. Copyright and license: see `lexer.rs` in this module.

pub(super) type TokId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Space,
    Code,
    Heading,
    Hr,
    Blockquote,
    List,
    ListItem,
    Html,
    Def,
    Table,
    TableCell,
    Paragraph,
    Text,
    Escape,
    Link,
    Image,
    Em,
    Strong,
    Codespan,
    Br,
    Del,
    Latex,
    LatexBlock,
    Checkbox,
}

#[derive(Clone, Debug)]
pub(super) struct Token {
    pub kind: Kind,
    pub raw: String,
    pub text: String,
    pub tokens: Vec<TokId>,
    pub depth: usize,
    pub lang: Option<String>,
    pub ordered: bool,
    pub start: i64,
    pub loose: bool,
    pub items: Vec<TokId>,
    pub task: bool,
    pub checked: bool,
    pub href: String,
    pub title: String,
    pub tag: String,
    pub header: Vec<TokId>,
    pub rows: Vec<Vec<TokId>>,
    pub block: bool,
    pub pending: bool,
}

impl Token {
    pub(super) fn new(kind: Kind, raw: impl Into<String>) -> Self {
        Self {
            kind,
            raw: raw.into(),
            text: String::new(),
            tokens: Vec::new(),
            depth: 0,
            lang: None,
            ordered: false,
            start: 0,
            loose: false,
            items: Vec::new(),
            task: false,
            checked: false,
            href: String::new(),
            title: String::new(),
            tag: String::new(),
            header: Vec::new(),
            rows: Vec::new(),
            block: false,
            pending: false,
        }
    }

    pub(super) fn with_text(kind: Kind, raw: impl Into<String>, text: impl Into<String>) -> Self {
        let mut token = Self::new(kind, raw);
        token.text = text.into();
        token
    }
}
