use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use htmd::{
    HtmlToMarkdown,
    element_handler::{Element, HandlerResult, Handlers},
    node::Node,
    options::Options,
};
use html5ever::{
    TokenizerResult,
    buffer_queue::BufferQueue,
    tendril::StrTendril,
    tokenizer::{Token, TokenSink, TokenSinkResult, Tokenizer},
    tree_builder::{TreeBuilder, TreeSink},
};
use reqwest::Url;
use scraper::{ElementRef, Html, HtmlTreeSink, Selector};

use super::{ConversionBudget, MAX_TITLE_CHARS, Page, WebFetchError, is_web_url};

const META_PRESCAN_BYTES: usize = 1024;
const HTML_CHUNK_BYTES: usize = 16 * 1024;
const MAX_DOM_DEPTH: usize = 128;
const MAX_DOM_NODES: usize = 50_000;
const MAX_ATTRIBUTE_BYTES: usize = 16 * 1024 * 1024;
const ATTRIBUTE_OVERHEAD_BYTES: usize = 64;
const MAX_WEIGHTED_TEXT_BYTES: usize = 64 * 1024 * 1024;
const MAX_TABLE_CELLS: usize = 250_000;
const MAX_LINK_BYTES: usize = 16 * 1024 * 1024;
const DROPPED_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "iframe", "nav", "header", "footer", "aside",
];

pub(super) fn charset_parameter(content_type: &str) -> Option<&str> {
    content_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches(['"', '\'']))
    })
}

fn meta_charset(body: &[u8]) -> Option<&'static Encoding> {
    static META_SELECTOR: LazyLock<Option<Selector>> =
        LazyLock::new(|| Selector::parse("meta").ok());
    let prefix = String::from_utf8_lossy(&body[..body.len().min(META_PRESCAN_BYTES)]);
    let prefix = Html::parse_fragment(&prefix);
    prefix.select(META_SELECTOR.as_ref()?).find_map(|meta| {
        let element = meta.value();
        let charset = element.attr("charset").or_else(|| {
            let pragma = element.attr("http-equiv")?;
            if !pragma.eq_ignore_ascii_case("content-type") {
                return None;
            }
            charset_parameter(element.attr("content")?)
        })?;
        let encoding = Encoding::for_label_no_replacement(charset.as_bytes())?;
        Some(if encoding == UTF_16BE || encoding == UTF_16LE {
            UTF_8
        } else {
            encoding
        })
    })
}

pub(super) fn decode<'a>(body: &'a [u8], charset: Option<&str>) -> Cow<'a, str> {
    let (encoding, skip) = Encoding::for_bom(body).unwrap_or_else(|| {
        (
            charset
                .and_then(|label| Encoding::for_label_no_replacement(label.as_bytes()))
                .unwrap_or(UTF_8),
            0,
        )
    });
    encoding.decode_without_bom_handling(&body[skip..]).0
}

type HtmlHandle = <HtmlTreeSink as TreeSink>::Handle;

struct BudgetedTree {
    builder: TreeBuilder<HtmlHandle, HtmlTreeSink>,
    error: RefCell<Option<WebFetchError>>,
    nodes: Cell<usize>,
    attribute_bytes: Cell<usize>,
}

impl BudgetedTree {
    fn check_nodes(&self) -> Result<(), WebFetchError> {
        let document = self.builder.sink.0.borrow();
        let count = document.tree.nodes().len();
        if count > MAX_DOM_NODES {
            return Err(WebFetchError::Conversion(format!(
                "HTML exceeds {MAX_DOM_NODES} DOM nodes"
            )));
        }
        let added = count - self.nodes.replace(count);
        for node in document.tree.nodes().rev().take(added) {
            if node.ancestors().nth(MAX_DOM_DEPTH).is_some() {
                return Err(nesting_error());
            }
            if let Some(element) = node.value().as_element() {
                let bytes = self.attribute_bytes.get()
                    + element
                        .attrs()
                        .map(|(name, value)| name.len() + value.len() + ATTRIBUTE_OVERHEAD_BYTES)
                        .sum::<usize>();
                if bytes > MAX_ATTRIBUTE_BYTES {
                    return Err(WebFetchError::Conversion(format!(
                        "HTML exceeds {MAX_ATTRIBUTE_BYTES} DOM attribute bytes"
                    )));
                }
                self.attribute_bytes.set(bytes);
            }
        }
        Ok(())
    }
}

impl TokenSink for BudgetedTree {
    type Handle = HtmlHandle;

    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<Self::Handle> {
        if self.error.borrow().is_some() {
            return TokenSinkResult::Continue;
        }
        let result = self.builder.process_token(token, line_number);
        if let Err(error) = self.check_nodes() {
            self.error.replace(Some(error));
        }
        result
    }

    fn end(&self) {
        self.builder.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.builder
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

fn nesting_error() -> WebFetchError {
    WebFetchError::Conversion(format!("HTML nesting exceeds {MAX_DOM_DEPTH} levels"))
}

fn preflight(decoded: &str, budget: &ConversionBudget) -> Result<(), WebFetchError> {
    let parser = Tokenizer::new(
        BudgetedTree {
            builder: TreeBuilder::new(HtmlTreeSink::new(Html::new_document()), Default::default()),
            error: RefCell::new(None),
            nodes: Cell::new(1),
            attribute_bytes: Cell::new(0),
        },
        Default::default(),
    );
    let input = BufferQueue::default();
    let mut remaining = decoded;
    while !remaining.is_empty() {
        budget.check()?;
        let end = remaining.floor_char_boundary(HTML_CHUNK_BYTES);
        input.push_back(StrTendril::from(&remaining[..end]));
        remaining = &remaining[end..];
        loop {
            let result = parser.feed(&input);
            if let Some(error) = parser.sink.error.take() {
                return Err(error);
            }
            if matches!(result, TokenizerResult::Done) {
                break;
            }
        }
    }
    budget.check()?;
    parser.end();
    if let Some(error) = parser.sink.error.take() {
        return Err(error);
    }
    let document = parser.sink.builder.sink.finish();
    let mut text_budget = MAX_WEIGHTED_TEXT_BYTES;
    for node in document.tree.nodes() {
        let depth = node.ancestors().take(MAX_DOM_DEPTH + 1).count();
        if depth > MAX_DOM_DEPTH {
            return Err(nesting_error());
        }
        if let Some(text) = node.value().as_text() {
            let line_breaks = text.bytes().filter(|&byte| byte == b'\n').count();
            let cost = text
                .len()
                .saturating_mul(depth + 1)
                .saturating_add(line_breaks.saturating_mul(depth * depth));
            text_budget = text_budget.checked_sub(cost).ok_or_else(|| {
                WebFetchError::Conversion(format!(
                    "HTML text exceeds {MAX_WEIGHTED_TEXT_BYTES} bytes weighted by nesting"
                ))
            })?;
        }
    }
    check_tables(&document, budget)
}

fn check_tables(document: &Html, budget: &ConversionBudget) -> Result<(), WebFetchError> {
    let mut remaining = MAX_TABLE_CELLS;
    for table in document
        .tree
        .nodes()
        .filter_map(ElementRef::wrap)
        .filter(|node| node.value().name() == "table")
    {
        budget.check()?;
        let rows = table
            .child_elements()
            .filter(|node| node.value().name() == "tr")
            .chain(
                table
                    .child_elements()
                    .filter(|node| matches!(node.value().name(), "thead" | "tbody" | "tfoot"))
                    .flat_map(|section| section.child_elements())
                    .filter(|node| node.value().name() == "tr"),
            );
        let mut row_count: usize = 0;
        let mut columns = 0;
        for row in rows {
            row_count += 1;
            columns = columns.max(
                row.child_elements()
                    .filter(|cell| matches!(cell.value().name(), "td" | "th"))
                    .count(),
            );
        }
        remaining = remaining
            .checked_sub(row_count.saturating_mul(columns))
            .ok_or_else(|| {
                WebFetchError::Conversion(format!(
                    "HTML tables exceed {MAX_TABLE_CELLS} cells after padding"
                ))
            })?;
    }
    budget.check()
}

fn fits_depth(node: &Node<'_>, depth: usize) -> bool {
    depth <= MAX_DOM_DEPTH
        && node
            .children()
            .iter()
            .all(|child| fits_depth(&child, depth + 1))
}

fn image_alt(_: &dyn Handlers, element: &Element<'_>) -> Option<HandlerResult> {
    let alt = element.node.attr("alt")?;
    let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut text = String::with_capacity(alt.len());
    for ch in alt.chars() {
        if ch.is_ascii_punctuation() && !element.context.literal {
            text.push('\\');
        }
        text.push(ch);
    }
    Some(text.into())
}

fn link(
    handlers: &dyn Handlers,
    element: &Element<'_>,
    base: &Url,
    link_bytes: &AtomicUsize,
) -> HandlerResult {
    let content = handlers.walk_children(element.node, element.context);
    if element.context.literal
        || content.content.is_empty()
        || link_bytes.load(Ordering::Relaxed) > MAX_LINK_BYTES
    {
        return content;
    }
    let Some(href) = element
        .node
        .attr("href")
        .and_then(|href| base.join(&href).ok())
        .filter(is_web_url)
    else {
        return content;
    };
    let bytes = href.as_str().len().saturating_mul(2);
    if link_bytes
        .fetch_add(bytes, Ordering::Relaxed)
        .saturating_add(bytes)
        > MAX_LINK_BYTES
    {
        return content;
    }
    let href = href.as_str().replace('(', "\\(").replace(')', "\\)");
    format!("[{}]({href})", content.content.trim()).into()
}

fn text_bytes(node: &Node<'_>, visible_only: bool) -> usize {
    if visible_only
        && (node
            .tag_name()
            .is_some_and(|name| DROPPED_TAGS.contains(&name))
            || node.attr("hidden").is_some())
    {
        return 0;
    }
    if let Some(text) = node.text() {
        return if visible_only {
            text.trim().len()
        } else {
            text.len()
        };
    }
    node.children()
        .iter()
        .map(|child| text_bytes(&child, visible_only))
        .sum()
}

fn script_bytes(node: &Node<'_>) -> usize {
    match node.tag_name() {
        Some("script") => text_bytes(node, false),
        Some("template") => 0,
        _ => node
            .children()
            .iter()
            .map(|child| script_bytes(&child))
            .sum(),
    }
}

fn find_landmarks<'a>(
    node: &Node<'a>,
    article: &mut Option<Node<'a>>,
    multiple_articles: &mut bool,
) -> Option<Node<'a>> {
    let tag = node.tag_name();
    if tag.is_some_and(|name| DROPPED_TAGS.contains(&name)) {
        return None;
    }
    if tag == Some("main") || node.attr("role").as_deref() == Some("main") {
        return Some(node.clone());
    }
    if tag == Some("article") && article.replace(node.clone()).is_some() {
        *multiple_articles = true;
    }
    let mut child = node.first_child();
    while let Some(node) = child {
        if let Some(main) = find_landmarks(&node, article, multiple_articles) {
            return Some(main);
        }
        child = node.next_sibling();
    }
    None
}

fn content_root(body: Node<'_>) -> Node<'_> {
    let mut article = None;
    let mut multiple_articles = false;
    find_landmarks(&body, &mut article, &mut multiple_articles)
        .or_else(|| article.filter(|_| !multiple_articles))
        .unwrap_or(body)
}

pub(super) fn convert(
    body: &[u8],
    content_type: &str,
    url: &Url,
    budget: &ConversionBudget,
) -> Result<Page, WebFetchError> {
    let (encoding, skip) = Encoding::for_bom(body).unwrap_or_else(|| {
        let encoding = charset_parameter(content_type)
            .and_then(|label| Encoding::for_label_no_replacement(label.as_bytes()))
            .or_else(|| meta_charset(body))
            .unwrap_or(UTF_8);
        (encoding, 0)
    });
    let decoded = encoding.decode_without_bom_handling(&body[skip..]).0;
    preflight(&decoded, budget)?;

    let tree = HtmlToMarkdown::new()
        .html_to_tree(&decoded)
        .map_err(|error| WebFetchError::Conversion(error.to_string()))?;
    budget.check()?;
    let root = tree.root();
    if !fits_depth(&root, 0) {
        return Err(nesting_error());
    }
    let head = root.find(|node| node.tag_name() == Some("head"));
    let title = head
        .as_ref()
        .and_then(|head| head.find(|node| node.tag_name() == Some("title")))
        .and_then(|title| title.first_child())
        .and_then(|node| {
            node.text().map(|text| {
                text.split_whitespace()
                    .take(MAX_TITLE_CHARS + 1)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        })
        .filter(|title| !title.is_empty());
    let base = root
        .find(|node| node.tag_name() == Some("base") && node.attr("href").is_some())
        .and_then(|base| base.attr("href").and_then(|href| url.join(&href).ok()))
        .unwrap_or_else(|| url.clone());
    let content_root = root
        .find(|node| node.tag_name() == Some("body"))
        .map(content_root);
    let visible_bytes = content_root
        .as_ref()
        .map_or(0, |node| text_bytes(node, true));
    let script_bytes = script_bytes(&root);

    let link_bytes = Arc::new(AtomicUsize::new(0));
    let rendered_link_bytes = link_bytes.clone();
    let converter = HtmlToMarkdown::builder()
        .options(Options {
            bare_pre_as_code_block: true,
            pad_table_cells: false,
            ..Options::default()
        })
        .skip_tags(DROPPED_TAGS.to_vec())
        .add_handler(vec!["img"], image_alt)
        .add_handler(
            vec!["a"],
            move |handlers: &dyn Handlers, element: &Element<'_>| {
                Some(link(handlers, element, &base, &rendered_link_bytes))
            },
        )
        .build();
    budget.check()?;
    let content = content_root
        .map(|node| converter.convert(node))
        .transpose()
        .map_err(|error| WebFetchError::Conversion(error.to_string()))?
        .unwrap_or_default();
    if link_bytes.load(Ordering::Relaxed) > MAX_LINK_BYTES {
        return Err(WebFetchError::Conversion(format!(
            "HTML links exceed {MAX_LINK_BYTES} bytes"
        )));
    }
    budget.check()?;
    Ok(Page {
        title,
        content,
        script_bytes,
        visible_bytes,
    })
}
