use pixy_identity::{
    ENV_CACHE_RETENTION, ENV_OAUTH_CALLBACK_HOST, ENV_OFFLINE, EnvKey,
    product_env::{CacheRetention, Offline, ProductEnv, TerminalImageProtocol},
};

#[test]
fn ai_options_read_only_the_product_keys() {
    let legacy = ProductEnv::from_lookup(|name: &str| match name {
        "PI_CACHE_RETENTION" => Some("long"),
        "PI_OAUTH_CALLBACK_HOST" => Some("legacy-host"),
        _ => None,
    });
    assert_eq!(legacy.cache_retention(), None);
    assert_eq!(legacy.oauth_callback_host(), None);

    for (host, expected) in [
        (None, None),
        (Some(""), None),
        (Some("localhost"), Some("localhost")),
    ] {
        let product = ProductEnv::from_lookup(|name: &str| match name {
            ENV_CACHE_RETENTION => Some("long"),
            ENV_OAUTH_CALLBACK_HOST => host,
            _ => None,
        });
        assert_eq!(product.cache_retention(), Some(CacheRetention::Long));
        assert_eq!(product.oauth_callback_host(), expected);
    }
}

#[test]
fn parses_each_option_with_its_own_value_rules() {
    for (raw, offline, startup, retention, image, status) in [
        (
            None,
            Offline::Unset,
            false,
            None,
            TerminalImageProtocol::Auto,
            None,
        ),
        (
            Some(""),
            Offline::Empty,
            false,
            None,
            TerminalImageProtocol::Auto,
            None,
        ),
        (
            Some("YES"),
            Offline::Enabled,
            true,
            None,
            TerminalImageProtocol::Auto,
            None,
        ),
        (
            Some("1"),
            Offline::Enabled,
            true,
            None,
            TerminalImageProtocol::Auto,
            Some(true),
        ),
        (
            Some("0"),
            Offline::Other,
            false,
            None,
            TerminalImageProtocol::Disabled,
            Some(false),
        ),
        (
            Some("long"),
            Offline::Other,
            false,
            Some(CacheRetention::Long),
            TerminalImageProtocol::Auto,
            None,
        ),
        (
            Some("LONG"),
            Offline::Other,
            false,
            None,
            TerminalImageProtocol::Auto,
            None,
        ),
        (
            Some("KiTtY"),
            Offline::Other,
            false,
            None,
            TerminalImageProtocol::Kitty,
            None,
        ),
        (
            Some("ITERM2"),
            Offline::Other,
            false,
            None,
            TerminalImageProtocol::Iterm2,
            None,
        ),
        (
            Some("none"),
            Offline::Other,
            false,
            None,
            TerminalImageProtocol::Disabled,
            None,
        ),
    ] {
        let product = ProductEnv::from_lookup(|_: &str| raw);
        assert_eq!(product.offline(), offline);
        assert_eq!(product.offline().is_present(), raw.is_some());
        assert_eq!(
            product.offline().is_non_empty(),
            raw.is_some_and(|value| !value.is_empty())
        );
        assert_eq!(product.startup_benchmark(), startup);
        assert_eq!(product.cache_retention(), retention);
        assert_eq!(product.package_dir(), raw.filter(|value| !value.is_empty()));
        assert_eq!(product.terminal_image_protocol(), image);
        assert_eq!(product.program_status(), status);
        assert_eq!(product.hyperlinks(), status);
        assert_eq!(product.true_color(), status);
        assert_eq!(product.tui_debug(), status == Some(true));
        assert_eq!(product.tui_debug_redraw(), status == Some(true));
        assert_eq!(product.clipboard_osc52(), status == Some(true));
        assert_eq!(product.tui_esc_timeout(), raw);
        assert_eq!(
            product.tui_write_log(),
            raw.filter(|value| !value.is_empty())
        );
    }
}

#[test]
fn terminal_and_clipboard_keys_accept_only_the_product_spelling() {
    for (key, original) in [
        (EnvKey::ClipboardOsc52, "PI_CLIPBOARD_OSC52"),
        (EnvKey::ProgramStatus, "PI_PROGRAM_STATUS"),
        (EnvKey::TuiEscTimeout, "PI_TUI_ESC_TIMEOUT"),
        (EnvKey::TuiWriteLog, "PI_TUI_WRITE_LOG"),
        (EnvKey::Hyperlinks, "PI_HYPERLINKS"),
        (EnvKey::ImageProtocol, "PI_IMAGE_PROTOCOL"),
        (EnvKey::TrueColor, "PI_TRUE_COLOR"),
        (EnvKey::TuiDebug, "PI_TUI_DEBUG"),
        (EnvKey::TuiDebugRedraw, "PI_TUI_DEBUG_REDRAW"),
    ] {
        let original_only = ProductEnv::from_lookup(|name: &str| (name == original).then_some("1"));
        assert_eq!(original_only.get(key), None);
        let both = ProductEnv::from_lookup(|name: &str| {
            if name == key.name() {
                Some("0")
            } else {
                (name == original).then_some("1")
            }
        });
        assert_eq!(both.get(key), Some("0"));
    }
}

#[test]
fn selects_only_the_configured_spelling() {
    let lookup = |name: &str| match name {
        "PI_OFFLINE" => Some("yes"),
        ENV_OFFLINE => Some(""),
        _ => None,
    };
    assert_eq!(ProductEnv::from_lookup(lookup).offline(), Offline::Empty);
    assert_eq!(
        ProductEnv::with_key_names(lookup, |_| "PI_OFFLINE").offline(),
        Offline::Enabled
    );
    let only_legacy = |name: &str| (name == "PI_OFFLINE").then_some("yes");
    assert_eq!(
        ProductEnv::from_lookup(only_legacy).offline(),
        Offline::Unset
    );
}

#[test]
fn core_options_request_only_product_keys() {
    for key in [
        EnvKey::Offline,
        EnvKey::SelfUpdateCommand,
        EnvKey::SkipVersionCheck,
        EnvKey::StartupBenchmark,
        EnvKey::Timing,
        EnvKey::Experimental,
        EnvKey::RadiusGateway,
        EnvKey::CodemodeMaxWorkers,
        EnvKey::ClearOnShrink,
        EnvKey::HardwareCursor,
    ] {
        let product = ProductEnv::from_lookup(|name: &str| (name == key.name()).then_some("1"));
        assert_eq!(product.get(key), Some("1"), "{key:?}");
    }
}
