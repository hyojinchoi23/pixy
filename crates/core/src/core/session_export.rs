use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

use super::{
    session_environment::SessionEnvironment,
    session_manager::{CURRENT_SESSION_VERSION, SessionStorage},
};

/// Export-only entries appended after the branch: `(parentId, timestamp) -> entries`.
pub type TrailingEntries<'a> = &'a dyn Fn(Option<&str>, &str) -> Vec<Value>;

fn now_iso() -> String {
    DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Serialize the current branch and optional export-only entries as JSONL.
pub fn serialize_session_branch(
    session: &dyn SessionStorage,
    trailing: Option<TrailingEntries<'_>>,
) -> String {
    let timestamp = now_iso();
    let mut entries = vec![json!({
        "type": "session",
        "version": CURRENT_SESSION_VERSION,
        "id": session.get_session_id(),
        "timestamp": timestamp,
        "cwd": session.get_cwd().to_string_lossy(),
    })];
    let mut parent_id: Option<String> = None;
    for entry in session.get_branch(None) {
        let mut entry = (*entry).clone();
        if let Value::Object(fields) = &mut entry {
            fields.insert(
                "parentId".into(),
                parent_id.as_ref().map_or(Value::Null, |id| json!(id)),
            );
        }
        parent_id = entry.get("id").and_then(Value::as_str).map(str::to_owned);
        entries.push(entry);
    }
    if let Some(trailing) = trailing {
        entries.extend(trailing(parent_id.as_deref(), &timestamp));
    }
    let mut out = entries
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    out
}

/// Write the current session branch and optional export-only entries as JSONL.
pub fn export_session_to_jsonl(
    session: &dyn SessionStorage,
    output_path: Option<&Path>,
    environment: &SessionEnvironment,
    trailing: Option<TrailingEntries<'_>>,
) -> io::Result<PathBuf> {
    let default_name;
    let output = match output_path {
        Some(path) => path,
        None => {
            default_name = PathBuf::from(format!(
                "session-{}.jsonl",
                now_iso().replace([':', '.'], "-")
            ));
            &default_name
        }
    };
    let file_path = crate::utils::paths::resolve_path(output, environment)?;
    if let Some(dir) = file_path.parent()
        && !dir.exists()
    {
        fs::create_dir_all(dir)?;
    }
    fs::write(&file_path, serialize_session_branch(session, trailing))?;
    Ok(file_path)
}
