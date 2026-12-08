use std::sync::Arc;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::core::{
    compaction::{
        GenerateBranchSummaryOptions, collect_entries_for_branch_summary, generate_branch_summary,
    },
    extensions::{SessionBeforeTreeEvent, SessionTreeEvent, TreePreparation},
    messages::content_text,
    session_manager::{SessionEntry, SummaryMetadata},
};

use super::{
    session::{AgentSession, Inner},
    types::SummarizationSource,
};

#[derive(Clone, Debug, Default)]
pub struct NavigateTreeOptions {
    pub summarize: bool,
    pub custom_instructions: Option<String>,
    pub replace_instructions: Option<bool>,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct NavigateTreeResult {
    pub editor_text: Option<String>,
    pub cancelled: bool,
    pub aborted: bool,
    pub summary_entry: Option<SessionEntry>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TreeNavigationTarget {
    pub new_leaf_id: Option<String>,
    pub editor_text: Option<String>,
}

fn parent_of(entry: &Value) -> Option<String> {
    entry["parentId"].as_str().map(str::to_owned)
}

pub fn resolve_tree_navigation_target(entry: &Value) -> TreeNavigationTarget {
    if entry["type"] == "message" && entry["message"]["role"] == "user" {
        return TreeNavigationTarget {
            new_leaf_id: parent_of(entry),
            editor_text: Some(content_text(&entry["message"]["content"], "")),
        };
    }
    if entry["type"] == "custom_message" {
        return TreeNavigationTarget {
            new_leaf_id: parent_of(entry),
            editor_text: Some(content_text(&entry["content"], "")),
        };
    }
    TreeNavigationTarget {
        new_leaf_id: entry["id"].as_str().map(str::to_owned),
        editor_text: None,
    }
}

struct TreePlan {
    target_id: String,
    old_leaf_id: Option<String>,
    new_leaf_id: Option<String>,
    editor_text: Option<String>,
    entries_to_summarize: Vec<SessionEntry>,
    custom_instructions: Option<String>,
    replace_instructions: Option<bool>,
    label: Option<String>,
}

impl AgentSession {
    pub fn abort_branch_summary(&self) {
        let cancel = self.inner.state.lock().branch_summary_cancel.clone();
        if let Some((_, cancel)) = cancel {
            cancel.cancel();
        }
    }

    pub async fn navigate_tree(
        &self,
        target_id: &str,
        options: NavigateTreeOptions,
    ) -> Result<NavigateTreeResult, String> {
        self.navigate_tree_with_confirmation(target_id, options, None)
            .await
    }

    pub(crate) async fn navigate_tree_with_confirmation(
        &self,
        target_id: &str,
        options: NavigateTreeOptions,
        confirmed: Option<&mut (dyn FnMut() + Send)>,
    ) -> Result<NavigateTreeResult, String> {
        let inner = &self.inner;
        let cancel = CancellationToken::new();
        let guard_id = {
            let mut state = inner.state.lock();
            if state.is_agent_run_active
                || state.prompt_preflight_count > 0
                || (confirmed.is_some()
                    && (state.is_emitting_agent_settled || state.draining_deferred_actions > 0))
            {
                return Err(
                    "Wait for the current response to finish before navigating the session tree."
                        .to_owned(),
                );
            }
            if state.auto_compaction_cancel.is_some()
                || state.manual_compaction_cancel.is_some()
                || state.branch_summary_cancel.is_some()
            {
                return Err("Wait for the current compaction or tree navigation to finish before navigating the session tree.".to_owned());
            }
            state.next_branch_summary_id += 1;
            let id = state.next_branch_summary_id;
            state.branch_summary_cancel = Some((id, cancel.clone()));
            id
        };
        let _reservation = TreeReservation {
            inner: inner.clone(),
            id: guard_id,
        };

        let old_leaf_id = inner
            .session_manager
            .lock()
            .get_leaf_id()
            .map(str::to_owned);
        let target_entry = inner
            .find_entry(target_id)
            .ok_or_else(|| format!("Entry {target_id} not found"))?;
        let TreeNavigationTarget {
            new_leaf_id,
            editor_text,
        } = resolve_tree_navigation_target(&target_entry);

        if old_leaf_id.as_deref() == Some(target_id) && new_leaf_id.as_deref() == Some(target_id) {
            return Ok(NavigateTreeResult::default());
        }

        let model = inner.current_model();
        if options.summarize && model.is_none() {
            return Err("No model available for summarization".to_owned());
        }

        let collected = {
            let manager = inner.session_manager.lock();
            collect_entries_for_branch_summary(
                &**manager,
                old_leaf_id.as_deref(),
                new_leaf_id.as_deref(),
            )
        };
        let entries_to_summarize = collected.entries;

        let preparation = TreePreparation {
            target_id: target_id.to_owned(),
            old_leaf_id: old_leaf_id.clone(),
            common_ancestor_id: collected.common_ancestor_id,
            entries_to_summarize: entries_to_summarize.clone(),
            user_wants_summary: options.summarize,
            custom_instructions: options.custom_instructions.clone(),
            replace_instructions: options.replace_instructions,
            label: options.label.clone(),
        };
        let plan = TreePlan {
            target_id: target_id.to_owned(),
            old_leaf_id,
            new_leaf_id,
            editor_text,
            entries_to_summarize,
            custom_instructions: options.custom_instructions.clone(),
            replace_instructions: options.replace_instructions,
            label: options.label.clone(),
        };

        self.navigate_with_summary(&options, &cancel, preparation, plan, confirmed)
            .await
    }

    async fn navigate_with_summary(
        &self,
        options: &NavigateTreeOptions,
        cancel: &CancellationToken,
        preparation: TreePreparation,
        plan: TreePlan,
        confirmed: Option<&mut (dyn FnMut() + Send)>,
    ) -> Result<NavigateTreeResult, String> {
        let inner = &self.inner;
        let TreePlan {
            target_id,
            old_leaf_id,
            new_leaf_id,
            editor_text,
            entries_to_summarize,
            mut custom_instructions,
            mut replace_instructions,
            mut label,
        } = plan;
        let target_id = target_id.as_str();
        let mut extension_summary = None;
        let mut from_extension = false;

        let runner = inner.runner();
        if runner.has_handlers::<SessionBeforeTreeEvent>() {
            let result = runner
                .emit(SessionBeforeTreeEvent {
                    preparation,
                    signal: cancel.clone(),
                })
                .await;
            if let Some(result) = result {
                if result.cancel == Some(true) {
                    return Ok(NavigateTreeResult {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                if let Some(summary) = result.summary
                    && options.summarize
                {
                    extension_summary = Some(summary);
                    from_extension = true;
                }
                if result.custom_instructions.is_some() {
                    custom_instructions = result.custom_instructions;
                }
                if result.replace_instructions.is_some() {
                    replace_instructions = result.replace_instructions;
                }
                if result.label.is_some() {
                    label = result.label;
                }
            }
        }

        let mut summary_text: Option<String> = None;
        let mut summary_details: Option<Value> = None;
        let mut summary_usage = None;
        if options.summarize && !entries_to_summarize.is_empty() && extension_summary.is_none() {
            let Some(model) = inner.current_model() else {
                return Err("No model available for summarization".to_owned());
            };
            let request = inner
                .summarization_request(&model, cancel)
                .await
                .map_err(|failure| failure.message())?;
            let reserve_tokens = inner
                .settings
                .lock()
                .get_branch_summary_settings()
                .reserve_tokens as i64;
            let mut summary_options =
                GenerateBranchSummaryOptions::new(request.model, cancel.clone());
            summary_options.api_key = request.api_key;
            summary_options.headers = request.headers;
            summary_options.env = request.env;
            summary_options.thinking_level = Some(request.thinking_level);
            summary_options.custom_instructions = custom_instructions.clone();
            summary_options.replace_instructions = replace_instructions.unwrap_or(false);
            summary_options.reserve_tokens = reserve_tokens;
            summary_options.stream_fn = Some(inner.agent.stream_fn());
            summary_options.retry =
                Some(inner.summarization_retry(SummarizationSource::BranchSummary));
            let result = generate_branch_summary(&entries_to_summarize, &summary_options)
                .await
                .map_err(|error| {
                    inner.summarization_failure_message(
                        &model.provider,
                        error.error_info.as_deref(),
                        error.message,
                    )
                })?;
            if result.aborted {
                return Ok(NavigateTreeResult {
                    cancelled: true,
                    aborted: true,
                    ..Default::default()
                });
            }
            if let Some(error) = result.error {
                return Err(error.message);
            }
            summary_text = result.summary;
            summary_usage = result.usage;
            summary_details = Some(json!({
                "readFiles": result.read_files.unwrap_or_default(),
                "modifiedFiles": result.modified_files.unwrap_or_default(),
            }));
        } else if let Some(extension_summary) = extension_summary {
            summary_text = Some(extension_summary.summary);
            summary_details = extension_summary.details;
            summary_usage = extension_summary.usage;
        }

        if cancel.is_cancelled() && confirmed.is_some() {
            return Ok(NavigateTreeResult {
                cancelled: true,
                aborted: true,
                ..Default::default()
            });
        }
        let mut summary_entry: Option<SessionEntry> = None;
        let has_summary = summary_text.as_deref().is_some_and(|text| !text.is_empty());
        let (current_leaf, label_result) = {
            let mut manager = inner.session_manager.lock();
            let label_target = if has_summary {
                let summary_id = manager
                    .branch_with_summary(
                        new_leaf_id.as_deref(),
                        summary_text.as_deref().unwrap_or_default(),
                        SummaryMetadata {
                            details: summary_details,
                            from_hook: Some(from_extension),
                            usage: summary_usage,
                        },
                    )
                    .map_err(|error| error.to_string())?;
                summary_entry = manager.get_entry(&summary_id).cloned();
                summary_id
            } else {
                match new_leaf_id.as_deref() {
                    Some(id) => manager.branch(id).map_err(|error| error.to_string())?,
                    None => manager.reset_leaf(),
                }
                target_id.to_owned()
            };
            let label_result = label
                .as_deref()
                .filter(|label| !label.is_empty())
                .map(|label| manager.append_label_change(&label_target, Some(label)))
                .transpose()
                .map_err(|error| error.to_string());
            (manager.get_leaf_id().map(str::to_owned), label_result)
        };

        if current_leaf != old_leaf_id {
            inner.shell_tasks.advance_generation();
        }
        inner.refresh_finalized_context();
        inner.restore_tools_from_transcript(&[]);
        inner.state.lock().branch_summary_cancel = None;
        if let Some(confirmed) = confirmed
            && current_leaf != old_leaf_id
        {
            confirmed();
        }
        label_result?;

        runner
            .emit(SessionTreeEvent {
                new_leaf_id: current_leaf,
                old_leaf_id,
                summary_entry: summary_entry.clone(),
                from_extension: has_summary.then_some(from_extension),
            })
            .await;

        Ok(NavigateTreeResult {
            editor_text,
            cancelled: false,
            aborted: false,
            summary_entry,
        })
    }
}

struct TreeReservation {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for TreeReservation {
    fn drop(&mut self) {
        {
            let mut state = self.inner.state.lock();
            if state
                .branch_summary_cancel
                .as_ref()
                .is_some_and(|(id, _)| *id == self.id)
            {
                state.branch_summary_cancel = None;
            }
        }
        self.inner.resolve_idle_wait_if_idle();
    }
}
