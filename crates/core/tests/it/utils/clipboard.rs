use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use pixy_core::utils::{
    clipboard::{ClipboardError, copy_to_clipboard, read_clipboard_text},
    clipboard_command::ClipboardCommandOptions,
    platform::HostPlatform,
};
use pixy_identity::{ENV_CLIPBOARD_OSC52, TEMP_WSL_CLIPBOARD_PREFIX};
use tokio::sync::Notify;

use super::clipboard_host::{FakeHost, FakeNative};

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn wsl_host(extra: &[(&str, &str)]) -> FakeHost {
    let mut env = vec![("WSL_DISTRO_NAME", "Ubuntu")];
    env.extend_from_slice(extra);
    FakeHost::new(HostPlatform::Linux, &env)
}

fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

#[tokio::test]
async fn awaits_native_clipboard_text_and_catches_rejected_reads() {
    let host = FakeHost::new(HostPlatform::Darwin, &[]);
    *host.native().text.lock().unwrap() = Ok(Some("clipboard text".into()));
    assert_eq!(
        read_clipboard_text(&host).await.as_deref(),
        Some("clipboard text")
    );
    *host.native().text.lock().unwrap() = Err(ClipboardError("clipboard unavailable".into()));
    assert_eq!(read_clipboard_text(&host).await, None);
}

#[tokio::test]
async fn command_result_stops_fallback() {
    let cases: [(&str, &str, &[&str], &[&str]); 3] = [
        (
            "WAYLAND_DISPLAY",
            "wl-paste",
            &["--no-newline", "--type", "text"],
            &["wl-paste"],
        ),
        (
            "DISPLAY",
            "xclip",
            &["-selection", "clipboard", "-out"],
            &["xclip"],
        ),
        (
            "DISPLAY",
            "xsel",
            &["--clipboard", "--output"],
            &["xclip", "xsel"],
        ),
    ];
    for (variable, command, args, calls) in cases {
        for text in ["clipboard text", ""] {
            let host = FakeHost::new(HostPlatform::Linux, &[("DISPLAY", ":0"), (variable, "1")])
                .with_handler(move |name, _, _| {
                    (name == command).then(|| text.as_bytes().to_vec())
                });
            let expected = if text.is_empty() {
                None
            } else {
                Some(text.to_owned())
            };
            assert_eq!(read_clipboard_text(&host).await, expected);
            assert_eq!(host.command_names(), calls);
            let recorded = host.calls.lock().unwrap();
            let (name, recorded_args, options) = recorded.last().unwrap();
            assert_eq!(
                (name.as_str(), recorded_args.clone()),
                (command, strings(args))
            );
            assert_eq!(options, &ClipboardCommandOptions::with_timeout(5000));
            assert_eq!(
                host.native_lookups
                    .load(std::sync::atomic::Ordering::SeqCst),
                0
            );
        }
    }
}

#[tokio::test]
async fn uses_native_x11_after_command_failures() {
    for text in [Some("native text"), Some(""), None] {
        let host = FakeHost::new(
            HostPlatform::Linux,
            &[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "wayland-0")],
        )
        .with_handler(|_, _, _| None);
        *host.native().text.lock().unwrap() = Ok(text.map(str::to_owned));
        let expected = text.filter(|text| !text.is_empty()).map(str::to_owned);
        assert_eq!(read_clipboard_text(&host).await, expected);
        assert_eq!(
            host.native_lookups
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(host.command_names(), ["wl-paste", "xclip", "xsel"]);
    }
}

#[tokio::test]
async fn termux_reads_termux_clipboard_get_result_on_android() {
    for text in ["clipboard text", ""] {
        let host = FakeHost::new(HostPlatform::Android, &[("TERMUX_VERSION", "0.119")])
            .with_handler(move |_, _, _| Some(text.as_bytes().to_vec()));
        let expected = if text.is_empty() {
            None
        } else {
            Some(text.to_owned())
        };
        assert_eq!(read_clipboard_text(&host).await, expected);
        let calls = host.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "termux-clipboard-get");
        assert!(calls[0].1.is_empty());
        assert_eq!(calls[0].2, ClipboardCommandOptions::with_timeout(5000));
        assert_eq!(
            host.native_lookups
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }
}

#[tokio::test]
async fn falls_back_to_x11_tools_when_wl_paste_is_unavailable() {
    let host = FakeHost::new(
        HostPlatform::Linux,
        &[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")],
    )
    .with_handler(|name, _, _| (name != "wl-paste").then(|| b"X11 text".to_vec()));
    assert_eq!(
        read_clipboard_text(&host).await.as_deref(),
        Some("X11 text")
    );
    assert_eq!(
        host.native_lookups
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn local_native_success_skips_osc_52_and_commands() {
    let host = FakeHost::new(HostPlatform::Darwin, &[]);
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert_eq!(*host.native().written.lock().unwrap(), ["hello"]);
    assert!(host.terminal.lock().unwrap().is_empty());
    assert!(host.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn linux_skips_the_native_writer() {
    let host = FakeHost::new(HostPlatform::Linux, &[("DISPLAY", ":0")]);
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert_eq!(
        host.native_lookups
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls[0].0, "xclip");
    assert_eq!(calls[0].1, strings(&["-selection", "clipboard"]));
    assert_eq!(
        calls[0].2,
        ClipboardCommandOptions::with_input("hello", 5000)
    );
}

#[tokio::test]
async fn waits_for_the_native_write_before_emitting_remote_osc_52() {
    let gate = Arc::new(Notify::new());
    let mut native = FakeNative::new();
    native.set_text_gate = Some(gate.clone());
    let mut host = FakeHost::new(HostPlatform::Darwin, &[("SSH_CONNECTION", "client server")]);
    host.native = Some(Arc::new(native));
    let host = Arc::new(host);
    let copy = {
        let host = host.clone();
        tokio::spawn(async move { copy_to_clipboard(host.as_ref(), "hello").await })
    };
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(host.terminal.lock().unwrap().is_empty());
    gate.notify_one();
    copy.await.unwrap().unwrap();
    assert_eq!(host.terminal.lock().unwrap().len(), 1);
    assert!(host.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn osc52_flag_emits_osc_52_after_a_successful_copy() {
    for (platform, display) in [
        (HostPlatform::Darwin, None),
        (HostPlatform::Win32, None),
        (HostPlatform::Linux, Some(":99")),
    ] {
        let mut env = vec![(ENV_CLIPBOARD_OSC52, "1")];
        if let Some(display) = display {
            env.push(("DISPLAY", display));
        }
        let host = FakeHost::new(platform, &env);
        copy_to_clipboard(&host, "hello").await.unwrap();
        if platform == HostPlatform::Linux {
            let calls = host.calls.lock().unwrap();
            assert_eq!(calls[0].0, "xclip");
            assert_eq!(
                calls[0].2,
                ClipboardCommandOptions::with_input("hello", 5000)
            );
        } else {
            assert_eq!(*host.native().written.lock().unwrap(), ["hello"]);
        }
        assert_eq!(*host.terminal.lock().unwrap(), [osc52("hello")]);
    }
}

#[tokio::test]
async fn osc52_stays_idle_after_a_successful_local_copy_without_an_enabled_flag() {
    for env in [
        None,
        Some((ENV_CLIPBOARD_OSC52, "0")),
        Some(("PI_CLIPBOARD_OSC52", "1")),
    ] {
        let host = FakeHost::new(HostPlatform::Darwin, env.as_slice());
        copy_to_clipboard(&host, "hello").await.unwrap();
        assert_eq!(*host.native().written.lock().unwrap(), ["hello"]);
        assert!(host.terminal.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_rejected_native_write_falls_back_to_pbcopy() {
    let host = FakeHost::new(HostPlatform::Darwin, &[]);
    *host.native().set_text_result.lock().unwrap() = Err(ClipboardError("native failed".into()));
    copy_to_clipboard(&host, "hello").await.unwrap();
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls[0].0, "pbcopy");
    assert_eq!(
        calls[0].2,
        ClipboardCommandOptions::with_input("hello", 5000)
    );
    assert!(host.terminal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_read_only_native_clipboard_uses_the_command_writer() {
    let mut native = FakeNative::new();
    native.can_set_text = false;
    let mut host = FakeHost::new(HostPlatform::Darwin, &[]);
    host.native = Some(Arc::new(native));
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert_eq!(host.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn wl_copy_copies_as_text_plain() {
    let host = FakeHost::new(HostPlatform::Linux, &[("WAYLAND_DISPLAY", "wayland-0")]);
    copy_to_clipboard(&host, "def foo").await.unwrap();
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "wl-copy");
    assert_eq!(calls[0].1, strings(&["-t", "text/plain"]));
    assert_eq!(
        calls[0].2,
        ClipboardCommandOptions::with_input("def foo", 5000)
    );
}

#[tokio::test]
async fn tries_xclip_and_xsel_after_wl_copy_fails() {
    let host = FakeHost::new(
        HostPlatform::Linux,
        &[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")],
    )
    .with_handler(|name, _, _| (name == "xsel").then(Vec::new));
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert_eq!(host.command_names(), ["wl-copy", "xclip", "xsel"]);
    assert!(host.terminal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn local_linux_failure_does_not_report_an_unverified_osc_52_write_as_success() {
    let host =
        FakeHost::new(HostPlatform::Linux, &[("DISPLAY", ":0")]).with_handler(|_, _, _| None);
    let error = copy_to_clipboard(&host, "hello").await.unwrap_err();
    assert_eq!(
        error.0,
        "Clipboard unavailable: install `xclip` or `xsel`, or check X11 access"
    );
    assert_eq!(host.command_names(), ["xclip", "xsel"]);
    assert!(host.terminal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn display_less_linux_falls_back_to_osc_52() {
    let host = FakeHost::new(HostPlatform::Linux, &[]);
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert!(host.calls.lock().unwrap().is_empty());
    assert_eq!(host.terminal.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn wsl_without_a_display_writes_the_windows_clipboard_through_powershell() {
    let written = Arc::new(std::sync::Mutex::new(None::<String>));
    let written_in_handler = written.clone();
    let host = wsl_host(&[]).with_handler(move |name, args, _| {
        if name != "wslpath" {
            return Some(Vec::new());
        }
        *written_in_handler.lock().unwrap() = std::fs::read_to_string(&args[1]).ok();
        Some(b"\\\\wsl.localhost\\Ubuntu\\tmp\\clip.txt\n".to_vec())
    });
    copy_to_clipboard(&host, "héllo").await.unwrap();
    assert_eq!(host.command_names(), ["wslpath", "powershell.exe"]);
    assert_eq!(written.lock().unwrap().as_deref(), Some("héllo"));
    let calls = host.calls.lock().unwrap();
    let path = std::path::Path::new(&calls[0].1[1]);
    let basename = path.file_name().unwrap().to_str().unwrap();
    assert!(basename.starts_with(&format!("{TEMP_WSL_CLIPBOARD_PREFIX}-")));
    assert!(basename.ends_with(".txt"));
    assert!(!path.exists());
    assert!(calls[1].1[2].contains("Set-Clipboard"));
    assert!(calls[1].1[2].contains("'\\\\wsl.localhost\\Ubuntu\\tmp\\clip.txt'"));
    assert!(host.terminal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn wsl_falls_back_to_osc_52_when_windows_interop_is_unavailable() {
    let host = wsl_host(&[]).with_handler(|_, _, _| None);
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert_eq!(host.command_names(), ["wslpath"]);
    assert_eq!(host.terminal.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn wsl_in_windows_terminal_prefers_osc_52_over_powershell() {
    let host = wsl_host(&[("WT_SESSION", "session")]);
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert!(host.calls.lock().unwrap().is_empty());
    assert_eq!(host.terminal.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn wsl_in_windows_terminal_emits_osc_52_once_in_a_remote_session() {
    let host = wsl_host(&[
        ("WT_SESSION", "session"),
        ("SSH_CONNECTION", "client server"),
    ]);
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert!(host.calls.lock().unwrap().is_empty());
    assert_eq!(host.terminal.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn wsl_in_windows_terminal_uses_powershell_for_oversized_osc_52_payloads() {
    let host = wsl_host(&[("WT_SESSION", "session")]).with_handler(|name, _, _| {
        Some(if name == "wslpath" {
            b"C:\\clip.txt".to_vec()
        } else {
            Vec::new()
        })
    });
    copy_to_clipboard(&host, &"x".repeat(80_000)).await.unwrap();
    assert_eq!(host.command_names(), ["wslpath", "powershell.exe"]);
    assert!(host.terminal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn wsl_with_a_display_prefers_the_linux_clipboard_tools() {
    let host = wsl_host(&[("WAYLAND_DISPLAY", "wayland-0")]);
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert_eq!(host.command_names(), ["wl-copy"]);
    assert!(host.terminal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reports_the_wayland_clipboard_tool_instead_of_the_x11_fallback() {
    let host = FakeHost::new(
        HostPlatform::Linux,
        &[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")],
    )
    .with_handler(|_, _, _| None);
    let error = copy_to_clipboard(&host, "hello").await.unwrap_err();
    assert_eq!(
        error.0,
        "Clipboard unavailable: install `wl-clipboard` (`wl-copy`) or check Wayland access"
    );
    assert_eq!(host.command_names(), ["wl-copy", "xclip", "xsel"]);
}

#[tokio::test]
async fn termux_on_android_writes_through_termux_clipboard_set() {
    let mut host = FakeHost::new(HostPlatform::Android, &[("TERMUX_VERSION", "0.119")]);
    host.native = None;
    copy_to_clipboard(&host, "hello").await.unwrap();
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "termux-clipboard-set");
    assert_eq!(
        calls[0].2,
        ClipboardCommandOptions::with_input("hello", 5000)
    );
    assert!(host.terminal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reports_the_termux_api_requirement_on_android() {
    let mut host = FakeHost::new(HostPlatform::Android, &[("TERMUX_VERSION", "0.119")])
        .with_handler(|_, _, _| None);
    host.native = None;
    let error = copy_to_clipboard(&host, "hello").await.unwrap_err();
    assert_eq!(
        error.0,
        "Clipboard unavailable: install the Termux:API app and `termux-api` package"
    );
}

#[tokio::test]
async fn uses_osc_52_when_native_and_command_writes_fail_in_a_remote_session() {
    let host = FakeHost::new(HostPlatform::Darwin, &[("SSH_CONNECTION", "client server")])
        .with_handler(|_, _, _| None);
    *host.native().set_text_result.lock().unwrap() = Err(ClipboardError("native failed".into()));
    copy_to_clipboard(&host, "hello").await.unwrap();
    assert_eq!(host.terminal.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn does_not_emit_oversized_osc_52_payloads() {
    let host = FakeHost::new(HostPlatform::Darwin, &[("SSH_CONNECTION", "client server")])
        .with_handler(|_, _, _| None);
    *host.native().set_text_result.lock().unwrap() = Err(ClipboardError("native failed".into()));
    let error = copy_to_clipboard(&host, &"x".repeat(80_000))
        .await
        .unwrap_err();
    assert_eq!(
        error.0,
        "Clipboard unavailable: text exceeds the OSC 52 size limit"
    );
    assert!(host.terminal.lock().unwrap().is_empty());
}
