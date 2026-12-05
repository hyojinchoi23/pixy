use std::{collections::BTreeMap, io, path::Path};

pub(super) fn quote_scan_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = if cfg!(windows) {
        path.replace('\\', "/").into()
    } else {
        path
    };
    let suffix = path.trim_start_matches(|c: char| c.is_ascii_digit());
    let numbered =
        suffix.len() < path.len() && (suffix.starts_with(": ") || suffix.starts_with("- "));
    if path == "--" || path.starts_with('"') || numbered || path.chars().any(char::is_control) {
        let json = serde_json::Value::String(path.into_owned()).to_string();
        let mut escaped = String::with_capacity(json.len());
        for c in json.chars() {
            if c.is_control() {
                escaped.push_str(&format!("\\u{:04x}", u32::from(c)));
            } else {
                escaped.push(c);
            }
        }
        escaped
    } else {
        path.into_owned()
    }
}

#[derive(Default)]
struct IssueGroup {
    count: usize,
    samples: Vec<String>,
}

#[derive(Default)]
pub(super) struct ScanIssues(BTreeMap<io::ErrorKind, IssueGroup>);

impl ScanIssues {
    pub(super) fn record_io(&mut self, path: Option<&Path>, error: &io::Error) {
        let group = self.0.entry(error.kind()).or_default();
        group.count += 1;
        if let Some(path) = path
            && group.samples.len() < 3
        {
            group.samples.push(quote_scan_path(path));
        }
    }

    pub(super) fn record_walk(&mut self, root: &Path, error: &ignore::Error) {
        let (mut error, mut path) = (error, None);
        loop {
            match error {
                ignore::Error::WithPath { path: entry, err } => {
                    path = Some(entry.as_path());
                    error = err;
                }
                ignore::Error::WithDepth { err, .. } => error = err,
                ignore::Error::Io(error) => {
                    self.record_io(path.map(|path| relative_to(root, path)), error);
                    break;
                }
                ignore::Error::Loop { .. }
                | ignore::Error::Partial(_)
                | ignore::Error::WithLineNumber { .. }
                | ignore::Error::Glob { .. }
                | ignore::Error::UnrecognizedFileType(_)
                | ignore::Error::InvalidDefinition => break,
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn notices(&self) -> impl Iterator<Item = String> + '_ {
        self.0.iter().map(|(kind, group)| {
            let reason = io::Error::from(*kind).to_string().to_ascii_lowercase();
            let plural = if group.count == 1 { "" } else { "s" };
            let mut notice = format!("Could not read {} path{plural} ({reason})", group.count);
            if !group.samples.is_empty() {
                notice.push_str(": ");
                notice.push_str(&group.samples.join(", "));
            }
            notice
        })
    }
}

fn relative_to<'a>(root: &Path, path: &'a Path) -> &'a Path {
    path.strip_prefix(root).unwrap_or(path)
}
