//! Client for the `pixy serve` host.
//!
//! A [`Client`] holds one connection to the host's local socket and keeps it alive: when the
//! connection drops it reconnects, re-attaches every session it follows with the last `seq` it
//! saw, and the host replays what was missed. Sessions keep running on the host while the
//! client is away.
//!
//! ```no_run
//! # async fn demo() -> Result<(), pixy_serve_client::ClientError> {
//! use pixy_serve_client::{Client, CreateOptions, SessionEvent};
//!
//! let client = Client::connect("/path/to/serve.sock").await?;
//! let (session, mut events) = client
//!     .create(CreateOptions::new("/path/to/project").args(["--model", "mock/mock-1"]))
//!     .await?;
//! session
//!     .request("prompt", [("message", "hello".into())])
//!     .await?;
//! while let Some(event) = events.next().await {
//!     if let SessionEvent::Event(event) = event {
//!         if event.body["type"] == "agent_end" {
//!             break;
//!         }
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The wire format is described in `docs/research/serve-protocol-2026-12-03.md`.

mod client;
mod driver;
mod error;
mod transport;

pub use client::{
    AttachInfo, Client, ClientConfig, ConnectionState, CreateOptions, Event, EventStream,
    ReconnectPolicy, Session, SessionEvent, SessionState, SessionSummary, StoredQuery,
    StoredSession,
};
pub use error::ClientError;
pub use transport::{
    BoxedStream, Connector, HostStream, SOCKET_NAME, SocketConnector, endpoint_in,
};

pub const PROTOCOL_VERSION: u64 = 1;
