use std::{fs, path::Path};

use pixy_ai::types::Model;
use pixy_core::{
    config::{AppConfig, CONFIG_DIR_NAME},
    core::{
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
    },
};
use serde_json::{Value, json};
use tempfile::TempDir;

const MODEL_KEY: &str = "provider/family/model";

fn model(provider: &str, id: &str) -> Model {
    serde_json::from_value(json!({
        "id": id, "name": id, "api": "openai-completions", "provider": provider,
        "baseUrl": "https://example.invalid/v1", "reasoning": false, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 1000, "maxTokens": 100,
    }))
    .expect("model")
}

fn target() -> Model {
    model("provider", "family/model")
}

struct Fixture {
    _dir: TempDir,
    environment: SessionEnvironment,
    agent: std::path::PathBuf,
    project: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("dir");
        let agent = dir.path().join("agent");
        let project = dir.path().join("project").join(CONFIG_DIR_NAME);
        let environment = SessionEnvironment::new(dir.path().join("project"), dir.path(), |_| None)
            .with_app_config(AppConfig::from_package_json("{}").expect("config"));
        fs::create_dir_all(&agent).expect("agent");
        fs::create_dir_all(&project).expect("project");
        Self {
            _dir: dir,
            environment,
            agent,
            project,
        }
    }

    fn manager(&self) -> SettingsManager {
        SettingsManager::create(
            &self.environment,
            Some(&self.agent),
            SettingsManagerCreateOptions {
                project_trusted: true,
            },
        )
        .expect("manager")
    }

    fn global(&self, value: Value) {
        fs::write(self.agent.join("settings.json"), value.to_string()).expect("write");
    }

    fn project(&self, value: Value) {
        fs::write(self.project.join("settings.json"), value.to_string()).expect("write");
    }
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read")).expect("json")
}

fn in_memory(settings: Value) -> SettingsManager {
    SettingsManager::in_memory(
        &SessionEnvironment::new("/", "/", |_| None),
        settings.as_object().expect("settings").clone(),
        Default::default(),
    )
}

fn settings(manager: &SettingsManager, model: Option<&Model>) -> Value {
    let settings = manager.get_compaction_settings(model).expect("settings");
    json!({
        "enabled": settings.enabled,
        "reserveTokens": settings.reserve_tokens,
        "keepRecentTokens": settings.keep_recent_tokens,
    })
}

fn defaults() -> Value {
    json!({"enabled": true, "reserveTokens": 16384, "keepRecentTokens": 20000})
}

fn fails(manager: &SettingsManager, model: Option<&Model>) -> String {
    manager
        .get_compaction_settings(model)
        .expect_err("invalid setting")
        .to_string()
}

#[test]
fn uses_defaults_without_compaction_settings() {
    let manager = in_memory(json!({}));
    assert_eq!(settings(&manager, None), defaults());
    assert_eq!(settings(&manager, Some(&target())), defaults());
}

#[test]
fn resolves_each_field_independently_and_keeps_individual_getters_consistent() {
    let mut manager = in_memory(json!({"compaction": {
        "reserveTokens": 8192, "keepRecentTokens": 10000,
        "modelOverrides": {MODEL_KEY: {"reserveTokens": 400000}},
    }}));
    assert_eq!(
        settings(&manager, Some(&target())),
        json!({"enabled": true, "reserveTokens": 400000, "keepRecentTokens": 10000})
    );
    assert_eq!(
        manager
            .get_compaction_reserve_tokens(Some(&target()))
            .expect("reserve"),
        400000
    );
    assert_eq!(
        manager
            .get_compaction_keep_recent_tokens(Some(&target()))
            .expect("keep"),
        10000
    );
    assert_eq!(
        settings(&manager, None),
        json!({"enabled": true, "reserveTokens": 8192, "keepRecentTokens": 10000})
    );
    manager.apply_overrides(
        json!({"compaction": {"modelOverrides": {MODEL_KEY: {"keepRecentTokens": 30000}}}})
            .as_object()
            .expect("overrides"),
    );
    assert_eq!(
        manager
            .get_compaction_keep_recent_tokens(Some(&target()))
            .expect("keep"),
        30000
    );
    assert_eq!(
        manager
            .get_compaction_reserve_tokens(Some(&target()))
            .expect("reserve"),
        400000
    );
}

#[test]
fn falls_back_to_built_in_defaults_for_missing_fields() {
    let manager = in_memory(
        json!({"compaction": {"modelOverrides": {MODEL_KEY: {"keepRecentTokens": 1024}}}}),
    );
    assert_eq!(
        settings(&manager, Some(&target())),
        json!({"enabled": true, "reserveTokens": 16384, "keepRecentTokens": 1024})
    );
}

#[test]
fn matches_exact_provider_model_ids_including_ids_containing_slashes() {
    let manager = in_memory(json!({"compaction": {"modelOverrides": {
        MODEL_KEY: {"reserveTokens": 400000},
        "provider/*": {"reserveTokens": 1},
        "family/model": {"reserveTokens": 2},
    }}}));
    assert_eq!(
        manager
            .get_compaction_reserve_tokens(Some(&target()))
            .expect("reserve"),
        400000
    );
    for other in [
        model("other", "family/model"),
        model("provider", "other"),
        model("provider", "family/Model"),
    ] {
        assert_eq!(settings(&manager, Some(&other)), defaults());
    }
}

#[test]
fn merges_project_model_overrides_per_field_before_resolving_fallbacks() {
    let fixture = Fixture::new();
    fixture.global(json!({"compaction": {
        "reserveTokens": 8192,
        "modelOverrides": {
            MODEL_KEY: {"reserveTokens": 400000, "keepRecentTokens": 30000},
            "provider/other": {"keepRecentTokens": 4096},
        },
    }}));
    fixture.project(json!({"compaction": {
        "reserveTokens": 1024,
        "modelOverrides": {MODEL_KEY: {"keepRecentTokens": 2000}},
    }}));
    let mut manager = fixture.manager();
    assert_eq!(
        settings(&manager, Some(&target())),
        json!({"enabled": true, "reserveTokens": 400000, "keepRecentTokens": 2000})
    );
    assert_eq!(
        settings(&manager, Some(&model("provider", "other"))),
        json!({"enabled": true, "reserveTokens": 1024, "keepRecentTokens": 4096})
    );
    manager.reload();
    assert_eq!(
        manager
            .get_compaction_keep_recent_tokens(Some(&target()))
            .expect("keep"),
        2000
    );
    manager.set_project_trusted(false);
    assert_eq!(
        manager
            .get_compaction_keep_recent_tokens(Some(&target()))
            .expect("keep"),
        30000
    );
}

#[test]
fn keeps_enabled_global_and_preserves_overrides_when_saving_the_toggle() {
    let fixture = Fixture::new();
    fixture.global(json!({"compaction": {"modelOverrides": {MODEL_KEY: {"enabled": false, "reserveTokens": 400000}}}}));
    let mut manager = fixture.manager();
    assert!(
        manager
            .get_compaction_settings(Some(&target()))
            .expect("settings")
            .enabled
    );
    manager.set_compaction_enabled(false);
    manager.reload();
    assert_eq!(
        settings(&manager, Some(&target())),
        json!({"enabled": false, "reserveTokens": 400000, "keepRecentTokens": 20000})
    );
    assert_eq!(
        read(&fixture.agent.join("settings.json"))["compaction"]["enabled"],
        false
    );
}

fn invalid_values() -> Vec<(Value, &'static str)> {
    vec![
        (json!(null), "null"),
        (json!(-1), "-1"),
        (json!(1.5), "1.5"),
        (json!("400000"), "400000"),
        (json!(true), "true"),
        (json!({}), "[object Object]"),
        (json!([]), ""),
        (json!(9_007_199_254_740_992_i64), "9007199254740992"),
    ]
}

#[test]
fn model_override_reports_invalid_token_values() {
    for field in ["reserveTokens", "keepRecentTokens"] {
        for (value, shown) in invalid_values() {
            let fixture = Fixture::new();
            fixture.global(json!({"compaction": {"modelOverrides": {MODEL_KEY: {field: value}}}}));
            let manager = fixture.manager();
            assert_eq!(
                fails(&manager, Some(&target())),
                format!(
                    "Invalid compaction.modelOverrides[\"{MODEL_KEY}\"].{field} setting: {shown}. Expected a non-negative safe integer."
                ),
                "{field} {value}"
            );
            assert_eq!(settings(&manager, None), defaults(), "{field} {value}");
            assert_eq!(
                settings(&manager, Some(&model("other", "family/model"))),
                defaults()
            );
        }
    }
}

#[test]
fn ordinary_compaction_reports_invalid_values_even_when_a_valid_model_override_exists() {
    for field in ["reserveTokens", "keepRecentTokens"] {
        for (value, shown) in invalid_values() {
            let fixture = Fixture::new();
            fixture.global(json!({"compaction": {
                field: value,
                "modelOverrides": {MODEL_KEY: {field: 4096}},
            }}));
            let manager = fixture.manager();
            let error = format!(
                "Invalid compaction.{field} setting: {shown}. Expected a non-negative safe integer."
            );
            assert_eq!(fails(&manager, None), error, "{field} {value}");
            assert_eq!(fails(&manager, Some(&target())), error, "{field} {value}");
        }
    }
}

#[test]
fn reports_malformed_model_entries() {
    for (entry, shown) in [
        (json!(null), "null"),
        (json!(false), "false"),
        (json!(42), "42"),
        (json!("invalid"), "invalid"),
        (json!([]), ""),
    ] {
        let fixture = Fixture::new();
        fixture.global(json!({"compaction": {"modelOverrides": {MODEL_KEY: entry}}}));
        assert_eq!(
            fails(&fixture.manager(), Some(&target())),
            format!(
                "Invalid compaction.modelOverrides[\"{MODEL_KEY}\"] setting: {shown}. Expected an object."
            ),
            "{entry}"
        );
    }
}

#[test]
fn accepts_zero_in_ordinary_settings_and_model_overrides() {
    let mut manager = in_memory(json!({"compaction": {"reserveTokens": 0, "keepRecentTokens": 0}}));
    assert_eq!(
        settings(&manager, Some(&target())),
        json!({"enabled": true, "reserveTokens": 0, "keepRecentTokens": 0})
    );
    manager.apply_overrides(
        json!({"compaction": {
            "reserveTokens": 1000, "keepRecentTokens": 1000,
            "modelOverrides": {MODEL_KEY: {"reserveTokens": 0, "keepRecentTokens": 0}},
        }})
        .as_object()
        .expect("overrides"),
    );
    assert_eq!(
        settings(&manager, Some(&target())),
        json!({"enabled": true, "reserveTokens": 0, "keepRecentTokens": 0})
    );
}
