mod decoder;
mod host;
pub mod modes;
mod reader;
pub mod time;

#[cfg(unix)]
#[path = "unix.rs"]
pub mod sys;
#[cfg(windows)]
#[path = "windows.rs"]
pub mod sys;

pub use decoder::Utf8Decoder;
pub use host::{HostEvent, OsHostConfig, OsTerminalHost};
pub use reader::Read;
