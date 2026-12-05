use std::{
    fs,
    path::{Path, PathBuf},
};

use pixy_ai::types::ThinkingLevel;
use pixy_core::{
    config::{AppConfig, CONFIG_DIR_NAME},
    core::{
        http_dispatcher::DEFAULT_HTTP_IDLE_TIMEOUT_MS,
        session_environment::SessionEnvironment,
        settings_defaults,
        settings_manager::{
            RetrySettings, Settings, SettingsManager, SettingsManagerCreateOptions, SettingsScope,
            TuiMode, WheelScrollLines, default_external_editor_command,
        },
    },
};
use pixy_identity::{ENV_CLEAR_ON_SHRINK, ENV_HARDWARE_CURSOR};
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    environment: SessionEnvironment,
    agent: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let agent = dir.path().join("agent");
        let project = dir.path().join("project").join(CONFIG_DIR_NAME);
        let environment = SessionEnvironment::new(dir.path().join("project"), dir.path(), |_| None)
            .with_app_config(AppConfig::from_package_json("{}").unwrap());
        fs::create_dir_all(&agent).unwrap();
        fs::create_dir_all(&project).unwrap();
        Self {
            _dir: dir,
            environment,
            agent,
            project,
        }
    }

    fn create(&self) -> SettingsManager {
        self.create_with_trust(true)
    }

    fn create_with_trust(&self, project_trusted: bool) -> SettingsManager {
        SettingsManager::create(
            &self.environment,
            Some(&self.agent),
            SettingsManagerCreateOptions { project_trusted },
        )
        .unwrap()
    }

    fn set_global(&self, value: Value) {
        write(&self.agent.join("settings.json"), value);
    }

    fn set_project(&self, value: Value) {
        write(&self.project.join("settings.json"), value);
    }

    fn saved(&self) -> Value {
        read(&self.agent.join("settings.json"))
    }
}

fn write(path: &Path, value: Value) {
    fs::write(path, value.to_string()).unwrap();
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn in_memory(settings: Value) -> SettingsManager {
    SettingsManager::in_memory(
        &SessionEnvironment::new("/", "/", |_| None),
        settings.as_object().unwrap().clone(),
        Default::default(),
    )
}

#[test]
fn terminal_settings_override_product_environment_defaults() {
    let environment = SessionEnvironment::new("/", "/", |name| {
        matches!(name, ENV_CLEAR_ON_SHRINK | ENV_HARDWARE_CURSOR).then(|| "1".to_owned())
    });
    let defaults = SettingsManager::in_memory(&environment, Settings::new(), Default::default());
    assert!(defaults.get_clear_on_shrink());
    assert!(defaults.get_show_hardware_cursor());

    let explicit = json!({"terminal": {"clearOnShrink": false}, "showHardwareCursor": false});
    let settings = SettingsManager::in_memory(
        &environment,
        explicit.as_object().unwrap().clone(),
        Default::default(),
    );
    assert!(!settings.get_clear_on_shrink());
    assert!(!settings.get_show_hardware_cursor());
}

#[test]
fn preserves_enabled_models_when_changing_thinking_level() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark", "defaultModel": "claude-sonnet"}));
    let mut manager = fixture.create();

    let mut external = fixture.saved();
    external["enabledModels"] = json!(["claude-opus-4-5", "gpt-5.2-codex"]);
    fixture.set_global(external);
    manager.set_default_thinking_level(ThinkingLevel::High);

    let saved = fixture.saved();
    assert_eq!(
        saved["enabledModels"],
        json!(["claude-opus-4-5", "gpt-5.2-codex"])
    );
    assert_eq!(saved["defaultThinkingLevel"], "high");
    assert_eq!(saved["theme"], "dark");
    assert_eq!(saved["defaultModel"], "claude-sonnet");
}

#[test]
fn preserves_custom_settings_when_changing_theme() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"defaultModel": "claude-sonnet"}));
    let mut manager = fixture.create();

    let mut external = fixture.saved();
    external["shellPath"] = json!("/bin/zsh");
    external["extensions"] = json!(["/path/to/extension.ts"]);
    fixture.set_global(external);
    manager.set_theme("light");

    let saved = fixture.saved();
    assert_eq!(saved["shellPath"], "/bin/zsh");
    assert_eq!(saved["extensions"], json!(["/path/to/extension.ts"]));
    assert_eq!(saved["theme"], "light");
}

#[test]
fn lets_in_memory_changes_override_file_changes_for_same_key() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    let mut manager = fixture.create();
    let mut external = fixture.saved();
    external["defaultThinkingLevel"] = json!("low");
    fixture.set_global(external);

    manager.set_default_thinking_level(ThinkingLevel::High);
    assert_eq!(fixture.saved()["defaultThinkingLevel"], "high");
}

#[test]
fn creates_one_global_device_id_and_reuses_it_in_later_processes() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    fixture.set_project(json!({"deviceId": "project-device"}));
    let mut first = fixture.create();

    let device_id = first.get_or_create_device_id();
    assert_eq!(
        uuid::Uuid::parse_str(&device_id).unwrap().to_string(),
        device_id
    );
    assert_eq!(first.get_or_create_device_id(), device_id);
    assert_eq!(fixture.create().get_or_create_device_id(), device_id);
    assert_eq!(
        fixture.saved(),
        json!({"theme": "dark", "deviceId": device_id})
    );
}

#[test]
fn keeps_local_only_extensions_in_extensions_array() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"extensions": ["/local/ext.ts", "./relative/ext.ts"]}));
    let manager = fixture.create();

    assert!(manager.get_packages().is_empty());
    assert_eq!(
        manager.get_extension_paths(),
        ["/local/ext.ts", "./relative/ext.ts"]
    );
}

#[test]
fn handles_packages_with_filtering_objects() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"packages": ["npm:simple-pkg", {
        "source": "npm:shitty-extensions", "extensions": ["extensions/oracle.ts"], "skills": []
    }]}));
    let packages = fixture.create().get_packages();

    assert_eq!(packages.len(), 2);
    assert_eq!(packages[0], "npm:simple-pkg");
    assert_eq!(
        packages[1],
        json!({
            "source": "npm:shitty-extensions", "extensions": ["extensions/oracle.ts"], "skills": []
        })
    );
}

#[test]
fn fills_in_defaults_for_unset_notices() {
    let manager = in_memory(json!({"notices": {"cacheMisses": true}}));
    let mut expected = settings_defaults::notices();
    expected.insert("cacheMisses".into(), json!(true));
    assert_eq!(manager.get_notices(), expected);
}

#[test]
fn migrates_show_cache_miss_notices_to_every_notice_and_drops_it_on_save() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"showCacheMissNotices": false}));
    let mut manager = fixture.create();
    assert_eq!(
        Value::Object(manager.get_notices()),
        json!({
            "cacheMisses": false, "cacheWarming": false, "compactionCosts": false, "reasoningDrops": false
        })
    );

    manager.set_notice("reasoningDrops", true);
    assert_eq!(
        fixture.saved(),
        json!({
            "notices": {"cacheMisses": false, "cacheWarming": false, "compactionCosts": false, "reasoningDrops": true}
        })
    );
}

#[test]
fn writes_only_the_toggled_notice_to_global_settings() {
    let fixture = Fixture::new();
    fixture.set_project(json!({"notices": {"cacheMisses": false}}));
    let mut manager = fixture.create();

    manager.set_notice("cacheWarming", false);
    assert_eq!(fixture.saved(), json!({"notices": {"cacheWarming": false}}));
    let mut expected = settings_defaults::notices();
    expected.insert("cacheMisses".into(), json!(false));
    expected.insert("cacheWarming".into(), json!(false));
    assert_eq!(manager.get_notices(), expected);
}

#[test]
fn keeps_notices_already_set_over_the_legacy_setting() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"showCacheMissNotices": true, "notices": {"cacheWarming": false}}));
    assert_eq!(
        Value::Object(fixture.create().get_notices()),
        json!({
            "cacheMisses": true, "cacheWarming": false, "compactionCosts": true, "reasoningDrops": true
        })
    );
}

#[test]
fn reloads_global_settings_from_disk() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark", "extensions": ["/before.ts"]}));
    let mut manager = fixture.create();

    fixture.set_global(
        json!({"theme": "light", "extensions": ["/after.ts"], "defaultModel": "claude-sonnet"}),
    );
    manager.reload();

    assert_eq!(manager.get_theme(), Some("light"));
    assert_eq!(manager.get_extension_paths(), ["/after.ts"]);
    assert_eq!(manager.get_default_model(), Some("claude-sonnet"));
}

#[test]
fn keeps_previous_settings_and_reports_the_file_path_when_the_file_is_invalid() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    let mut manager = fixture.create();

    let path = fixture.agent.join("settings.json");
    fs::write(&path, "{ invalid json").unwrap();
    manager.reload();

    assert_eq!(manager.get_theme(), Some("dark"));
    let errors = manager.drain_errors();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].scope, SettingsScope::Global);
    assert_eq!(errors[0].path.as_deref(), Some(path.as_path()));
}

#[test]
fn stores_slash_separated_automatic_theme_settings_separately_from_fixed_theme_names() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "light/dark"}));
    let mut manager = fixture.create();

    assert_eq!(manager.get_theme(), None);
    assert_eq!(manager.get_theme_setting(), Some("light/dark"));
    manager.set_theme("solarized-light/tokyo-night");
    assert_eq!(fixture.saved()["theme"], "solarized-light/tokyo-night");
}

#[test]
fn collects_and_clears_load_errors_via_drain_errors() {
    let fixture = Fixture::new();
    let global = fixture.agent.join("settings.json");
    let project = fixture.project.join("settings.json");
    fs::write(&global, "{ invalid global json").unwrap();
    fs::write(&project, "{ invalid project json").unwrap();

    let mut manager = fixture.create();
    let errors = manager.drain_errors();
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].scope, SettingsScope::Global);
    assert_eq!(errors[0].path.as_deref(), Some(global.as_path()));
    assert_eq!(errors[1].scope, SettingsScope::Project);
    assert_eq!(errors[1].path.as_deref(), Some(project.as_path()));
    assert!(manager.drain_errors().is_empty());
}

#[test]
fn skips_project_settings_when_project_is_not_trusted() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "global"}));
    fixture.set_project(json!({"theme": "project"}));
    let manager = fixture.create_with_trust(false);

    assert!(!manager.is_project_trusted());
    assert_eq!(manager.get_theme(), Some("global"));
    assert!(manager.get_project_settings().is_empty());
}

#[test]
fn reloads_project_settings_after_trust_changes_to_true() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "global"}));
    fixture.set_project(json!({"theme": "project"}));
    let mut manager = fixture.create_with_trust(false);

    manager.set_project_trusted(true);

    assert!(manager.is_project_trusted());
    assert_eq!(manager.get_theme(), Some("project"));
}

#[test]
fn fails_project_settings_writes_when_project_is_not_trusted() {
    let fixture = Fixture::new();
    fixture.set_project(json!({"packages": ["npm:existing"]}));
    let mut manager = fixture.create_with_trust(false);

    let error = manager
        .set_project_packages(vec![json!("npm:new")])
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Project is not trusted; refusing to write project settings")
    );
    assert!(manager.get_project_settings().is_empty());
    assert_eq!(
        read(&fixture.project.join("settings.json")),
        json!({"packages": ["npm:existing"]})
    );
}

#[test]
fn reads_default_project_trust_from_global_settings_only() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"defaultProjectTrust": "always"}));
    fixture.set_project(json!({"defaultProjectTrust": "never"}));
    assert_eq!(fixture.create().get_default_project_trust(), "always");
}

#[test]
fn defaults_invalid_project_trust_settings_to_ask() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"defaultProjectTrust": "sometimes"}));
    assert_eq!(fixture.create().get_default_project_trust(), "ask");
}

#[test]
fn does_not_create_pi_folder_when_only_reading_project_settings() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    fs::remove_dir(&fixture.project).unwrap();

    let manager = fixture.create();
    assert!(!fixture.project.exists());
    assert_eq!(manager.get_theme(), Some("dark"));
}

#[test]
fn creates_pi_folder_when_writing_project_settings() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    fs::remove_dir(&fixture.project).unwrap();

    let mut manager = fixture.create();
    assert!(!fixture.project.exists());

    manager
        .set_project_packages(vec![json!({"source": "npm:test-pkg"})])
        .unwrap();
    assert!(fixture.project.exists());
    assert!(fixture.project.join("settings.json").exists());
}

#[test]
fn maps_explicit_values_and_omits_auto_values() {
    let get_overrides = |terminal| {
        Value::Object(in_memory(json!({"terminal": terminal})).get_terminal_capability_overrides())
    };
    assert_eq!(
        get_overrides(json!({"images": false, "trueColor": false, "hyperlinks": false})),
        json!({"images": null, "trueColor": false, "hyperlinks": false})
    );
    assert_eq!(
        get_overrides(json!({"images": "kitty", "trueColor": true, "hyperlinks": true})),
        json!({"images": "kitty", "trueColor": true, "hyperlinks": true})
    );
    assert_eq!(
        get_overrides(json!({"images": "auto", "trueColor": "auto", "hyperlinks": "auto"})),
        json!({})
    );
}

#[test]
fn defaults_and_overrides_agent_retry_delay_cap() {
    assert_eq!(
        in_memory(json!({})).get_retry_settings(),
        RetrySettings {
            enabled: true,
            max_retries: 3.0,
            base_delay_ms: 2000.0,
            max_agent_delay_ms: 60_000.0
        }
    );
    assert_eq!(in_memory(json!({
        "retry": {"enabled": true, "maxRetries": 10, "baseDelayMs": 500, "maxAgentDelayMs": 5000}
    })).get_retry_settings(), RetrySettings {
        enabled: true, max_retries: 10.0, base_delay_ms: 500.0, max_agent_delay_ms: 5000.0
    });
}

#[test]
fn defaults_http_idle_timeout_to_five_minutes() {
    assert_eq!(
        Fixture::new().create().get_http_idle_timeout_ms().unwrap(),
        DEFAULT_HTTP_IDLE_TIMEOUT_MS as f64
    );
}

#[test]
fn uses_merged_global_and_project_settings_for_http_idle_timeout() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"httpIdleTimeoutMs": 300000}));
    fixture.set_project(json!({"httpIdleTimeoutMs": 0}));
    assert_eq!(fixture.create().get_http_idle_timeout_ms().unwrap(), 0.0);
}

#[test]
fn rejects_invalid_timeout_values() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"httpIdleTimeoutMs": -1}));
    let error = fixture.create().get_http_idle_timeout_ms().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Invalid httpIdleTimeoutMs setting")
    );
}

#[test]
fn defaults_cache_warming_to_idle_and_ignores_project_settings() {
    let fixture = Fixture::new();
    assert_eq!(fixture.create().get_cache_warming_mode(), "idle");
    fixture.set_project(json!({"cacheWarming": "streaming"}));
    assert_eq!(fixture.create().get_cache_warming_mode(), "idle");
    fixture.set_global(json!({"cacheWarming": "streaming"}));
    assert_eq!(fixture.create().get_cache_warming_mode(), "streaming");
    fixture.set_global(json!({"cacheWarming": "bogus"}));
    assert_eq!(fixture.create().get_cache_warming_mode(), "idle");
}

#[test]
fn persists_cache_warming_mode_globally() {
    let fixture = Fixture::new();
    fixture.create().set_cache_warming_mode("off");
    assert_eq!(fixture.create().get_cache_warming_mode(), "off");
    assert_eq!(fixture.saved(), json!({"cacheWarming": "off"}));
}

#[test]
fn resolves_editor_commands_by_precedence() {
    let environment = SessionEnvironment::new("/", "/", |name| match name {
        "VISUAL" => Some("vim".into()),
        "EDITOR" => Some("nano".into()),
        _ => None,
    });
    let configured = Settings::from_iter([("externalEditor".into(), json!("code --wait"))]);
    assert_eq!(
        SettingsManager::in_memory(&environment, configured, Default::default())
            .get_external_editor_command(),
        "code --wait"
    );
    assert_eq!(
        SettingsManager::in_memory(&environment, Settings::new(), Default::default())
            .get_external_editor_command(),
        "vim"
    );

    let editor_only =
        SessionEnvironment::new("/", "/", |name| (name == "EDITOR").then(|| "emacs".into()));
    assert_eq!(
        SettingsManager::in_memory(&editor_only, Settings::new(), Default::default())
            .get_external_editor_command(),
        "emacs"
    );
}

#[test]
fn falls_back_to_platform_defaults() {
    assert_eq!(default_external_editor_command("win32"), "notepad");
    assert_eq!(default_external_editor_command("darwin"), "nano");
    assert_eq!(default_external_editor_command("linux"), "nano");
}

#[test]
fn defaults_to_fullscreen_and_persists_regular_mode() {
    let fixture = Fixture::new();
    let mut manager = fixture.create();
    assert_eq!(manager.get_tui_mode(), TuiMode::Fullscreen);

    manager.set_tui_mode(TuiMode::Regular);
    assert_eq!(manager.get_tui_mode(), TuiMode::Regular);
    assert_eq!(fixture.saved()["tuiMode"], "regular");
}

#[test]
fn falls_back_to_fullscreen_for_unsupported_values() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"tuiMode": "other"}));
    assert_eq!(fixture.create().get_tui_mode(), TuiMode::Fullscreen);
}

#[test]
fn does_not_recognize_the_old_ui_mode_setting() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"uiMode": "regular"}));
    assert_eq!(fixture.create().get_tui_mode(), TuiMode::Fullscreen);
}

#[test]
fn validates_and_persists_fullscreen_settings() {
    let fixture = Fixture::new();
    let mut manager = fixture.create();
    assert_eq!(manager.get_fullscreen_exit_output(), "transcript");
    assert_eq!(manager.get_fullscreen_scrollbar(), "auto");
    assert!(manager.get_fullscreen_copy_on_select());

    manager.set_fullscreen_exit_output("resume-hint");
    manager.set_fullscreen_scrollbar("hidden");
    manager.set_fullscreen_copy_on_select(false);
    let saved = fixture.saved();
    assert_eq!(saved["fullscreenExitOutput"], "resume-hint");
    assert_eq!(saved["fullscreenScrollbar"], "hidden");
    assert_eq!(saved["fullscreenCopyOnSelect"], false);

    fixture
        .set_global(json!({"fullscreenExitOutput": "nothing", "fullscreenScrollbar": "sometimes"}));
    let reloaded = fixture.create();
    assert_eq!(reloaded.get_fullscreen_exit_output(), "transcript");
    assert_eq!(reloaded.get_fullscreen_scrollbar(), "auto");
    assert!(reloaded.get_fullscreen_copy_on_select());
}

#[test]
fn persists_fullscreen_wheel_scroll_lines() {
    let fixture = Fixture::new();
    let mut manager = fixture.create();
    assert_eq!(
        manager.get_fullscreen_wheel_scroll_lines(),
        WheelScrollLines::Auto
    );

    manager.set_fullscreen_wheel_scroll_lines(WheelScrollLines::Lines(3.0));
    assert_eq!(
        fixture.saved()["fullscreenWheelScrollLines"].as_f64(),
        Some(3.0)
    );

    for (value, expected) in [
        (json!(7.9), WheelScrollLines::Lines(7.0)),
        (json!(0), WheelScrollLines::Lines(1.0)),
        (json!(1000), WheelScrollLines::Lines(100.0)),
        (json!("fast"), WheelScrollLines::Auto),
        (Value::Null, WheelScrollLines::Auto),
    ] {
        fixture.set_global(json!({"fullscreenWheelScrollLines": value}));
        assert_eq!(
            fixture.create().get_fullscreen_wheel_scroll_lines(),
            expected
        );
    }
}

#[test]
fn defaults_output_pad_to_one_and_persists_binary_values() {
    let fixture = Fixture::new();
    let mut manager = fixture.create();
    assert_eq!(manager.get_output_pad(), 1);

    manager.set_output_pad(0);
    assert_eq!(manager.get_output_pad(), 0);
    assert_eq!(fixture.saved()["outputPad"], 0);
}

#[test]
fn treats_unsupported_output_pad_values_as_default_padding() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"outputPad": 2}));
    assert_eq!(fixture.create().get_output_pad(), 1);
}

#[test]
fn defaults_mermaid_to_streaming_and_persists_rendering_modes() {
    let fixture = Fixture::new();
    let mut manager = fixture.create();
    assert_eq!(manager.get_mermaid_rendering_mode(), "streaming");

    manager.set_mermaid_rendering_mode("final");
    assert_eq!(manager.get_mermaid_rendering_mode(), "final");
    assert_eq!(fixture.saved()["markdown"]["mermaid"], "final");
}

#[test]
fn falls_back_to_streaming_for_unsupported_values() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"markdown": {"mermaid": "sometimes"}}));
    assert_eq!(fixture.create().get_mermaid_rendering_mode(), "streaming");
}

#[test]
fn loads_shell_command_prefix_from_settings() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"shellCommandPrefix": "shopt -s expand_aliases"}));
    assert_eq!(
        fixture.create().get_shell_command_prefix(),
        Some("shopt -s expand_aliases")
    );
}

#[test]
fn returns_none_when_shell_command_prefix_is_not_set() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    assert_eq!(fixture.create().get_shell_command_prefix(), None);
}

#[test]
fn preserves_shell_command_prefix_when_saving_unrelated_settings() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"shellCommandPrefix": "shopt -s expand_aliases"}));
    fixture.create().set_theme("light");
    let saved = fixture.saved();
    assert_eq!(saved["shellCommandPrefix"], "shopt -s expand_aliases");
    assert_eq!(saved["theme"], "light");
}

#[test]
fn loads_global_default_tools_and_lets_project_settings_replace_them() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"defaultTools": ["read", "bash"]}));
    assert_eq!(
        fixture.create().get_default_tools().unwrap(),
        ["read", "bash"]
    );

    fixture.set_project(json!({"defaultTools": ["grep"]}));
    assert_eq!(fixture.create().get_default_tools().unwrap(), ["grep"]);
}

#[test]
fn preserves_an_empty_tool_list() {
    assert!(
        in_memory(json!({"defaultTools": []}))
            .get_default_tools()
            .unwrap()
            .is_empty()
    );
    assert_eq!(in_memory(json!({})).get_default_tools(), None);
}

#[test]
fn keeps_default_tool_setting_order_with_a_no_op_modifier() {
    assert_eq!(
        in_memory(json!({"defaultTools": ["+read"]}))
            .get_default_tools()
            .unwrap(),
        [
            "read", "bash", "edit", "write", "grep", "find", "webfetch", "codemode"
        ]
    );
}

#[test]
fn applies_tool_modifiers_to_the_default_selection() {
    assert_eq!(
        in_memory(json!({"defaultTools": ["+ls", "-write"]}))
            .get_default_tools()
            .unwrap(),
        [
            "read", "bash", "edit", "grep", "find", "webfetch", "codemode", "ls"
        ]
    );
    assert_eq!(
        in_memory(json!({"defaultTools": ["read", "+grep", "+read"]}))
            .get_default_tools()
            .unwrap(),
        ["read", "grep"]
    );
}

#[test]
fn layers_project_tool_modifiers_on_top_of_the_global_selection() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"defaultTools": ["read", "bash", "+codemode"]}));
    fixture.set_project(json!({"defaultTools": ["-codemode", "+tool_search"]}));

    let mut manager = fixture.create();
    assert_eq!(
        manager.get_default_tools().unwrap(),
        ["read", "bash", "tool_search"]
    );
    manager.apply_overrides(&Settings::from_iter([(
        "defaultTools".into(),
        json!(["+codemode"]),
    )]));
    assert_eq!(
        manager.get_default_tools().unwrap(),
        ["read", "bash", "tool_search", "codemode"]
    );
}

#[test]
fn applies_project_tool_modifiers_to_the_built_in_defaults_without_a_global_setting() {
    let fixture = Fixture::new();
    fixture.set_project(json!({"defaultTools": ["-codemode"]}));
    assert_eq!(
        fixture.create().get_default_tools().unwrap(),
        ["read", "bash", "edit", "write", "grep", "find", "webfetch"]
    );
}

#[test]
fn returns_none_when_session_dir_is_not_set() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    assert_eq!(fixture.create().get_session_dir().unwrap(), None);
}

#[test]
fn returns_global_session_dir() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"sessionDir": "/tmp/sessions"}));
    assert_eq!(
        fixture.create().get_session_dir().unwrap().as_deref(),
        Some(Path::new("/tmp/sessions"))
    );
}

#[test]
fn returns_project_session_dir_overriding_global() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"sessionDir": "/global/sessions"}));
    fixture.set_project(json!({"sessionDir": "./sessions"}));
    assert_eq!(
        fixture.create().get_session_dir().unwrap().as_deref(),
        Some(Path::new("./sessions"))
    );
}

#[test]
fn expands_tilde_in_session_dir() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"sessionDir": "~/sessions"}));
    assert_eq!(
        fixture.create().get_session_dir().unwrap().unwrap(),
        fixture.environment.home_dir().join("sessions")
    );
}

#[test]
fn returns_none_when_shell_path_is_not_set() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark"}));
    assert_eq!(fixture.create().get_shell_path().unwrap(), None);
}

#[test]
fn returns_an_absolute_shell_path_unchanged() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"shellPath": "/bin/zsh"}));
    assert_eq!(
        fixture.create().get_shell_path().unwrap().as_deref(),
        Some(Path::new("/bin/zsh"))
    );
}

#[test]
fn expands_tilde_in_shell_path() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"shellPath": "~/.local/bin/agent-shell-sandbox"}));
    assert_eq!(
        fixture.create().get_shell_path().unwrap().unwrap(),
        fixture
            .environment
            .home_dir()
            .join(".local")
            .join("bin")
            .join("agent-shell-sandbox")
    );
}

#[test]
fn expands_a_bare_tilde_in_shell_path() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"shellPath": "~"}));
    assert_eq!(
        fixture.create().get_shell_path().unwrap().as_deref(),
        Some(fixture.environment.home_dir())
    );
}

#[test]
fn independent_writers_merge_changes_when_creating_the_same_settings_file() {
    let fixture = Fixture::new();
    let mut first = fixture.create();
    let mut second = fixture.create();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            first.set_theme("light");
        });
        scope.spawn(|| {
            barrier.wait();
            second.set_notice("reasoningDrops", true);
        });
    });

    assert!(first.drain_errors().is_empty());
    assert!(second.drain_errors().is_empty());
    assert_eq!(
        fixture.saved(),
        json!({"theme": "light", "notices": {"reasoningDrops": true}})
    );
}

#[test]
fn legacy_settings_and_unknown_fields_survive_a_change() {
    let fixture = Fixture::new();
    let path = fixture.agent.join("settings.json");
    fs::write(&path, "\u{feff}{\"queueMode\":\"all\",\"websockets\":true,\"skills\":{\"enableSkillCommands\":false,\"customDirectories\":[\"./skills\"]},\"retry\":{\"maxDelayMs\":10},\"futureKey\":1}").unwrap();
    let mut manager = fixture.create();

    assert_eq!(manager.get_steering_mode(), "all");
    assert_eq!(manager.get_transport(), "websocket");
    assert!(!manager.get_enable_skill_commands());
    assert_eq!(manager.get_skill_paths(), ["./skills"]);
    assert_eq!(
        manager.get_provider_retry_settings().max_retry_delay_ms,
        10.0
    );

    manager.set_fullscreen_wheel_scroll_lines(WheelScrollLines::Lines(3.0));
    assert_eq!(
        fixture.saved(),
        json!({
            "steeringMode": "all",
            "transport": "websocket",
            "enableSkillCommands": false,
            "skills": ["./skills"],
            "retry": {"provider": {"maxRetryDelayMs": 10}},
            "futureKey": 1,
            "fullscreenWheelScrollLines": 3
        })
    );
}

#[test]
fn preserves_file_changes_to_the_packages_array_when_changing_an_unrelated_setting() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark", "packages": ["npm:pi-mcp-adapter"]}));
    let mut manager = fixture.create();
    assert_eq!(manager.get_packages(), vec![json!("npm:pi-mcp-adapter")]);

    let mut external = fixture.saved();
    external["packages"] = json!([]);
    fixture.set_global(external);
    assert_eq!(fixture.saved()["packages"], json!([]));

    manager.set_theme("light");

    let saved = fixture.saved();
    assert_eq!(saved["packages"], json!([]));
    assert_eq!(saved["theme"], "light");
}

#[test]
fn preserves_file_changes_to_the_extensions_array_when_changing_an_unrelated_setting() {
    let fixture = Fixture::new();
    fixture.set_global(json!({"theme": "dark", "extensions": ["/old/extension.ts"]}));
    let mut manager = fixture.create();

    let mut external = fixture.saved();
    external["extensions"] = json!(["/new/extension.ts"]);
    fixture.set_global(external);
    manager.set_default_thinking_level(ThinkingLevel::High);

    assert_eq!(fixture.saved()["extensions"], json!(["/new/extension.ts"]));
}

#[test]
fn preserves_external_project_settings_changes_when_updating_an_unrelated_project_field() {
    let fixture = Fixture::new();
    fixture.set_project(json!({
        "extensions": ["./old-extension.ts"], "prompts": ["./old-prompt.md"],
    }));
    let mut manager = fixture.create();

    let path = fixture.project.join("settings.json");
    let mut external = read(&path);
    external["prompts"] = json!(["./new-prompt.md"]);
    write(&path, external);
    manager
        .set_project_extension_paths(vec!["./updated-extension.ts".into()])
        .unwrap();

    let saved = read(&path);
    assert_eq!(saved["prompts"], json!(["./new-prompt.md"]));
    assert_eq!(saved["extensions"], json!(["./updated-extension.ts"]));
}

#[test]
fn lets_in_memory_project_changes_override_external_changes_for_the_same_project_field() {
    let fixture = Fixture::new();
    fixture.set_project(json!({"extensions": ["./initial-extension.ts"]}));
    let mut manager = fixture.create();

    let path = fixture.project.join("settings.json");
    let mut external = read(&path);
    external["extensions"] = json!(["./external-extension.ts"]);
    write(&path, external);
    manager
        .set_project_extension_paths(vec!["./in-memory-extension.ts".into()])
        .unwrap();

    assert_eq!(
        read(&path)["extensions"],
        json!(["./in-memory-extension.ts"])
    );
}

#[test]
fn defaults_block_images_to_false() {
    assert!(!in_memory(json!({})).get_block_images());
}

#[test]
fn returns_true_when_block_images_is_set_to_true() {
    assert!(in_memory(json!({"images": {"blockImages": true}})).get_block_images());
}

#[test]
fn persists_the_block_images_setting_via_set_block_images() {
    let mut manager = in_memory(json!({}));
    assert!(!manager.get_block_images());

    manager.set_block_images(true);
    assert!(manager.get_block_images());

    manager.set_block_images(false);
    assert!(!manager.get_block_images());
}

#[test]
fn handles_block_images_alongside_auto_resize() {
    let manager = in_memory(json!({"images": {"autoResize": true, "blockImages": true}}));

    assert!(manager.get_image_auto_resize());
    assert!(manager.get_block_images());
}
