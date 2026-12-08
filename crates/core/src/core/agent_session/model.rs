use std::{future::Future, sync::Arc};

use pixy_agent::types::{QueueMode, ThinkingLevel};
use pixy_ai::{models::get_supported_thinking_levels, types::Model};

use crate::core::{
    extensions::{ModelSelectEvent, ModelSelectSource, ThinkingLevelSelectEvent},
    model_config::ConfiguredModel,
    model_resolver::ScopedModel,
};

use super::{
    session::{AgentSession, Inner, spawn_detached},
    types::{AgentSessionEvent, thinking_level_name},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModelMutationOptions {
    pub persist: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CycleDirection {
    Forward,
    Backward,
}

#[derive(Clone, Debug)]
pub struct ModelCycleResult {
    pub model: Arc<Model>,
    pub thinking_level: ThinkingLevel,
    pub is_scoped: bool,
}

fn next_cycle_index(
    current_index: Option<usize>,
    length: usize,
    direction: CycleDirection,
) -> Option<usize> {
    if length == 0 {
        return None;
    }
    let Some(current) = current_index else {
        return Some(match direction {
            CycleDirection::Forward => 0,
            CycleDirection::Backward => length - 1,
        });
    };
    if length == 1 {
        return None;
    }
    Some(match direction {
        CycleDirection::Forward => (current + 1) % length,
        CycleDirection::Backward => (current + length - 1) % length,
    })
}

fn same_model(left: &Model, right: &Model) -> bool {
    left.provider == right.provider && left.id == right.id
}

pub(super) fn queue_mode_from_name(name: &str) -> QueueMode {
    match name {
        "all" => QueueMode::All,
        _ => QueueMode::OneAtATime,
    }
}

impl AgentSession {
    pub async fn set_model(&self, model: Arc<Model>) -> Result<(), String> {
        self.set_model_with(model, ModelMutationOptions::default())
            .await
    }

    pub async fn set_model_with(
        &self,
        model: Arc<Model>,
        options: ModelMutationOptions,
    ) -> Result<(), String> {
        let inner = &self.inner;
        if !inner.check_auth_fresh(&model.provider).await? {
            return Err(format!("No API key for {}/{}", model.provider, model.id));
        }
        let previous = inner.current_model();
        let level = inner.thinking_level_for_model_switch(&model, None);
        let model_changed = inner.apply_model_selection(&model, previous.as_ref())?;
        if options.persist {
            inner
                .settings
                .lock()
                .set_default_model_and_provider(&model.provider, &model.id);
            inner.add_persisted_default_to_non_empty_scope(&model);
        }
        self.publish_model_selection(level, model_changed).await;
        inner
            .emit_model_select(model, previous, ModelSelectSource::Set)
            .await;
        Ok(())
    }

    pub async fn cycle_model(
        &self,
        direction: CycleDirection,
        options: ModelMutationOptions,
    ) -> Result<Option<ModelCycleResult>, String> {
        let inner = &self.inner;
        let scoped: Arc<[ScopedModel]> = inner.state.lock().scoped_models.clone();
        let (next, explicit_level, is_scoped, current) = if scoped.is_empty() {
            let available: Vec<Arc<ConfiguredModel>> =
                inner.model_runtime.lock().get_available_snapshot();
            let current = inner.current_model();
            let index = current.as_deref().and_then(|current| {
                available
                    .iter()
                    .position(|model| same_model(&model.model, current))
            });
            let Some(next_index) = next_cycle_index(index, available.len(), direction) else {
                return Ok(None);
            };
            (available[next_index].model.clone(), None, false, current)
        } else {
            let available_ids: Vec<(String, String)> = inner
                .model_runtime
                .lock()
                .get_available_snapshot()
                .iter()
                .map(|model| (model.provider.clone(), model.id.clone()))
                .collect();
            let candidates: Vec<&ScopedModel> = scoped
                .iter()
                .filter(|candidate| {
                    available_ids.iter().any(|(provider, id)| {
                        *provider == candidate.model.provider && *id == candidate.model.id
                    })
                })
                .collect();
            let current = inner.current_model();
            let index = current.as_deref().and_then(|current| {
                candidates
                    .iter()
                    .position(|candidate| same_model(&candidate.model.model, current))
            });
            let Some(next_index) = next_cycle_index(index, candidates.len(), direction) else {
                return Ok(None);
            };
            let next = candidates[next_index];
            (next.model.model.clone(), next.thinking_level, true, current)
        };

        let level = inner.thinking_level_for_model_switch(&next, explicit_level);
        let model_changed = inner.apply_model_selection(&next, current.as_ref())?;
        if options.persist {
            inner
                .settings
                .lock()
                .set_default_model_and_provider(&next.provider, &next.id);
            inner.add_persisted_default_to_non_empty_scope(&next);
        }
        self.publish_model_selection(level, model_changed).await;
        inner
            .emit_model_select(next.clone(), current, ModelSelectSource::Cycle)
            .await;
        Ok(Some(ModelCycleResult {
            model: next,
            thinking_level: self.thinking_level(),
            is_scoped,
        }))
    }

    pub fn set_thinking_level(&self, level: ThinkingLevel) {
        self.set_thinking_level_with(level, ModelMutationOptions::default());
    }

    pub fn set_thinking_level_with(&self, level: ThinkingLevel, options: ModelMutationOptions) {
        let Some(event) = self.apply_thinking_level(level, options) else {
            return;
        };
        let runner = self.inner.runner();
        spawn_detached(async move {
            runner.emit(event).await;
        });
    }

    async fn publish_model_selection(&self, level: ThinkingLevel, model_changed: bool) {
        let event = self.apply_thinking_level(level, ModelMutationOptions::default());
        if model_changed || event.is_some() {
            self.inner.publish_model_change();
        }
        let Some(event) = event else {
            return;
        };
        let runner = self.inner.runner();
        let mut pending = Box::pin(async move {
            runner.emit(event).await;
        });
        let started =
            std::future::poll_fn(|cx| std::task::Poll::Ready(pending.as_mut().poll(cx))).await;
        if started.is_pending() {
            spawn_detached(pending);
        }
    }

    fn apply_thinking_level(
        &self,
        level: ThinkingLevel,
        options: ModelMutationOptions,
    ) -> Option<ThinkingLevelSelectEvent> {
        let available = self.get_available_thinking_levels();
        let effective = if available.contains(&level) {
            level
        } else {
            self.inner.clamp_thinking_level(level)
        };
        let previous = self.inner.agent.state().thinking_level;
        self.inner.agent.set_thinking_level(effective);
        if options.persist {
            self.inner.settings.lock().set_default_thinking_level(level);
        }
        if effective == previous {
            return None;
        }
        let _ = self
            .inner
            .session_manager
            .lock()
            .append_thinking_level_change(thinking_level_name(effective));
        self.inner
            .emit(AgentSessionEvent::ThinkingLevelChanged { level: effective });
        Some(ThinkingLevelSelectEvent {
            level: effective,
            previous_level: previous,
        })
    }

    pub fn cycle_thinking_level(&self, options: ModelMutationOptions) -> Option<ThinkingLevel> {
        if !self.supports_thinking() {
            return None;
        }
        let levels = self.get_available_thinking_levels();
        let current = levels
            .iter()
            .position(|level| *level == self.thinking_level());
        let next = match current {
            Some(index) => (index + 1) % levels.len(),
            None => 0,
        };
        let level = *levels.get(next)?;
        self.set_thinking_level_with(level, options);
        Some(level)
    }

    pub fn get_available_thinking_levels(&self) -> Vec<ThinkingLevel> {
        match self.inner.current_model() {
            Some(model) => get_supported_thinking_levels(&model),
            None => crate::core::defaults::THINKING_LEVEL_OPTIONS.to_vec(),
        }
    }

    pub fn supports_thinking(&self) -> bool {
        self.inner
            .current_model()
            .is_some_and(|model| model.reasoning)
    }

    pub fn set_steering_mode(&self, mode: QueueMode) {
        self.inner.agent.set_steering_mode(mode);
        self.inner
            .settings
            .lock()
            .set_steering_mode(super::session::queue_mode_name(mode));
    }

    pub fn set_follow_up_mode(&self, mode: QueueMode) {
        self.inner.agent.set_follow_up_mode(mode);
        self.inner
            .settings
            .lock()
            .set_follow_up_mode(super::session::queue_mode_name(mode));
    }
}

impl Inner {
    fn apply_model_selection(
        self: &Arc<Self>,
        model: &Arc<Model>,
        previous: Option<&Arc<Model>>,
    ) -> Result<bool, String> {
        let changed = previous.is_none_or(|previous| !Arc::ptr_eq(previous, model));
        self.agent.set_model(model.clone());
        let recorded = self
            .session_manager
            .lock()
            .append_model_change(&model.provider, &model.id);
        if recorded.is_err() && changed {
            self.publish_model_change();
        }
        recorded.map_err(|error| error.to_string())?;
        Ok(changed)
    }

    pub(super) fn sync_queue_modes_from_settings(&self) {
        let (steering, follow_up) = {
            let settings = self.settings.lock();
            (
                queue_mode_from_name(settings.get_steering_mode()),
                queue_mode_from_name(settings.get_follow_up_mode()),
            )
        };
        self.agent.set_steering_mode(steering);
        self.agent.set_follow_up_mode(follow_up);
    }

    pub(super) fn thinking_level_for_model_switch(
        &self,
        model: &Model,
        explicit: Option<ThinkingLevel>,
    ) -> ThinkingLevel {
        if let Some(level) = explicit {
            return level;
        }
        let settings = self.settings.lock();
        settings
            .get_model_thinking_level(&model.provider, &model.id)
            .or_else(|| settings.get_default_thinking_level())
            .unwrap_or_else(|| {
                let current = self.agent.state().thinking_level;
                if current == ThinkingLevel::Off {
                    crate::core::defaults::DEFAULT_THINKING_LEVEL
                } else {
                    current
                }
            })
    }

    pub(super) async fn emit_model_select(
        &self,
        model: Arc<Model>,
        previous: Option<Arc<Model>>,
        source: ModelSelectSource,
    ) {
        if previous
            .as_deref()
            .is_some_and(|previous| same_model(previous, &model))
        {
            return;
        }
        self.runner()
            .emit(ModelSelectEvent {
                model,
                previous_model: previous,
                source,
            })
            .await;
    }

    fn add_persisted_default_to_non_empty_scope(&self, model: &Arc<Model>) {
        {
            let mut state = self.state.lock();
            if state.scoped_models.is_empty()
                || state
                    .scoped_models
                    .iter()
                    .any(|scoped| same_model(&scoped.model.model, model))
            {
                return;
            }
            let configured = self
                .model_runtime
                .lock()
                .get_model(&model.provider, &model.id)
                .unwrap_or_else(|| {
                    Arc::new(ConfiguredModel {
                        model: model.clone(),
                        input_limits: None,
                        prompt_cache: None,
                        wire_order: None,
                    })
                });
            let mut next: Vec<ScopedModel> = state.scoped_models.to_vec();
            next.push(ScopedModel {
                model: configured,
                thinking_level: None,
            });
            state.scoped_models = next.into();
        }
        let mut settings = self.settings.lock();
        let Some(enabled) = settings
            .get_enabled_models()
            .filter(|list| !list.is_empty())
        else {
            return;
        };
        let reference = format!("{}/{}", model.provider, model.id);
        if enabled
            .iter()
            .any(|pattern| pattern.to_lowercase() == reference.to_lowercase())
        {
            return;
        }
        let mut next = enabled;
        next.push(reference);
        settings.set_enabled_models(Some(next));
    }
}
