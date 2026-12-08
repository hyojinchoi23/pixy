use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use pixy_ai::{
    types::{
        Content, InputContent, Message, Model, SimpleStreamOptions, StopReason, StreamError,
        TextContent, ThinkingLevel, Usage, UserMessage,
    },
    utils::{event_stream::now_ms, transcript::normalize_context},
};
use tokio_util::sync::CancellationToken;

use super::{
    AssistantRetry, StreamFn, assistant_text, complete_summarization, estimate_tokens,
    get_summarization_failure, has_tool_call, truthy,
    utils::{
        FileOperations, SUMMARIZATION_SYSTEM_PROMPT, compute_file_lists, create_file_ops,
        extract_file_ops_from_message, format_file_operations, serialize_conversation,
    },
};
use crate::core::{
    host_context::HOST_CONTEXT_ROLE,
    messages::{
        AgentMessage, convert_to_llm, create_branch_summary_message,
        create_compaction_summary_message, create_custom_message,
    },
    session_manager::{SessionEntry, SessionStorage, project_context_entry},
};

const BRANCH_SUMMARY_PREAMBLE: &str = r#"The user explored a different conversation branch before returning here.
Summary of that exploration:

"#;

const BRANCH_SUMMARY_PROMPT: &str = r#"Create a structured summary of this conversation branch for context when returning later.

Use this EXACT format:

## Goal
[What was the user trying to accomplish in this branch?]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned]
- [Or "(none)" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Work that was started but not finished]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [What should happen next to continue this work]

Keep each section concise. Preserve exact file paths, function names, and error messages."#;

#[derive(Clone, Debug, Default)]
pub struct BranchSummaryResult {
    pub summary: Option<String>,
    pub usage: Option<Usage>,
    pub read_files: Option<Vec<String>>,
    pub modified_files: Option<Vec<String>>,
    pub aborted: bool,
    pub error: Option<StreamError>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSummaryDetails {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct BranchPreparation {
    pub messages: Vec<AgentMessage>,
    pub file_ops: FileOperations,
    pub total_tokens: i64,
}

#[derive(Clone, Debug)]
pub struct CollectEntriesResult {
    pub entries: Vec<SessionEntry>,
    pub common_ancestor_id: Option<String>,
}

#[derive(Clone)]
pub struct GenerateBranchSummaryOptions {
    pub model: Arc<Model>,
    pub api_key: Option<String>,
    pub headers: pixy_ai::types::ProviderHeaders,
    pub env: pixy_ai::types::ProviderEnv,
    pub signal: CancellationToken,
    pub thinking_level: Option<ThinkingLevel>,
    pub custom_instructions: Option<String>,
    pub replace_instructions: bool,
    pub reserve_tokens: i64,
    pub stream_fn: Option<StreamFn>,
    pub retry: Option<Arc<dyn AssistantRetry>>,
}

impl GenerateBranchSummaryOptions {
    pub fn new(model: Arc<Model>, signal: CancellationToken) -> Self {
        Self {
            model,
            api_key: None,
            headers: Default::default(),
            env: Default::default(),
            signal,
            thinking_level: None,
            custom_instructions: None,
            replace_instructions: false,
            reserve_tokens: 16384,
            stream_fn: None,
            retry: None,
        }
    }
}

pub fn collect_entries_for_branch_summary<S: SessionStorage + ?Sized>(
    session: &S,
    old_leaf_id: Option<&str>,
    new_leaf_id: Option<&str>,
) -> CollectEntriesResult {
    let Some(old_leaf_id) = old_leaf_id.filter(|id| !id.is_empty()) else {
        return CollectEntriesResult {
            entries: Vec::new(),
            common_ancestor_id: None,
        };
    };

    let old_path: HashSet<String> = session
        .get_branch(Some(old_leaf_id))
        .iter()
        .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
        .collect();
    let new_leaf_path = match new_leaf_id {
        Some(id) => session.get_branch(Some(id)),
        None => Vec::new(),
    };

    let common_ancestor_id = new_leaf_path
        .iter()
        .rev()
        .filter_map(|entry| entry["id"].as_str())
        .find(|id| old_path.contains(*id))
        .map(str::to_owned);

    let mut entries = Vec::new();
    let mut current = Some(old_leaf_id.to_owned());
    while let Some(id) = current.filter(|id| Some(id.as_str()) != common_ancestor_id.as_deref()) {
        let Some(entry) = session.get_entry(&id) else {
            break;
        };
        entries.push(Arc::clone(entry));
        current = entry["parentId"]
            .as_str()
            .filter(|parent| !parent.is_empty())
            .map(str::to_owned);
    }
    entries.reverse();

    CollectEntriesResult {
        entries,
        common_ancestor_id,
    }
}

fn message_from_entry(entry: &SessionEntry, edit: Option<&SessionEntry>) -> Option<AgentMessage> {
    let timestamp = entry["timestamp"].as_str().unwrap_or_default();
    match entry["type"].as_str()? {
        "message" => {
            if matches!(
                entry["message"]["role"].as_str(),
                Some("toolResult" | HOST_CONTEXT_ROLE)
            ) {
                return None;
            }
            match edit {
                Some(edit) => project_context_entry(entry, Some(edit)).into_iter().next(),
                None => Some(AgentMessage::new(entry["message"].clone())),
            }
        }
        "custom_message" => match edit {
            Some(edit) => project_context_entry(entry, Some(edit)).into_iter().next(),
            None => Some(create_custom_message(
                &entry["customType"],
                &entry["content"],
                &entry["display"],
                entry.get("details"),
                timestamp,
            )),
        },
        "branch_summary" => Some(create_branch_summary_message(
            &entry["summary"],
            &entry["fromId"],
            timestamp,
        )),
        "compaction" => Some(create_compaction_summary_message(
            &entry["summary"],
            &entry["tokensBefore"],
            timestamp,
        )),
        _ => None,
    }
}

pub fn prepare_branch_entries(entries: &[SessionEntry], token_budget: i64) -> BranchPreparation {
    let mut messages: Vec<AgentMessage> = Vec::new();
    let mut file_ops = create_file_ops();
    let mut total_tokens = 0;

    for entry in entries {
        if entry["type"] == "branch_summary"
            && !truthy(&entry["fromHook"])
            && truthy(&entry["details"])
        {
            for file in entry["details"]["readFiles"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(file) = file.as_str() {
                    file_ops.read.insert(file.to_owned());
                }
            }
            for file in entry["details"]["modifiedFiles"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(file) = file.as_str() {
                    file_ops.edited.insert(file.to_owned());
                }
            }
        }
    }

    let mut edits: HashMap<&str, &SessionEntry> = HashMap::new();
    for entry in entries {
        if entry["type"] == "context_edit"
            && let Some(target) = entry["targetId"].as_str()
        {
            edits.insert(target, entry);
        }
    }

    for entry in entries.iter().rev() {
        let edit = entry["id"].as_str().and_then(|id| edits.get(id).copied());
        let Some(message) = message_from_entry(entry, edit) else {
            continue;
        };

        extract_file_ops_from_message(&message, &mut file_ops);

        let tokens = estimate_tokens(&message);

        if token_budget > 0 && total_tokens + tokens > token_budget {
            if matches!(
                entry["type"].as_str(),
                Some("compaction" | "branch_summary")
            ) && (total_tokens as f64) < (token_budget as f64) * 0.9
            {
                messages.push(message);
                total_tokens += tokens;
            }
            break;
        }

        messages.push(message);
        total_tokens += tokens;
    }
    messages.reverse();

    BranchPreparation {
        messages,
        file_ops,
        total_tokens,
    }
}

pub async fn generate_branch_summary(
    entries: &[SessionEntry],
    options: &GenerateBranchSummaryOptions,
) -> Result<BranchSummaryResult, StreamError> {
    let model = &options.model;
    let context_window = if model.context_window != 0 {
        model.context_window
    } else {
        128000
    };
    let token_budget = context_window - options.reserve_tokens;

    let BranchPreparation {
        messages, file_ops, ..
    } = prepare_branch_entries(entries, token_budget);

    if messages.is_empty() {
        return Ok(BranchSummaryResult {
            summary: Some("No content to summarize".to_owned()),
            ..Default::default()
        });
    }

    let conversation_text = serialize_conversation(&convert_to_llm(&messages));

    let custom_instructions = options
        .custom_instructions
        .as_deref()
        .filter(|text| !text.is_empty());
    let instructions = match custom_instructions {
        Some(custom) if options.replace_instructions => custom.to_owned(),
        Some(custom) => format!("{BRANCH_SUMMARY_PROMPT}\n\nAdditional focus: {custom}"),
        None => BRANCH_SUMMARY_PROMPT.to_owned(),
    };
    let prompt_text =
        format!("<conversation>\n{conversation_text}\n</conversation>\n\n{instructions}");

    let context = normalize_context(pixy_ai::types::Context {
        system_prompt: Some(SUMMARIZATION_SYSTEM_PROMPT.to_owned()),
        messages: vec![Message::User(Arc::new(UserMessage {
            content: Content::Blocks(vec![InputContent::Text(TextContent::from(
                prompt_text.as_str(),
            ))]),
            timestamp: now_ms(),
            host_context: false,
        }))],
        tools: Vec::new(),
    });
    let mut request_options = SimpleStreamOptions::default();
    request_options.stream.api_key = options.api_key.clone();
    request_options.stream.headers = options.headers.clone();
    request_options.stream.env = options.env.clone();
    request_options.stream.signal = Some(options.signal.clone());
    if model.reasoning
        && let Some(level) = options
            .thinking_level
            .filter(|level| *level != ThinkingLevel::Off)
    {
        request_options.reasoning = Some(level);
    }
    let response = complete_summarization(
        model,
        &context,
        request_options,
        options.stream_fn.as_ref(),
        options.retry.as_deref(),
    )
    .await?;

    if response.stop_reason == StopReason::Aborted {
        return Ok(BranchSummaryResult {
            aborted: true,
            ..Default::default()
        });
    }
    if let Some(failure) = get_summarization_failure(&response, "Branch summarization") {
        return Ok(BranchSummaryResult {
            error: Some(failure),
            ..Default::default()
        });
    }
    if has_tool_call(&response.content) {
        return Ok(BranchSummaryResult {
            error: Some(StreamError::new(
                "Branch summarization attempted to call a tool",
            )),
            ..Default::default()
        });
    }

    let mut summary = format!(
        "{BRANCH_SUMMARY_PREAMBLE}{}",
        assistant_text(&response.content)
    );
    let lists = compute_file_lists(&file_ops);
    summary.push_str(&format_file_operations(
        &lists.read_files,
        &lists.modified_files,
    ));

    Ok(BranchSummaryResult {
        summary: Some(if summary.is_empty() {
            "No summary generated".to_owned()
        } else {
            summary
        }),
        usage: Some(response.usage),
        read_files: Some(lists.read_files),
        modified_files: Some(lists.modified_files),
        ..Default::default()
    })
}
