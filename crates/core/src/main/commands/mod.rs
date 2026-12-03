pub mod auth;
pub mod auth_login;
pub mod config;
pub mod export;
pub mod list_models;
pub mod package;
pub mod trust;

use std::sync::Arc;

use parking_lot::Mutex;

use crate::{
    core::{
        settings_manager::{SettingsManager, SettingsScope},
        trust_manager::ProjectTrustStore,
    },
    main::console::{Console, Style},
};

pub type SharedSettings = Arc<Mutex<SettingsManager>>;

pub fn report_settings_errors(console: &Console, settings: &SharedSettings, context: &str) {
    let errors = settings.lock().drain_errors();
    for error in errors {
        let scope = match error.scope {
            SettingsScope::Global => "global",
            SettingsScope::Project => "project",
        };
        console.error_line(
            Style::Yellow,
            &format!("Warning ({context}, {scope} settings): {}", error.error),
        );
    }
}

pub fn saved_trust(store: &ProjectTrustStore, cwd: &std::path::Path) -> bool {
    store.get(cwd).ok().flatten() == Some(true)
}
