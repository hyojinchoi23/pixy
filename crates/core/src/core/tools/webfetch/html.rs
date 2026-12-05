use std::{borrow::Cow, sync::LazyLock};

use grep_regex::RegexMatcher;
use grep_searcher::{Encoding, SearcherBuilder, sinks};
use htmd::{
    HtmlToMarkdown,
    element_handler::{Element, HandlerResult, Handlers},
    node::Node,
    options::Options,
};
use reqwest::Url;
use scraper::{Html, Selector};

use super::{Page, WebFetchError, is_web_url};

const META_PRESCAN_BYTES: usize = 1024;
const MAX_DOM_DEPTH: usize = 128;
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

fn meta_charset(body: &[u8]) -> Option<String> {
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
        Encoding::new(charset).ok().map(|_| charset.to_owned())
    })
}

pub(super) fn decode<'a>(body: &'a [u8], charset: Option<&str>) -> Cow<'a, str> {
    if let Some(charset) = charset
        && !charset.eq_ignore_ascii_case("utf-8")
        && let Ok(encoding) = Encoding::new(charset)
    {
        static ALL_LINES: LazyLock<Option<RegexMatcher>> =
            LazyLock::new(|| RegexMatcher::new("").ok());
        if let Some(matcher) = ALL_LINES.as_ref() {
            let mut decoded = Vec::with_capacity(body.len());
            let result = SearcherBuilder::new()
                .encoding(Some(encoding))
                .build()
                .search_reader(
                    matcher,
                    body,
                    sinks::Bytes(|_, line| {
                        decoded.extend_from_slice(line);
                        Ok(true)
                    }),
                );
            if result.is_ok()
                && let Ok(decoded) = String::from_utf8(decoded)
            {
                return Cow::Owned(decoded);
            }
        }
    }
    String::from_utf8_lossy(body)
}

fn fits_depth(node: &Node<'_>, depth: usize) -> bool {
    depth <= MAX_DOM_DEPTH
        && node
            .children()
            .iter()
            .all(|child| fits_depth(&child, depth + 1))
}

fn in_dropped_tag(node: &Node<'_>) -> bool {
    let mut ancestor = Some(node.clone());
    while let Some(element) = ancestor {
        if element
            .tag_name()
            .is_some_and(|tag| DROPPED_TAGS.contains(&tag))
        {
            return true;
        }
        ancestor = element.parent();
    }
    false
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

fn link(handlers: &dyn Handlers, element: &Element<'_>, base: &Url) -> HandlerResult {
    let content = handlers.walk_children(element.node, element.context);
    if element.context.literal || content.content.is_empty() {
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
    let href = href.as_str().replace('(', "\\(").replace(')', "\\)");
    format!("[{}]({href})", content.content.trim()).into()
}

fn script_bytes(html: &str) -> usize {
    let lower = html.to_ascii_lowercase();
    let mut total = 0;
    let mut rest = lower.as_str();
    while let Some(open) = rest.find("<script") {
        let after_open = &rest[open..];
        let Some(body_start) = after_open.find('>') else {
            break;
        };
        let body = &after_open[body_start + 1..];
        let Some(close) = body.find("</script") else {
            total += body.len();
            break;
        };
        total += close;
        rest = &body[close..];
    }
    total
}

pub(super) fn convert(body: &[u8], content_type: &str, url: &Url) -> Result<Page, WebFetchError> {
    let header_charset =
        charset_parameter(content_type).filter(|label| Encoding::new(label).is_ok());
    let meta_charset = if header_charset.is_none() {
        meta_charset(body)
    } else {
        None
    };
    let decoded = decode(body, header_charset.or(meta_charset.as_deref()));

    let base = url.clone();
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
                Some(link(handlers, element, &base))
            },
        )
        .build();
    let tree = converter
        .html_to_tree(&decoded)
        .map_err(|error| WebFetchError::Conversion(error.to_string()))?;
    let root = tree.root();
    if !fits_depth(&root, 0) {
        return Err(WebFetchError::Conversion(format!(
            "HTML nesting exceeds {MAX_DOM_DEPTH} levels"
        )));
    }
    let title = root
        .find(|node| node.tag_name() == Some("head"))
        .and_then(|head| head.find(|node| node.tag_name() == Some("title")))
        .and_then(|title| title.first_child())
        .and_then(|node| {
            node.text()
                .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        })
        .filter(|title| !title.is_empty());
    let body = root.find(|node| node.tag_name() == Some("body"));
    let content_root = body
        .as_ref()
        .and_then(|body| {
            body.find(|node| {
                (matches!(node.tag_name(), Some("main" | "article"))
                    || node.attr("role").as_deref() == Some("main"))
                    && !in_dropped_tag(node)
            })
        })
        .or(body);
    let content = content_root
        .map(|node| converter.convert(node))
        .transpose()
        .map_err(|error| WebFetchError::Conversion(error.to_string()))?
        .unwrap_or_default();
    Ok(Page {
        title,
        content,
        script_bytes: script_bytes(&decoded),
    })
}
