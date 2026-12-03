use std::borrow::Cow;

use reqwest::Url;

use crate::types::{ProviderEnv, StreamError};

pub const UNSUPPORTED_PROXY_PROTOCOL_MESSAGE: &str = "Unsupported proxy protocol. SOCKS and PAC proxy URLs are not supported; use an HTTP or HTTPS proxy URL.";

fn default_port(protocol: &str) -> u16 {
    match protocol {
        "ftp" => 21,
        "gopher" => 70,
        "http" | "ws" => 80,
        "https" | "wss" => 443,
        _ => 0,
    }
}

fn proxy_env(
    key: &str,
    scoped: Option<&ProviderEnv>,
    process: &dyn Fn(&str) -> Option<String>,
) -> String {
    let lower = key.to_lowercase();
    let upper = key.to_uppercase();
    let present = |value: Option<String>| value.filter(|value| !value.is_empty());
    present(scoped.and_then(|env| env.get(&lower).cloned()))
        .or_else(|| present(scoped.and_then(|env| env.get(&upper).cloned())))
        .or_else(|| present(process(&lower)))
        .or_else(|| present(process(&upper)))
        .unwrap_or_default()
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

fn parse_port(text: &str) -> Option<u32> {
    let digits: String = text
        .trim_start()
        .chars()
        .enumerate()
        .take_while(|(index, character)| {
            character.is_ascii_digit() || (*index == 0 && matches!(character, '+' | '-'))
        })
        .map(|(_, character)| character)
        .collect();
    digits.parse::<u32>().ok()
}

fn parse_no_proxy_entry(entry: &str) -> Option<(String, u32)> {
    let trimmed = entry.trim().to_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('[')
        && let Some(closing) = trimmed.find(']')
    {
        let host = trimmed[1..closing].to_owned();
        let rest = &trimmed[closing + 1..];
        if let Some(port) = rest.strip_prefix(':') {
            return Some((host, parse_port(port).unwrap_or(0)));
        }
        return Some((host, 0));
    }
    if trimmed.matches(':').count() > 1 {
        return Some((trimmed, 0));
    }
    if let Some(colon) = trimmed.find(':')
        && let Some(port) = parse_port(&trimmed[colon + 1..])
    {
        return Some((trimmed[..colon].to_owned(), port));
    }
    Some((trimmed, 0))
}

fn should_proxy_hostname(
    hostname: &str,
    port: u32,
    scoped: Option<&ProviderEnv>,
    process: &dyn Fn(&str) -> Option<String>,
) -> bool {
    let no_proxy = proxy_env("no_proxy", scoped, process).to_lowercase();
    if no_proxy.is_empty() {
        return true;
    }
    if no_proxy == "*" {
        return false;
    }
    let target = strip_brackets(&hostname.to_lowercase()).to_owned();
    no_proxy
        .split(|character: char| character == ',' || character.is_whitespace())
        .all(|entry| {
            let Some((host, entry_port)) = parse_no_proxy_entry(entry) else {
                return true;
            };
            if entry_port != 0 && entry_port != port {
                return true;
            }
            let host = strip_brackets(&host);
            let domain = if let Some(rest) = host.strip_prefix("*.") {
                rest
            } else if host.starts_with('.') || host.starts_with('*') {
                &host[1..]
            } else {
                host
            };
            if domain.is_empty() {
                return true;
            }
            !(target == domain || target.ends_with(&format!(".{domain}")))
        })
}

fn proxy_for_url(
    target: &str,
    scoped: Option<&ProviderEnv>,
    process: &dyn Fn(&str) -> Option<String>,
) -> String {
    let Ok(url) = Url::parse(target) else {
        return String::new();
    };
    let Some(host) = url.host_str() else {
        return String::new();
    };
    let protocol = url.scheme();
    let port = u32::from(url.port().unwrap_or_else(|| default_port(protocol)));
    if !should_proxy_hostname(strip_brackets(host), port, scoped, process) {
        return String::new();
    }
    let mut proxy = proxy_env(&format!("{protocol}_proxy"), scoped, process);
    if proxy.is_empty() {
        proxy = proxy_env("all_proxy", scoped, process);
    }
    if !proxy.is_empty() && !proxy.contains("://") {
        proxy = format!("{protocol}://{proxy}");
    }
    proxy
}

fn redact_proxy_userinfo(proxy: &str) -> Cow<'_, str> {
    let Some((scheme, rest)) = proxy.split_once("://") else {
        return Cow::Borrowed(proxy);
    };
    let authority_and_tail = rest.trim_start_matches(['/', '\\']);
    let extra_separators = &rest[..rest.len() - authority_and_tail.len()];
    let end = authority_and_tail
        .find(['/', '\\', '?', '#'])
        .unwrap_or(authority_and_tail.len());
    let Some((userinfo, host)) = authority_and_tail[..end].rsplit_once('@') else {
        return Cow::Borrowed(proxy);
    };
    let redact = |value: &str| if value.is_empty() { "" } else { "***" };
    let userinfo = match userinfo.split_once(':') {
        Some((name, password)) => format!("{}:{}", redact(name), redact(password)),
        None => redact(userinfo).to_owned(),
    };
    let tail = &authority_and_tail[end..];
    Cow::Owned(format!(
        "{scheme}://{extra_separators}{userinfo}@{host}{tail}"
    ))
}

pub fn resolve_http_proxy_url_for_target(
    target: &str,
    scoped_env: Option<&ProviderEnv>,
    process_env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Url>, StreamError> {
    let proxy = proxy_for_url(target, scoped_env, process_env);
    if proxy.is_empty() {
        return Ok(None);
    }
    let url = Url::parse(&proxy).map_err(|error| {
        StreamError::new(format!(
            "Invalid proxy URL {}: {error}",
            serde_json::to_string(&redact_proxy_userinfo(&proxy)).unwrap_or_default()
        ))
    })?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(StreamError::new(format!(
            "{UNSUPPORTED_PROXY_PROTOCOL_MESSAGE} Got {}:",
            url.scheme()
        )));
    }
    Ok(Some(url))
}
