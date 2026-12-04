use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use parking_lot::Mutex;
use pixy_ai::{
    types::StreamError,
    utils::http::{Fetch, HttpBody, HttpConfig, HttpRequest, ReqwestFetch},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub type LlamaResult<T> = Result<T, LlamaFailure>;
pub type ProgressCallback = Arc<dyn Fn(LlamaProgress) + Send + Sync>;

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub const TIMEOUT_MESSAGE: &str = "The operation was aborted due to timeout";
pub const CANCELLED_MESSAGE: &str = "Cancelled";

#[derive(Debug, thiserror::Error)]
pub enum LlamaFailure {
    #[error("Could not reach llama.cpp server at {server_url}: {}", .source.connection_detail())]
    Connection {
        server_url: String,
        source: StreamError,
    },
    #[error("{TIMEOUT_MESSAGE}")]
    Timeout,
    #[error("{CANCELLED_MESSAGE}")]
    Cancelled,
    #[error("{0}")]
    Transport(#[source] StreamError),
    #[error("{0}")]
    External(String),
    #[error("{0}")]
    Other(String),
}

impl LlamaFailure {
    pub(super) fn uses_connection_recovery(&self) -> bool {
        match self {
            Self::Timeout => true,
            Self::Connection { server_url, source } => {
                external_connection_error(server_url)
                    || external_connection_error(source.connection_detail())
            }
            Self::Transport(source) => external_connection_error(source.connection_detail()),
            Self::External(message) => external_connection_error(message),
            Self::Cancelled | Self::Other(_) => false,
        }
    }
}

impl From<String> for LlamaFailure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<LlamaFailure> for String {
    fn from(failure: LlamaFailure) -> Self {
        failure.to_string()
    }
}

fn external_connection_error(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("fetch failed") || message.contains("timeout") || message.contains("network")
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LlamaModelStatus {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Value>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LlamaArchitecture {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_modalities: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LlamaModelMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_ctx: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_ctx_train: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ftype: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LlamaModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    pub status: LlamaModelStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<LlamaArchitecture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<LlamaModelMeta>,
}

impl LlamaModelInfo {
    pub fn new(id: &str, status: &str) -> Self {
        Self {
            id: id.to_owned(),
            status: LlamaModelStatus {
                value: status.to_owned(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlamaServerProps {
    pub models_autoload: Option<bool>,
    pub chat_template: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LlamaModelEvent {
    pub model: String,
    pub event: String,
    pub data: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlamaProgress {
    pub message: String,
    pub ratio: Option<f64>,
    pub detail: Option<String>,
}

impl LlamaProgress {
    pub fn message(message: &str) -> Self {
        Self {
            message: message.to_owned(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerSentEvent {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Default)]
pub struct SseDecoder {
    bytes: Vec<u8>,
    pending_line: String,
    skip_leading_lf: bool,
    event: Option<String>,
    data: Vec<String>,
}

impl SseDecoder {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<ServerSentEvent> {
        self.bytes.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.bytes) {
            Ok(text) => text.len(),
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => self.bytes.len(),
        };
        let text = String::from_utf8_lossy(&self.bytes[..valid]).into_owned();
        self.bytes.drain(..valid);
        self.decode_text(&text)
    }

    pub fn end(&mut self) -> Vec<ServerSentEvent> {
        let rest = String::from_utf8_lossy(&std::mem::take(&mut self.bytes)).into_owned();
        let mut events = self.decode_text(&rest);
        if !self.pending_line.is_empty() {
            let line = std::mem::take(&mut self.pending_line);
            self.decode_line(&line);
        }
        self.skip_leading_lf = false;
        events.extend(self.flush());
        events
    }

    fn decode_text(&mut self, text: &str) -> Vec<ServerSentEvent> {
        let mut events = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut start = usize::from(self.skip_leading_lf && chars.first() == Some(&'\n'));
        if !chars.is_empty() {
            self.skip_leading_lf = false;
        }
        let mut index = start;
        while index < chars.len() {
            let ch = chars[index];
            if ch != '\r' && ch != '\n' {
                index += 1;
                continue;
            }
            let line = format!(
                "{}{}",
                self.pending_line,
                chars[start..index].iter().collect::<String>()
            );
            if let Some(event) = self.decode_line(&line) {
                events.push(event);
            }
            self.pending_line.clear();
            if ch == '\r' {
                if index + 1 == chars.len() {
                    self.skip_leading_lf = true;
                } else if chars[index + 1] == '\n' {
                    index += 1;
                }
            }
            start = index + 1;
            index += 1;
        }
        if start < chars.len() {
            self.pending_line
                .push_str(&chars[start..].iter().collect::<String>());
        }
        events
    }

    fn decode_line(&mut self, line: &str) -> Option<ServerSentEvent> {
        if line.is_empty() {
            return self.flush();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.find(':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line, ""),
        };
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => {
                self.event = Some(value.to_owned());
            }
            "data" => {
                self.data.push(value.to_owned());
            }
            _ => {}
        }
        None
    }

    fn flush(&mut self) -> Option<ServerSentEvent> {
        let event = self.event.take().filter(|event| !event.is_empty());
        if event.is_none() && self.data.is_empty() {
            return None;
        }
        Some(ServerSentEvent {
            event,
            data: std::mem::take(&mut self.data).join("\n"),
        })
    }
}

fn response_failure(payload: &Option<Value>, fallback: impl FnOnce() -> String) -> LlamaFailure {
    payload
        .as_ref()
        .and_then(|payload| payload.get("error"))
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
        .map_or_else(
            || LlamaFailure::Other(fallback()),
            |message| LlamaFailure::External(message.to_owned()),
        )
}

fn is_model_info(value: &Value) -> bool {
    value.get("id").is_some_and(Value::is_string)
        && value
            .get("status")
            .and_then(|status| status.get("value"))
            .is_some_and(Value::is_string)
}

fn parse_load_progress(data: &Value) -> Option<LlamaProgress> {
    let progress = data.get("progress")?.as_object()?;
    let stage = progress
        .get("current")
        .and_then(Value::as_str)
        .or_else(|| progress.get("stage").and_then(Value::as_str));
    let stages: Vec<&str> = progress
        .get("stages")
        .and_then(Value::as_array)
        .map(|stages| stages.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let stage_ratio = progress
        .get("value")
        .and_then(Value::as_f64)
        .map(|value| value.clamp(0.0, 1.0));
    let mut ratio = stage_ratio;
    if let Some(stage) = stage.filter(|_| !stages.is_empty())
        && let Some(index) = stages.iter().position(|entry| *entry == stage)
    {
        ratio = Some((index as f64 + stage_ratio.unwrap_or(0.0)) / stages.len() as f64);
    }
    Some(LlamaProgress {
        message: stage.map_or_else(
            || "Loading model".to_owned(),
            |stage| format!("Loading {}", stage.replace('_', " ")),
        ),
        ratio,
        detail: None,
    })
}

pub fn parse_download_progress(data: &Value) -> Option<LlamaProgress> {
    let object = data.as_object()?;
    let files = match object.get("progress") {
        Some(Value::Object(nested)) => nested,
        _ => object,
    };
    let mut done = 0.0;
    let mut total = 0.0;
    for value in files.values() {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let (Some(entry_done), Some(entry_total)) = (
            entry.get("done").and_then(Value::as_f64),
            entry.get("total").and_then(Value::as_f64),
        ) else {
            continue;
        };
        done += entry_done;
        total += entry_total;
    }
    if total <= 0.0 {
        return None;
    }
    Some(LlamaProgress {
        message: "Downloading model".to_owned(),
        ratio: Some(done / total),
        detail: Some(format!("{} / {}", format_bytes(done), format_bytes(total))),
    })
}

pub fn to_fixed(value: f64, digits: i32) -> String {
    let scale = 10f64.powi(digits);
    let scaled = value * scale;
    if value >= 0.0 && scaled - scaled.floor() == 0.5 {
        return format!("{:.*}", digits as usize, (scaled.floor() + 1.0) / scale);
    }
    format!("{:.*}", digits as usize, value)
}

pub fn format_bytes(bytes: f64) -> String {
    if bytes < 1024.0 {
        return format!("{} B", js_number(bytes));
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes / 1024.0;
    let mut unit = units[0];
    let mut index = 1;
    while index < units.len() && value >= 1024.0 {
        value /= 1024.0;
        unit = units[index];
        index += 1;
    }
    let text = if value >= 10.0 {
        to_fixed(value, 1)
    } else {
        to_fixed(value, 2)
    };
    format!("{text} {unit}")
}

fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

pub fn normalize_llama_server_url(value: &str) -> LlamaResult<String> {
    let trimmed = value.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    let mut url = url::Url::parse(trimmed).map_err(|_| "Invalid URL".to_owned())?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(LlamaFailure::Other(
            "Server URL must use http or https".to_owned(),
        ));
    }
    url.set_fragment(None);
    url.set_query(None);
    let path = url.path().trim_end_matches('/').to_owned();
    let path = path.strip_suffix("/v1").unwrap_or(&path).to_owned();
    url.set_path(if path.is_empty() { "/" } else { &path });
    Ok(url.to_string().trim_end_matches('/').to_owned())
}

pub fn llama_inference_url(server_url: &str) -> LlamaResult<String> {
    Ok(format!("{}/v1", normalize_llama_server_url(server_url)?))
}

pub type LlamaHttp = Result<HttpConfig, StreamError>;

pub fn default_fetch(http: &LlamaHttp) -> LlamaResult<Arc<dyn Fetch>> {
    http.clone()
        .and_then(|config| ReqwestFetch::with_config(&config))
        .map(|fetch| Arc::new(fetch) as Arc<dyn Fetch>)
        .map_err(LlamaFailure::Transport)
}

#[derive(Clone)]
pub struct FetchSource {
    configured: Option<Arc<dyn Fetch>>,
    fallback: Arc<OnceLock<Arc<dyn Fetch>>>,
    http: LlamaHttp,
}

impl Default for FetchSource {
    fn default() -> Self {
        Self::new(None)
    }
}

impl FetchSource {
    pub fn new(configured: Option<Arc<dyn Fetch>>) -> Self {
        Self {
            configured,
            fallback: Arc::default(),
            http: Ok(HttpConfig::default()),
        }
    }

    pub fn with_http(mut self, http: LlamaHttp) -> Self {
        self.http = http;
        self
    }

    pub fn get(&self) -> LlamaResult<Arc<dyn Fetch>> {
        if let Some(fetch) = &self.configured {
            return Ok(fetch.clone());
        }
        if let Some(fetch) = self.fallback.get() {
            return Ok(fetch.clone());
        }
        let fetch = default_fetch(&self.http)?;
        Ok(self.fallback.get_or_init(|| fetch).clone())
    }
}

pub(super) struct RawResponse {
    pub status: u16,
    pub body: Option<HttpBody>,
}

impl RawResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

pub(super) async fn read_json(body: Option<HttpBody>) -> Option<Value> {
    let mut body = body?;
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.ok()?);
    }
    serde_json::from_slice(&bytes).ok()
}

pub(super) async fn within<T>(
    signal: Option<&CancellationToken>,
    timeout: Option<Duration>,
    work: impl std::future::Future<Output = LlamaResult<T>>,
) -> LlamaResult<T> {
    let limited = async {
        match timeout {
            Some(limit) => tokio::time::timeout(limit, work)
                .await
                .unwrap_or(Err(LlamaFailure::Timeout)),
            None => work.await,
        }
    };
    match signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => Err(LlamaFailure::Cancelled),
            result = limited => result,
        },
        None => limited.await,
    }
}

pub async fn sleep(duration: Duration, signal: Option<&CancellationToken>) -> LlamaResult<()> {
    within(signal, None, async {
        tokio::time::sleep(duration).await;
        Ok(())
    })
    .await
}

#[derive(Clone)]
pub struct LlamaClient {
    server_url: String,
    api_key: Option<String>,
    fetch: FetchSource,
}

impl LlamaClient {
    pub fn new(server_url: &str, api_key: Option<String>, fetch: FetchSource) -> LlamaResult<Self> {
        Ok(Self {
            server_url: normalize_llama_server_url(server_url)?,
            api_key: api_key.filter(|key| !key.is_empty()),
            fetch,
        })
    }

    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    async fn fetch_server(
        &self,
        path: &str,
        method: &str,
        headers: BTreeMap<String, String>,
        body: Option<Value>,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<RawResponse> {
        let fetch = self.fetch.get()?;
        let request = HttpRequest {
            method: method.to_owned(),
            url: format!("{}{path}", self.server_url),
            headers,
            body_bytes: Some(
                body.as_ref()
                    .map_or_else(Bytes::new, |body| Bytes::from(body.to_string())),
            ),
            body: body.unwrap_or(Value::Null),
        };
        let outcome = fetch.fetch(&request).await;
        match outcome {
            Ok(response) => Ok(RawResponse {
                status: response.info.status,
                body: response.body,
            }),
            Err(error) => {
                if signal.is_some_and(CancellationToken::is_cancelled) {
                    return Err(LlamaFailure::Cancelled);
                }
                Err(LlamaFailure::Connection {
                    server_url: self.server_url.clone(),
                    source: error,
                })
            }
        }
    }

    fn auth_headers(&self) -> BTreeMap<String, String> {
        let mut headers = BTreeMap::new();
        if let Some(key) = &self.api_key {
            headers.insert("Authorization".to_owned(), format!("Bearer {key}"));
        }
        headers
    }

    async fn request(
        &self,
        path: &str,
        method: &str,
        body: Option<Value>,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<Option<Value>> {
        let mut headers = self.auth_headers();
        if body.is_some() {
            headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        }
        within(signal, Some(REQUEST_TIMEOUT), async {
            let response = self
                .fetch_server(path, method, headers, body, signal)
                .await?;
            let ok = response.ok();
            let status = response.status;
            let payload = read_json(response.body).await;
            if !ok {
                return Err(response_failure(&payload, || {
                    format!("llama.cpp returned HTTP {status}")
                }));
            }
            Ok(payload)
        })
        .await
    }

    pub async fn list(
        &self,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<Vec<LlamaModelInfo>> {
        self.list_with(false, signal).await
    }

    pub async fn list_reload(
        &self,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<Vec<LlamaModelInfo>> {
        self.list_with(true, signal).await
    }

    async fn list_with(
        &self,
        reload: bool,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<Vec<LlamaModelInfo>> {
        let path = if reload {
            "/models?reload=1"
        } else {
            "/models"
        };
        let payload = self.request(path, "GET", None, signal).await?;
        let Some(data) = payload
            .as_ref()
            .and_then(|payload| payload.get("data"))
            .and_then(Value::as_array)
        else {
            return Err(LlamaFailure::Other(
                "llama.cpp returned an invalid model catalog".to_owned(),
            ));
        };
        if !data.iter().all(is_model_info) {
            return Err(LlamaFailure::Other(
                "Server is not running in llama.cpp router mode".to_owned(),
            ));
        }
        data.iter()
            .map(|value| {
                serde_json::from_value(value.clone()).map_err(|_| {
                    LlamaFailure::Other("Server is not running in llama.cpp router mode".to_owned())
                })
            })
            .collect()
    }

    pub async fn props(
        &self,
        model: Option<&str>,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<LlamaServerProps> {
        let query = model.map_or_else(String::new, |model| {
            let encoded = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("model", model)
                .append_pair("autoload", "false")
                .finish();
            format!("?{encoded}")
        });
        let payload = self
            .request(&format!("/props{query}"), "GET", None, signal)
            .await?;
        let Some(Value::Object(payload)) = payload else {
            return Ok(LlamaServerProps::default());
        };
        Ok(LlamaServerProps {
            models_autoload: payload.get("models_autoload").and_then(Value::as_bool),
            chat_template: payload
                .get("chat_template")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    pub async fn load(&self, model: &str, signal: Option<&CancellationToken>) -> LlamaResult<()> {
        self.request(
            "/models/load",
            "POST",
            Some(json!({ "model": model })),
            signal,
        )
        .await
        .map(|_| ())
    }

    pub async fn unload(&self, model: &str, signal: Option<&CancellationToken>) -> LlamaResult<()> {
        self.request(
            "/models/unload",
            "POST",
            Some(json!({ "model": model })),
            signal,
        )
        .await
        .map(|_| ())
    }

    pub async fn unload_and_wait(
        &self,
        model: &str,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<()> {
        self.unload(model, signal).await?;
        loop {
            let models = self.list(signal).await?;
            let entry = models.iter().find(|candidate| candidate.id == model);
            if entry.is_none_or(|entry| entry.status.value == "unloaded") {
                return Ok(());
            }
            sleep(Duration::from_millis(100), signal).await?;
        }
    }

    pub async fn download(
        &self,
        model: &str,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<()> {
        self.request("/models", "POST", Some(json!({ "model": model })), signal)
            .await
            .map(|_| ())
    }

    pub async fn watch(
        &self,
        on_event: impl Fn(LlamaModelEvent) + Send,
        signal: &CancellationToken,
    ) -> LlamaResult<()> {
        let response = within(Some(signal), None, async {
            self.fetch_server(
                "/models/sse",
                "GET",
                self.auth_headers(),
                None,
                Some(signal),
            )
            .await
        })
        .await?;
        let status = response.status;
        let ok = response.ok();
        let Some(mut body) = response.body.filter(|_| ok) else {
            return Err(LlamaFailure::Other(format!(
                "llama.cpp SSE returned HTTP {status}"
            )));
        };
        let mut decoder = SseDecoder::default();
        loop {
            let chunk = within(Some(signal), None, async {
                body.next()
                    .await
                    .transpose()
                    .map_err(LlamaFailure::Transport)
            })
            .await?;
            let events = match chunk {
                Some(chunk) => decoder.push(&chunk),
                None => {
                    for event in decoder.end() {
                        dispatch_event(&event, &on_event);
                    }
                    return Ok(());
                }
            };
            for event in events {
                dispatch_event(&event, &on_event);
            }
        }
    }

    pub async fn load_and_wait(
        &self,
        model: &str,
        on_progress: ProgressCallback,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<LlamaModelInfo> {
        #[derive(Default)]
        struct Seen {
            loaded: bool,
            error: Option<String>,
        }
        let watcher = signal.map_or_else(CancellationToken::new, CancellationToken::child_token);
        let _stop_watching = watcher.clone().drop_guard();
        let seen = Arc::new(Mutex::new(Seen::default()));
        {
            let client = self.clone();
            let watcher = watcher.clone();
            let seen = seen.clone();
            let model = model.to_owned();
            let on_progress = on_progress.clone();
            tokio::spawn(async move {
                let _ = client
                    .watch(
                        |event| {
                            if event.model != model {
                                return;
                            }
                            if event.event != "model_status" && event.event != "status_change" {
                                return;
                            }
                            let status = event
                                .data
                                .as_ref()
                                .and_then(|data| data.get("status"))
                                .and_then(Value::as_str);
                            {
                                let mut seen = seen.lock();
                                if status == Some("loaded") {
                                    seen.loaded = true;
                                }
                                if status == Some("unloaded") {
                                    seen.error = Some("Model failed to load".to_owned());
                                }
                            }
                            if let Some(progress) =
                                event.data.as_ref().and_then(parse_load_progress)
                            {
                                on_progress(progress);
                            }
                        },
                        &watcher,
                    )
                    .await;
            });
        }
        async {
            self.load(model, signal).await?;
            on_progress(LlamaProgress::message("Loading model"));
            loop {
                if signal.is_some_and(CancellationToken::is_cancelled) {
                    return Err(LlamaFailure::Cancelled);
                }
                let models = self.list(signal).await?;
                let entry = models.into_iter().find(|candidate| candidate.id == model);
                if let Some(entry) = entry
                    .as_ref()
                    .filter(|entry| entry.status.value == "loaded")
                {
                    return Ok(entry.clone());
                }
                let (event_loaded, event_error) = {
                    let seen = seen.lock();
                    (seen.loaded, seen.error.clone())
                };
                if event_loaded && entry.is_none() {
                    return Ok(LlamaModelInfo::new(model, "loaded"));
                }
                if entry.as_ref().and_then(|entry| entry.status.failed) == Some(true)
                    || event_error.is_some()
                {
                    return Err(LlamaFailure::Other(
                        match entry.as_ref().and_then(|entry| entry.status.exit_code) {
                            Some(code) => format!("Model exited with code {code}"),
                            None => {
                                event_error.unwrap_or_else(|| "Model failed to load".to_owned())
                            }
                        },
                    ));
                }
                sleep(Duration::from_millis(250), signal).await?;
            }
        }
        .await
    }

    pub async fn download_and_wait(
        &self,
        model: &str,
        on_progress: ProgressCallback,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<Vec<LlamaModelInfo>> {
        #[derive(Default)]
        struct Seen {
            finished: bool,
            failure: Option<LlamaFailure>,
            downloading: bool,
        }
        let watcher = signal.map_or_else(CancellationToken::new, CancellationToken::child_token);
        let _stop_watching = watcher.clone().drop_guard();
        let seen = Arc::new(Mutex::new(Seen::default()));
        {
            let client = self.clone();
            let watcher = watcher.clone();
            let seen = seen.clone();
            let model = model.to_owned();
            let on_progress = on_progress.clone();
            tokio::spawn(async move {
                let _ = client
                    .watch(
                        |event| {
                            if event.model != model {
                                return;
                            }
                            let data = event.data.clone().unwrap_or(Value::Null);
                            match event.event.as_str() {
                                "download_finished" => seen.lock().finished = true,
                                "download_failed" => {
                                    seen.lock().failure =
                                        Some(response_failure(&Some(data), || {
                                            "Download failed".to_owned()
                                        }));
                                }
                                "download_progress" => {
                                    seen.lock().downloading = true;
                                    if let Some(progress) = parse_download_progress(&data) {
                                        on_progress(progress);
                                    }
                                }
                                _ => {}
                            }
                        },
                        &watcher,
                    )
                    .await;
            });
        }
        async {
            self.download(model, signal).await?;
            on_progress(LlamaProgress::message("Downloading model"));
            let mut polls = 0;
            loop {
                if signal.is_some_and(CancellationToken::is_cancelled) {
                    return Err(LlamaFailure::Cancelled);
                }
                if let Some(failure) = seen.lock().failure.take() {
                    return Err(failure);
                }
                let models = self.list(signal).await?;
                polls += 1;
                let entry = models.iter().find(|candidate| candidate.id == model);
                if let Some(entry) = entry.filter(|entry| entry.status.value == "downloading") {
                    seen.lock().downloading = true;
                    if let Some(progress) = entry
                        .status
                        .progress
                        .as_ref()
                        .and_then(parse_download_progress)
                    {
                        on_progress(progress);
                    }
                } else {
                    let (finished, downloading) = {
                        let seen = seen.lock();
                        (seen.finished, seen.downloading)
                    };
                    if finished || (entry.is_some() && (downloading || polls >= 2)) {
                        return self.list_reload(signal).await;
                    }
                }
                sleep(Duration::from_millis(500), signal).await?;
            }
        }
        .await
    }
}

fn dispatch_event(event: &ServerSentEvent, on_event: &impl Fn(LlamaModelEvent)) {
    if event.data.is_empty() {
        return;
    }
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&event.data) else {
        return;
    };
    let (Some(model), Some(name)) = (
        object.get("model").and_then(Value::as_str),
        object.get("event").and_then(Value::as_str),
    ) else {
        return;
    };
    on_event(LlamaModelEvent {
        model: model.to_owned(),
        event: name.to_owned(),
        data: object.get("data").cloned(),
    });
}

pub fn status_args(model: &LlamaModelInfo) -> &[String] {
    model.status.args.as_deref().unwrap_or(&[])
}
