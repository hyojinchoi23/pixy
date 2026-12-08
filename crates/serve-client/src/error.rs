use std::{fmt, io};

use serde::{Deserialize, Serialize};

use crate::ConversationKey;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationErrorCode {
    StaleConversation,
    MissingExpected,
}

#[derive(Debug)]
pub struct CommandError {
    pub message: String,
    pub key: Option<ConversationKey>,
    pub current: Option<ConversationKey>,
}

/// Why a client call failed.
#[derive(Debug)]
pub enum ClientError {
    /// The socket could not be opened or broke while writing.
    Io(io::Error),
    /// The connection is down. The client is reconnecting if its policy allows; retry later.
    Disconnected,
    /// The client was shut down or gave up reconnecting.
    Closed,
    /// No response arrived within `ClientConfig::request_timeout`.
    Timeout,
    /// The host answered with `success: false`.
    Command(CommandError),
    Conversation {
        code: ConversationErrorCode,
        current: ConversationKey,
        key: Option<ConversationKey>,
        message: String,
    },
    TooManyPending {
        message: String,
    },
    AlreadyResolved {
        request_id: String,
        key: Option<ConversationKey>,
        message: String,
    },
    /// The host sent something this client does not understand.
    Protocol(String),
    VersionMismatch {
        expected: u64,
        actual: u64,
    },
    /// The session is already followed by this client.
    AlreadyAttached(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "connection error: {error}"),
            Self::Disconnected => formatter.write_str("the connection to pixy serve is down"),
            Self::Closed => formatter.write_str("the pixy serve client is closed"),
            Self::Timeout => formatter.write_str("pixy serve did not answer in time"),
            Self::Command(CommandError { message, .. })
            | Self::Conversation { message, .. }
            | Self::TooManyPending { message }
            | Self::AlreadyResolved { message, .. } => formatter.write_str(message),
            Self::Protocol(message) => write!(formatter, "unexpected message: {message}"),
            Self::VersionMismatch { expected, actual } => {
                write!(
                    formatter,
                    "pixy serve protocol version mismatch: expected {expected}, got {actual}"
                )
            }
            Self::AlreadyAttached(session) => {
                write!(formatter, "session {session} is already attached")
            }
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
