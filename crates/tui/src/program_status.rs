//! Program Status Protocol (OSC 7501): a program tells the terminal whether it is idle, working,
//! blocked on the user, done, or failed. Only the root record is supported.
//!
//! Spec: <https://www.superlogical.com/rex/docs/build/program-status>

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::js;
use crate::utils::replace_control_characters;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

impl ProgramState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramStatusKind {
    Permission,
    Question,
    Auth,
}

impl ProgramStatusKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatus {
    pub state: ProgramState,
    pub app: Option<String>,
    pub kind: Option<ProgramStatusKind>,
    pub message: Option<String>,
}

impl ProgramStatus {
    pub fn new(state: ProgramState) -> Self {
        Self {
            state,
            app: None,
            kind: None,
            message: None,
        }
    }
}

pub const PROGRAM_STATUS_QUERY: &str = "\x1b]7501;?\x1b\\";

pub fn is_program_status_reply(sequence: &str) -> bool {
    let Some(rest) = sequence.strip_prefix("\x1b]7501;?") else {
        return false;
    };
    let body = rest
        .strip_suffix('\x07')
        .or_else(|| rest.strip_suffix("\x1b\\"));
    body.is_some_and(|body| !body.contains(['\x07', '\x1b']))
}

fn is_app_name(app: &str) -> bool {
    (1..=32).contains(&app.len())
        && app
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'))
}

const MAX_MESSAGE_BYTES: usize = 2048;

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut bytes = 0;
    let mut end = 0;
    for ch in text.chars() {
        let size = ch.len_utf8();
        if bytes + size > max_bytes {
            break;
        }
        bytes += size;
        end += size;
    }
    &text[..end]
}

pub fn format_program_status(status: &ProgramStatus) -> String {
    let mut pairs = vec![format!("state={}", status.state.as_str())];
    if let Some(app) = status.app.as_deref().filter(|app| is_app_name(app)) {
        pairs.push(format!("app={app}"));
    }
    if status.state == ProgramState::Blocked
        && let Some(kind) = status.kind
    {
        pairs.push(format!("kind={}", kind.as_str()));
    }
    let message = replace_control_characters(status.message.as_deref().unwrap_or(""));
    let message = truncate_utf8(message.trim_matches(js::whitespace), MAX_MESSAGE_BYTES);
    if !message.is_empty() {
        pairs.push(format!("msg={}", STANDARD.encode(message)));
    }
    format!("\x1b]7501;{}\x1b\\", pairs.join(":"))
}
