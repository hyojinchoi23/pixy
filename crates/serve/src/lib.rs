//! `pixy serve`: one process, one current-thread runtime, many agent sessions behind a local
//! socket. The wire format is the RPC mode's JSON lines plus a `session` field; see
//! `docs/research/serve-protocol.md`.

pub mod host;
pub mod protocol;
pub mod session;
pub mod transport;

pub use host::{DEFAULT_CLIENT_QUEUE, DEFAULT_EVENT_BUFFER, Host, HostConfig};
pub use transport::{endpoint, run};
