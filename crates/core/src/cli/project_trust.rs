use std::path::PathBuf;

use crate::core::extensions::{ExtensionMode, ProjectTrustContext};

/// `createProjectTrustContext` for the modes without a startup UI: trust prompts get no
/// selector, so they resolve to the default answers. The startup selectors of the interactive
/// mode are not ported (ADR-051·053).
pub fn create_project_trust_context(cwd: PathBuf, mode: ExtensionMode) -> ProjectTrustContext {
    ProjectTrustContext {
        cwd,
        mode,
        ui: None,
    }
}
