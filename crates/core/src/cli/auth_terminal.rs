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

/// Line-based terminal input and output for `auth login`. Prompts fail when `signal` fires.
pub trait LoginTerminal: AuthOutput {
    fn interactive(&self) -> bool;
    fn question<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>>;
    fn secret<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>>;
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

    async fn read_line(&self, message: &str, signal: &CancellationToken) -> Result<String, String> {
        let _ = self.console.write_stdout_raw(message);
        let mut slot = self.input.lock().await;
        if slot.is_none() {
            match TerminalInput::standard() {
                Ok(input) => *slot = Some(input),
                Err(error) => {
                    return Err(match error.kind() {
                        std::io::ErrorKind::UnexpectedEof => {
                            self.interrupt.cancel();
                            "Login cancelled".to_owned()
                        }
                        _ => error.to_string(),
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
            TerminalQuestionError::Aborted if signal.is_cancelled() => "Login cancelled".to_owned(),
            TerminalQuestionError::Aborted => {
                self.interrupt.cancel();
                "Login cancelled".to_owned()
            }
            TerminalQuestionError::Io(error)
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                self.interrupt.cancel();
                "Login cancelled".to_owned()
            }
            TerminalQuestionError::Io(error) => error.to_string(),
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
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(self.read_line(message, signal))
    }

    fn secret<'a>(
        &'a self,
        message: &'a str,
        signal: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let echo = EchoGuard::disable()?;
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
