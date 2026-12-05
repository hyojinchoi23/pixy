use std::{
    error::Error as _,
    sync::Arc,
    time::{Duration, Instant as WallClock},
};

use pixy_agent::types::ToolExecution;
use pixy_ai::types::ConstrainedSampling;
use reqwest::{
    Client, StatusCode, Url,
    header::{CONTENT_TYPE, LOCATION},
    redirect::Policy,
};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{
    declared_tool, set_constrained_sampling,
    shared::{abortable, string_arg, text_result},
    strict_sampling,
    truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES},
};
use crate::core::{
    extensions::types::{ExtensionToolContext, ToolDefinition},
    session_environment::SessionEnvironment,
};

mod html;

const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const CONVERSION_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REDIRECTS: usize = 10;
const MAX_URL_CHARS: usize = 2048;
const MAX_TITLE_CHARS: usize = 200;

#[derive(Debug, Error)]
enum WebFetchError {
    #[error("Invalid webfetch URL. Use an absolute http or https URL.")]
    InvalidUrl,
    #[error("HTTP {0}")]
    Status(StatusCode),
    #[error("Webfetch timed out.")]
    Timeout,
    #[error("Webfetch response is too large (maximum 5 MiB).")]
    TooLarge,
    #[error("Unsupported webfetch content type: {0}")]
    UnsupportedContentType(String),
    #[error("Webfetch network failure: {0}")]
    Network(String),
    #[error("Webfetch could not convert the page: {0}")]
    Conversion(String),
}

impl WebFetchError {
    fn request(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            return Self::Timeout;
        }
        let error = error.without_url();
        let mut details = error.to_string();
        let mut cause = error.source();
        while let Some(error) = cause {
            if matches!(error.downcast_ref::<Self>(), Some(Self::InvalidUrl)) {
                return Self::InvalidUrl;
            }
            details.push_str(": ");
            details.push_str(&error.to_string());
            cause = error.source();
        }
        Self::Network(details)
    }
}

struct ConversionBudget {
    deadline: WallClock,
    cancelled: CancellationToken,
}

impl ConversionBudget {
    fn check(&self) -> Result<(), WebFetchError> {
        if self.cancelled.is_cancelled() {
            return Err(WebFetchError::Conversion("conversion cancelled".to_owned()));
        }
        if WallClock::now() >= self.deadline {
            return Err(WebFetchError::Conversion(
                "conversion deadline exceeded".to_owned(),
            ));
        }
        Ok(())
    }
}

const RENDER_HINT_MIN_SCRIPT_BYTES: usize = 32 * 1024;
const RENDER_HINT_RATIO: usize = 10;

struct Page {
    title: Option<String>,
    content: String,
    script_bytes: usize,
    visible_bytes: usize,
}

fn is_web_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn request_url(input: &str) -> Result<Url, WebFetchError> {
    Url::parse(input)
        .ok()
        .filter(is_web_url)
        .ok_or(WebFetchError::InvalidUrl)
}

fn create_client(environment: &SessionEnvironment) -> Result<Client, WebFetchError> {
    let fallback_proxy = environment
        .http_proxy_setting()
        .map(str::to_owned)
        .or_else(|| environment.env("all_proxy"))
        .or_else(|| environment.env("ALL_PROXY"));
    let environment = environment.clone().with_http(fallback_proxy, Some(0));
    let config = environment
        .http_config()
        .map_err(|error| WebFetchError::Network(error.to_string()))?;
    config
        .client_builder()
        .timeout(FETCH_TIMEOUT)
        .referer(false)
        .redirect(Policy::custom(|attempt| {
            if is_web_url(attempt.url()) {
                Policy::limited(MAX_REDIRECTS).redirect(attempt)
            } else {
                attempt.error(WebFetchError::InvalidUrl)
            }
        }))
        .build()
        .map_err(WebFetchError::request)
}

async fn fetch(client: &Client, url: Url, deadline: Instant) -> Result<(Url, Page), WebFetchError> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(WebFetchError::request)?;
    if response.status().is_redirection()
        && response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| response.url().join(location).ok())
            .is_some_and(|url| !is_web_url(&url))
    {
        return Err(WebFetchError::InvalidUrl);
    }
    if !response.status().is_success() {
        return Err(WebFetchError::Status(response.status()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_BODY_BYTES as u64)
    {
        return Err(WebFetchError::TooLarge);
    }
    let final_url = response.url().clone();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .unwrap_or_default();
    let format = ContentFormat::parse(&content_type)?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(WebFetchError::request)? {
        if chunk.len() > MAX_BODY_BYTES - body.len() {
            return Err(WebFetchError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    let url = final_url.clone();
    let cancelled = CancellationToken::new();
    let budget = ConversionBudget {
        deadline: WallClock::now()
            + CONVERSION_TIMEOUT.min(deadline.saturating_duration_since(Instant::now())),
        cancelled: cancelled.clone(),
    };
    let _cancel_on_drop = cancelled.drop_guard();
    let page = tokio::task::spawn_blocking(move || {
        convert_with_budget(&content_type, format, &body, &url, &budget)
    })
    .await
    .map_err(|error| WebFetchError::Conversion(error.to_string()))??;
    Ok((final_url, page))
}

#[derive(Clone, Copy)]
enum ContentFormat {
    Html,
    Text,
}

impl ContentFormat {
    fn parse(content_type: &str) -> Result<Self, WebFetchError> {
        let media_type = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match media_type.as_str() {
            "text/html" | "application/xhtml+xml" => Ok(Self::Html),
            "application/json" | "application/xml" => Ok(Self::Text),
            value if value.ends_with("+json") || value.ends_with("+xml") => Ok(Self::Text),
            text if text.starts_with("text/") && text.len() > "text/".len() => Ok(Self::Text),
            "" => Err(WebFetchError::UnsupportedContentType(
                "(missing)".to_owned(),
            )),
            _ => Err(WebFetchError::UnsupportedContentType(
                content_type.to_owned(),
            )),
        }
    }
}

fn convert_with_budget(
    content_type: &str,
    format: ContentFormat,
    body: &[u8],
    url: &Url,
    budget: &ConversionBudget,
) -> Result<Page, WebFetchError> {
    budget.check()?;
    let page = match format {
        ContentFormat::Html => html::convert(body, content_type, url, budget)?,
        ContentFormat::Text => Page {
            title: None,
            script_bytes: 0,
            visible_bytes: 0,
            content: html::decode(body, html::charset_parameter(content_type)).into_owned(),
        },
    };
    budget.check()?;
    Ok(page)
}

fn push_header(output: &mut String, label: &str, value: &str, max_chars: usize) {
    output.push_str(label);
    if let Some((cut, _)) = value.char_indices().nth(max_chars) {
        let end = value[..cut]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        output.push_str(&value[..end]);
        output.push('…');
    } else {
        output.push_str(value);
    }
    output.push('\n');
}

fn window_start(content: &str, offset: usize) -> usize {
    if offset >= content.len() {
        return content.len();
    }
    let offset = content.floor_char_boundary(offset);
    let line_start = content[..offset]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let line_end = content[offset..]
        .find('\n')
        .map_or(content.len(), |newline| offset + newline);
    if line_end - line_start > DEFAULT_MAX_BYTES {
        offset
    } else {
        line_start
    }
}

fn window_end(remaining: &str) -> (usize, usize) {
    let end = remaining.floor_char_boundary(DEFAULT_MAX_BYTES);
    let prefix = &remaining[..end];
    if let Some((newline, _)) = prefix.match_indices('\n').nth(DEFAULT_MAX_LINES - 1)
        && newline + 1 < remaining.len()
    {
        return (newline, newline + 1);
    }
    match remaining.as_bytes().get(end) {
        None => (end, end),
        Some(b'\n') => (end, end + 1),
        Some(_) => prefix
            .rfind('\n')
            .map_or((end, end), |newline| (newline, newline + 1)),
    }
}

fn render(url: &Url, page: &Page, offset: usize) -> String {
    let mut output = String::new();
    push_header(&mut output, "URL: ", url.as_str(), MAX_URL_CHARS);
    if let Some(title) = &page.title {
        push_header(&mut output, "Title: ", title, MAX_TITLE_CHARS);
    }
    output.push('\n');

    let content = &page.content;
    let start = window_start(content, offset);
    let remaining = &content[start..];
    let (end, next) = window_end(remaining);
    output.push_str(&remaining[..end]);
    if start + next < content.len() {
        let end = start + end;
        let next = start + next;
        output.push_str(&format!(
            "\n\n[Showing bytes {start}..{end} of {}. Use offset={next} to continue.]",
            content.len(),
        ));
    }
    if page.script_bytes >= RENDER_HINT_MIN_SCRIPT_BYTES
        && page.script_bytes >= RENDER_HINT_RATIO * page.visible_bytes
    {
        output.push_str(&format!(
            "\n\n[The page holds {} KB of script data but little readable text; its content may be rendered by JavaScript. If the answer is missing, read the raw HTML with bash (for example curl).]",
            page.script_bytes / 1024,
        ));
    }
    output
}

pub(super) fn create_webfetch_tool_definition() -> ToolDefinition {
    let mut definition = declared_tool(
        "webfetch",
        "Fetch an HTTP or HTTPS page as Markdown or plain text. Use the suggested byte offset to continue reading a truncated page.",
        json!({
            "type": "object",
            "required": ["url"],
            "properties": {
                "url": {"type": "string", "description": "Absolute HTTP or HTTPS URL to fetch"},
                "offset": {"type": "integer", "minimum": 0, "description": "Zero-based byte offset in the converted content. Use the suggested offset to continue."}
            }
        }),
    );
    definition.options.prompt_snippet = Some("Fetch web pages as Markdown or text".to_owned());
    definition.options.output_schema = Some(json!({"type": "string"}));
    set_constrained_sampling(
        &mut definition,
        ConstrainedSampling::Config(strict_sampling()),
    );
    definition.execute = Arc::new(
        move |(execution, context): (ToolExecution, ExtensionToolContext)| {
            Box::pin(async move {
                let args = &execution.args;
                let url = string_arg(args, "Webfetch", "url")
                    .and_then(|input| request_url(input).map_err(|error| error.to_string()))?;
                let offset = match args.get("offset") {
                    None | Some(Value::Null) => 0,
                    Some(value) => usize::try_from(
                        value
                            .as_u64()
                            .ok_or("Webfetch offset must be a non-negative integer")?,
                    )
                    .unwrap_or(usize::MAX),
                };
                abortable(execution.signal.as_ref(), async {
                    let deadline = Instant::now() + FETCH_TIMEOUT;
                    tokio::time::timeout_at(deadline, async {
                        let client = create_client(&context.session.environment()?)
                            .map_err(|error| error.to_string())?;
                        let (url, page) = fetch(&client, url, deadline)
                            .await
                            .map_err(|error| error.to_string())?;
                        Ok(text_result(render(&url, &page, offset), Map::new()))
                    })
                    .await
                    .map_err(|_| WebFetchError::Timeout.to_string())?
                })
                .await
            })
        },
    );
    definition
}

#[cfg(test)]
mod tests;
