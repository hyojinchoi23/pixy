use std::sync::atomic::Ordering;

use pixy_core::utils::{
    clipboard::{ClipboardError, NativeImage},
    clipboard_command::ClipboardCommandOptions,
    clipboard_image::{ClipboardImage, read_clipboard_image},
    platform::HostPlatform,
};
use pixy_identity::TEMP_WSL_CLIPBOARD_PREFIX;

use super::{clipboard_host::FakeHost, image_fixtures::tiny_bmp_1x1_red_24bpp};

const PNG: [u8; 16] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52,
];

fn png_image() -> ClipboardImage {
    ClipboardImage {
        bytes: PNG.to_vec(),
        mime_type: "image/png".into(),
    }
}

fn host(platform: HostPlatform, env: &[(&str, &str)]) -> FakeHost {
    let host = FakeHost::new(platform, env).with_handler(|_, _, _| None);
    *host.native().image.lock().unwrap() = Ok(NativeImage::Bytes(Some(PNG.to_vec())));
    host
}

fn is_listing(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--list-types" || arg == "TARGETS")
}

#[tokio::test]
async fn command_image_presence_stops_fallback() {
    for (command, env) in [
        (
            "wl-paste",
            &[("WAYLAND_DISPLAY", "1"), ("DISPLAY", ":0")][..],
        ),
        ("xclip", &[("DISPLAY", ":0")][..]),
    ] {
        for present in [true, false] {
            let expected_command = command;
            let host =
                FakeHost::new(HostPlatform::Linux, env).with_handler(move |name, args, _| {
                    assert_eq!(name, expected_command);
                    Some(if is_listing(args) {
                        if present {
                            b"text/plain\nimage/png\n".to_vec()
                        } else {
                            b"text/plain\n".to_vec()
                        }
                    } else {
                        PNG.to_vec()
                    })
                });
            let result = read_clipboard_image(&host).await.unwrap();
            assert_eq!(result, present.then(png_image));
            assert_eq!(
                host.calls.lock().unwrap().len(),
                if present { 2 } else { 1 }
            );
            assert_eq!(host.native_lookups.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn x11_does_not_probe_image_types_when_targets_fails() {
    let host =
        FakeHost::new(HostPlatform::Linux, &[("DISPLAY", ":0")]).with_handler(|_, args, _| {
            if args.iter().any(|arg| arg == "TARGETS") {
                None
            } else {
                Some(b"hello".to_vec())
            }
        });
    *host.native().image.lock().unwrap() = Ok(NativeImage::Bytes(None));
    assert_eq!(read_clipboard_image(&host).await.unwrap(), None);
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "xclip");
    assert_eq!(
        calls[0].1,
        ["-selection", "clipboard", "-t", "TARGETS", "-o"]
    );
    assert_eq!(calls[0].2, ClipboardCommandOptions::with_timeout(1000));
    assert_eq!(host.native().image_reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn x11_does_not_probe_unadvertised_image_types() {
    let host =
        FakeHost::new(HostPlatform::Linux, &[("DISPLAY", ":0")]).with_handler(|_, args, _| {
            if args.iter().any(|arg| arg == "TARGETS") {
                Some(b"image/png\n".to_vec())
            } else if args.iter().any(|arg| arg == "image/png") {
                None
            } else {
                Some(b"hello".to_vec())
            }
        });
    *host.native().image.lock().unwrap() = Ok(NativeImage::Bytes(None));
    assert_eq!(read_clipboard_image(&host).await.unwrap(), None);
    let fourth: Vec<String> = host
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, args, _)| args[3].clone())
        .collect();
    assert_eq!(fourth, ["TARGETS", "image/png"]);
    assert_eq!(host.native().image_reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn native_x11_result_stops_fallback() {
    for bytes in [Some(PNG.to_vec()), None, Some(Vec::new())] {
        let host = host(HostPlatform::Linux, &[("DISPLAY", ":0")]);
        *host.native().image.lock().unwrap() = Ok(NativeImage::Bytes(bytes.clone()));
        let expected = bytes.filter(|bytes| !bytes.is_empty()).map(|_| png_image());
        assert_eq!(read_clipboard_image(&host).await.unwrap(), expected);
        assert_eq!(host.native_lookups.load(Ordering::SeqCst), 1);
        assert_eq!(host.native().image_reads.load(Ordering::SeqCst), 1);
        assert_eq!(host.command_names(), ["xclip"]);
    }
}

#[tokio::test]
async fn wayland_falls_back_to_x11_after_native_failures() {
    let host = FakeHost::new(HostPlatform::Linux, &[("WAYLAND_DISPLAY", "1")]).with_handler(
        |command, args, _| {
            if command == "wl-paste" {
                None
            } else if args.iter().any(|arg| arg == "TARGETS") {
                Some(b"image/png\n".to_vec())
            } else {
                Some(PNG.to_vec())
            }
        },
    );
    assert_eq!(
        read_clipboard_image(&host).await.unwrap(),
        Some(png_image())
    );
    assert_eq!(host.native_lookups.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn wsl_tries_powershell_before_a_broken_native_x11_bridge() {
    let temporary = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let recorded = temporary.clone();
    let host = FakeHost::new(HostPlatform::Linux, &[("WSL_DISTRO_NAME", "Ubuntu")]).with_handler(
        move |command, args, _| match command {
            "wl-paste" | "xclip" => None,
            "wslpath" => {
                *recorded.lock().unwrap() = Some(args[1].clone());
                Some(b"C:\\Users\\example\\O'Hare\\clip.png\n".to_vec())
            }
            "powershell.exe" => {
                assert!(args[2].contains("$path = 'C:\\Users\\example\\O''Hare\\clip.png'"));
                let path = recorded
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("wslpath runs before powershell.exe");
                std::fs::write(path, PNG).unwrap();
                Some(b"ok\n".to_vec())
            }
            other => panic!("Unexpected command: {other}"),
        },
    );
    *host.native().image.lock().unwrap() = Err(ClipboardError("Broken X11 bridge".into()));
    assert_eq!(
        read_clipboard_image(&host).await.unwrap(),
        Some(png_image())
    );
    assert_eq!(host.native_lookups.load(Ordering::SeqCst), 0);
    let path = temporary.lock().unwrap();
    let path = std::path::Path::new(path.as_deref().unwrap());
    let basename = path.file_name().unwrap().to_str().unwrap();
    assert!(basename.starts_with(&format!("{TEMP_WSL_CLIPBOARD_PREFIX}-")));
    assert!(basename.ends_with(".png"));
    assert!(!path.exists());
}

#[tokio::test]
async fn reads_the_native_image_once_on_darwin_and_win32() {
    for platform in [HostPlatform::Darwin, HostPlatform::Win32] {
        let cases = [
            (NativeImage::Bytes(Some(PNG.to_vec())), Some(png_image())),
            (NativeImage::Bytes(None), None),
            (NativeImage::Bytes(Some(Vec::new())), None),
            (NativeImage::Unavailable, None),
        ];
        for (native, expected) in cases {
            let host = host(platform, &[]);
            *host.native().image.lock().unwrap() = Ok(native);
            assert_eq!(read_clipboard_image(&host).await.unwrap(), expected);
            assert_eq!(host.native().image_reads.load(Ordering::SeqCst), 1);
            assert!(host.calls.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn returns_none_without_a_native_helper() {
    let mut host = host(HostPlatform::Win32, &[]);
    let native = host.native.take().unwrap();
    assert_eq!(read_clipboard_image(&host).await.unwrap(), None);
    assert_eq!(native.image_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn propagates_native_transfer_errors_without_fallback() {
    for platform in [HostPlatform::Linux, HostPlatform::Win32] {
        let host = host(platform, &[("WAYLAND_DISPLAY", "1"), ("DISPLAY", ":0")]);
        let error = ClipboardError("Native clipboard operation failed".into());
        *host.native().image.lock().unwrap() = Err(error.clone());
        assert_eq!(read_clipboard_image(&host).await.unwrap_err(), error);
        let expected: &[&str] = if platform == HostPlatform::Linux {
            &["wl-paste", "xclip"]
        } else {
            &[]
        };
        assert_eq!(host.command_names(), expected);
    }
}

#[tokio::test]
async fn termux_does_not_read_image_clipboards() {
    let host = host(HostPlatform::Linux, &[("TERMUX_VERSION", "0.119")]);
    assert_eq!(read_clipboard_image(&host).await.unwrap(), None);
    assert_eq!(host.native_lookups.load(Ordering::SeqCst), 0);
    assert!(host.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn converts_command_and_native_bmp_to_png() {
    let bmp = tiny_bmp_1x1_red_24bpp();
    for platform in [HostPlatform::Linux, HostPlatform::Win32] {
        let command_bmp = bmp.clone();
        let host = FakeHost::new(platform, &[("WAYLAND_DISPLAY", "wayland-0")]).with_handler(
            move |command, args, _| {
                if command == "wl-paste" && args.iter().any(|arg| arg == "--list-types") {
                    Some(b"image/bmp\n".to_vec())
                } else if command == "wl-paste" && args.iter().any(|arg| arg == "image/bmp") {
                    Some(command_bmp.clone())
                } else {
                    None
                }
            },
        );
        *host.native().image.lock().unwrap() = Ok(NativeImage::Bytes(Some(bmp.clone())));
        let image = read_clipboard_image(&host).await.unwrap().unwrap();
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(&image.bytes[..4], &[0x89, 0x50, 0x4e, 0x47]);
    }
}
