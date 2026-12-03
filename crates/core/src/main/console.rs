use std::io;

use crate::{
    core::{output_guard::OutputGuard, session_environment::SessionEnvironment},
    modes::diagnostics_stderr::{BOLD, DIM, GREEN, RED, YELLOW, paint},
};

#[derive(Clone, Copy)]
pub enum Style {
    Red,
    Yellow,
    Green,
    Dim,
    Bold,
}

impl Style {
    fn codes(self) -> (&'static str, &'static str) {
        match self {
            Self::Red => RED,
            Self::Yellow => YELLOW,
            Self::Green => GREEN,
            Self::Dim => DIM,
            Self::Bold => BOLD,
        }
    }
}

/// `console.log` and `console.error` with chalk's colors: each stream is painted only when it is a
/// color-capable terminal.
#[derive(Clone)]
pub struct Console {
    output: OutputGuard,
    stdout_color: bool,
}

impl Console {
    pub fn new(output: OutputGuard, environment: &SessionEnvironment) -> Self {
        let plain = environment.env("NO_COLOR").is_some()
            || environment.env("TERM").is_some_and(|term| term == "dumb");
        Self {
            output,
            stdout_color: environment.stdout_is_tty() && !plain,
        }
    }

    pub fn output(&self) -> &OutputGuard {
        &self.output
    }

    pub fn out(&self, style: Style, text: &str) -> String {
        if self.stdout_color {
            paint(text, style.codes())
        } else {
            text.to_owned()
        }
    }

    pub fn err(&self, style: Style, text: &str) -> String {
        if self.output.stderr_supports_color() {
            paint(text, style.codes())
        } else {
            text.to_owned()
        }
    }

    pub fn log(&self, text: &str) {
        let _ = self.output.write_stdout(&format!("{text}\n"));
    }

    pub fn error(&self, text: &str) {
        let _ = self.output.write_stderr_line(text);
    }

    pub fn error_line(&self, style: Style, text: &str) {
        self.error(&self.err(style, text));
    }

    pub fn write_stdout_raw(&self, text: &str) -> io::Result<()> {
        self.output.write_stdout(text)
    }
}
