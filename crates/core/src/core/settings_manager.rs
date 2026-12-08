use std::{
    borrow::Cow,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use pixy_ai::types::{Model, ThinkingLevel};
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    config::{expand_tilde_path, get_agent_dir},
    extensions::codemode::tool::CODEMODE_TOOL_NAME,
    utils::{
        json::stringify_object,
        paths::resolve_path,
        platform::HostPlatform,
        shell::{ShellContext, SystemShellProbe, get_shell_config},
        text::{strip_bom, trim_js},
    },
};

pub use super::settings_schema::{
    BranchSummarySettings, CompactionSettings, ProviderRetrySettings, QuietStartup, RetrySettings,
    Settings, ToolMode, TuiMode, WheelScrollLines,
};
use super::{
    auth_storage::file_lock::acquire_settings_sync,
    http_dispatcher::{DEFAULT_HTTP_IDLE_TIMEOUT_MS, parse_http_idle_timeout_ms},
    session_environment::SessionEnvironment,
    settings_defaults as defaults,
    tools::{DEFAULT_ACTIVE_TOOL_NAMES, DEFAULT_DIRECT_TOOL_NAMES, ToolName},
};

pub const CACHE_WARMING_MODES: &[&str] = &["off", "streaming", "idle"];
pub const DEFAULT_TOOL_NAMES: &[&str] = &{
    let [read, bash, edit, write, grep, find, webfetch] = DEFAULT_ACTIVE_TOOL_NAMES;
    [
        read,
        bash,
        edit,
        write,
        grep,
        find,
        webfetch,
        CODEMODE_TOOL_NAME,
    ]
};

pub fn is_tool_modifier(entry: &str) -> bool {
    entry.starts_with(['+', '-'])
}

pub fn get_tool_list_error(entries: &[String]) -> Option<String> {
    let modifiers: Vec<_> = entries
        .iter()
        .filter(|entry| is_tool_modifier(entry))
        .collect();
    if modifiers.is_empty() {
        return None;
    }
    if modifiers.len() != entries.len() {
        return Some("tool names cannot be mixed with +name or -name entries".to_owned());
    }
    modifiers
        .iter()
        .find(|entry| entry.contains('*'))
        .map(|pattern| {
            format!("+name and -name entries take exact tool names, not patterns: {pattern}")
        })
}

pub fn apply_tool_modifiers(base: &[String], entries: &[String]) -> Vec<String> {
    let mut tools = base.to_vec();
    for entry in entries.iter().filter(|entry| is_tool_modifier(entry)) {
        let (sign, name) = entry.split_at(1);
        let index = tools.iter().position(|tool| tool == name);
        match (sign, index) {
            ("+", None) if !name.is_empty() => tools.push(name.to_owned()),
            ("-", Some(index)) => {
                tools.remove(index);
            }
            _ => {}
        }
    }
    tools
}

fn resolve_default_tools(base: &[&str], entries: Vec<String>) -> Vec<String> {
    let mut tools: Vec<_> = entries
        .iter()
        .filter(|entry| !is_tool_modifier(entry))
        .cloned()
        .collect();
    if tools.is_empty() && !entries.is_empty() {
        tools = base.iter().map(|name| (*name).to_owned()).collect();
    }
    apply_tool_modifiers(&tools, &entries)
}

fn deep_merge_objects(base: &mut Settings, overrides: &Settings) {
    for (key, value) in overrides {
        if let (Some(Value::Object(previous)), Value::Object(value)) = (base.get_mut(key), value) {
            deep_merge_objects(previous, value);
        } else {
            base.insert(key.clone(), value.clone());
        }
    }
}

pub fn shell_mode_tool(context: &ShellContext<'_>, shell_path: Option<&str>) -> ToolName {
    if context.platform.is_windows() && get_shell_config(context, shell_path).is_err() {
        ToolName::Powershell
    } else {
        ToolName::Bash
    }
}

fn bash_settings_overrides(settings: &Settings) -> Option<&Value> {
    settings
        .get("experimental")
        .and_then(|value| value.get("bash"))
}

pub(crate) fn bash_background_tasks_enabled(settings: &Value) -> bool {
    settings
        .get("backgroundTasks")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

pub(crate) fn effective_bash_settings(settings: &Settings) -> Cow<'_, Value> {
    let explicit = bash_settings_overrides(settings);
    match ToolMode::from_settings(settings) {
        ToolMode::Codemode | ToolMode::Direct => {
            explicit.map_or(Cow::Owned(Value::Null), Cow::Borrowed)
        }
        ToolMode::Shell => {
            let mut features = Settings::from_iter(
                [
                    ("commands", json!(true)),
                    ("outputShape", json!("headTail")),
                    ("lineBytes", json!(1024)),
                    ("inlineBytes", json!(16384)),
                    ("imageHint", json!(true)),
                    ("noMatch", json!("ok")),
                    ("heredocHint", json!(true)),
                ]
                .map(|(key, value)| (key.to_owned(), value)),
            );
            if let Some(overrides) = explicit.and_then(Value::as_object) {
                deep_merge_objects(&mut features, overrides);
            }
            Cow::Owned(Value::Object(features))
        }
    }
}

fn deep_merge_settings(base: &Settings, overrides: &Settings) -> Settings {
    let mut merged = base.clone();
    deep_merge_objects(&mut merged, overrides);
    if let (Some(Value::Array(base)), Some(Value::Array(overrides))) =
        (base.get("defaultTools"), overrides.get("defaultTools"))
        && overrides
            .iter()
            .all(|entry| entry.as_str().is_some_and(is_tool_modifier))
    {
        merged.insert(
            "defaultTools".to_owned(),
            Value::Array(base.iter().chain(overrides).cloned().collect()),
        );
    }
    merged
}

fn object_properties(value: Option<&Value>) -> Settings {
    match value {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::Array(array)) => array
            .iter()
            .enumerate()
            .map(|(index, value)| (index.to_string(), value.clone()))
            .collect(),
        Some(Value::String(string)) => string
            .chars()
            .enumerate()
            .map(|(index, ch)| (index.to_string(), Value::String(ch.to_string())))
            .collect(),
        _ => Settings::new(),
    }
}

fn migrate_settings(mut settings: Settings) -> Settings {
    if !settings.contains_key("steeringMode")
        && let Some(mode) = settings.shift_remove("queueMode")
    {
        settings.insert("steeringMode".to_owned(), mode);
    }

    if !settings.contains_key("transport")
        && let Some(websockets) = settings.get("websockets").and_then(Value::as_bool)
    {
        settings.insert(
            "transport".to_owned(),
            json!(if websockets { "websocket" } else { "sse" }),
        );
        settings.shift_remove("websockets");
    }

    if let Some(shown) = settings
        .shift_remove("showCacheMissNotices")
        .and_then(|value| value.as_bool())
    {
        let mut notices: Settings = defaults::NOTICE_KEYS
            .into_iter()
            .map(|key| (key.to_owned(), json!(shown)))
            .collect();
        notices.extend(object_properties(
            settings.get("notices").filter(|value| !value.is_string()),
        ));
        settings.insert("notices".to_owned(), Value::Object(notices));
    }

    if let Some(Value::Object(skills)) = settings.get("skills") {
        let enabled = skills.get("enableSkillCommands").cloned();
        let directories = skills
            .get("customDirectories")
            .filter(|value| value.as_array().is_some_and(|dirs| !dirs.is_empty()))
            .cloned();
        if let Some(enabled) = enabled {
            settings.entry("enableSkillCommands").or_insert(enabled);
        }
        replace_field(&mut settings, "skills", directories);
    }

    if let Some(Value::Object(retry)) = settings.get_mut("retry")
        && let Some(max_delay) = retry.shift_remove("maxDelayMs").filter(Value::is_number)
        && retry
            .get("provider")
            .and_then(|provider| provider.get("maxRetryDelayMs"))
            .is_none_or(Value::is_null)
    {
        let mut provider =
            object_properties(retry.get("provider").filter(|value| !value.is_string()));
        provider.insert("maxRetryDelayMs".to_owned(), max_delay);
        retry.insert("provider".to_owned(), Value::Object(provider));
    }

    settings
}

fn parse_settings(content: Option<&str>) -> Result<Settings, serde_json::Error> {
    match content.filter(|value| !value.is_empty()) {
        Some(value) => serde_json::from_str(strip_bom(value)).map(migrate_settings),
        None => Ok(Settings::new()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsScope {
    Global,
    Project,
}

#[derive(Clone, Copy, Debug)]
pub struct SettingsManagerCreateOptions {
    pub project_trusted: bool,
}

impl Default for SettingsManagerCreateOptions {
    fn default() -> Self {
        Self {
            project_trusted: true,
        }
    }
}

#[derive(Debug, Error)]
pub enum SettingsFailure {
    #[error("Project is not trusted; refusing to write project settings")]
    UntrustedProject,
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    InvalidJson(#[from] serde_json::Error),
    #[error("{0}")]
    InvalidSetting(String),
}

#[derive(Debug)]
pub struct SettingsError {
    pub scope: SettingsScope,
    pub path: Option<PathBuf>,
    pub error: SettingsFailure,
}

pub type UpdateSettings<'a> =
    dyn FnMut(Option<&str>) -> Result<Option<String>, SettingsFailure> + 'a;

pub trait SettingsStorage: Send {
    fn with_lock(
        &mut self,
        scope: SettingsScope,
        write: bool,
        update: &mut UpdateSettings<'_>,
    ) -> Result<(), SettingsFailure>;

    fn path(&self, _scope: SettingsScope) -> Option<&Path> {
        None
    }
}

pub struct FileSettingsStorage {
    global: PathBuf,
    project: PathBuf,
}

impl FileSettingsStorage {
    pub fn new(environment: &SessionEnvironment, agent_dir: &Path) -> io::Result<Self> {
        let cwd = resolve_path(environment.cwd(), environment)?;
        let agent_dir = resolve_path(agent_dir, environment)?;
        Ok(Self {
            global: agent_dir.join("settings.json"),
            project: cwd
                .join(environment.app_config().config_dir_name())
                .join("settings.json"),
        })
    }

    fn scope_path(&self, scope: SettingsScope) -> &Path {
        match scope {
            SettingsScope::Global => &self.global,
            SettingsScope::Project => &self.project,
        }
    }
}

fn read_settings_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn parent_dir(path: &Path) -> io::Result<&Path> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Settings path has no parent directory",
            )
        })
}

fn write_settings_file(path: &Path, data: &str) -> io::Result<()> {
    let mut file = NamedTempFile::new_in(parent_dir(path)?)?;
    match fs::metadata(path) {
        Ok(metadata) => file.as_file().set_permissions(metadata.permissions())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    file.write_all(data.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

impl SettingsStorage for FileSettingsStorage {
    fn with_lock(
        &mut self,
        scope: SettingsScope,
        write: bool,
        update: &mut UpdateSettings<'_>,
    ) -> Result<(), SettingsFailure> {
        let path = self.scope_path(scope);
        if write {
            fs::create_dir_all(parent_dir(path)?)?;
        } else if !path.try_exists()? {
            update(None)?;
            return Ok(());
        }
        let lock = acquire_settings_sync(path).map_err(io::Error::other)?;
        let target = match fs::canonicalize(path) {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => path.to_owned(),
            Err(error) => return Err(error.into()),
        };
        let current = read_settings_file(&target)?;
        if let Some(next) = update(current.as_deref())? {
            lock.check().map_err(io::Error::other)?;
            write_settings_file(&target, &next)?;
        }
        lock.release()?;
        Ok(())
    }

    fn path(&self, scope: SettingsScope) -> Option<&Path> {
        Some(self.scope_path(scope))
    }
}

#[derive(Default)]
pub struct InMemorySettingsStorage {
    global: Option<String>,
    project: Option<String>,
}

impl SettingsStorage for InMemorySettingsStorage {
    fn with_lock(
        &mut self,
        scope: SettingsScope,
        _write: bool,
        update: &mut UpdateSettings<'_>,
    ) -> Result<(), SettingsFailure> {
        let content = match scope {
            SettingsScope::Global => &mut self.global,
            SettingsScope::Project => &mut self.project,
        };
        if let Some(next) = update(content.as_deref())? {
            *content = Some(next);
        }
        Ok(())
    }
}

enum FieldUpdate {
    Field(&'static str, Option<Value>),
    Nested(&'static str, String, Value),
}

impl FieldUpdate {
    fn apply(&self, settings: &mut Settings) {
        match self {
            Self::Field(key, value) => replace_field(settings, key, value.clone()),
            Self::Nested(key, nested, value) => {
                let mut object = object_properties(settings.get(*key));
                object.insert(nested.clone(), value.clone());
                settings.insert((*key).to_owned(), Value::Object(object));
            }
        }
    }
}

fn replace_field(settings: &mut Settings, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        settings.insert(key.to_owned(), value);
    } else {
        settings.shift_remove(key);
    }
}

#[derive(Default)]
struct ScopedSettings {
    values: Settings,
    pending: Vec<FieldUpdate>,
    load_failed: bool,
}

pub struct SettingsManager {
    environment: SessionEnvironment,
    storage: Box<dyn SettingsStorage>,
    global: ScopedSettings,
    project: ScopedSettings,
    effective: Settings,
    project_trusted: bool,
    errors: Vec<SettingsError>,
}

impl SettingsManager {
    pub fn create(
        environment: &SessionEnvironment,
        agent_dir: Option<&Path>,
        options: SettingsManagerCreateOptions,
    ) -> io::Result<Self> {
        let default_dir;
        let agent_dir = if let Some(dir) = agent_dir {
            dir
        } else {
            default_dir = get_agent_dir(environment)?;
            &default_dir
        };
        let storage = FileSettingsStorage::new(environment, agent_dir)?;
        Ok(Self::from_storage(environment, storage, options))
    }

    pub fn from_storage(
        environment: &SessionEnvironment,
        storage: impl SettingsStorage + 'static,
        options: SettingsManagerCreateOptions,
    ) -> Self {
        let mut manager = Self {
            environment: environment.clone(),
            storage: Box::new(storage),
            global: ScopedSettings::default(),
            project: ScopedSettings::default(),
            effective: Settings::new(),
            project_trusted: options.project_trusted,
            errors: Vec::new(),
        };
        manager.reload();
        manager
    }

    pub fn in_memory(
        environment: &SessionEnvironment,
        settings: Settings,
        options: SettingsManagerCreateOptions,
    ) -> Self {
        let storage = InMemorySettingsStorage {
            global: Some(Value::Object(migrate_settings(settings)).to_string()),
            project: None,
        };
        Self::from_storage(environment, storage, options)
    }

    pub fn get_settings(&self) -> Settings {
        self.effective.clone()
    }

    pub fn get_global_settings(&self) -> Settings {
        self.global.values.clone()
    }

    pub fn get_project_settings(&self) -> Settings {
        self.project.values.clone()
    }

    pub fn is_project_trusted(&self) -> bool {
        self.project_trusted
    }

    pub fn set_project_trusted(&mut self, trusted: bool) {
        if self.project_trusted != trusted {
            self.project = ScopedSettings::default();
            self.project_trusted = trusted;
            if trusted {
                self.reload_scope(SettingsScope::Project);
            }
            self.refresh_effective_settings();
        }
    }

    pub fn reload(&mut self) {
        self.reload_scope(SettingsScope::Global);
        if self.project_trusted {
            self.reload_scope(SettingsScope::Project);
        }
        self.refresh_effective_settings();
    }

    fn reload_scope(&mut self, scope: SettingsScope) {
        let mut loaded = Settings::new();
        let result = self.storage.with_lock(scope, false, &mut |current| {
            loaded = parse_settings(current)?;
            Ok(None)
        });
        let layer = self.layer_mut(scope);
        layer.pending.clear();
        layer.load_failed = result.is_err();
        match result {
            Ok(()) => {
                let invalid_tool_mode = loaded
                    .get("toolMode")
                    .is_some_and(|value| ToolMode::parse(value).is_none());
                layer.values = loaded;
                if invalid_tool_mode {
                    self.record_error(
                        scope,
                        SettingsFailure::InvalidSetting(
                            "toolMode must be \"codemode\", \"direct\", or \"shell\". An invalid value falls back to \"shell\"."
                                .to_owned(),
                        ),
                    );
                }
            }
            Err(error) => self.record_error(scope, error),
        }
    }

    pub fn apply_overrides(&mut self, overrides: &Settings) {
        self.effective = deep_merge_settings(&self.effective, overrides);
    }

    pub fn drain_errors(&mut self) -> Vec<SettingsError> {
        std::mem::take(&mut self.errors)
    }

    fn record_error(&mut self, scope: SettingsScope, error: SettingsFailure) {
        self.errors.push(SettingsError {
            scope,
            path: self.storage.path(scope).map(Path::to_owned),
            error,
        });
    }

    fn layer_mut(&mut self, scope: SettingsScope) -> &mut ScopedSettings {
        match scope {
            SettingsScope::Global => &mut self.global,
            SettingsScope::Project => &mut self.project,
        }
    }

    fn refresh_effective_settings(&mut self) {
        self.effective = deep_merge_settings(&self.global.values, &self.project.values);
    }

    fn persist_updates(
        &mut self,
        scope: SettingsScope,
        updates: impl IntoIterator<Item = FieldUpdate>,
    ) {
        let layer = self.layer_mut(scope);
        for update in updates {
            update.apply(&mut layer.values);
            if !layer.load_failed {
                layer.pending.push(update);
            }
        }
        let pending = std::mem::take(&mut layer.pending);
        self.refresh_effective_settings();
        if pending.is_empty() {
            return;
        }

        let result = self.storage.with_lock(scope, true, &mut |current| {
            let mut settings = parse_settings(current)?;
            for update in &pending {
                update.apply(&mut settings);
            }
            Ok(Some(stringify_object(&settings)?))
        });
        if let Err(error) = result {
            self.layer_mut(scope).pending = pending;
            self.record_error(scope, error);
        }
    }

    fn set_global(&mut self, key: &'static str, value: Option<Value>) {
        self.persist_updates(SettingsScope::Global, [FieldUpdate::Field(key, value)]);
    }

    fn set_nested(&mut self, key: &'static str, nested: &str, value: Value) {
        self.persist_updates(
            SettingsScope::Global,
            [FieldUpdate::Nested(key, nested.to_owned(), value)],
        );
    }

    fn set_project(&mut self, key: &'static str, value: Value) -> Result<(), SettingsFailure> {
        if !self.project_trusted {
            return Err(SettingsFailure::UntrustedProject);
        }
        self.persist_updates(
            SettingsScope::Project,
            [FieldUpdate::Field(key, Some(value))],
        );
        Ok(())
    }

    fn get_path(&self, key: &str) -> io::Result<Option<PathBuf>> {
        self.get_str(key)
            .map(|path| expand_tilde_path(Path::new(path), &self.environment))
            .transpose()
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        self.effective.get(key).and_then(Value::as_str)
    }

    fn nested_setting(&self, key: &str, nested: &str) -> Option<&Value> {
        self.effective.get(key)?.get(nested)
    }

    fn list_setting(&self, key: &str) -> Option<Vec<String>> {
        self.effective
            .get(key)?
            .as_array()
            .map(|value| array_strings(value))
    }

    fn timeout_setting(&self, key: &str) -> Result<Option<f64>, SettingsFailure> {
        self.effective
            .get(key)
            .map(|value| {
                parse_http_idle_timeout_ms(value).ok_or_else(|| {
                    SettingsFailure::InvalidSetting(format!(
                        "Invalid {key} setting: {}",
                        display_setting(value)
                    ))
                })
            })
            .transpose()
    }
}

fn array_strings(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn display_setting(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(_) => "[object Object]".to_owned(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    display_setting(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        _ => value.to_string(),
    }
}

impl SettingsManager {
    pub fn get_extension_changelog_version(&self, key: &str) -> Option<&str> {
        self.nested_setting("extensionChangelogVersions", key)?
            .as_str()
    }

    pub fn set_extension_changelog_version(&mut self, key: &str, version: &str) {
        self.set_nested("extensionChangelogVersions", key, json!(version));
    }

    pub fn get_session_dir(&self) -> io::Result<Option<PathBuf>> {
        self.get_path("sessionDir")
    }

    pub fn set_default_model_and_provider(&mut self, provider: &str, model_id: &str) {
        self.persist_updates(
            SettingsScope::Global,
            [
                FieldUpdate::Field("defaultProvider", Some(json!(provider))),
                FieldUpdate::Field("defaultModel", Some(json!(model_id))),
            ],
        );
    }

    pub fn get_theme_setting(&self) -> Option<&str> {
        self.get_str("theme")
    }

    pub fn get_theme(&self) -> Option<&str> {
        self.get_theme_setting()
            .filter(|theme| !theme.contains('/'))
    }

    pub fn get_default_thinking_level(&self) -> Option<ThinkingLevel> {
        serde_json::from_value(self.effective.get("defaultThinkingLevel")?.clone()).ok()
    }

    pub fn set_default_thinking_level(&mut self, level: ThinkingLevel) {
        self.set_global("defaultThinkingLevel", Some(json!(level)));
    }

    pub fn get_model_thinking_level(
        &self,
        provider: &str,
        model_id: &str,
    ) -> Option<ThinkingLevel> {
        serde_json::from_value(
            self.nested_setting("modelThinkingLevels", &format!("{provider}/{model_id}"))?
                .clone(),
        )
        .ok()
    }

    pub fn get_all_model_thinking_levels(&self) -> Settings {
        object_properties(self.effective.get("modelThinkingLevels"))
    }

    pub fn set_model_thinking_level(
        &mut self,
        provider: &str,
        model_id: &str,
        level: ThinkingLevel,
    ) {
        let mut levels = object_properties(self.global.values.get("modelThinkingLevels"));
        levels.insert(format!("{provider}/{model_id}"), json!(level));
        self.set_global("modelThinkingLevels", Some(Value::Object(levels)));
    }

    pub fn remove_model_thinking_level(&mut self, provider: &str, model_id: &str) {
        if let Some(Value::Object(levels)) = self.global.values.get("modelThinkingLevels") {
            let mut levels = levels.clone();
            levels.shift_remove(&format!("{provider}/{model_id}"));
            self.set_global(
                "modelThinkingLevels",
                (!levels.is_empty()).then_some(Value::Object(levels)),
            );
        }
    }

    fn compaction_token_setting(
        &self,
        field: &str,
        model: Option<&Model>,
        default: u64,
    ) -> Result<u64, SettingsFailure> {
        const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
        let parse = |value: &Value, key: &str| {
            value
                .as_f64()
                .filter(|value| (0.0..=MAX_SAFE_INTEGER).contains(value) && value.fract() == 0.0)
                .map(|value| value as u64)
                .ok_or_else(|| {
                    SettingsFailure::InvalidSetting(format!(
                        "Invalid {key} setting: {}. Expected a non-negative safe integer.",
                        display_setting(value)
                    ))
                })
        };
        let ordinary = self
            .nested_setting("compaction", field)
            .map(|value| parse(value, &format!("compaction.{field}")))
            .transpose()?;
        if let Some(model) = model {
            let key = format!("{}/{}", model.provider, model.id);
            if let Some(value) = self
                .nested_setting("compaction", "modelOverrides")
                .and_then(|value| value.get(&key))
            {
                let path = format!("compaction.modelOverrides[\"{key}\"]");
                let entry = value.as_object().ok_or_else(|| {
                    SettingsFailure::InvalidSetting(format!(
                        "Invalid {path} setting: {}. Expected an object.",
                        display_setting(value)
                    ))
                })?;
                if let Some(value) = entry.get(field) {
                    return parse(value, &format!("{path}.{field}"));
                }
            }
        }
        Ok(ordinary.unwrap_or(default))
    }

    pub fn get_compaction_reserve_tokens(
        &self,
        model: Option<&Model>,
    ) -> Result<u64, SettingsFailure> {
        self.compaction_token_setting("reserveTokens", model, defaults::COMPACTION_RESERVE_TOKENS)
    }

    pub fn get_compaction_keep_recent_tokens(
        &self,
        model: Option<&Model>,
    ) -> Result<u64, SettingsFailure> {
        self.compaction_token_setting(
            "keepRecentTokens",
            model,
            defaults::COMPACTION_KEEP_RECENT_TOKENS,
        )
    }

    pub fn get_compaction_settings(
        &self,
        model: Option<&Model>,
    ) -> Result<CompactionSettings, SettingsFailure> {
        Ok(CompactionSettings {
            enabled: self.get_compaction_enabled(),
            reserve_tokens: self.get_compaction_reserve_tokens(model)?,
            keep_recent_tokens: self.get_compaction_keep_recent_tokens(model)?,
        })
    }

    pub fn get_branch_summary_settings(&self) -> BranchSummarySettings {
        BranchSummarySettings {
            reserve_tokens: self
                .nested_setting("branchSummary", "reserveTokens")
                .and_then(Value::as_f64)
                .unwrap_or(defaults::BRANCH_SUMMARY_RESERVE_TOKENS as f64),
            skip_prompt: self.get_branch_summary_skip_prompt(),
        }
    }

    pub fn get_branch_summary_skip_prompt(&self) -> bool {
        self.nested_setting("branchSummary", "skipPrompt")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::BRANCH_SUMMARY_SKIP_PROMPT)
    }

    pub fn get_retry_settings(&self) -> RetrySettings {
        RetrySettings {
            enabled: self.get_retry_enabled(),
            max_retries: self
                .nested_setting("retry", "maxRetries")
                .and_then(Value::as_f64)
                .unwrap_or(defaults::RETRY_MAX_RETRIES as f64),
            base_delay_ms: self
                .nested_setting("retry", "baseDelayMs")
                .and_then(Value::as_f64)
                .unwrap_or(defaults::RETRY_BASE_DELAY_MS as f64),
            max_agent_delay_ms: self
                .nested_setting("retry", "maxAgentDelayMs")
                .and_then(Value::as_f64)
                .unwrap_or(defaults::RETRY_MAX_AGENT_DELAY_MS as f64),
        }
    }

    pub fn get_http_idle_timeout_ms(&self) -> Result<f64, SettingsFailure> {
        Ok(self
            .timeout_setting("httpIdleTimeoutMs")?
            .unwrap_or(DEFAULT_HTTP_IDLE_TIMEOUT_MS as f64))
    }

    pub fn set_http_idle_timeout_ms(&mut self, timeout_ms: f64) -> Result<(), SettingsFailure> {
        if !timeout_ms.is_finite() || timeout_ms < 0.0 {
            return Err(SettingsFailure::InvalidSetting(format!(
                "Invalid httpIdleTimeoutMs setting: {timeout_ms}"
            )));
        }
        self.set_global("httpIdleTimeoutMs", Some(json!(timeout_ms.floor())));
        Ok(())
    }

    pub fn get_cache_warming_mode(&self) -> &str {
        self.global
            .values
            .get("cacheWarming")
            .and_then(Value::as_str)
            .filter(|entry| CACHE_WARMING_MODES.contains(entry))
            .unwrap_or(defaults::CACHE_WARMING)
    }

    pub fn get_provider_retry_settings(&self) -> ProviderRetrySettings {
        let provider = self.nested_setting("retry", "provider");
        let number = |key: &str| {
            provider
                .and_then(|provider| provider.get(key))
                .and_then(Value::as_f64)
        };
        ProviderRetrySettings {
            timeout_ms: number("timeoutMs"),
            max_retries: number("maxRetries"),
            max_retry_delay_ms: number("maxRetryDelayMs")
                .unwrap_or(defaults::PROVIDER_MAX_RETRY_DELAY_MS as f64),
        }
    }

    pub fn get_websocket_connect_timeout_ms(&self) -> Result<Option<f64>, SettingsFailure> {
        self.timeout_setting("websocketConnectTimeoutMs")
    }

    pub fn get_external_editor_command(&self) -> String {
        self.get_str("externalEditor")
            .filter(|value| !trim_js(value).is_empty())
            .map(str::to_owned)
            .or_else(|| {
                self.environment
                    .env("VISUAL")
                    .filter(|value| !value.is_empty())
            })
            .or_else(|| {
                self.environment
                    .env("EDITOR")
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| default_external_editor_command(std::env::consts::OS).to_owned())
    }

    pub fn get_shell_path(&self) -> io::Result<Option<PathBuf>> {
        self.get_path("shellPath")
    }

    pub fn get_quiet_startup(&self) -> QuietStartup {
        match self.effective.get("quietStartup") {
            Some(Value::String(value)) if value == "header" => QuietStartup::Header,
            Some(Value::Bool(true)) => QuietStartup::On,
            _ => QuietStartup::Off,
        }
    }

    pub fn set_quiet_startup(&mut self, value: QuietStartup) {
        let value = match value {
            QuietStartup::Off => json!(false),
            QuietStartup::On => json!(true),
            QuietStartup::Header => json!("header"),
        };
        self.set_global("quietStartup", Some(value));
    }

    pub fn get_default_project_trust(&self) -> &str {
        match self
            .global
            .values
            .get("defaultProjectTrust")
            .and_then(Value::as_str)
        {
            Some(value @ ("always" | "never")) => value,
            _ => defaults::DEFAULT_PROJECT_TRUST,
        }
    }

    pub fn get_npm_command(&self) -> Option<Vec<String>> {
        self.list_setting("npmCommand")
    }

    pub fn set_npm_command(&mut self, command: Option<Vec<String>>) {
        self.set_global("npmCommand", command.map(|value| json!(value)));
    }

    pub fn set_enable_analytics(&mut self, enabled: bool) {
        let opt_in = FieldUpdate::Field("enableAnalytics", Some(json!(enabled)));
        if enabled
            && self
                .global
                .values
                .get("trackingId")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            let tracking_id =
                FieldUpdate::Field("trackingId", Some(json!(Uuid::new_v4().to_string())));
            self.persist_updates(SettingsScope::Global, [opt_in, tracking_id]);
        } else {
            self.persist_updates(SettingsScope::Global, [opt_in]);
        }
    }

    pub fn get_or_create_device_id(&mut self) -> String {
        if let Some(id) = self
            .global
            .values
            .get("deviceId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return id.to_owned();
        }
        let mut id = Uuid::new_v4().to_string();
        if !self.global.load_failed {
            let result = self
                .storage
                .with_lock(SettingsScope::Global, true, &mut |current| {
                    let mut settings = parse_settings(current)?;
                    if let Some(saved) = settings
                        .get("deviceId")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                    {
                        id = saved.to_owned();
                        return Ok(None);
                    }
                    settings.insert("deviceId".to_owned(), json!(id));
                    Ok(Some(stringify_object(&settings)?))
                });
            if let Err(error) = result {
                self.record_error(SettingsScope::Global, error);
            }
        }
        self.global.values.insert("deviceId".to_owned(), json!(id));
        self.refresh_effective_settings();
        id
    }

    pub fn get_packages(&self) -> Vec<Value> {
        self.effective
            .get("packages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_packages(&mut self, packages: Vec<Value>) {
        self.set_global("packages", Some(Value::Array(packages)));
    }

    pub fn set_project_packages(&mut self, packages: Vec<Value>) -> Result<(), SettingsFailure> {
        self.set_project("packages", Value::Array(packages))
    }

    pub fn get_thinking_budgets(&self) -> Option<&Settings> {
        self.effective.get("thinkingBudgets")?.as_object()
    }

    pub fn get_terminal_capability_overrides(&self) -> Settings {
        let mut overrides = Settings::new();
        if let Some(images) = self.nested_setting("terminal", "images") {
            match images {
                Value::String(mode) if mode == "kitty" || mode == "iterm2" => {
                    overrides.insert("images".to_owned(), images.clone());
                }
                Value::Bool(false) => {
                    overrides.insert("images".to_owned(), Value::Null);
                }
                _ => {}
            }
        }
        for key in ["trueColor", "hyperlinks"] {
            if let Some(value @ Value::Bool(_)) = self.nested_setting("terminal", key) {
                overrides.insert(key.to_owned(), value.clone());
            }
        }
        overrides
    }

    pub fn get_image_width_cells(&self) -> f64 {
        self.nested_setting("terminal", "imageWidthCells")
            .and_then(Value::as_f64)
            .map_or(defaults::IMAGE_WIDTH_CELLS as f64, |width| {
                width.floor().max(1.0)
            })
    }

    pub fn set_image_width_cells(&mut self, width: f64) {
        self.set_nested("terminal", "imageWidthCells", json!(width.floor().max(1.0)));
    }

    pub fn get_clear_on_shrink(&self) -> bool {
        self.nested_setting("terminal", "clearOnShrink")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                self.environment.product_env().clear_on_shrink() || defaults::CLEAR_ON_SHRINK
            })
    }

    pub fn set_clear_on_shrink(&mut self, enabled: bool) {
        self.set_nested("terminal", "clearOnShrink", json!(enabled));
    }

    pub fn get_tui_mode(&self) -> TuiMode {
        self.get_str("tuiMode")
            .and_then(TuiMode::parse)
            .unwrap_or(defaults::TUI_MODE)
    }

    pub fn set_tui_mode(&mut self, mode: TuiMode) {
        self.set_global("tuiMode", Some(json!(mode.as_str())));
    }

    pub fn get_fullscreen_exit_output(&self) -> &str {
        match self.get_str("fullscreenExitOutput") {
            Some(value @ "resume-hint") => value,
            _ => defaults::FULLSCREEN_EXIT_OUTPUT,
        }
    }

    pub fn get_fullscreen_scrollbar(&self) -> &str {
        match self.get_str("fullscreenScrollbar") {
            Some(value @ ("always" | "hidden")) => value,
            _ => defaults::FULLSCREEN_SCROLLBAR,
        }
    }

    pub fn get_fullscreen_wheel_scroll_lines(&self) -> WheelScrollLines {
        self.effective
            .get("fullscreenWheelScrollLines")
            .and_then(Value::as_f64)
            .map_or(WheelScrollLines::Auto, |lines| {
                WheelScrollLines::Lines(lines.floor().clamp(1.0, 100.0))
            })
    }

    pub fn set_fullscreen_wheel_scroll_lines(&mut self, lines: WheelScrollLines) {
        let value = match lines {
            WheelScrollLines::Auto => json!(defaults::FULLSCREEN_WHEEL_SCROLL_LINES),
            WheelScrollLines::Lines(lines) => json!(lines.floor().clamp(1.0, 100.0)),
        };
        self.set_global("fullscreenWheelScrollLines", Some(value));
    }

    pub fn get_enabled_models(&self) -> Option<Vec<String>> {
        self.list_setting("enabledModels")
    }

    pub(crate) fn host_context_enabled(&self) -> bool {
        self.effective
            .get("experimental")
            .and_then(|settings| settings.get("hostContext"))
            == Some(&Value::Bool(true))
    }

    pub(crate) fn codemode_persistent(&self) -> bool {
        self.effective
            .get("experimental")
            .and_then(|settings| settings.pointer("/codemode/persistent"))
            == Some(&Value::Bool(true))
    }

    pub(crate) fn bash_background_tasks_enabled(&self) -> bool {
        bash_settings_overrides(&self.effective).is_none_or(bash_background_tasks_enabled)
    }

    pub fn get_tool_mode(&self) -> ToolMode {
        ToolMode::from_settings(&self.effective)
    }

    pub(crate) fn command_shell_tool(&self) -> ToolName {
        let shell_path = self
            .get_shell_path()
            .ok()
            .flatten()
            .map(|path| path.to_string_lossy().into_owned());
        shell_mode_tool(
            &ShellContext {
                platform: HostPlatform::current(),
                environment: &self.environment,
                probe: &SystemShellProbe::for_session(&self.environment),
            },
            shell_path.as_deref(),
        )
    }

    pub(crate) fn tool_mode_defaults(&self) -> &'static [&'static str] {
        const BASH_TOOLS: &[&str] = &[ToolName::Bash.as_str()];
        const POWERSHELL_TOOLS: &[&str] = &[ToolName::Powershell.as_str()];
        match self.get_tool_mode() {
            ToolMode::Codemode => DEFAULT_TOOL_NAMES,
            ToolMode::Direct => &DEFAULT_DIRECT_TOOL_NAMES,
            ToolMode::Shell if self.command_shell_tool() == ToolName::Powershell => {
                POWERSHELL_TOOLS
            }
            ToolMode::Shell => BASH_TOOLS,
        }
    }

    pub(crate) fn get_default_tool_names(&self) -> Vec<String> {
        self.get_default_tools().unwrap_or_else(|| {
            self.tool_mode_defaults()
                .iter()
                .copied()
                .map(str::to_owned)
                .collect()
        })
    }

    pub fn get_default_tools(&self) -> Option<Vec<String>> {
        self.resolve_default_tools(self.tool_mode_defaults())
    }

    pub(crate) fn explicit_default_tool_names(&self, modifiers: &[String]) -> Vec<String> {
        apply_tool_modifiers(
            &self.resolve_default_tools(&[]).unwrap_or_default(),
            modifiers,
        )
    }

    fn resolve_default_tools(&self, base: &[&str]) -> Option<Vec<String>> {
        self.effective.get("defaultTools").map(|value| {
            resolve_default_tools(
                base,
                value
                    .as_array()
                    .map_or_else(Vec::new, |entries| array_strings(entries)),
            )
        })
    }

    pub fn set_enabled_models(&mut self, patterns: Option<Vec<String>>) {
        self.set_global("enabledModels", patterns.map(|value| json!(value)));
    }

    pub fn get_tree_filter_mode(&self) -> &str {
        match self.get_str("treeFilterMode") {
            Some(value @ ("no-tools" | "user-only" | "labeled-only" | "all")) => value,
            _ => defaults::TREE_FILTER_MODE,
        }
    }

    pub fn get_show_hardware_cursor(&self) -> bool {
        self.effective
            .get("showHardwareCursor")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| self.environment.product_env().hardware_cursor())
    }

    pub fn get_output_pad(&self) -> u8 {
        if self.effective.get("outputPad").and_then(Value::as_f64) == Some(0.0) {
            0
        } else {
            defaults::OUTPUT_PAD
        }
    }

    pub fn set_output_pad(&mut self, padding: u8) {
        self.set_global("outputPad", Some(json!(u8::from(padding != 0))));
    }

    pub fn get_code_block_indent(&self) -> &str {
        self.nested_setting("markdown", "codeBlockIndent")
            .and_then(Value::as_str)
            .unwrap_or(defaults::CODE_BLOCK_INDENT)
    }

    pub fn get_mermaid_rendering_mode(&self) -> &str {
        match self
            .nested_setting("markdown", "mermaid")
            .and_then(Value::as_str)
        {
            Some(value @ ("off" | "final")) => value,
            _ => defaults::MERMAID_RENDERING_MODE,
        }
    }

    pub fn set_mermaid_rendering_mode(&mut self, mode: &str) {
        self.set_nested("markdown", "mermaid", json!(mode));
    }

    pub fn get_warnings(&self) -> Settings {
        object_properties(self.effective.get("warnings"))
    }

    pub fn set_warnings(&mut self, warnings: Settings) {
        self.set_global("warnings", Some(Value::Object(warnings)));
    }

    pub fn get_notices(&self) -> Settings {
        let mut notices = defaults::notices();
        notices.extend(object_properties(self.effective.get("notices")));
        notices
    }

    pub fn set_notice(&mut self, key: &str, shown: bool) {
        self.set_nested("notices", key, json!(shown));
    }

    pub fn get_editor_padding_x(&self) -> f64 {
        self.effective
            .get("editorPaddingX")
            .and_then(Value::as_f64)
            .unwrap_or(defaults::EDITOR_PADDING_X as f64)
    }

    pub fn set_editor_padding_x(&mut self, padding: f64) {
        self.set_global(
            "editorPaddingX",
            Some(json!(padding.floor().clamp(0.0, 3.0))),
        );
    }

    pub fn get_autocomplete_max_visible(&self) -> f64 {
        self.effective
            .get("autocompleteMaxVisible")
            .and_then(Value::as_f64)
            .unwrap_or(defaults::AUTOCOMPLETE_MAX_VISIBLE as f64)
    }

    pub fn set_autocomplete_max_visible(&mut self, max_visible: f64) {
        self.set_global(
            "autocompleteMaxVisible",
            Some(json!(max_visible.floor().clamp(3.0, 20.0))),
        );
    }
}

pub fn default_external_editor_command(platform: &str) -> &'static str {
    match platform {
        "windows" | "win32" => "notepad",
        _ => "nano",
    }
}

impl SettingsManager {
    pub fn get_last_changelog_version(&self) -> Option<&str> {
        self.get_str("lastChangelogVersion")
    }

    pub fn get_default_provider(&self) -> Option<&str> {
        self.get_str("defaultProvider")
    }

    pub fn get_default_model(&self) -> Option<&str> {
        self.get_str("defaultModel")
    }

    pub fn get_steering_mode(&self) -> &str {
        self.get_str("steeringMode")
            .filter(|value| !value.is_empty())
            .unwrap_or(defaults::STEERING_MODE)
    }

    pub fn get_follow_up_mode(&self) -> &str {
        self.get_str("followUpMode")
            .filter(|value| !value.is_empty())
            .unwrap_or(defaults::FOLLOW_UP_MODE)
    }

    pub fn get_transport(&self) -> &str {
        self.get_str("transport").unwrap_or(defaults::TRANSPORT)
    }

    pub fn get_double_escape_action(&self) -> &str {
        self.get_str("doubleEscapeAction")
            .unwrap_or(defaults::DOUBLE_ESCAPE_ACTION)
    }

    pub fn get_shell_command_prefix(&self) -> Option<&str> {
        self.get_str("shellCommandPrefix")
    }

    pub fn get_tracking_id(&self) -> Option<&str> {
        self.get_str("trackingId")
    }

    pub fn set_last_changelog_version(&mut self, value: &str) {
        self.set_global("lastChangelogVersion", Some(json!(value)));
    }

    pub fn set_default_provider(&mut self, value: &str) {
        self.set_global("defaultProvider", Some(json!(value)));
    }

    pub fn set_default_model(&mut self, value: &str) {
        self.set_global("defaultModel", Some(json!(value)));
    }

    pub fn set_steering_mode(&mut self, value: &str) {
        self.set_global("steeringMode", Some(json!(value)));
    }

    pub fn set_follow_up_mode(&mut self, value: &str) {
        self.set_global("followUpMode", Some(json!(value)));
    }

    pub fn set_transport(&mut self, value: &str) {
        self.set_global("transport", Some(json!(value)));
    }

    pub fn set_double_escape_action(&mut self, value: &str) {
        self.set_global("doubleEscapeAction", Some(json!(value)));
    }

    pub fn set_theme(&mut self, value: &str) {
        self.set_global("theme", Some(json!(value)));
    }

    pub fn set_cache_warming_mode(&mut self, value: &str) {
        self.set_global("cacheWarming", Some(json!(value)));
    }

    pub fn set_fullscreen_exit_output(&mut self, value: &str) {
        self.set_global("fullscreenExitOutput", Some(json!(value)));
    }

    pub fn set_fullscreen_scrollbar(&mut self, value: &str) {
        self.set_global("fullscreenScrollbar", Some(json!(value)));
    }

    pub fn set_tree_filter_mode(&mut self, value: &str) {
        self.set_global("treeFilterMode", Some(json!(value)));
    }

    pub fn set_default_project_trust(&mut self, value: &str) {
        self.set_global("defaultProjectTrust", Some(json!(value)));
    }

    pub fn set_shell_path(&mut self, value: Option<&str>) {
        self.set_global("shellPath", value.map(|value| json!(value)));
    }

    pub fn set_shell_command_prefix(&mut self, value: Option<&str>) {
        self.set_global("shellCommandPrefix", value.map(|value| json!(value)));
    }

    pub fn get_compaction_enabled(&self) -> bool {
        self.nested_setting("compaction", "enabled")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::COMPACTION_ENABLED)
    }

    pub fn set_compaction_enabled(&mut self, enabled: bool) {
        self.set_nested("compaction", "enabled", json!(enabled));
    }

    pub fn get_retry_enabled(&self) -> bool {
        self.nested_setting("retry", "enabled")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::RETRY_ENABLED)
    }

    pub fn set_retry_enabled(&mut self, enabled: bool) {
        self.set_nested("retry", "enabled", json!(enabled));
    }

    pub fn get_hide_thinking_block(&self) -> bool {
        self.effective
            .get("hideThinkingBlock")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::HIDE_THINKING_BLOCK)
    }

    pub fn set_hide_thinking_block(&mut self, enabled: bool) {
        self.set_global("hideThinkingBlock", Some(json!(enabled)));
    }

    pub fn get_collapse_changelog(&self) -> bool {
        self.effective
            .get("collapseChangelog")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::COLLAPSE_CHANGELOG)
    }

    pub fn set_collapse_changelog(&mut self, enabled: bool) {
        self.set_global("collapseChangelog", Some(json!(enabled)));
    }

    pub fn get_enable_analytics(&self) -> bool {
        self.effective
            .get("enableAnalytics")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::ENABLE_ANALYTICS)
    }

    pub fn get_enable_skill_commands(&self) -> bool {
        self.effective
            .get("enableSkillCommands")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::ENABLE_SKILL_COMMANDS)
    }

    pub fn set_enable_skill_commands(&mut self, enabled: bool) {
        self.set_global("enableSkillCommands", Some(json!(enabled)));
    }

    pub fn get_show_images(&self) -> bool {
        self.nested_setting("terminal", "showImages")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::SHOW_IMAGES)
    }

    pub fn set_show_images(&mut self, enabled: bool) {
        self.set_nested("terminal", "showImages", json!(enabled));
    }

    pub fn get_show_terminal_progress(&self) -> bool {
        self.nested_setting("terminal", "showTerminalProgress")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::SHOW_TERMINAL_PROGRESS)
    }

    pub fn set_show_terminal_progress(&mut self, enabled: bool) {
        self.set_nested("terminal", "showTerminalProgress", json!(enabled));
    }

    pub fn get_fullscreen_copy_on_select(&self) -> bool {
        self.effective
            .get("fullscreenCopyOnSelect")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::FULLSCREEN_COPY_ON_SELECT)
    }

    pub fn set_fullscreen_copy_on_select(&mut self, enabled: bool) {
        self.set_global("fullscreenCopyOnSelect", Some(json!(enabled)));
    }

    pub fn get_image_auto_resize(&self) -> bool {
        self.nested_setting("images", "autoResize")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::IMAGE_AUTO_RESIZE)
    }

    pub fn set_image_auto_resize(&mut self, enabled: bool) {
        self.set_nested("images", "autoResize", json!(enabled));
    }

    pub fn get_block_images(&self) -> bool {
        self.nested_setting("images", "blockImages")
            .and_then(Value::as_bool)
            .unwrap_or(defaults::BLOCK_IMAGES)
    }

    pub fn set_block_images(&mut self, enabled: bool) {
        self.set_nested("images", "blockImages", json!(enabled));
    }

    pub fn set_show_hardware_cursor(&mut self, enabled: bool) {
        self.set_global("showHardwareCursor", Some(json!(enabled)));
    }

    pub fn get_extension_paths(&self) -> Vec<String> {
        self.list_setting("extensions").unwrap_or_default()
    }

    pub fn set_extension_paths(&mut self, paths: Vec<String>) {
        self.set_global("extensions", Some(json!(paths)));
    }

    pub fn set_project_extension_paths(
        &mut self,
        paths: Vec<String>,
    ) -> Result<(), SettingsFailure> {
        self.set_project("extensions", json!(paths))
    }

    pub fn get_skill_paths(&self) -> Vec<String> {
        self.list_setting("skills").unwrap_or_default()
    }

    pub fn set_skill_paths(&mut self, paths: Vec<String>) {
        self.set_global("skills", Some(json!(paths)));
    }

    pub fn set_project_skill_paths(&mut self, paths: Vec<String>) -> Result<(), SettingsFailure> {
        self.set_project("skills", json!(paths))
    }

    pub fn get_prompt_template_paths(&self) -> Vec<String> {
        self.list_setting("prompts").unwrap_or_default()
    }

    pub fn set_prompt_template_paths(&mut self, paths: Vec<String>) {
        self.set_global("prompts", Some(json!(paths)));
    }

    pub fn set_project_prompt_template_paths(
        &mut self,
        paths: Vec<String>,
    ) -> Result<(), SettingsFailure> {
        self.set_project("prompts", json!(paths))
    }

    pub fn get_theme_paths(&self) -> Vec<String> {
        self.list_setting("themes").unwrap_or_default()
    }

    pub fn set_theme_paths(&mut self, paths: Vec<String>) {
        self.set_global("themes", Some(json!(paths)));
    }

    pub fn set_project_theme_paths(&mut self, paths: Vec<String>) -> Result<(), SettingsFailure> {
        self.set_project("themes", json!(paths))
    }
}
