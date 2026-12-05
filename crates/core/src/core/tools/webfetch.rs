use std::{error::Error as _, sync::Arc, time::Duration};

use pixy_agent::types::ToolExecution;
use pixy_ai::types::ConstrainedSampling;
use reqwest::{Client, StatusCode, Url, header::CONTENT_TYPE, redirect::Policy};
use serde_json::{Map, Value, json};
use thiserror::Error;

use super::{
    declared_tool, set_constrained_sampling,
    shared::{abortable, string_arg, text_result},
    strict_sampling,
    truncate::{DEFAULT_MAX_BYTES, truncate_head},
};
use crate::core::{
    extensions::types::{ExtensionToolContext, ToolDefinition},
    session_environment::SessionEnvironment,
};

mod html;

const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;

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
        let mut cause = error.source();
        while let Some(error) = cause {
            if let Some(Self::InvalidUrl) = error.downcast_ref::<Self>() {
                return Self::InvalidUrl;
            }
            cause = error.source();
        }
        Self::Network(error.without_url().to_string())
    }
}

const RENDER_HINT_MIN_SCRIPT_BYTES: usize = 32 * 1024;
const RENDER_HINT_RATIO: usize = 10;

struct Page {
    title: Option<String>,
    content: String,
    script_bytes: usize,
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
        .timeout(Duration::from_secs(30))
        .redirect(Policy::custom(|attempt| {
            if is_web_url(attempt.url()) {
                Policy::limited(10).redirect(attempt)
            } else {
                attempt.error(WebFetchError::InvalidUrl)
            }
        }))
        .build()
        .map_err(WebFetchError::request)
}

async fn fetch(client: &Client, url: Url) -> Result<(Url, Page), WebFetchError> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(WebFetchError::request)?;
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
    let page = tokio::task::spawn_blocking(move || convert(&content_type, format, &body, &url))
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
            "application/json" => Ok(Self::Text),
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

fn convert(
    content_type: &str,
    format: ContentFormat,
    body: &[u8],
    url: &Url,
) -> Result<Page, WebFetchError> {
    match format {
        ContentFormat::Html => html::convert(body, content_type, url),
        ContentFormat::Text => Ok(Page {
            title: None,
            script_bytes: 0,
            content: html::decode(body, html::charset_parameter(content_type)).into_owned(),
        }),
    }
}

fn render(url: &Url, page: &Page, offset: usize) -> String {
    let mut output = format!("URL: {url}\n");
    if let Some(title) = &page.title {
        output.push_str(&format!("Title: {title}\n"));
    }
    output.push('\n');

    let content = &page.content;
    let start = if offset >= content.len() {
        content.len()
    } else {
        content.as_bytes()[..offset]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |newline| newline + 1)
    };
    let remaining = &content[start..];
    let truncated = truncate_head(remaining, Default::default());
    output.push_str(&truncated.content);
    if truncated.truncated {
        let (end, next) = if truncated.first_line_exceeds_limit {
            (
                start,
                start + remaining.find('\n').map_or(remaining.len(), |pos| pos + 1),
            )
        } else {
            let end = start + truncated.output_bytes;
            (end, (end + 1).min(content.len()))
        };
        if truncated.first_line_exceeds_limit {
            output.push_str(&format!(
                "\n\n[Showing bytes {start}..{end} of {}. Skipped a line longer than {} KB. Use offset={next} to continue.]",
                content.len(),
                DEFAULT_MAX_BYTES / 1024,
            ));
        } else {
            output.push_str(&format!(
                "\n\n[Showing bytes {start}..{end} of {}. Use offset={next} to continue.]",
                content.len(),
            ));
        }
    }
    if page.script_bytes >= RENDER_HINT_MIN_SCRIPT_BYTES
        && page.script_bytes >= RENDER_HINT_RATIO * page.content.len()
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
                "offset": {"type": "integer", "minimum": 0, "description": "Zero-based byte offset in the converted content, snapped to a line start"}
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
                    let client = create_client(&context.session.environment()?)
                        .map_err(|error| error.to_string())?;
                    let (url, page) = fetch(&client, url)
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok(text_result(render(&url, &page, offset), Map::new()))
                })
                .await
            })
        },
    );
    definition
}

#[cfg(test)]
mod tests;
