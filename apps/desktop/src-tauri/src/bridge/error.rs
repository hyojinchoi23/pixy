use std::fmt;

use pixy_serve_client::{ClientError, ConversationErrorCode};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorKind {
    ServeNotFound,
    ServeStartFailed,
    ProtocolMismatch,
    Disconnected,
    Timeout,
    Command,
    NotAttached,
    AlreadyAttached,
    Io,
    Protocol,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    StaleConversation,
    MissingExpected,
    AlreadyResolved,
}

impl From<ConversationErrorCode> for ErrorCode {
    fn from(code: ConversationErrorCode) -> Self {
        match code {
            ConversationErrorCode::StaleConversation => Self::StaleConversation,
            ConversationErrorCode::MissingExpected => Self::MissingExpected,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BridgeError {
    pub kind: ErrorKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl BridgeError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            code: None,
            data: None,
        }
    }

    pub fn missing_expected() -> Self {
        Self {
            code: Some(ErrorCode::MissingExpected),
            ..Self::new(
                ErrorKind::Command,
                "This command requires an expected conversation key.",
            )
        }
    }

    pub fn not_attached(session: &str) -> Self {
        Self::new(
            ErrorKind::NotAttached,
            format!("Session {session} is not attached to this window."),
        )
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for BridgeError {}

impl From<ClientError> for BridgeError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Io(error) => Self::new(
                ErrorKind::Io,
                format!("The connection to pixy serve failed: {error}."),
            ),
            ClientError::Disconnected => Self::new(
                ErrorKind::Disconnected,
                "The connection to pixy serve is down and reconnecting.",
            ),
            ClientError::Closed => Self::new(
                ErrorKind::Disconnected,
                "The connection to pixy serve is closed.",
            ),
            ClientError::Timeout => {
                Self::new(ErrorKind::Timeout, "Pixy serve did not answer in time.")
            }
            ClientError::Command(error) => Self::new(ErrorKind::Command, error.message),
            ClientError::TooManyPending { message } => Self::new(ErrorKind::Command, message),
            ClientError::Conversation {
                code,
                current,
                message,
                ..
            } => Self {
                code: Some(code.into()),
                data: Some(json!({"current": current})),
                ..Self::new(ErrorKind::Command, message)
            },
            ClientError::AlreadyResolved {
                request_id,
                message,
                ..
            } => Self {
                code: Some(ErrorCode::AlreadyResolved),
                data: Some(json!({"requestId": request_id})),
                ..Self::new(ErrorKind::Command, message)
            },
            ClientError::Protocol(message) => Self::new(
                ErrorKind::Protocol,
                format!("Pixy serve sent an unexpected message: {message}."),
            ),
            ClientError::VersionMismatch { .. } => Self::new(
                ErrorKind::ProtocolMismatch,
                "This pixy serve speaks another protocol version, so restart pixy serve and try again.",
            ),
            ClientError::AlreadyAttached(session) => Self::new(
                ErrorKind::AlreadyAttached,
                format!("Session {session} is already attached."),
            ),
        }
    }
}

impl From<std::io::Error> for BridgeError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorKind::Io, format!("A system call failed: {error}."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_already_resolved_answer_reaches_the_screen_as_a_code_with_its_request() {
        let error = BridgeError::from(ClientError::AlreadyResolved {
            request_id: "q1".into(),
            key: None,
            message: "This question has already been answered.".into(),
        });
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({
                "kind": "command",
                "message": "This question has already been answered.",
                "code": "already_resolved",
                "data": {"requestId": "q1"},
            })
        );
    }
}
