use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use bytes::Bytes;
use pixy_ai::utils::http::{Fetch, HttpRequest};
use regex::Regex;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::client::{FetchSource, LlamaFailure, LlamaResult, REQUEST_TIMEOUT, read_json, within};

const DEFAULT_HUGGING_FACE_URL: &str = "https://huggingface.co";
const QUANTIZATION_PATTERN: &str = r"(?i)(?:^|[-_.])((?:UD-)?(?:IQ\d(?:_[A-Z0-9]+)+|Q\d(?:_[A-Z0-9]+)+|BF16|F16|F32|MXFP\d(?:_[A-Z0-9]+)*))$";
const SHARD_SUFFIX_PATTERN: &str = r"-\d{5}-of-\d{5}$";

#[derive(Clone, Debug, PartialEq)]
pub struct HuggingFaceModel {
    pub id: String,
    pub downloads: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HuggingFaceQuantization {
    pub name: String,
    pub size: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HuggingFaceGate {
    Auto,
    Manual,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HuggingFaceModelDetails {
    pub id: String,
    pub gated: Option<HuggingFaceGate>,
    pub quantizations: Vec<HuggingFaceQuantization>,
}

fn payload_error(payload: &Option<Value>, fallback: String) -> LlamaFailure {
    payload
        .as_ref()
        .and_then(|payload| payload.get("error"))
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty())
        .map_or_else(
            || LlamaFailure::Other(fallback),
            |message| LlamaFailure::External(message.to_owned()),
        )
}

fn parse_rate_limit_delay(value: Option<&str>) -> Option<u64> {
    let value = value?;
    value
        .split(';')
        .find_map(|part| part.strip_prefix("t="))
        .and_then(|digits| {
            let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
}

fn encode_uri_component(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

async fn read_token(path: &Path) -> Option<String> {
    let token = tokio::fs::read_to_string(path).await.ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

pub async fn find_hugging_face_token(
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    home_dir: &Path,
    cwd: &Path,
) -> Option<String> {
    if let Some(token) = env("HF_TOKEN")
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
    {
        return Some(token);
    }
    let candidates: Vec<PathBuf> = [
        env("HF_TOKEN_PATH")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        env("HF_HOME")
            .filter(|path| !path.is_empty())
            .map(|home| PathBuf::from(home).join("token")),
        env("XDG_CACHE_HOME")
            .filter(|path| !path.is_empty())
            .map(|cache| PathBuf::from(cache).join("huggingface").join("token")),
        Some(home_dir.join(".cache").join("huggingface").join("token")),
    ]
    .into_iter()
    .flatten()
    .map(|path| cwd.join(path))
    .collect();
    let mut seen = BTreeSet::new();
    for path in candidates {
        if !seen.insert(path.clone()) {
            continue;
        }
        if let Some(token) = read_token(&path).await {
            return Some(token);
        }
    }
    None
}

#[derive(Clone)]
pub struct HuggingFaceClient {
    token: Option<String>,
    base_url: String,
    fetch: FetchSource,
}

impl HuggingFaceClient {
    pub fn new(token: Option<String>, base_url: Option<&str>, fetch: FetchSource) -> Self {
        Self {
            token,
            base_url: base_url
                .unwrap_or(DEFAULT_HUGGING_FACE_URL)
                .trim_end_matches('/')
                .to_owned(),
            fetch,
        }
    }

    pub fn from_fetch(token: Option<String>, fetch: Arc<dyn Fetch>) -> Self {
        Self::new(token, None, FetchSource::new(Some(fetch)))
    }

    async fn request(
        &self,
        path: &str,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<Option<Value>> {
        let mut headers = std::collections::BTreeMap::new();
        if let Some(token) = &self.token {
            headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
        }
        let fetch = self.fetch.get()?;
        let request = HttpRequest {
            method: "GET".to_owned(),
            url: format!("{}{path}", self.base_url),
            headers,
            body: Value::Null,
            body_bytes: Some(Bytes::new()),
        };
        within(signal, Some(REQUEST_TIMEOUT), async {
            let response = fetch
                .fetch(&request)
                .await
                .map_err(LlamaFailure::Transport)?;
            let status = response.info.status;
            let rate_limit = response.info.headers.clone();
            let payload = read_json(response.body).await;
            if !(200..300).contains(&status) {
                let fallback = format!("Hugging Face returned HTTP {status}");
                if status == 429 {
                    let retry_after = rate_limit
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
                        .and_then(|(_, value)| value.parse::<f64>().ok())
                        .filter(|delay| *delay != 0.0 && delay.is_finite())
                        .map(|delay| delay as u64);
                    let delay = retry_after.or_else(|| {
                        parse_rate_limit_delay(
                            rate_limit
                                .iter()
                                .find(|(name, _)| name.eq_ignore_ascii_case("ratelimit"))
                                .map(|(_, value)| value.as_str()),
                        )
                    });
                    return Err(LlamaFailure::Other(
                        match delay.filter(|delay| *delay != 0) {
                            Some(delay) => {
                                format!("Hugging Face rate limit reached; retry in {delay}s")
                            }
                            None => "Hugging Face rate limit reached".to_owned(),
                        },
                    ));
                }
                return Err(payload_error(&payload, fallback));
            }
            Ok(payload)
        })
        .await
    }

    pub async fn search(
        &self,
        query: &str,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<Vec<HuggingFaceModel>> {
        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("search", query)
            .append_pair("filter", "gguf")
            .append_pair("sort", "downloads")
            .append_pair("direction", "-1")
            .append_pair("limit", "20")
            .finish();
        let payload = self
            .request(&format!("/api/models?{params}"), signal)
            .await?;
        let Some(Value::Array(models)) = payload else {
            return Err(LlamaFailure::Other(
                "Hugging Face returned invalid search results".to_owned(),
            ));
        };
        Ok(models
            .iter()
            .filter_map(|value| {
                let id = value.get("id")?.as_str()?;
                Some(HuggingFaceModel {
                    id: id.to_owned(),
                    downloads: value
                        .get("downloads")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                })
            })
            .collect())
    }

    pub async fn details(
        &self,
        id: &str,
        signal: Option<&CancellationToken>,
    ) -> LlamaResult<HuggingFaceModelDetails> {
        let encoded: Vec<String> = id.split('/').map(encode_uri_component).collect();
        let payload = self
            .request(
                &format!("/api/models/{}?blobs=true", encoded.join("/")),
                signal,
            )
            .await?;
        let Some(model @ Value::Object(_)) = payload else {
            return Err(LlamaFailure::Other(
                "Hugging Face returned invalid model details".to_owned(),
            ));
        };
        let quantization_pattern =
            Regex::new(QUANTIZATION_PATTERN).map_err(|error| error.to_string())?;
        let shard_pattern = Regex::new(SHARD_SUFFIX_PATTERN).map_err(|error| error.to_string())?;
        let mut sizes: Vec<(String, f64, bool)> = Vec::new();
        if let Some(siblings) = model.get("siblings").and_then(Value::as_array) {
            for file in siblings {
                let Some(name) = file.get("rfilename").and_then(Value::as_str) else {
                    continue;
                };
                if !name.to_lowercase().ends_with(".gguf") {
                    continue;
                }
                let filename = name.rsplit('/').next().unwrap_or(name);
                if filename.to_lowercase().starts_with("mmproj") {
                    continue;
                }
                let stem = &filename[..filename.len() - 5];
                let stem = shard_pattern.replace(stem, "");
                let Some(quantization) = quantization_pattern
                    .captures(&stem)
                    .and_then(|captures| captures.get(1))
                    .map(|found| found.as_str().to_uppercase())
                else {
                    continue;
                };
                let position = sizes.iter().position(|entry| entry.0 == quantization);
                let index = position.unwrap_or_else(|| {
                    sizes.push((quantization, 0.0, true));
                    sizes.len() - 1
                });
                let entry = &mut sizes[index];
                match file.get("size").and_then(Value::as_f64) {
                    Some(size) => entry.1 += size,
                    None => entry.2 = false,
                }
            }
        }
        let mut quantizations: Vec<HuggingFaceQuantization> = sizes
            .into_iter()
            .map(|(name, total, complete)| HuggingFaceQuantization {
                name,
                size: complete.then_some(total),
            })
            .collect();
        quantizations.sort_by(|left, right| {
            if left.name == "Q4_K_M" {
                return std::cmp::Ordering::Less;
            }
            if right.name == "Q4_K_M" {
                return std::cmp::Ordering::Greater;
            }
            let left_size = left.size.unwrap_or(9_007_199_254_740_991.0);
            let right_size = right.size.unwrap_or(9_007_199_254_740_991.0);
            left_size
                .partial_cmp(&right_size)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(HuggingFaceModelDetails {
            id: model
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_owned(),
            gated: match model.get("gated").and_then(Value::as_str) {
                Some("auto") => Some(HuggingFaceGate::Auto),
                Some("manual") => Some(HuggingFaceGate::Manual),
                _ => None,
            },
            quantizations,
        })
    }
}
