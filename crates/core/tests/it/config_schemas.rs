use std::fs;

use pixy_core::{
    config::AppConfig,
    core::{
        agent_session::{parse_thinking_level, thinking_level_name},
        model_config::ModelConfig,
        session_environment::SessionEnvironment,
        settings_manager::SettingsManager,
    },
};
use serde_json::{Value, json};
use tempfile::TempDir;

const MODELS_SCHEMA: &str = "https://pi.dev/schemas/models.schema.json";
const SETTINGS_SCHEMA: &str = "https://pi.dev/schemas/settings.schema.json";

fn environment(dir: &TempDir) -> SessionEnvironment {
    SessionEnvironment::new(dir.path(), dir.path(), |_| None)
        .with_app_config(AppConfig::from_package_json("{}").expect("config"))
}

async fn load(dir: &TempDir, value: Value) -> ModelConfig {
    let path = dir.path().join("models.json");
    fs::write(&path, value.to_string()).expect("write");
    ModelConfig::load(Some(&path), &environment(dir)).await
}

#[tokio::test]
async fn accepts_custom_compatibility_settings_and_rejects_malformed_known_fields() {
    let dir = TempDir::new().expect("dir");
    let compat =
        json!({"customOption": "value", "supportsStore": true, "supportsAdditionalTools": true});
    let config = load(
        &dir,
        json!({"providers": {"demo": {"api": "custom-api", "compat": compat}}}),
    )
    .await;
    assert_eq!(config.get_error(), None);
    assert_eq!(
        config
            .get_provider("demo")
            .and_then(|provider| provider.compat.clone())
            .map(Value::Object),
        Some(compat)
    );
    let config = load(
        &dir,
        json!({"providers": {"demo": {"compat": {"supportsLongCacheRetention": "yes"}}}}),
    )
    .await;
    assert!(
        config
            .get_error()
            .is_some_and(|error| error.contains("Invalid models.json schema"))
    );
}

#[tokio::test]
async fn validates_schema_in_models_json_at_runtime() {
    let dir = TempDir::new().expect("dir");
    let config = load(
        &dir,
        json!({"$schema": MODELS_SCHEMA, "providers": {"demo": {
            "baseUrl": "http://localhost:9931/v1", "models": [{"id": "demo"}]}}}),
    )
    .await;
    assert_eq!(config.get_error(), None);
    assert_eq!(
        config
            .get_provider("demo")
            .and_then(|provider| provider.models.first())
            .map(|model| model.id.as_str()),
        Some("demo")
    );
    let config = load(
        &dir,
        json!({"$schema": MODELS_SCHEMA, "providers": {"demo": {"models": [{"id": ""}]}}}),
    )
    .await;
    assert!(
        config
            .get_error()
            .is_some_and(|error| error.contains("Invalid models.json schema"))
    );
    let config = load(&dir, json!({"$schema": 42, "providers": {}})).await;
    assert!(
        config
            .get_error()
            .is_some_and(|error| error.contains("$schema"))
    );
}

#[test]
fn accepts_schema_in_settings_json_and_preserves_unknown_settings() {
    let dir = TempDir::new().expect("dir");
    fs::write(
        dir.path().join("settings.json"),
        json!({"$schema": SETTINGS_SCHEMA, "theme": "light", "extensionSetting": {"enabled": true}}).to_string(),
    )
    .expect("write");
    let manager = SettingsManager::create(&environment(&dir), Some(dir.path()), Default::default())
        .expect("manager");
    assert_eq!(manager.get_theme(), Some("light"));
    let global = Value::Object(manager.get_global_settings());
    assert_eq!(global["$schema"], SETTINGS_SCHEMA);
    assert_eq!(global["extensionSetting"], json!({"enabled": true}));
}

fn settings_manager(value: Value) -> (TempDir, SettingsManager) {
    let dir = TempDir::new().expect("dir");
    fs::write(dir.path().join("settings.json"), value.to_string()).expect("write");
    let manager = SettingsManager::create(&environment(&dir), Some(dir.path()), Default::default())
        .expect("manager");
    (dir, manager)
}

fn token_model() -> pixy_ai::types::Model {
    serde_json::from_value(json!({
        "id": "model", "name": "model", "api": "openai-completions", "provider": "provider",
        "baseUrl": "https://example.invalid/v1", "reasoning": false, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 1000, "maxTokens": 100,
    }))
    .expect("model")
}

#[tokio::test]
async fn validates_representative_models_json_documents() {
    let dir = TempDir::new().expect("dir");
    let valid = json!({"providers": {"local": {
        "compat": {
            "zaiToolStream": true,
            "thinkingTokenBudgetField": "thinking_budget",
            "chatTemplateKwargs": {"budget": {"$var": "thinking.budget"}},
            "supportsMidConvoSystemMessages": true,
        },
        "models": [{
            "id": "model",
            "inputLimits": {"maxRequestBytes": 1024, "images": {"maxPerRequest": 2}},
            "promptCache": {"short": 300},
        }],
    }}});
    assert_eq!(load(&dir, valid).await.get_error(), None);
    let invalid = json!({"providers": {"local": {"models": [{"id": ""}]}}});
    assert!(
        load(&dir, invalid)
            .await
            .get_error()
            .is_some_and(|error| error.contains("Invalid models.json schema"))
    );
}

#[tokio::test]
async fn model_enum_validation_preserves_error_text_and_property_order() {
    let dir = TempDir::new().expect("dir");
    let path = dir.path().join("models.json");
    let cases = [
        ("input", json!(["Image"])),
        ("thinkingLevelMap", json!({"off": false})),
        ("samplingParamsByThinkingLevel", json!({"max": []})),
        ("promptCache", json!({"long": 0})),
    ];
    for (field, value) in cases {
        let config = load(
            &dir,
            json!({"providers": {"local": {
                "models": [{"id": "model", field: &value, "contextWindow": 0}],
            }}}),
        )
        .await;
        let expected = format!(
            "Invalid models.json schema: providers.local.models.0.{field}: Invalid model property\n\nFile: {}",
            path.display()
        );
        assert_eq!(config.get_error(), Some(expected.as_str()));

        let config = load(
            &dir,
            json!({"providers": {"local": {
                "modelOverrides": {"model": {field: value, "contextWindow": 0}},
            }}}),
        )
        .await;
        let expected = format!(
            "Invalid models.json schema: providers.local.modelOverrides.model.{field}: Invalid model property\n\nFile: {}",
            path.display()
        );
        assert_eq!(config.get_error(), Some(expected.as_str()));
    }

    let config = load(
        &dir,
        json!({"providers": {"local": {"models": [{
            "id": "model",
            "input": ["text", "image"],
            "thinkingLevelMap": {"off": null, "unknown": false},
            "samplingParamsByThinkingLevel": {"off": {}, "unknown": false},
            "promptCache": {"short": 30, "long": 60, "none": false},
        }]}}}),
    )
    .await;
    assert_eq!(config.get_error(), None);
}

#[test]
fn model_enum_session_conversion_uses_exact_wire_names() {
    for name in ["off", "minimal", "low", "medium", "high", "xhigh", "max"] {
        let level = parse_thinking_level(name).expect("thinking level");
        assert_eq!(thinking_level_name(level), name);
        assert_eq!(json!(level), json!(name));
    }
    for name in ["High", "none", " high", "\"high\""] {
        assert_eq!(parse_thinking_level(name), None);
    }
}

#[tokio::test]
async fn rejects_non_positive_model_token_limits() {
    let dir = TempDir::new().expect("dir");
    for field in ["contextWindow", "maxTokens"] {
        for value in [0, -1] {
            let config = load(
                &dir,
                json!({"providers": {"local": {"models": [{"id": "model", field: value}]}}}),
            )
            .await;
            assert!(config.get_error().is_some(), "models[].{field}={value}");
            let config = load(
                &dir,
                json!({"providers": {"local": {"modelOverrides": {"model": {field: value}}}}}),
            )
            .await;
            assert!(
                config.get_error().is_some(),
                "modelOverrides.{field}={value}"
            );
        }
    }
    let config = load(
        &dir,
        json!({"providers": {"local": {
            "models": [{"id": "model", "contextWindow": 1, "maxTokens": 1}],
            "modelOverrides": {"model": {"contextWindow": 1, "maxTokens": 1}},
        }}}),
    )
    .await;
    assert_eq!(config.get_error(), None);
}

#[test]
fn validates_representative_settings_json_documents() {
    let (_dir, mut manager) = settings_manager(json!({
        "theme": "dark",
        "cacheWarming": "idle",
        "extensionSetting": {"enabled": true},
        "queueMode": "all",
        "websockets": true,
        "skills": {"enableSkillCommands": true, "customDirectories": ["./skills"]},
        "retry": {"maxDelayMs": 1000},
    }));
    assert!(manager.drain_errors().is_empty());
    assert_eq!(manager.get_theme(), Some("dark"));
    assert_eq!(manager.get_cache_warming_mode(), "idle");
    assert_eq!(manager.get_steering_mode(), "all");
    assert!(manager.get_enable_skill_commands());

    let (_dir, manager) = settings_manager(json!({"cacheWarming": "always"}));
    assert_ne!(manager.get_cache_warming_mode(), "always");
}

#[test]
fn rejects_settings_values_that_runtime_accessors_reject() {
    let model = token_model();
    let rejected = |settings: Value| {
        let (_dir, manager) = settings_manager(settings);
        manager.get_compaction_reserve_tokens(Some(&model)).is_err()
            || manager
                .get_compaction_keep_recent_tokens(Some(&model))
                .is_err()
            || manager.get_http_idle_timeout_ms().is_err()
            || manager.get_websocket_connect_timeout_ms().is_err()
    };
    for invalid in [
        json!({"compaction": {"reserveTokens": -1}}),
        json!({"compaction": {"keepRecentTokens": 1.5}}),
        json!({"compaction": {"modelOverrides": {"provider/model": {"reserveTokens": 9_007_199_254_740_992_u64}}}}),
        json!({"httpIdleTimeoutMs": -1}),
        json!({"websocketConnectTimeoutMs": -1}),
        json!({"httpIdleTimeoutMs": "bogus"}),
    ] {
        assert!(rejected(invalid.clone()), "{invalid}");
    }
    let (_dir, manager) = settings_manager(json!({
        "compaction": {
            "reserveTokens": 0,
            "keepRecentTokens": 9_007_199_254_740_991_u64,
            "modelOverrides": {"provider/model": {"reserveTokens": 0}},
        },
        "httpIdleTimeoutMs": 0,
        "websocketConnectTimeoutMs": "disabled",
    }));
    assert_eq!(
        manager
            .get_compaction_reserve_tokens(Some(&model))
            .expect("reserve"),
        0
    );
    assert_eq!(
        manager
            .get_compaction_keep_recent_tokens(Some(&model))
            .expect("keep"),
        9_007_199_254_740_991
    );
    assert_eq!(manager.get_http_idle_timeout_ms().expect("idle"), 0.0);
    assert!(manager.get_websocket_connect_timeout_ms().is_ok());
}

#[test]
fn accepts_schema_in_mcp_json_and_keeps_it_when_mcp_saves_a_change() {
    use pixy_core::extensions::mcp::config::{
        LoadMcpConfigOptions, McpServerConfigPatch, load_mcp_config, update_mcp_server_config,
    };

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("mcp.json");
    let schema = "https://pi.dev/schemas/mcp.schema.json";
    fs::write(
        &path,
        json!({ "$schema": schema, "mcpServers": { "docs": { "command": "server" } } }).to_string(),
    )
    .unwrap();

    let loaded = load_mcp_config(&LoadMcpConfigOptions {
        agent_dir: dir.path().to_owned(),
        cwd: dir.path().to_owned(),
        project_trusted: false,
        config_dir_name: ".pi".to_owned(),
    });
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert_eq!(
        loaded
            .servers
            .iter()
            .map(|server| server.name.as_str())
            .collect::<Vec<_>>(),
        ["docs"]
    );

    update_mcp_server_config(
        &path,
        "docs",
        &McpServerConfigPatch {
            enabled: Some(false),
            exposure: None,
        },
        false,
    )
    .unwrap();
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({ "$schema": schema, "mcpServers": { "docs": { "command": "server", "enabled": false } } })
    );
}
