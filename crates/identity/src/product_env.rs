use std::borrow::Cow;

use crate::{APP_ENVIRONMENT_PREFIX, CLI_AI_AGENT_VALUE, CLI_CODING_AGENT_VALUE, EnvKey};

const CURRENT_ENV_PREFIX: &str = "PI";

/// The single spelling used by the current product during the name transition.
pub fn current_env_name(key: EnvKey) -> Cow<'static, str> {
    let name = key.name();
    match key {
        EnvKey::CodingAgentDir
        | EnvKey::CodingAgentSessionDir
        | EnvKey::PackageDir
        | EnvKey::Offline
        | EnvKey::SelfUpdateCommand
        | EnvKey::SkipVersionCheck
        | EnvKey::StartupBenchmark
        | EnvKey::Timing
        | EnvKey::Experimental
        | EnvKey::RadiusGateway
        | EnvKey::CodemodeMaxWorkers
        | EnvKey::ClearOnShrink
        | EnvKey::HardwareCursor
        | EnvKey::CodingAgent
        | EnvKey::SessionId
        | EnvKey::SessionFile
        | EnvKey::Provider
        | EnvKey::Model
        | EnvKey::ReasoningLevel
        | EnvKey::BashCommand
        | EnvKey::ClipboardOsc52
        | EnvKey::ProgramStatus
        | EnvKey::TuiEscTimeout
        | EnvKey::TuiWriteLog
        | EnvKey::Hyperlinks
        | EnvKey::ImageProtocol
        | EnvKey::TrueColor
        | EnvKey::TuiDebug
        | EnvKey::TuiDebugRedraw
        | EnvKey::CacheRetention
        | EnvKey::OauthCallbackHost => Cow::Borrowed(name),
        _ => match name.strip_prefix(APP_ENVIRONMENT_PREFIX) {
            Some(suffix) => Cow::Owned(format!("{CURRENT_ENV_PREFIX}{suffix}")),
            None => Cow::Borrowed(name),
        },
    }
}

/// Interprets product options on demand against the supplied environment lookup.
pub struct ProductEnv<L, N = fn(EnvKey) -> Cow<'static, str>> {
    lookup: L,
    names: N,
}

impl<L> ProductEnv<L> {
    pub fn from_lookup(lookup: L) -> Self {
        Self::with_key_names(lookup, current_env_name)
    }
}

impl<L, N> ProductEnv<L, N> {
    pub fn with_key_names(lookup: L, names: N) -> Self {
        Self { lookup, names }
    }
}

impl<L, N, V, S> ProductEnv<L, N>
where
    L: Fn(&str) -> Option<V>,
    N: Fn(EnvKey) -> S,
    V: AsRef<str>,
    S: AsRef<str>,
{
    /// Reads an option by meaning, preserving the raw value for contextual parsing.
    pub fn get(&self, key: EnvKey) -> Option<V> {
        (self.lookup)((self.names)(key).as_ref())
    }

    pub fn offline(&self) -> Offline {
        match self.get(EnvKey::Offline).as_ref().map(AsRef::as_ref) {
            None => Offline::Unset,
            Some("") => Offline::Empty,
            Some(value) if truthy_flag(value) => Offline::Enabled,
            Some(_) => Offline::Other,
        }
    }

    pub fn package_dir(&self) -> Option<V> {
        self.get(EnvKey::PackageDir)
            .filter(|value| !value.as_ref().is_empty())
    }

    pub fn cache_retention(&self) -> Option<CacheRetention> {
        match self.get(EnvKey::CacheRetention).as_ref().map(AsRef::as_ref) {
            Some("long") => Some(CacheRetention::Long),
            _ => None,
        }
    }

    pub fn oauth_callback_host(&self) -> Option<V> {
        self.get(EnvKey::OauthCallbackHost)
            .filter(|value| !value.as_ref().is_empty())
    }

    pub fn skip_version_check(&self) -> bool {
        self.get(EnvKey::SkipVersionCheck)
            .is_some_and(|value| !value.as_ref().is_empty())
    }

    pub fn startup_benchmark(&self) -> bool {
        self.get(EnvKey::StartupBenchmark)
            .is_some_and(|value| truthy_flag(value.as_ref()))
    }

    pub fn self_update_command(&self) -> Option<V> {
        self.get(EnvKey::SelfUpdateCommand)
    }

    pub fn radius_gateway(&self) -> Option<V> {
        self.get(EnvKey::RadiusGateway)
    }

    pub fn codemode_max_workers(&self) -> Option<V> {
        self.get(EnvKey::CodemodeMaxWorkers)
    }

    pub fn terminal_image_protocol(&self) -> TerminalImageProtocol {
        match self
            .get(EnvKey::ImageProtocol)
            .map(|value| value.as_ref().to_lowercase())
            .as_deref()
        {
            Some("kitty") => TerminalImageProtocol::Kitty,
            Some("iterm2") => TerminalImageProtocol::Iterm2,
            Some("none" | "0") => TerminalImageProtocol::Disabled,
            _ => TerminalImageProtocol::Auto,
        }
    }

    pub fn hyperlinks(&self) -> Option<bool> {
        self.boolean_override(EnvKey::Hyperlinks)
    }

    pub fn true_color(&self) -> Option<bool> {
        self.boolean_override(EnvKey::TrueColor)
    }

    pub fn program_status(&self) -> Option<bool> {
        self.boolean_override(EnvKey::ProgramStatus)
    }

    pub fn tui_esc_timeout(&self) -> Option<V> {
        self.get(EnvKey::TuiEscTimeout)
    }

    pub fn tui_write_log(&self) -> Option<V> {
        self.get(EnvKey::TuiWriteLog)
            .filter(|value| !value.as_ref().is_empty())
    }

    pub fn timing(&self) -> bool {
        self.boolean_override(EnvKey::Timing) == Some(true)
    }

    pub fn experimental(&self) -> bool {
        self.boolean_override(EnvKey::Experimental) == Some(true)
    }

    pub fn clear_on_shrink(&self) -> bool {
        self.boolean_override(EnvKey::ClearOnShrink) == Some(true)
    }

    pub fn hardware_cursor(&self) -> bool {
        self.boolean_override(EnvKey::HardwareCursor) == Some(true)
    }

    pub fn clipboard_osc52(&self) -> bool {
        self.boolean_override(EnvKey::ClipboardOsc52) == Some(true)
    }

    pub fn tui_debug(&self) -> bool {
        self.boolean_override(EnvKey::TuiDebug) == Some(true)
    }

    pub fn tui_debug_redraw(&self) -> bool {
        self.boolean_override(EnvKey::TuiDebugRedraw) == Some(true)
    }

    fn boolean_override(&self, key: EnvKey) -> Option<bool> {
        match self.get(key).as_ref().map(AsRef::as_ref) {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        }
    }
}

fn truthy_flag(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Offline {
    Unset,
    Empty,
    Enabled,
    Other,
}

impl Offline {
    pub fn is_enabled(self) -> bool {
        self == Self::Enabled
    }

    pub fn is_present(self) -> bool {
        self != Self::Unset
    }

    pub fn is_non_empty(self) -> bool {
        matches!(self, Self::Enabled | Self::Other)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheRetention {
    Long,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalImageProtocol {
    Auto,
    Disabled,
    Kitty,
    Iterm2,
}

#[derive(Default)]
pub struct SessionMetadata {
    pub id: Option<String>,
    pub file: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_level: Option<String>,
}

pub enum ChildMetadata {
    Cli,
    Session(SessionMetadata),
    BashCommand(String),
}

/// Emits child environment updates. Missing session metadata clears inherited values.
pub fn serialize_child_env<N: AsRef<str>>(
    metadata: ChildMetadata,
    names: impl Fn(EnvKey) -> N,
) -> Vec<(N, Option<String>)> {
    let pairs: &mut [(EnvKey, Option<String>)] = match metadata {
        ChildMetadata::Cli => &mut [
            (EnvKey::CodingAgent, Some(CLI_CODING_AGENT_VALUE.to_owned())),
            (EnvKey::AiAgent, Some(CLI_AI_AGENT_VALUE.to_owned())),
        ],
        ChildMetadata::BashCommand(command) => &mut [(EnvKey::BashCommand, Some(command))],
        ChildMetadata::Session(session) => &mut [
            (EnvKey::SessionId, session.id),
            (EnvKey::SessionFile, session.file),
            (EnvKey::Provider, session.provider),
            (EnvKey::Model, session.model),
            (EnvKey::ReasoningLevel, session.reasoning_level),
        ],
    };
    pairs
        .iter_mut()
        .map(|(key, value)| (names(*key), value.take()))
        .collect()
}
