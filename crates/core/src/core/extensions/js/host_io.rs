//! Pixy plugin API brokers `pixy.fs` and `pixy.http`.
//!
//! `pixy.fs.readFile(path, { encoding })`, `writeFile(path, data, { encoding, flag })`, `readdir(path)`,
//! `stat(path)`, `exists(path)`, `mkdir(path, { recursive })` and `rm(path, { recursive, force })`
//! resolve relative paths against the session working directory and reject empty paths. Encodings are
//! `"utf8"` (default) and `"base64"`; flags are `"w"` (default), `"a"`, `"wx"` and `"ax"`. A file is
//! limited to 16 MiB, measured on the bytes actually read or written.
//!
//! `pixy.http.fetch(url, { method, headers, body, encoding, timeout })` uses the session proxy, CA and idle
//! settings. It takes at most 30 s (`timeout` can only lower that), returns `{ status, ok, headers, body }`
//! with the body capped at 4 MiB, and drops credential headers when a redirect leaves the origin.
//!
//! Every call accepts an optional `signal` and fails with "aborted" once it is cancelled.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::Engine;
use bytes::Bytes;
use futures::{FutureExt, StreamExt};
use pixy_ai::utils::http::{
    CrossOriginHeaders, Fetch, HttpRequest, HttpResponse, ReqwestFetch, redirect_target,
    redirected_request,
};
use pixy_ext_host::BridgeReply;
use pixy_identity as identity;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::utils::paths::plugin_path_text;

use super::{ExtShared, bridge::signal_of};

type Reply = Result<Value, String>;

pub(super) const FILE_LIMIT: usize = 16 * 1024 * 1024;
pub(super) const HTTP_BODY_LIMIT: usize = 4 * 1024 * 1024;
pub(super) const HTTP_TIMEOUT_MS: u64 = 30_000;

pub(super) fn dispatch(shared: &Arc<ExtShared>, name: &str, arg: &Value) -> Option<BridgeReply> {
    if !name.starts_with(identity::EXTENSION_BRIDGE_FS_PREFIX)
        && name != identity::EXTENSION_BRIDGE_HTTP_FETCH
    {
        return None;
    }
    let shared = shared.clone();
    let arg = arg.clone();
    let name = name.to_owned();
    let token = arg.get("signal").and_then(|reference| {
        let scope = reference.get("scope")?.as_u64()?;
        signal_of(&shared, scope, reference.get("source")?)
    });
    Some(BridgeReply::Pending(
        async move {
            if token.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(ABORTED.to_owned());
            }
            match name.as_str() {
                identity::EXTENSION_BRIDGE_HTTP_FETCH => match token {
                    Some(token) => tokio::select! {
                        biased;
                        () = token.cancelled() => Err(ABORTED.to_owned()),
                        reply = http_fetch(&shared, &arg) => reply,
                    },
                    None => http_fetch(&shared, &arg).await,
                },
                other => fs_call(&shared, other, &arg, token.as_ref()).await,
            }
        }
        .boxed(),
    ))
}

const ABORTED: &str = "The operation was aborted";

fn text(arg: &Value, key: &str) -> Option<String> {
    arg.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub(super) fn resolve_path(cwd: &Path, arg: &Value) -> Result<PathBuf, String> {
    let raw = text(arg, "path").ok_or("The path must be a string")?;
    if raw.is_empty() {
        return Err("The path must not be empty".to_owned());
    }
    Ok(cwd.join(plugin_path_text(&raw, cfg!(windows))))
}

fn io_error(action: &str, path: &Path, error: &std::io::Error) -> String {
    format!("Cannot {action} {}: {error}", path.display())
}

fn too_large(path: &Path) -> String {
    format!(
        "{} is larger than the {} MiB limit",
        path.display(),
        FILE_LIMIT / (1024 * 1024)
    )
}

fn encoding_of(arg: &Value) -> Result<&'static str, String> {
    match arg.get("encoding").and_then(Value::as_str) {
        None | Some("utf8" | "utf-8") => Ok("utf8"),
        Some("base64") => Ok("base64"),
        Some(other) => Err(format!(
            "Unsupported encoding \"{other}\"; use \"utf8\" or \"base64\""
        )),
    }
}

async fn fs_call(
    shared: &Arc<ExtShared>,
    operation: &str,
    arg: &Value,
    token: Option<&CancellationToken>,
) -> Reply {
    let path = resolve_path(shared.environment().cwd(), arg)?;
    match operation {
        identity::EXTENSION_BRIDGE_FS_READ_FILE => {
            let encoding = encoding_of(arg)?;
            let file = tokio::fs::File::open(&path)
                .await
                .map_err(|error| io_error("read", &path, &error))?;
            let mut bytes = Vec::new();
            file.take(FILE_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|error| io_error("read", &path, &error))?;
            if bytes.len() > FILE_LIMIT {
                return Err(too_large(&path));
            }
            Ok(Value::String(match encoding {
                "base64" => base64::engine::general_purpose::STANDARD.encode(&bytes),
                _ => String::from_utf8_lossy(&bytes).into_owned(),
            }))
        }
        identity::EXTENSION_BRIDGE_FS_WRITE_FILE => {
            let data = text(arg, "data").ok_or("The data must be a string")?;
            let bytes = match encoding_of(arg)? {
                "base64" => base64::engine::general_purpose::STANDARD
                    .decode(data.as_bytes())
                    .map_err(|error| format!("Invalid base64 data: {error}"))?,
                _ => data.into_bytes(),
            };
            if bytes.len() > FILE_LIMIT {
                return Err(too_large(&path));
            }
            let flag = arg.get("flag").and_then(Value::as_str).unwrap_or("w");
            if !matches!(flag, "w" | "a" | "wx" | "ax") {
                return Err(format!(
                    "Unsupported flag \"{flag}\"; use \"w\", \"a\", \"wx\" or \"ax\""
                ));
            }
            let queue = shared.environment().file_mutation_queue();
            let target = path.clone();
            queue
                .run(&path, async move {
                    let mut options = tokio::fs::OpenOptions::new();
                    match flag {
                        "w" => options.write(true).create(true).truncate(true),
                        "a" => options.append(true).create(true),
                        "wx" => options.write(true).create_new(true),
                        _ => options.append(true).create_new(true),
                    };
                    let mut file = options
                        .open(&target)
                        .await
                        .map_err(|error| io_error("write", &target, &error))?;
                    if flag.starts_with('a') {
                        let existing = file
                            .metadata()
                            .await
                            .map_err(|error| io_error("write", &target, &error))?
                            .len();
                        if existing.saturating_add(bytes.len() as u64) > FILE_LIMIT as u64 {
                            return Err(too_large(&target));
                        }
                    }
                    file.write_all(&bytes)
                        .await
                        .map_err(|error| io_error("write", &target, &error))?;
                    file.flush()
                        .await
                        .map_err(|error| io_error("write", &target, &error))?;
                    Ok(Value::Null)
                })
                .await
                .map_err(|error| io_error("write", &path, &error))?
        }
        identity::EXTENSION_BRIDGE_FS_READDIR => {
            let mut entries = tokio::fs::read_dir(&path)
                .await
                .map_err(|error| io_error("list", &path, &error))?;
            let mut names = Vec::new();
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|error| io_error("list", &path, &error))?
            {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
            names.sort();
            Ok(json!(names))
        }
        identity::EXTENSION_BRIDGE_FS_STAT => {
            let metadata = tokio::fs::metadata(&path)
                .await
                .map_err(|error| io_error("stat", &path, &error))?;
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0);
            Ok(json!({
                "size": metadata.len(),
                "isFile": metadata.is_file(),
                "isDirectory": metadata.is_dir(),
                "mtimeMs": modified,
            }))
        }
        identity::EXTENSION_BRIDGE_FS_EXISTS => Ok(Value::Bool(
            tokio::fs::try_exists(&path).await.unwrap_or(false),
        )),
        identity::EXTENSION_BRIDGE_FS_MKDIR => {
            let recursive = arg
                .get("recursive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let created = if recursive {
                tokio::fs::create_dir_all(&path).await
            } else {
                tokio::fs::create_dir(&path).await
            };
            created.map_err(|error| io_error("create directory", &path, &error))?;
            Ok(Value::Null)
        }
        identity::EXTENSION_BRIDGE_FS_RM => {
            let recursive = arg
                .get("recursive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let force = arg.get("force").and_then(Value::as_bool).unwrap_or(false);
            let removed = match tokio::fs::symlink_metadata(&path).await {
                Ok(metadata) if metadata.is_dir() => {
                    if recursive {
                        remove_tree(&path, token).await
                    } else {
                        return Err(format!(
                            "{} is a directory; pass recursive: true to remove it",
                            path.display()
                        ));
                    }
                }
                Ok(_) => tokio::fs::remove_file(&path).await,
                Err(error) => Err(error),
            };
            match removed {
                Ok(()) => Ok(Value::Null),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                    Err(ABORTED.to_owned())
                }
                Err(error) if force && error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(Value::Null)
                }
                Err(error) => Err(io_error("remove", &path, &error)),
            }
        }
        other => Err(format!("Unknown host call \"{other}\"")),
    }
}

fn remove_tree<'a>(
    path: &'a Path,
    token: Option<&'a CancellationToken>,
) -> futures::future::BoxFuture<'a, std::io::Result<()>> {
    async move {
        let mut entries = tokio::fs::read_dir(path).await?;
        while let Some(entry) = entries.next_entry().await? {
            if token.is_some_and(CancellationToken::is_cancelled) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let child = entry.path();
            if entry.file_type().await?.is_dir() {
                remove_tree(&child, token).await?;
            } else {
                tokio::fs::remove_file(&child).await?;
            }
        }
        tokio::fs::remove_dir(path).await
    }
    .boxed()
}

pub(super) fn http_timeout(arg: &Value) -> Duration {
    let requested = arg
        .get("timeout")
        .and_then(Value::as_f64)
        .filter(|millis| *millis > 0.0)
        .map_or(HTTP_TIMEOUT_MS, |millis| millis as u64);
    Duration::from_millis(requested.min(HTTP_TIMEOUT_MS))
}

async fn http_fetch(shared: &Arc<ExtShared>, arg: &Value) -> Reply {
    let url = text(arg, "url").ok_or("The url must be a string")?;
    let parsed = reqwest::Url::parse(&url).map_err(|error| format!("Invalid URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("Unsupported URL scheme \"{}\"", parsed.scheme()));
    }
    let method = text(arg, "method")
        .unwrap_or_else(|| "GET".to_owned())
        .to_uppercase();
    let mut headers = BTreeMap::new();
    if let Some(map) = arg.get("headers").and_then(Value::as_object) {
        for (name, value) in map {
            let value = value.as_str().ok_or("Header values must be strings")?;
            headers.insert(name.to_lowercase(), value.to_owned());
        }
    }
    let body = Bytes::from(text(arg, "body").unwrap_or_default().into_bytes());
    let encoding = encoding_of(arg)?;
    let config = shared
        .environment()
        .http_config()
        .map_err(|error| error.message)?;
    let fetch =
        ReqwestFetch::with_config_without_redirects(&config).map_err(|error| error.message)?;
    let mut request = HttpRequest {
        method,
        url,
        headers,
        body: Value::Null,
        body_bytes: Some(body),
    };
    let limit = http_timeout(arg);
    let work = async {
        let mut response = fetch.fetch(&request).await.map_err(|error| error.message)?;
        for _ in 0..MAX_REDIRECTS {
            let Some(next) = follow_redirect(&request, &response) else {
                break;
            };
            request = next;
            response = fetch.fetch(&request).await.map_err(|error| error.message)?;
        }
        if follow_redirect(&request, &response).is_some() {
            return Err("Too many redirects".to_owned());
        }
        let mut bytes = Vec::new();
        if let Some(mut stream) = response.body {
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk.map_err(|error| error.message)?);
                if bytes.len() > HTTP_BODY_LIMIT {
                    return Err(format!(
                        "The response is larger than the {} MiB limit",
                        HTTP_BODY_LIMIT / (1024 * 1024)
                    ));
                }
            }
        }
        let status = response.info.status;
        Ok(json!({
            "status": status,
            "ok": (200..300).contains(&status),
            "headers": response.info.headers,
            "body": match encoding {
                "base64" => base64::engine::general_purpose::STANDARD.encode(&bytes),
                _ => String::from_utf8_lossy(&bytes).into_owned(),
            },
        }))
    };
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| format!("The request timed out after {} ms", limit.as_millis()))?
}

const MAX_REDIRECTS: usize = 10;
const CROSS_ORIGIN_HEADERS: [&str; 4] = ["accept", "accept-language", "content-type", "user-agent"];

fn follow_redirect(request: &HttpRequest, response: &HttpResponse) -> Option<HttpRequest> {
    let from = reqwest::Url::parse(&request.url).ok()?;
    let (status, to) = redirect_target(&from, response)?;
    Some(redirected_request(
        request,
        status,
        &from,
        &to,
        CrossOriginHeaders::KeepOnly(&CROSS_ORIGIN_HEADERS),
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_http_timeout_defaults_to_thirty_seconds_and_cannot_be_raised() {
        assert_eq!(http_timeout(&json!({})), Duration::from_secs(30));
        assert_eq!(
            http_timeout(&json!({ "timeout": 500 })),
            Duration::from_millis(500)
        );
        assert_eq!(
            http_timeout(&json!({ "timeout": 600_000 })),
            Duration::from_secs(30)
        );
        assert_eq!(
            http_timeout(&json!({ "timeout": 0 })),
            Duration::from_secs(30)
        );
    }
}
