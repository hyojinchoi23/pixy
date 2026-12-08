use tauri::plugin::{Builder, TauriPlugin};
use tauri::{Manager, Runtime, Url};

const MAIN_WEBVIEW: &str = "main";

#[derive(Debug, PartialEq, Eq)]
struct Origin<'a> {
    scheme: &'a str,
    host: Option<&'a str>,
    port: Option<u16>,
}

impl<'a> Origin<'a> {
    fn of(url: &'a Url) -> Self {
        Self {
            scheme: url.scheme(),
            host: url.host_str(),
            port: url.port_or_known_default(),
        }
    }
}

#[cfg(not(windows))]
const BUNDLED: Origin<'static> = Origin {
    scheme: "tauri",
    host: Some("localhost"),
    port: None,
};

#[cfg(windows)]
const BUNDLED: Origin<'static> = Origin {
    scheme: "http",
    host: Some("tauri.localhost"),
    port: Some(80),
};

fn stays_in_app(dev_url: Option<&Url>, target: &Url) -> bool {
    let own = match dev_url {
        Some(dev_url) => Origin::of(dev_url),
        None => BUNDLED,
    };
    Origin::of(target) == own
}

pub fn guard<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("navigation-guard")
        .on_navigation(|webview, target| {
            if webview.label() != MAIN_WEBVIEW {
                return true;
            }
            let config = webview.config();
            let dev_url = config.build.dev_url.as_ref().filter(|_| tauri::is_dev());
            stays_in_app(dev_url, target)
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn dev_allows_only_the_dev_server_origin() {
        let dev = url("http://localhost:1420");
        assert!(stays_in_app(Some(&dev), &url("http://localhost:1420/")));
        assert!(stays_in_app(
            Some(&dev),
            &url("http://localhost:1420/index.html#session")
        ));
        for other in [
            "http://localhost:1421/",
            "https://localhost:1420/",
            "http://127.0.0.1:1420/",
            "https://example.com/",
            "file:///etc/passwd",
            "tauri://localhost/",
        ] {
            assert!(!stays_in_app(Some(&dev), &url(other)), "{other}");
        }
    }

    #[test]
    fn release_allows_only_the_bundled_origin() {
        let own = if cfg!(windows) {
            "http://tauri.localhost/index.html"
        } else {
            "tauri://localhost/index.html"
        };
        assert!(stays_in_app(None, &url(own)));
        for other in [
            "https://example.com/",
            "http://localhost:1420/",
            "https://tauri.localhost/",
            "tauri://evil.example/",
            "about:blank",
        ] {
            assert!(!stays_in_app(None, &url(other)), "{other}");
        }
    }
}
