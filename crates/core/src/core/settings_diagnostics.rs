use std::collections::HashSet;

use parking_lot::Mutex;

use crate::core::{
    agent_session_services::{AgentSessionRuntimeDiagnostic, RuntimeDiagnosticKind},
    settings_manager::{SettingsManager, SettingsScope},
};

pub fn collect_settings_diagnostics(
    settings: &Mutex<SettingsManager>,
) -> Vec<AgentSessionRuntimeDiagnostic> {
    let errors = settings.lock().drain_errors();
    errors
        .into_iter()
        .map(|failure| AgentSessionRuntimeDiagnostic {
            kind: RuntimeDiagnosticKind::Warning,
            message: match failure.path {
                Some(path) => format!(
                    "Invalid settings file {}: {}",
                    path.display(),
                    failure.error
                ),
                None => {
                    let scope = match failure.scope {
                        SettingsScope::Global => "global",
                        SettingsScope::Project => "project",
                    };
                    format!("Invalid {scope} settings: {}", failure.error)
                }
            },
        })
        .collect()
}

/// Removes duplicate kind/message diagnostics while preserving their first occurrence.
/// Startup and runtime settings managers can report the same file error.
pub fn deduplicate_diagnostics(
    diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
) -> Vec<AgentSessionRuntimeDiagnostic> {
    let mut seen = HashSet::new();
    diagnostics
        .into_iter()
        .filter(|diagnostic| seen.insert((diagnostic.kind as u8, diagnostic.message.clone())))
        .collect()
}
