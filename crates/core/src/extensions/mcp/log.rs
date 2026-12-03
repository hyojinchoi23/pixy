use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::SystemTime,
};

use chrono::{DateTime, SecondsFormat, Utc};
use parking_lot::Mutex;
use serde_json::Value;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

fn format_data(data: &Value) -> String {
    match data {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

pub fn format_mcp_log_message(server: &str, params: Option<&Value>, now: SystemTime) -> String {
    let wrapped;
    let message = match params {
        Some(Value::Object(message)) => message,
        other => {
            wrapped = other
                .map(|data| serde_json::Map::from_iter([("data".to_owned(), data.clone())]))
                .unwrap_or_default();
            &wrapped
        }
    };
    let level = message
        .get("level")
        .and_then(Value::as_str)
        .unwrap_or("info");
    let logger = message
        .get("logger")
        .and_then(Value::as_str)
        .filter(|logger| !logger.is_empty())
        .map(|logger| format!(" {logger}:"))
        .unwrap_or_default();
    let data = message
        .get("data")
        .map(format_data)
        .unwrap_or_else(|| "undefined".to_owned());
    let text = data.replace("\r\n", "\n").replace('\n', "\n    ");
    let stamp = DateTime::<Utc>::from(now).to_rfc3339_opts(SecondsFormat::Millis, true);
    format!("{stamp} [{server}] {level}{logger} {text}\n")
}

pub struct McpServerLog {
    path: PathBuf,
    size: Mutex<Option<u64>>,
}

impl McpServerLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            size: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write(&self, server: &str, params: Option<&Value>) {
        let line = format_mcp_log_message(server, params, SystemTime::now());
        let mut size = self.size.lock();
        let _ = self.append(&mut size, &line);
    }

    fn append(&self, size: &mut Option<u64>, line: &str) -> std::io::Result<()> {
        let mut current = match *size {
            Some(current) => current,
            None => {
                if let Some(parent) = self.path.parent() {
                    fs::create_dir_all(parent)?;
                }
                self.current_size()
            }
        };
        if current > MAX_LOG_BYTES {
            if self.current_size() > MAX_LOG_BYTES {
                let mut rotated = self.path.clone().into_os_string();
                rotated.push(".1");
                fs::rename(&self.path, rotated)?;
            }
            current = self.current_size();
        }
        *size = Some(current);
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?
            .write_all(line.as_bytes())?;
        *size = Some(current + line.len() as u64);
        Ok(())
    }

    fn current_size(&self) -> u64 {
        fs::metadata(&self.path).map_or(0, |metadata| metadata.len())
    }
}
