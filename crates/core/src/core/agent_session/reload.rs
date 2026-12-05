use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::core::{
    extensions::{
        DiscoveryReason, SessionShutdownEvent, SessionShutdownReason, SessionStartEvent,
        SessionStartReason, runner::emit_session_shutdown_event,
    },
    resource_loader::{
        ContextFile, LoadExtensionsResult, PromptsResult, ResourceExtensionPaths, ResourceLoader,
        SkillsResult, ThemesResult,
    },
    settings_manager::apply_tool_modifiers,
};

use super::session::{AgentSession, Inner};

#[derive(Default)]
pub struct ReloadOptions {
    pub before_session_start: Option<Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>>,
}

struct FrozenLoader {
    extensions: LoadExtensionsResult,
    skills: SkillsResult,
    prompts: PromptsResult,
    themes: ThemesResult,
    agents_files: Vec<ContextFile>,
    system_prompt: Option<String>,
    system_prompt_source: Option<PathBuf>,
    append_system_prompt: Vec<String>,
    append_system_prompt_sources: Vec<PathBuf>,
    deferred: Arc<Mutex<Vec<ResourceExtensionPaths>>>,
}

impl FrozenLoader {
    fn capture(
        loader: &dyn ResourceLoader,
        deferred: Arc<Mutex<Vec<ResourceExtensionPaths>>>,
    ) -> Self {
        let extensions = loader.get_extensions();
        Self {
            extensions: LoadExtensionsResult {
                runner: extensions.runner.clone(),
                extensions: extensions.extensions.clone(),
                errors: extensions.errors.clone(),
                warnings: extensions.warnings.clone(),
            },
            skills: loader.get_skills(),
            prompts: loader.get_prompts(),
            themes: loader.get_themes(),
            agents_files: loader.get_agents_files().to_vec(),
            system_prompt: loader.get_system_prompt().map(str::to_owned),
            system_prompt_source: loader.get_system_prompt_source().map(Path::to_path_buf),
            append_system_prompt: loader.get_append_system_prompt().to_vec(),
            append_system_prompt_sources: loader.get_append_system_prompt_sources().to_vec(),
            deferred,
        }
    }
}

impl ResourceLoader for FrozenLoader {
    fn get_extensions(&self) -> &LoadExtensionsResult {
        &self.extensions
    }
    fn get_skills(&self) -> SkillsResult {
        self.skills.clone()
    }
    fn get_prompts(&self) -> PromptsResult {
        self.prompts.clone()
    }
    fn get_themes(&self) -> ThemesResult {
        self.themes.clone()
    }
    fn get_agents_files(&self) -> &[ContextFile] {
        &self.agents_files
    }
    fn get_system_prompt(&self) -> Option<&str> {
        self.system_prompt.as_deref()
    }
    fn get_system_prompt_source(&self) -> Option<&Path> {
        self.system_prompt_source.as_deref()
    }
    fn get_append_system_prompt(&self) -> &[String] {
        &self.append_system_prompt
    }
    fn get_append_system_prompt_sources(&self) -> &[PathBuf] {
        &self.append_system_prompt_sources
    }
    fn extend_resources(&mut self, paths: ResourceExtensionPaths) {
        self.deferred.lock().push(paths);
    }
}

struct ReloadGuard<'a>(&'a Inner);

impl Drop for ReloadGuard<'_> {
    fn drop(&mut self) {
        self.0.state.lock().reload_in_progress = false;
    }
}

impl AgentSession {
    pub async fn reload(&self, options: ReloadOptions) -> Result<(), String> {
        let inner = &self.inner;
        {
            let mut state = inner.state.lock();
            if state.is_agent_run_active {
                return Err("Wait for the current response to finish before reloading.".to_owned());
            }
            if state.reload_in_progress {
                return Err("A reload is already in progress.".to_owned());
            }
            state.reload_in_progress = true;
        }
        let _reload = ReloadGuard(inner);
        if inner.is_compacting() {
            return Err("Wait for compaction to finish before reloading.".to_owned());
        }

        let old_runner = inner.runner();
        let previous_flag_values = old_runner.get_flag_values();
        emit_session_shutdown_event(
            &old_runner,
            SessionShutdownEvent {
                reason: SessionShutdownReason::Reload,
                target_session_file: None,
            },
        )
        .await;
        old_runner.invalidate(None);
        inner.model_runtime.lock().clear_extension_providers();

        let previous_default_tools: HashSet<String> =
            inner.default_tools_for_reload().into_iter().collect();
        let previous_mode = inner.settings.lock().get_tool_mode();
        inner.settings.lock().reload();
        inner.sync_queue_modes_from_settings();
        let fork = inner.resource_loader.lock().fork_for_reload();
        let handle = tokio::runtime::Handle::current();
        match fork {
            Some(mut fresh) => {
                let (fresh, reloaded) = tokio::task::spawn_blocking(move || {
                    let reloaded = handle.block_on(fresh.reload_all());
                    (fresh, reloaded)
                })
                .await
                .map_err(|error| error.to_string())?;
                reloaded?;
                *inner.resource_loader.lock() = fresh;
            }
            None => {
                let deferred = Arc::new(Mutex::new(Vec::new()));
                let mut real = {
                    let mut slot = inner.resource_loader.lock();
                    let frozen = FrozenLoader::capture(&**slot, deferred.clone());
                    std::mem::replace(&mut *slot, Box::new(frozen))
                };
                let restore = inner.clone();
                let reloaded = tokio::task::spawn_blocking(move || {
                    let reloaded = handle.block_on(real.reload_all());
                    for paths in std::mem::take(&mut *deferred.lock()) {
                        real.extend_resources(paths);
                    }
                    *restore.resource_loader.lock() = real;
                    reloaded
                })
                .await
                .map_err(|error| error.to_string())?;
                reloaded?;
            }
        }

        let added_default_tools: Vec<String> = inner
            .default_tools_for_reload()
            .into_iter()
            .filter(|name| !previous_default_tools.contains(name))
            .collect();
        let (mode, mode_defaults, explicit) = {
            let modifiers = inner.state.lock().default_tool_modifiers.clone();
            let settings = inner.settings.lock();
            (
                settings.get_tool_mode(),
                settings.tool_mode_defaults(),
                settings.explicit_default_tool_names(&modifiers),
            )
        };
        let mut active = inner.active_tool_names();
        {
            let mut state = inner.state.lock();
            state
                .mode_default_tool_names
                .retain(|name| !explicit.contains(name));
            if previous_mode != mode {
                let dropped: HashSet<String> = state
                    .mode_default_tool_names
                    .extract_if(|name| !mode_defaults.contains(&name.as_str()))
                    .collect();
                active.retain(|name| !dropped.contains(name));
                state
                    .pending_tool_names
                    .retain(|name| !dropped.contains(name));
            }
            for name in &added_default_tools {
                if !active.contains(name)
                    && !state.pending_tool_names.contains(name)
                    && !explicit.contains(name)
                {
                    state.mode_default_tool_names.insert(name.clone());
                }
            }
            for name in &active {
                if !state.pending_tool_names.contains(name) {
                    state.pending_tool_names.push(name.clone());
                }
            }
            state.restored_tool_names = active.iter().cloned().collect();
        }

        let new_runner = inner.resource_loader.lock().get_extensions().runner.clone();
        for (name, value) in previous_flag_values {
            new_runner.set_flag_value(name, value);
        }
        inner.install_runner(new_runner);
        let mut next_active = active;
        next_active.extend(added_default_tools);
        inner.build_runtime(Some(next_active), true).await;

        if inner.state.lock().extensions_bound {
            if let Some(before_session_start) = options.before_session_start {
                before_session_start().await;
            }
            let runner = inner.runner();
            runner
                .emit(SessionStartEvent {
                    reason: SessionStartReason::Reload,
                    previous_session_file: None,
                })
                .await;
            runner.report_unhandled_mcp_servers();
            inner
                .extend_resources_from_extensions(DiscoveryReason::Reload)
                .await;
        }
        Ok(())
    }
}

impl Inner {
    fn default_tools_for_reload(&self) -> Vec<String> {
        let (uses_default_tools, modifiers) = {
            let state = self.state.lock();
            (
                state.uses_default_tools,
                state.default_tool_modifiers.clone(),
            )
        };
        if !uses_default_tools {
            return Vec::new();
        }
        let base = self.settings.lock().get_default_tool_names();
        apply_tool_modifiers(&base, &modifiers)
    }

    pub(super) fn install_runner(
        self: &Arc<Self>,
        runner: Arc<crate::core::extensions::ExtensionRunner>,
    ) {
        *self.runner_slot.lock() = runner.clone();
        if let Some(runner_ref) = &self.runner_ref {
            *runner_ref.lock() = runner;
        }
    }
}
