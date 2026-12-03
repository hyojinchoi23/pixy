use serde_json::Value;

/// Prompt-cache TTL: idle gaps longer than this are worth mentioning as the
/// likely cause of a miss. Anthropic's default cache TTL is 5 minutes.
pub const CACHE_TTL_MS: f64 = 5.0 * 60.0 * 1000.0;

const NOISE_FLOOR_TOKENS: f64 = 1024.0;

/// A counted cache miss on a single assistant message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CacheMiss {
    /// Prompt tokens that were in the previous turn's prompt but not read from cache.
    pub missed_tokens: f64,
    /// Extra dollars paid vs. a full cache hit; 0 when pricing is unknown.
    pub missed_cost: f64,
    /// Milliseconds since the previous request (which last refreshed the cache).
    pub idle_ms: f64,
    /// True when the model changed relative to the previous request.
    pub model_changed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CacheWasteTotals {
    pub missed_tokens: f64,
    pub missed_cost: f64,
    /// Number of counted misses (turns above the noise floor).
    pub miss_count: usize,
}

/// Minimal pricing lookup, satisfied by the model runtime. Cost is $/million tokens.
pub trait ModelPriceSource {
    fn cache_read_cost(&self, provider: &str, model_id: &str) -> Option<f64>;
}

struct PreviousRequest {
    prompt_tokens: f64,
    model_key: String,
    timestamp: f64,
    reported_cache: bool,
}

fn number(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or(0.0)
}

fn model_key(value: &Value) -> String {
    format!(
        "{}/{}",
        value["provider"].as_str().unwrap_or("undefined"),
        value["model"].as_str().unwrap_or("undefined")
    )
}

fn detect_miss(
    prev: Option<&PreviousRequest>,
    message: &Value,
    models: &dyn ModelPriceSource,
) -> Option<CacheMiss> {
    let usage = &message["usage"];
    let (input, cache_read, cache_write) = (
        number(usage, "input"),
        number(usage, "cacheRead"),
        number(usage, "cacheWrite"),
    );
    let prompt_tokens = input + cache_read + cache_write;
    let prev = prev?;
    if prompt_tokens <= 0.0 || (cache_read + cache_write == 0.0 && !prev.reported_cache) {
        return None;
    }

    let missed_tokens = prev.prompt_tokens.min(prompt_tokens) - cache_read;
    if missed_tokens <= NOISE_FLOOR_TOKENS {
        return None;
    }

    let cost = &usage["cost"];
    let paid_tokens = input + cache_write;
    let paid_per_token = if paid_tokens > 0.0 {
        (number(cost, "input") + number(cost, "cacheWrite")) / paid_tokens
    } else {
        0.0
    };
    let read_per_token = if cache_read > 0.0 {
        number(cost, "cacheRead") / cache_read
    } else {
        models
            .cache_read_cost(
                message["provider"].as_str().unwrap_or_default(),
                message["model"].as_str().unwrap_or_default(),
            )
            .unwrap_or(0.0)
            / 1_000_000.0
    };

    Some(CacheMiss {
        missed_tokens,
        missed_cost: missed_tokens * (paid_per_token - read_per_token).max(0.0),
        idle_ms: (number(message, "timestamp") - prev.timestamp).max(0.0),
        model_changed: model_key(message) != prev.model_key,
    })
}

fn as_previous_request(message: &Value, reported_cache: bool) -> Option<PreviousRequest> {
    let usage = &message["usage"];
    let (input, cache_read, cache_write) = (
        number(usage, "input"),
        number(usage, "cacheRead"),
        number(usage, "cacheWrite"),
    );
    let prompt_tokens = input + cache_read + cache_write;
    if prompt_tokens <= 0.0 {
        return None;
    }
    Some(PreviousRequest {
        prompt_tokens,
        model_key: model_key(message),
        timestamp: number(message, "timestamp"),
        reported_cache: reported_cache || cache_read + cache_write > 0.0,
    })
}

struct Scan {
    prev: Option<PreviousRequest>,
    totals: CacheWasteTotals,
    misses: Vec<(usize, CacheMiss)>,
}

fn scan(entries: &[Value], models: &dyn ModelPriceSource) -> Scan {
    let mut prev: Option<PreviousRequest> = None;
    let mut totals = CacheWasteTotals::default();
    let mut misses = Vec::new();

    for (index, entry) in entries.iter().enumerate() {
        match entry["type"].as_str() {
            Some("compaction" | "branch_summary") => {
                prev = None;
            }
            Some("usage") if entry["kind"] == "cache_warm" => {
                let usage = &entry["usage"];
                let prompt_tokens = number(usage, "input")
                    + number(usage, "cacheRead")
                    + number(usage, "cacheWrite");
                if prompt_tokens > 0.0 {
                    prev = Some(PreviousRequest {
                        prompt_tokens,
                        model_key: model_key(entry),
                        timestamp: entry["timestamp"]
                            .as_str()
                            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                            .map_or(f64::NAN, |date| date.timestamp_millis() as f64),
                        reported_cache: true,
                    });
                }
            }
            Some("message") if entry["message"]["role"] == "assistant" => {
                let message = &entry["message"];
                if let Some(miss) = detect_miss(prev.as_ref(), message, models) {
                    totals.missed_tokens += miss.missed_tokens;
                    totals.missed_cost += miss.missed_cost;
                    totals.miss_count += 1;
                    misses.push((index, miss));
                }
                let reported = prev.as_ref().is_some_and(|prev| prev.reported_cache);
                prev = as_previous_request(message, reported).or(prev);
            }
            _ => {}
        }
    }
    Scan {
        prev,
        totals,
        misses,
    }
}

/// Cumulative cache waste across a session: prompt tokens that should have been
/// cache reads (they were in the previous turn's prompt) but were re-billed.
pub fn compute_cache_waste(entries: &[Value], models: &dyn ModelPriceSource) -> CacheWasteTotals {
    scan(entries, models).totals
}

/// All counted cache misses across a session, keyed by the index of the entry
/// holding the assistant message that paid for them.
pub fn collect_cache_misses(
    entries: &[Value],
    models: &dyn ModelPriceSource,
) -> Vec<(usize, CacheMiss)> {
    scan(entries, models).misses
}

/// Detects a cache miss on a just-completed assistant message.
/// `entries` must not yet contain `message` (message_end fires before persistence).
pub fn detect_cache_miss(
    entries: &[Value],
    message: &Value,
    models: &dyn ModelPriceSource,
) -> Option<CacheMiss> {
    detect_miss(scan(entries, models).prev.as_ref(), message, models)
}
