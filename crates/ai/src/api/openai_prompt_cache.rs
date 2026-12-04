use crate::types::{CacheRetention, StreamOptions};

pub(super) fn clamp_openai_prompt_cache_key(key: &str) -> String {
    key.chars().take(64).collect()
}

pub(super) fn cache_retention(options: &StreamOptions) -> CacheRetention {
    options
        .cache_retention
        .or_else(|| CacheRetention::from_env(&options.env))
        .unwrap_or_default()
}
