pub use crate::types::{
    CacheRetention, InputModality as ModelInputModality, ModelCost, ModelCostRates, ModelCostTier,
    ModelImageInputLimits, ModelImageResizeOptions, ModelInputLimits, ModelPromptCache,
    ThinkingLevel,
};

pub const THINKING_LEVELS: [&str; MODEL_THINKING_LEVELS.len() - 1] = {
    let [_, levels @ ..] = MODEL_THINKING_LEVELS;
    levels
};
pub const MODEL_THINKING_LEVELS: [&str; ThinkingLevel::VARIANTS.len()] = ThinkingLevel::WIRE_NAMES;
pub const MODEL_INPUT_MODALITIES: [&str; ModelInputModality::VARIANTS.len()] =
    ModelInputModality::WIRE_NAMES;
pub const CACHE_RETENTIONS: [&str; CacheRetention::VARIANTS.len()] = CacheRetention::WIRE_NAMES;
pub const MODEL_PROMPT_CACHE_RETENTIONS: [&str; CACHE_RETENTIONS.len() - 1] = {
    let [_, retentions @ ..] = CACHE_RETENTIONS;
    retentions
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_schema_enum_lists_keep_their_wire_order() {
        let enums = json!({
            "thinkingLevels": THINKING_LEVELS,
            "modelThinkingLevels": MODEL_THINKING_LEVELS,
            "modelInputModalities": MODEL_INPUT_MODALITIES,
            "cacheRetentions": CACHE_RETENTIONS,
            "modelPromptCacheRetentions": MODEL_PROMPT_CACHE_RETENTIONS,
        });
        assert_eq!(
            enums.to_string(),
            concat!(
                r#"{"thinkingLevels":["minimal","low","medium","high","xhigh","max"],"#,
                r#""modelThinkingLevels":["off","minimal","low","medium","high","xhigh","max"],"#,
                r#""modelInputModalities":["text","image"],"#,
                r#""cacheRetentions":["none","short","long"],"#,
                r#""modelPromptCacheRetentions":["short","long"]}"#,
            )
        );
    }
}
