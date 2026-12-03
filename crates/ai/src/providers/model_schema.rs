pub use crate::types::{
    CacheRetention, InputModality as ModelInputModality, ModelCost, ModelCostRates, ModelCostTier,
    ModelImageInputLimits, ModelImageResizeOptions, ModelInputLimits, ModelPromptCache,
    ThinkingLevel,
};

pub const THINKING_LEVELS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];
pub const MODEL_THINKING_LEVELS: [&str; 7] =
    ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const MODEL_INPUT_MODALITIES: [&str; 2] = ["text", "image"];
pub const CACHE_RETENTIONS: [&str; 3] = ["none", "short", "long"];
pub const MODEL_PROMPT_CACHE_RETENTIONS: [&str; 2] = ["short", "long"];
