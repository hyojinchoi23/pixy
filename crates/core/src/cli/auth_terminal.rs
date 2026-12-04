use futures::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use crate::{
    main::console::Console,
    utils::{
        console_echo::EchoGuard, open_browser::open_browser_with_env, platform::HostPlatform,
        terminal_input::TerminalInput, terminal_question::TerminalQuestionError,
    },
};

/// Output shared by the terminal authentication commands.
pub trait AuthOutput: Send + Sync {
    fn write(&self, line: &str);
    fn error(&self, line: &str);
}

impl AuthOutput for Console {
    fn write(&self, line: &str) {
        self.log(line);
    }

    fn error(&self, line: &str) {
        Console::error(self, line);
    }
}

#[derive(Debug)]
pub enum LoginTerminalError {
    Cancelled,
    Failed(String),
}

/// Line-based terminal input and output for `auth login`. Prompts fail when `signal` fires.
pub trait LoginTerminal: AuthOutput {
    fn interactive(&self) -> bool;
    fn question<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, LoginTerminalError>>;
    fn secret<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, LoginTerminalError>>;
    fn open_url(&self, url: &str);
}

pub struct ProcessLoginTerminal {
    console: Console,
    interactive: bool,
    interrupt: CancellationToken,
    env: Vec<(String, String)>,
    input: tokio::sync::Mutex<Option<TerminalInput>>,
}

impl ProcessLoginTerminal {
    pub fn new(
        console: Console,
        interactive: bool,
        interrupt: CancellationToken,
        env: Vec<(String, String)>,
    ) -> Self {
        Self {
            console,
            interactive,
            interrupt,
            env,
            input: tokio::sync::Mutex::new(None),
        }
    }

    pub fn with_input(mut self, input: TerminalInput) -> Self {
        self.input = tokio::sync::Mutex::new(Some(input));
        self
    }

    async fn read_line(
        &self,
        message: &str,
        signal: &CancellationToken,
    ) -> Result<String, LoginTerminalError> {
        let _ = self.console.write_stdout_raw(message);
        let mut slot = self.input.lock().await;
        if slot.is_none() {
            match TerminalInput::standard() {
                Ok(input) => *slot = Some(input),
                Err(error) => {
                    return Err(match error.kind() {
                        std::io::ErrorKind::UnexpectedEof => {
                            self.interrupt.cancel();
                            LoginTerminalError::Cancelled
                        }
                        _ => LoginTerminalError::Failed(error.to_string()),
                    });
                }
            }
        }
        let line = match slot.as_mut() {
            Some(input) => input.read_line(signal).await,
            None => Err(TerminalQuestionError::Io(
                std::io::ErrorKind::UnexpectedEof.into(),
            )),
        };
        line.map_err(|error| match error {
            TerminalQuestionError::Aborted if signal.is_cancelled() => {
                LoginTerminalError::Cancelled
            }
            TerminalQuestionError::Aborted => {
                self.interrupt.cancel();
                LoginTerminalError::Cancelled
            }
            TerminalQuestionError::Io(error)
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                self.interrupt.cancel();
                LoginTerminalError::Cancelled
            }
            TerminalQuestionError::Io(error) => LoginTerminalError::Failed(error.to_string()),
        })
    }
}

impl AuthOutput for ProcessLoginTerminal {
    fn write(&self, line: &str) {
        self.console.log(line);
    }

    fn error(&self, line: &str) {
        self.console.error(line);
    }
}

impl LoginTerminal for ProcessLoginTerminal {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn question<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, LoginTerminalError>> {
        Box::pin(self.read_line(message, signal))
    }

    fn secret<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, LoginTerminalError>> {
        Box::pin(async move {
            let echo = EchoGuard::disable().map_err(LoginTerminalError::Failed)?;
            let answer = self.read_line(message, signal).await;
            drop(echo);
            let _ = self.console.write_stdout_raw("\n");
            answer
        })
    }

    fn open_url(&self, url: &str) {
        open_browser_with_env(HostPlatform::current(), url, &self.env);
    }
}
