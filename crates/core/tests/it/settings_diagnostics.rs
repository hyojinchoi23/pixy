use std::fs;

use parking_lot::Mutex;
use pixy_core::core::{
    agent_session_services::{AgentSessionRuntimeDiagnostic, RuntimeDiagnosticKind},
    session_environment::SessionEnvironment,
    settings_diagnostics::{collect_settings_diagnostics, deduplicate_diagnostics},
    settings_manager::{
        SettingsFailure, SettingsManager, SettingsManagerCreateOptions, SettingsScope,
        SettingsStorage, ToolMode, UpdateSettings,
    },
};
use tempfile::TempDir;

struct FailingGlobal;

impl SettingsStorage for FailingGlobal {
    fn with_lock(
        &mut self,
        scope: SettingsScope,
        _write: bool,
        update: &mut UpdateSettings<'_>,
    ) -> Result<(), SettingsFailure> {
        if scope == SettingsScope::Global {
            return Err(SettingsFailure::InvalidSetting("backend failed".into()));
        }
        update(None).map(|_| ())
    }
}

#[test]
fn includes_the_settings_file_path_for_file_backed_storage() {
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir(&agent).unwrap();
    let settings_path = agent.join("settings.json");
    fs::write(&settings_path, "{").unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);

    let manager = Mutex::new(
        SettingsManager::create(
            &environment,
            Some(&agent),
            SettingsManagerCreateOptions::default(),
        )
        .unwrap(),
    );
    let diagnostics = collect_settings_diagnostics(&manager);

    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].kind, RuntimeDiagnosticKind::Warning);
    assert!(
        diagnostics[0].message.contains(&format!(
            "Invalid settings file {}:",
            settings_path.display()
        )),
        "{}",
        diagnostics[0].message
    );
}

#[test]
fn warns_about_invalid_tool_mode_values_and_uses_shell() {
    let dir = TempDir::new().unwrap();
    let settings_path = dir.path().join("settings.json");
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    for invalid in [
        serde_json::json!("unknown"),
        serde_json::json!(17),
        serde_json::Value::Null,
    ] {
        fs::write(
            &settings_path,
            serde_json::json!({"toolMode": invalid, "defaultTools": ["read"]}).to_string(),
        )
        .unwrap();
        let manager = Mutex::new(
            SettingsManager::create(&environment, Some(dir.path()), Default::default()).unwrap(),
        );
        assert_eq!(manager.lock().get_tool_mode(), ToolMode::Shell);
        assert_eq!(manager.lock().get_default_tools().unwrap(), ["read"]);
        let diagnostics = collect_settings_diagnostics(&manager);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].kind, RuntimeDiagnosticKind::Warning);
        assert!(
            diagnostics[0]
                .message
                .contains("toolMode must be \"codemode\", \"direct\", or \"shell\"")
        );
        assert!(
            diagnostics[0]
                .message
                .contains(&settings_path.display().to_string())
        );

        fs::write(&settings_path, r#"{"toolMode":"direct"}"#).unwrap();
        manager.lock().reload();
        assert_eq!(manager.lock().get_tool_mode(), ToolMode::Direct);
        assert!(collect_settings_diagnostics(&manager).is_empty());

        fs::write(&settings_path, r#"{"toolMode":"shell"}"#).unwrap();
        manager.lock().reload();
        assert_eq!(manager.lock().get_tool_mode(), ToolMode::Shell);
        assert!(collect_settings_diagnostics(&manager).is_empty());
    }
}

#[test]
fn falls_back_to_the_settings_scope_for_storage_without_file_paths() {
    let environment = SessionEnvironment::new("/", "/", |_| None);
    let manager = Mutex::new(SettingsManager::from_storage(
        &environment,
        FailingGlobal,
        SettingsManagerCreateOptions::default(),
    ));

    assert_eq!(
        collect_settings_diagnostics(&manager),
        vec![AgentSessionRuntimeDiagnostic {
            kind: RuntimeDiagnosticKind::Warning,
            message: "Invalid global settings: backend failed".into(),
        }]
    );
}

#[test]
fn deduplicates_diagnostics_by_type_and_message() {
    let warning = AgentSessionRuntimeDiagnostic {
        kind: RuntimeDiagnosticKind::Warning,
        message: "Invalid settings file /tmp/settings.json".into(),
    };
    let error = AgentSessionRuntimeDiagnostic {
        kind: RuntimeDiagnosticKind::Error,
        ..warning.clone()
    };

    assert_eq!(
        deduplicate_diagnostics(vec![warning.clone(), warning.clone(), error.clone()]),
        vec![warning, error]
    );
}
