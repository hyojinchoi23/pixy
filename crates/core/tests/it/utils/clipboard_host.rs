use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::{FutureExt, future::BoxFuture};
use pixy_core::utils::{
    clipboard::{ClipboardError, ClipboardHost, NativeClipboard, NativeImage},
    clipboard_command::ClipboardCommandOptions,
    platform::HostPlatform,
    wsl::is_wsl_with,
};
use tokio::sync::Notify;

pub type CommandHandler =
    Box<dyn Fn(&str, &[String], &ClipboardCommandOptions) -> Option<Vec<u8>> + Send + Sync>;

pub struct FakeNative {
    pub text: Mutex<Result<Option<String>, ClipboardError>>,
    pub image: Mutex<Result<NativeImage, ClipboardError>>,
    pub can_set_text: bool,
    pub set_text_result: Mutex<Result<(), ClipboardError>>,
    pub set_text_gate: Option<Arc<Notify>>,
    pub written: Mutex<Vec<String>>,
    pub image_reads: AtomicUsize,
}

impl FakeNative {
    pub fn new() -> Self {
        Self {
            text: Mutex::new(Ok(None)),
            image: Mutex::new(Ok(NativeImage::Bytes(None))),
            can_set_text: true,
            set_text_result: Mutex::new(Ok(())),
            set_text_gate: None,
            written: Mutex::new(Vec::new()),
            image_reads: AtomicUsize::new(0),
        }
    }
}

impl NativeClipboard for FakeNative {
    fn get_text(&self) -> BoxFuture<'_, Result<Option<String>, ClipboardError>> {
        async move { self.text.lock().unwrap().clone() }.boxed()
    }

    fn get_image(&self) -> BoxFuture<'_, Result<NativeImage, ClipboardError>> {
        self.image_reads.fetch_add(1, Ordering::SeqCst);
        async move { self.image.lock().unwrap().clone() }.boxed()
    }

    fn can_set_text(&self) -> bool {
        self.can_set_text
    }

    fn set_text(&self, text: &str) -> BoxFuture<'_, Result<(), ClipboardError>> {
        let text = text.to_owned();
        async move {
            self.written.lock().unwrap().push(text);
            if let Some(gate) = &self.set_text_gate {
                gate.notified().await;
            }
            self.set_text_result.lock().unwrap().clone()
        }
        .boxed()
    }
}

pub struct FakeHost {
    pub platform: HostPlatform,
    pub env: HashMap<String, String>,
    pub temp_dir: PathBuf,
    pub native: Option<Arc<FakeNative>>,
    pub native_lookups: AtomicUsize,
    pub handler: CommandHandler,
    pub calls: Mutex<Vec<(String, Vec<String>, ClipboardCommandOptions)>>,
    pub terminal: Mutex<Vec<String>>,
}

impl FakeHost {
    pub fn new(platform: HostPlatform, env: &[(&str, &str)]) -> Self {
        Self {
            platform,
            env: env
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            temp_dir: tempfile::env::temp_dir(),
            native: Some(Arc::new(FakeNative::new())),
            native_lookups: AtomicUsize::new(0),
            handler: Box::new(|_, _, _| Some(Vec::new())),
            calls: Mutex::new(Vec::new()),
            terminal: Mutex::new(Vec::new()),
        }
    }

    pub fn with_handler(
        mut self,
        handler: impl Fn(&str, &[String], &ClipboardCommandOptions) -> Option<Vec<u8>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.handler = Box::new(handler);
        self
    }

    pub fn native(&self) -> &FakeNative {
        self.native.as_ref().unwrap()
    }

    pub fn command_names(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect()
    }
}

impl ClipboardHost for FakeHost {
    fn platform(&self) -> HostPlatform {
        self.platform
    }

    fn env(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }

    fn is_wsl(&self) -> bool {
        is_wsl_with(self.platform, &|name| self.env.get(name).cloned(), &|| {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        })
    }

    fn temp_dir(&self) -> PathBuf {
        self.temp_dir.clone()
    }

    fn run_command<'a>(
        &'a self,
        command: &'a str,
        args: &'a [String],
        options: &'a ClipboardCommandOptions,
    ) -> BoxFuture<'a, Option<Vec<u8>>> {
        self.calls
            .lock()
            .unwrap()
            .push((command.to_owned(), args.to_vec(), options.clone()));
        let result = (self.handler)(command, args, options);
        async move { result }.boxed()
    }

    fn write_terminal(&self, text: &str) {
        self.terminal.lock().unwrap().push(text.to_owned());
    }

    fn native_clipboard(&self) -> Option<Arc<dyn NativeClipboard>> {
        self.native_lookups.fetch_add(1, Ordering::SeqCst);
        self.native
            .clone()
            .map(|native| native as Arc<dyn NativeClipboard>)
    }
}
