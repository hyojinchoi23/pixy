use std::{path::PathBuf, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::future::BoxFuture;
use pixy_identity::{TEMP_WSL_CLIPBOARD_PREFIX, product_env::ProductEnv};
use uuid::Uuid;

use super::{clipboard_command::ClipboardCommandOptions, platform::HostPlatform};

const MAX_OSC52_ENCODED_LENGTH: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ClipboardError(pub String);

/// An image read from the native clipboard: `Unavailable` is "no native image support right now",
/// `Bytes(None)` or empty bytes is "no image".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeImage {
    Unavailable,
    Bytes(Option<Vec<u8>>),
}

/// The platform clipboard bridge (pi-tui's native clipboard).
pub trait NativeClipboard: Send + Sync {
    fn get_text(&self) -> BoxFuture<'_, Result<Option<String>, ClipboardError>>;
    fn get_image(&self) -> BoxFuture<'_, Result<NativeImage, ClipboardError>>;
    fn get_file_paths(&self) -> BoxFuture<'_, Result<Option<Vec<String>>, ClipboardError>> {
        Box::pin(async { Ok(None) })
    }
    /// Whether this bridge can write text.
    fn can_set_text(&self) -> bool {
        false
    }
    fn set_text(&self, _text: &str) -> BoxFuture<'_, Result<(), ClipboardError>> {
        Box::pin(async { Err(ClipboardError("setText is not supported".into())) })
    }
}

/// Everything the clipboard utilities need from the process: environment, platform, tools, terminal, files.
pub trait ClipboardHost: Send + Sync {
    fn platform(&self) -> HostPlatform;
    fn env(&self, name: &str) -> Option<String>;
    fn is_wsl(&self) -> bool;
    fn temp_dir(&self) -> PathBuf;
    fn run_command<'a>(
        &'a self,
        command: &'a str,
        args: &'a [String],
        options: &'a ClipboardCommandOptions,
    ) -> BoxFuture<'a, Option<Vec<u8>>>;
    fn write_terminal(&self, text: &str);
    fn native_clipboard(&self) -> Option<Arc<dyn NativeClipboard>>;
}

fn env_set(host: &dyn ClipboardHost, name: &str) -> bool {
    host.env(name).is_some_and(|value| !value.is_empty())
}

fn is_remote_session(host: &dyn ClipboardHost) -> bool {
    env_set(host, "SSH_CONNECTION")
        || env_set(host, "SSH_CLIENT")
        || env_set(host, "MOSH_CONNECTION")
        || ProductEnv::from_lookup(|name: &str| host.env(name)).clipboard_osc52()
}

fn emit_osc52(host: &dyn ClipboardHost, text: &str) -> bool {
    let encoded = STANDARD.encode(text.as_bytes());
    if encoded.len() > MAX_OSC52_ENCODED_LENGTH {
        return false;
    }
    host.write_terminal(&format!("\u{1b}]52;c;{encoded}\u{7}"));
    true
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// WSL without WSLg has no Linux display, so the Windows clipboard is written through interop.
/// PowerShell reads the text from a file because `clip.exe` and PowerShell stdin decode piped bytes with the
/// console code page, which mangles non-ASCII UTF-8.
async fn copy_via_windows_clipboard(host: &dyn ClipboardHost, text: &str) -> bool {
    let tmp_file = host.temp_dir().join(format!(
        "{TEMP_WSL_CLIPBOARD_PREFIX}-{}.txt",
        Uuid::new_v4()
    ));
    let _cleanup = TempFileGuard::new(tmp_file.clone());
    let outcome = async {
        write_private_file(&tmp_file, text.as_bytes()).ok()?;
        let wslpath_args = vec!["-w".to_owned(), tmp_file.to_string_lossy().into_owned()];
        let win_path = host
            .run_command("wslpath", &wslpath_args, &ClipboardCommandOptions::with_timeout(1000))
            .await
            .map(|bytes| super::text::trim_js(&String::from_utf8_lossy(&bytes)).to_owned())?;
        if win_path.is_empty() {
            return None;
        }
        let script = format!(
            "Set-Clipboard -Value ([System.IO.File]::ReadAllText('{}', [System.Text.Encoding]::UTF8))",
            win_path.replace('\'', "''")
        );
        let result = host
            .run_command(
                "powershell.exe",
                &args(&["-NoProfile", "-Command", &script]),
                &ClipboardCommandOptions::with_timeout(5000),
            )
            .await;
        Some(result.is_some())
    }
    .await;
    outcome.unwrap_or(false)
}

pub(crate) struct TempFileGuard(PathBuf);

impl TempFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self(path)
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn write_private_file(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(data)
}

/// Read plain text from the system clipboard.
pub async fn read_clipboard_text(host: &dyn ClipboardHost) -> Option<String> {
    let mut commands: Vec<(&str, Vec<String>)> = Vec::new();
    if env_set(host, "TERMUX_VERSION") {
        commands.push(("termux-clipboard-get", Vec::new()));
    }
    if host.platform() == HostPlatform::Linux {
        if env_set(host, "WAYLAND_DISPLAY") {
            commands.push(("wl-paste", args(&["--no-newline", "--type", "text"])));
        }
        if env_set(host, "DISPLAY") {
            commands.push(("xclip", args(&["-selection", "clipboard", "-out"])));
            commands.push(("xsel", args(&["--clipboard", "--output"])));
        }
    }
    for (command, command_args) in &commands {
        let bytes = host
            .run_command(
                command,
                command_args,
                &ClipboardCommandOptions::with_timeout(5000),
            )
            .await;
        if let Some(bytes) = bytes {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            return if text.is_empty() { None } else { Some(text) };
        }
    }
    let native = host.native_clipboard()?;
    native
        .get_text()
        .await
        .ok()
        .flatten()
        .filter(|text| !text.is_empty())
}

/// Read file paths, such as Finder file copies, from the native clipboard.
pub async fn read_clipboard_file_paths(
    host: &dyn ClipboardHost,
) -> Result<Option<Vec<String>>, ClipboardError> {
    let Some(native) = host.native_clipboard() else {
        return Ok(None);
    };
    Ok(native
        .get_file_paths()
        .await?
        .filter(|paths| !paths.is_empty()))
}

pub async fn copy_to_clipboard(host: &dyn ClipboardHost, text: &str) -> Result<(), ClipboardError> {
    let platform = host.platform();
    let mut copied = false;
    if platform != HostPlatform::Linux
        && let Some(native) = host.native_clipboard()
        && native.can_set_text()
        && native.set_text(text).await.is_ok()
    {
        copied = true;
    }
    if !copied {
        let mut commands: Vec<(&str, Vec<String>)> = Vec::new();
        match platform {
            HostPlatform::Darwin => commands.push(("pbcopy", Vec::new())),
            HostPlatform::Win32 => commands.push(("clip", Vec::new())),
            _ => {
                if env_set(host, "TERMUX_VERSION") {
                    commands.push(("termux-clipboard-set", Vec::new()));
                }
                if env_set(host, "WAYLAND_DISPLAY") {
                    commands.push(("wl-copy", args(&["-t", "text/plain"])));
                }
                if env_set(host, "DISPLAY") {
                    commands.push(("xclip", args(&["-selection", "clipboard"])));
                    commands.push(("xsel", args(&["--clipboard", "--input"])));
                }
            }
        }
        for (command, command_args) in &commands {
            let options = ClipboardCommandOptions::with_input(text, 5000);
            if host
                .run_command(command, command_args, &options)
                .await
                .is_some()
            {
                copied = true;
                break;
            }
        }
    }
    let mut osc52_emitted = false;
    if !copied && host.is_wsl() {
        if env_set(host, "WT_SESSION") {
            osc52_emitted = emit_osc52(host, text);
        }
        copied = osc52_emitted || copy_via_windows_clipboard(host, text).await;
    }
    let headless = platform == HostPlatform::Linux
        && !env_set(host, "DISPLAY")
        && !env_set(host, "WAYLAND_DISPLAY")
        && !env_set(host, "TERMUX_VERSION");
    let mut oversized = false;
    if !osc52_emitted && (is_remote_session(host) || (!copied && headless)) {
        if emit_osc52(host, text) {
            copied = true;
        } else {
            oversized = true;
        }
    }
    if copied {
        return Ok(());
    }
    if oversized {
        return Err(ClipboardError(
            "Clipboard unavailable: text exceeds the OSC 52 size limit".into(),
        ));
    }
    if env_set(host, "TERMUX_VERSION") {
        return Err(ClipboardError(
            "Clipboard unavailable: install the Termux:API app and `termux-api` package".into(),
        ));
    }
    if platform == HostPlatform::Linux {
        if env_set(host, "WAYLAND_DISPLAY") {
            return Err(ClipboardError(
                "Clipboard unavailable: install `wl-clipboard` (`wl-copy`) or check Wayland access"
                    .into(),
            ));
        }
        if env_set(host, "DISPLAY") {
            return Err(ClipboardError(
                "Clipboard unavailable: install `xclip` or `xsel`, or check X11 access".into(),
            ));
        }
    }
    Err(ClipboardError("Clipboard unavailable".into()))
}
