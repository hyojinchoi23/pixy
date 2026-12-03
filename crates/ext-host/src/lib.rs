//! QuickJS host for TypeScript and JavaScript extensions (ADR-056). `.ts` sources are stripped of
//! type annotations with oxc and run as ES modules. Every value crossing the Rust and JavaScript
//! boundary is JSON, so embedders never see engine types (rule P6).

mod engine;
mod host;
mod modules;
pub mod transpile;

pub use host::{Bridge, BridgeReply, HostOptions, JsHost, Limits, Spawner};
