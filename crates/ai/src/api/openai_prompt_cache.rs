use crate::types::{CacheRetention, StreamOptions};

pub(super) fn clamp_openai_prompt_cache_key(key: &str) -> String {
    key.chars().take(64).collect()
}

pub(super) fn cache_retention(options: &StreamOptions) -> CacheRetention {
    options.cache_retention.unwrap_or_else(|| {
        if options
            .env
            .get("PI_CACHE_RETENTION")
            .is_some_and(|value| value == "long")
        {
            CacheRetention::Long
        } else {
            CacheRetention::Short
        }
    })
}
