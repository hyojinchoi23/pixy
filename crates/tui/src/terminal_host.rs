//! The single seam between the terminal modules and the operating system: environment variables,
//! the file system, process facts, and the terminal device itself.

use std::rc::Rc;

use pixy_identity::product_env::ProductEnv;

use crate::native_platform::{NativePlatformHelper, Platform};

pub(crate) fn product_env(
    host: &dyn TerminalHost,
) -> ProductEnv<impl Fn(&str) -> Option<String> + '_> {
    ProductEnv::from_lookup(|name: &str| host.env(name))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

pub trait TerminalHost {
    fn env(&self, name: &str) -> Option<String>;

    fn platform(&self) -> Platform;

    fn home_dir(&self) -> Option<String>;

    fn pid(&self) -> u32;

    fn local_time(&self) -> LocalTime;

    /// Output of `tmux display-message -p '#{client_termfeatures}'`, or `None` when it fails.
    fn tmux_client_termfeatures(&self) -> Option<String>;

    fn is_directory(&self, path: &str) -> bool;

    fn append_file(&self, path: &str, data: &str) -> Result<(), String>;

    fn write_stdout(&self, data: &str);

    /// Write synchronously so the bytes are flushed even while the process is exiting.
    fn write_stdout_sync(&self, data: &str) -> Result<(), String>;

    /// Terminal width in columns, when the output device reports one.
    fn stdout_columns(&self) -> Option<f64>;

    fn stdout_rows(&self) -> Option<f64>;

    fn stdin_is_raw(&self) -> bool;

    /// Switch stdin raw mode. Does nothing when stdin is not a terminal.
    fn set_stdin_raw_mode(&self, raw: bool);

    fn stdin_resume(&self);

    fn stdin_pause(&self);

    /// Deliver SIGWINCH to this process so dimensions are re-read. Errors are the caller's to ignore.
    fn send_sigwinch_to_self(&self) -> Result<(), String>;

    fn native_platform_helper(&self) -> Option<Rc<dyn NativePlatformHelper>>;
}
