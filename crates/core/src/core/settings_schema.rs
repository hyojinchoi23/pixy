use serde_json::{Map, Value};

pub type Settings = Map<String, Value>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TuiMode {
    #[default]
    Fullscreen,
    Regular,
}

impl TuiMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "fullscreen" => Some(Self::Fullscreen),
            "regular" => Some(Self::Regular),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fullscreen => "fullscreen",
            Self::Regular => "regular",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelScrollLines {
    Auto,
    Lines(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionSettings {
    pub enabled: bool,
    pub reserve_tokens: u64,
    pub keep_recent_tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BranchSummarySettings {
    pub reserve_tokens: f64,
    pub skip_prompt: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetrySettings {
    pub enabled: bool,
    pub max_retries: f64,
    pub base_delay_ms: f64,
    pub max_agent_delay_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProviderRetrySettings {
    pub timeout_ms: Option<f64>,
    pub max_retries: Option<f64>,
    pub max_retry_delay_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuietStartup {
    Off,
    On,
    Header,
}
