//! Client for the `pixy serve` host.
//!
//! A [`Client`] holds one connection to the host's local socket and keeps it alive: when the
//! connection drops it reconnects, re-attaches every session it follows with the last `seq` it
//! saw, and the host replays what was missed. Sessions keep running on the host while the
//! client is away.

mod client;
mod driver;
mod error;
mod transport;

pub use client::{
    AttachInfo, Client, ClientConfig, ConnectionState, ConversationKey, CreateOptions, Event,
    EventStream, ReconnectPolicy, Session, SessionEvent, SessionSnapshot, SessionState,
    SessionSummary, StoredQuery, StoredSession,
};
pub use error::{ClientError, CommandError, ConversationErrorCode};
pub use transport::{
    BoxedStream, Connector, HostStream, SOCKET_NAME, SocketConnector, endpoint_in,
};

pub const PROTOCOL_VERSION: u64 = 2;
