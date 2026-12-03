use std::path::{Path, PathBuf};

use thiserror::Error;

use super::{session_environment::SessionEnvironment, session_manager::SessionStorage};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionCwdIssue {
    pub session_file: Option<PathBuf>,
    pub session_cwd: PathBuf,
    pub fallback_cwd: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MissingSessionCwdChoice {
    Continue,
    Fork,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingSessionCwdOption {
    pub label: String,
    pub value: Option<MissingSessionCwdChoice>,
}

#[derive(Debug, Error)]
#[error("{}", format_missing_session_cwd_error(.issue))]
pub struct MissingSessionCwdError {
    pub issue: SessionCwdIssue,
}

pub fn get_missing_session_cwd_issue(
    session: &dyn SessionStorage,
    environment: &SessionEnvironment,
) -> Option<SessionCwdIssue> {
    let file = session.get_session_file()?;
    let cwd = session.get_cwd();
    (!cwd.as_os_str().is_empty() && !cwd.exists()).then(|| SessionCwdIssue {
        session_file: Some(file.to_owned()),
        session_cwd: cwd.to_owned(),
        fallback_cwd: environment.cwd().to_owned(),
    })
}

pub fn format_missing_session_cwd_error(issue: &SessionCwdIssue) -> String {
    let session_file = issue
        .session_file
        .as_deref()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|file| format!("\nSession file: {}", file.display()))
        .unwrap_or_default();
    format!(
        "Stored session working directory does not exist: {}{session_file}\nCurrent working directory: {}",
        issue.session_cwd.display(),
        issue.fallback_cwd.display()
    )
}

pub fn format_missing_session_cwd_prompt(issue: &SessionCwdIssue) -> String {
    format!(
        "Session cwd does not exist: {}",
        issue.session_cwd.display()
    )
}

pub fn get_missing_session_cwd_options(issue: &SessionCwdIssue) -> [MissingSessionCwdOption; 3] {
    let cwd = Path::display(&issue.fallback_cwd);
    [
        MissingSessionCwdOption {
            label: format!("Continue in {cwd} (asks again next time)"),
            value: Some(MissingSessionCwdChoice::Continue),
        },
        MissingSessionCwdOption {
            label: format!("Fork into {cwd} (new session ID, original kept)"),
            value: Some(MissingSessionCwdChoice::Fork),
        },
        MissingSessionCwdOption {
            label: "Cancel".into(),
            value: None,
        },
    ]
}

pub fn assert_session_cwd_exists(
    session: &dyn SessionStorage,
    environment: &SessionEnvironment,
) -> Result<(), MissingSessionCwdError> {
    match get_missing_session_cwd_issue(session, environment) {
        Some(issue) => Err(MissingSessionCwdError { issue }),
        None => Ok(()),
    }
}
