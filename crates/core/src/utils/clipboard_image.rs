use pixy_identity::TEMP_WSL_CLIPBOARD_PREFIX;
use uuid::Uuid;

use super::{
    clipboard::{ClipboardError, ClipboardHost, NativeImage},
    clipboard_command::ClipboardCommandOptions,
    image_convert::convert_image_bytes_to_png,
    mime::detect_supported_image_mime_type,
    platform::HostPlatform,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardImage {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

const SUPPORTED_IMAGE_MIME_TYPES: [&str; 4] =
    ["image/png", "image/jpeg", "image/webp", "image/gif"];
const DEFAULT_LIST_TIMEOUT_MS: u64 = 1000;
const DEFAULT_POWERSHELL_TIMEOUT_MS: u64 = 5000;

/// The result of one backend: `Failed` falls through to the next backend, `Empty` stops the search.
enum Backend {
    Failed,
    Empty,
    Image(ClipboardImage),
}

pub fn is_wayland_session(host: &dyn ClipboardHost) -> bool {
    host.env("WAYLAND_DISPLAY")
        .is_some_and(|value| !value.is_empty())
        || host.env("XDG_SESSION_TYPE").as_deref() == Some("wayland")
}

fn base_mime_type(mime_type: &str) -> String {
    super::text::trim_js(mime_type.split(';').next().unwrap_or(mime_type)).to_lowercase()
}

pub fn extension_for_image_mime_type(mime_type: &str) -> Option<&'static str> {
    match base_mime_type(mime_type).as_str() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

fn select_preferred_image_mime_type(mime_types: &[String]) -> Option<String> {
    let normalized: Vec<(String, String)> = mime_types
        .iter()
        .map(|mime| super::text::trim_js(mime).to_owned())
        .filter(|mime| !mime.is_empty())
        .map(|mime| {
            let base = base_mime_type(&mime);
            (mime, base)
        })
        .collect();
    for preferred in SUPPORTED_IMAGE_MIME_TYPES {
        if let Some((raw, _)) = normalized.iter().find(|(_, base)| base == preferred) {
            return Some(raw.clone());
        }
    }
    normalized
        .into_iter()
        .find(|(_, base)| base.starts_with("image/"))
        .map(|(raw, _)| raw)
}

fn is_supported_image_mime_type(mime_type: &str) -> bool {
    SUPPORTED_IMAGE_MIME_TYPES.contains(&base_mime_type(mime_type).as_str())
}

fn split_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .split('\n')
        .map(|line| super::text::trim_js(line.trim_end_matches('\r')).to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// An empty Wayland clipboard must not fall through to stale X11 clipboard contents.
async fn read_via_wl_paste(host: &dyn ClipboardHost) -> Backend {
    let list = host
        .run_command(
            "wl-paste",
            &args(&["--list-types"]),
            &ClipboardCommandOptions::with_timeout(DEFAULT_LIST_TIMEOUT_MS),
        )
        .await;
    let Some(list) = list else {
        return Backend::Failed;
    };
    let Some(selected) = select_preferred_image_mime_type(&split_lines(&list)) else {
        return Backend::Empty;
    };
    let data = host
        .run_command(
            "wl-paste",
            &args(&["--type", &selected, "--no-newline"]),
            &ClipboardCommandOptions::default(),
        )
        .await;
    match data {
        None => Backend::Failed,
        Some(data) if data.is_empty() => Backend::Empty,
        Some(data) => Backend::Image(ClipboardImage {
            bytes: data,
            mime_type: base_mime_type(&selected),
        }),
    }
}

/// On WSL, the Linux clipboard does not receive image data from Windows screenshots (Win+Shift+S).
/// PowerShell can access the Windows clipboard directly, so it is used as a fallback.
async fn read_via_power_shell(host: &dyn ClipboardHost) -> Option<ClipboardImage> {
    let tmp_file = host.temp_dir().join(format!(
        "{TEMP_WSL_CLIPBOARD_PREFIX}-{}.png",
        Uuid::new_v4()
    ));
    let _cleanup = super::clipboard::TempFileGuard::new(tmp_file.clone());
    async {
        let wslpath_args = vec!["-w".to_owned(), tmp_file.to_string_lossy().into_owned()];
        let win_path_bytes = host
            .run_command("wslpath", &wslpath_args, &ClipboardCommandOptions::with_timeout(DEFAULT_LIST_TIMEOUT_MS))
            .await?;
        let win_path = super::text::trim_js(&String::from_utf8_lossy(&win_path_bytes)).to_owned();
        if win_path.is_empty() {
            return None;
        }
        let quoted = win_path.replace('\'', "''");
        let script = [
            "Add-Type -AssemblyName System.Windows.Forms".to_owned(),
            "Add-Type -AssemblyName System.Drawing".to_owned(),
            format!("$path = '{quoted}'"),
            "$img = [System.Windows.Forms.Clipboard]::GetImage()".to_owned(),
            "if ($img) { $img.Save($path, [System.Drawing.Imaging.ImageFormat]::Png); Write-Output 'ok' } else { Write-Output 'empty' }".to_owned(),
        ]
        .join("; ");
        let result = host
            .run_command(
                "powershell.exe",
                &args(&["-NoProfile", "-Command", &script]),
                &ClipboardCommandOptions::with_timeout(DEFAULT_POWERSHELL_TIMEOUT_MS),
            )
            .await?;
        if super::text::trim_js(&String::from_utf8_lossy(&result)) != "ok" {
            return None;
        }
        let bytes = std::fs::read(&tmp_file).ok()?;
        if bytes.is_empty() {
            return None;
        }
        Some(ClipboardImage {
            bytes,
            mime_type: "image/png".into(),
        })
    }
    .await
}

async fn read_via_xclip(host: &dyn ClipboardHost) -> Backend {
    let targets = host
        .run_command(
            "xclip",
            &args(&["-selection", "clipboard", "-t", "TARGETS", "-o"]),
            &ClipboardCommandOptions::with_timeout(DEFAULT_LIST_TIMEOUT_MS),
        )
        .await;
    let Some(targets) = targets else {
        return Backend::Failed;
    };
    let Some(preferred) = select_preferred_image_mime_type(&split_lines(&targets)) else {
        return Backend::Empty;
    };
    let data = host
        .run_command(
            "xclip",
            &args(&["-selection", "clipboard", "-t", &preferred, "-o"]),
            &ClipboardCommandOptions::default(),
        )
        .await;
    match data {
        None => Backend::Failed,
        Some(data) if data.is_empty() => Backend::Empty,
        Some(data) => Backend::Image(ClipboardImage {
            bytes: data,
            mime_type: base_mime_type(&preferred),
        }),
    }
}

async fn read_via_native(host: &dyn ClipboardHost) -> Result<Backend, ClipboardError> {
    let Some(native) = host.native_clipboard() else {
        return Ok(Backend::Failed);
    };
    Ok(match native.get_image().await? {
        NativeImage::Unavailable => Backend::Failed,
        NativeImage::Bytes(None) => Backend::Empty,
        NativeImage::Bytes(Some(bytes)) if bytes.is_empty() => Backend::Empty,
        NativeImage::Bytes(Some(bytes)) => {
            let mime_type = detect_supported_image_mime_type(&bytes)
                .unwrap_or("application/octet-stream")
                .to_owned();
            Backend::Image(ClipboardImage { bytes, mime_type })
        }
    })
}

/// Read an image from the clipboard. Native transfer errors propagate without falling back.
pub async fn read_clipboard_image(
    host: &dyn ClipboardHost,
) -> Result<Option<ClipboardImage>, ClipboardError> {
    if host
        .env("TERMUX_VERSION")
        .is_some_and(|value| !value.is_empty())
    {
        return Ok(None);
    }
    let mut result: Backend;
    if host.platform() == HostPlatform::Linux {
        let wsl = host.is_wsl();
        result = Backend::Failed;
        if is_wayland_session(host) || wsl {
            result = read_via_wl_paste(host).await;
        }
        if matches!(result, Backend::Failed) {
            result = read_via_xclip(host).await;
        }
        if wsl
            && !matches!(result, Backend::Image(_))
            && let Some(image) = read_via_power_shell(host).await
        {
            result = Backend::Image(image);
        }
        if matches!(result, Backend::Failed) {
            result = read_via_native(host).await?;
        }
    } else {
        result = read_via_native(host).await?;
    }
    let Backend::Image(image) = result else {
        return Ok(None);
    };
    if !is_supported_image_mime_type(&image.mime_type) {
        let Some(png) = convert_image_bytes_to_png(&image.bytes) else {
            return Ok(None);
        };
        return Ok(Some(ClipboardImage {
            bytes: png,
            mime_type: "image/png".into(),
        }));
    }
    Ok(Some(image))
}
