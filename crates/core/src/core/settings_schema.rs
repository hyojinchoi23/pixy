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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolMode {
    Codemode,
    Direct,
    #[default]
    Shell,
}

impl ToolMode {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "codemode" => Some(Self::Codemode),
            "direct" => Some(Self::Direct),
            "shell" => Some(Self::Shell),
            _ => None,
        }
    }

    pub(crate) fn from_settings(settings: &Settings) -> Self {
        settings
            .get("toolMode")
            .and_then(Self::parse)
            .unwrap_or(super::settings_defaults::TOOL_MODE)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BashOutputShape {
    #[default]
    Tail,
    HeadTail,
    Middle,
}

impl BashOutputShape {
    pub(crate) fn from_settings(settings: &Value) -> Self {
        match settings.get("outputShape").and_then(Value::as_str) {
            Some("headTail") => Self::HeadTail,
            Some("middle") => Self::Middle,
            _ => Self::Tail,
        }
    }
}

pub(crate) fn bash_commands_note(settings: &Value) -> Option<&str> {
    settings
        .get("commandsNote")
        .and_then(Value::as_str)
        .filter(|note| !note.is_empty())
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
