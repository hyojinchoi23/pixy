use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollisionResourceType {
    Extension,
    Skill,
    Prompt,
    Theme,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceCollision {
    pub resource_type: CollisionResourceType,
    pub name: String,
    pub winner_path: PathBuf,
    pub loser_path: PathBuf,
    pub winner_source: Option<String>,
    pub loser_source: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticKind {
    Warning,
    Error,
    Collision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceDiagnostic {
    pub kind: DiagnosticKind,
    pub message: String,
    pub path: Option<PathBuf>,
    pub collision: Option<ResourceCollision>,
}

impl ResourceDiagnostic {
    pub fn warning(message: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            kind: DiagnosticKind::Warning,
            message: message.into(),
            path: Some(path.into()),
            collision: None,
        }
    }

    pub fn error(message: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            kind: DiagnosticKind::Error,
            message: message.into(),
            path: Some(path.into()),
            collision: None,
        }
    }

    pub fn collision(
        message: impl Into<String>,
        path: impl Into<PathBuf>,
        collision: ResourceCollision,
    ) -> Self {
        Self {
            kind: DiagnosticKind::Collision,
            message: message.into(),
            path: Some(path.into()),
            collision: Some(collision),
        }
    }
}
