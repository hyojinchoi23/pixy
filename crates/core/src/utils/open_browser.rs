use std::process::{Command, Stdio};

use super::platform::HostPlatform;

/// The launcher command for opening a URL or file in the platform default handler.
///
/// This never invokes a shell. On Windows, `cmd /c start` would let cmd.exe re-parse metacharacters (`&`, `|`,
/// `^`, ...) of an attacker-controlled URL.
pub fn browser_command(platform: HostPlatform, target: &str) -> (&'static str, Vec<String>) {
    match platform {
        HostPlatform::Darwin => ("open", vec![target.to_owned()]),
        HostPlatform::Win32 => (
            "rundll32",
            vec!["url.dll,FileProtocolHandler".to_owned(), target.to_owned()],
        ),
        _ => ("xdg-open", vec![target.to_owned()]),
    }
}

/// Open a URL or file in the platform browser/default handler. Launching is best-effort: a launcher failure,
/// such as a missing `xdg-open`, is ignored because callers still present the target to the user.
/// The launcher runs from `/`: on WSL a cwd under `\\wsl.localhost\...` can exceed MAX_PATH.
pub fn open_browser(platform: HostPlatform, target: &str) {
    let (command, args) = browser_command(platform, target);
    let spawned = Command::new(command)
        .args(args)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = spawned {
        let _ = std::thread::Builder::new()
            .name("pixy-browser-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}
