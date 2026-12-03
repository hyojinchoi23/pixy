mod branch_summarization;
mod utils;

use std::{collections::HashSet, sync::Arc};

use futures::future::BoxFuture;
use pixy_ai::{
    types::{
        AssistantContent, AssistantMessage, AssistantMessageEventStream, CacheRetention, Content,
        InputContent, Message, Model, ProviderEnv, ProviderHeaders, SimpleStreamOptions,
        StopReason, StreamError, TextContent, ThinkingLevel, TranscriptContext, Usage, UserMessage,
    },
    utils::{event_stream::now_ms, transcript::normalize_context},
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub use branch_summarization::{
    BranchPreparation, BranchSummaryDetails, BranchSummaryResult, CollectEntriesResult,
    GenerateBranchSummaryOptions, collect_entries_for_branch_summary, generate_branch_summary,
    prepare_branch_entries,
};
pub use utils::{
    FileLists, FileOperations, SUMMARIZATION_SYSTEM_PROMPT, compute_file_lists, create_file_ops,
    extract_file_ops_from_message, format_file_operations, serialize_conversation,
};

use utils::js_len;

use super::{
    messages::{AgentMessage, convert_to_llm, current_system_message, nonempty},
    session_manager::{
        ContextLeaf, ProjectedSessionEntry, SessionEntry, SessionProjection,
        build_session_projection, session_entry_to_context_messages,
    },
};
use crate::utils::json::stringify_compact;

pub type StreamFn = Arc<
    dyn Fn(
            Arc<Model>,
            TranscriptContext,
            SimpleStreamOptions,
        ) -> BoxFuture<'static, Result<AssistantMessageEventStream, StreamError>>
        + Send
        + Sync,
>;

pub trait AssistantRetry: Send + Sync {
    fn call<'a>(
        &'a self,
        produce: &'a (
                dyn Fn() -> BoxFuture<'a, Result<AssistantMessage, StreamError>> + Send + Sync
            ),
        signal: Option<&'a CancellationToken>,
    ) -> BoxFuture<'a, Result<AssistantMessage, StreamError>>;
}

#[derive(Clone, Default)]
pub struct SummarizationOptions {
    pub api_key: Option<String>,
    pub headers: ProviderHeaders,
    pub env: ProviderEnv,
    pub signal: Option<CancellationToken>,
    pub thinking_level: Option<ThinkingLevel>,
    pub stream_fn: Option<StreamFn>,
    pub retry: Option<Arc<dyn AssistantRetry>>,
    pub session_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CompactionError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Stream(#[from] StreamError),
}

const SUMMARIZATION_PROMPT: &str = r#"The messages above are a conversation to summarize. Create a structured context checkpoint summary that another LLM will use to continue the work.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned by user]
- [Or "(none)" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue]
- [Or "(none)" if not applicable]

Keep each section concise. Preserve exact file paths, function names, and error messages."#;

const UPDATE_SUMMARIZATION_INSTRUCTIONS: &str = r#"Update the existing structured summary with new information. RULES:
- PRESERVE all existing information from the previous summary
- ADD new progress, decisions, and context from the new messages
- UPDATE the Progress section: move items from "In Progress" to "Done" when completed
- UPDATE "Next Steps" based on what was accomplished
- PRESERVE exact file paths, function names, and error messages
- If something is no longer relevant, you may remove it

Use this EXACT format:

## Goal
[Preserve existing goals, add new ones if the task expanded]

## Constraints & Preferences
- [Preserve existing, add new ones discovered]

## Progress
### Done
- [x] [Include previously done items AND newly completed items]

### In Progress
- [ ] [Current work - update based on progress]

### Blocked
- [Current blockers - remove if resolved]

## Key Decisions
- **[Decision]**: [Brief rationale] (preserve all previous, add new)

## Next Steps
1. [Update based on current state]

## Critical Context
- [Preserve important context, add new if needed]

Keep each section concise. Preserve exact file paths, function names, and error messages."#;

const TURN_PREFIX_SUMMARIZATION_PROMPT: &str = r#"The messages above are earlier context from an ongoing conversation. Later messages are stored separately and do not need to be reconstructed.

Create a concise checkpoint of the user's request and the progress shown above. This checkpoint will be placed before the later messages so the conversation can continue with the necessary context.

## Original Request
[What did the user ask for?]

## Progress So Far
- [Key decisions and work completed in these messages]

## Context Needed to Continue
- [Information from these messages needed to understand the later work]

Only summarize information explicitly present above. Do not infer or recreate later messages."#;

const ESTIMATED_IMAGE_CHARS: usize = 4800;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionDetails {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CompactionResult {
    pub summary: String,
    pub first_kept_entry_id: String,
    pub tokens_before: i64,
    pub estimated_tokens_after: Option<i64>,
    pub usage: Option<Usage>,
    pub details: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionSettings {
    pub enabled: bool,
    pub reserve_tokens: i64,
    pub keep_recent_tokens: i64,
}

pub const DEFAULT_COMPACTION_SETTINGS: CompactionSettings = CompactionSettings {
    enabled: true,
    reserve_tokens: 16384,
    keep_recent_tokens: 20000,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextUsageEstimate {
    pub tokens: i64,
    pub usage_tokens: i64,
    pub trailing_tokens: i64,
    pub last_usage_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutPointResult {
    pub first_kept_entry_index: usize,
    pub turn_start_index: Option<usize>,
    pub is_split_turn: bool,
}

#[derive(Clone, Debug)]
pub struct CompactionPreparation {
    pub first_kept_entry_id: String,
    pub messages_to_summarize: Vec<AgentMessage>,
    pub turn_prefix_messages: Vec<AgentMessage>,
    pub is_split_turn: bool,
    pub tokens_before: i64,
    pub previous_summary: Option<String>,
    pub file_ops: FileOperations,
    pub settings: CompactionSettings,
}

#[derive(Clone, Debug)]
pub struct SummaryWithUsage {
    pub text: String,
    pub usage: Usage,
}

fn extract_file_operations(
    messages: &[AgentMessage],
    entries: &[SessionEntry],
    prev_compaction_index: Option<usize>,
) -> FileOperations {
    let mut file_ops = create_file_ops();
    if let Some(previous) = prev_compaction_index.map(|index| &entries[index])
        && !truthy(&previous["fromHook"])
        && truthy(&previous["details"])
    {
        for file in previous["details"]["readFiles"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(file) = file.as_str() {
                file_ops.read.insert(file.to_owned());
            }
        }
        for file in previous["details"]["modifiedFiles"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(file) = file.as_str() {
                file_ops.edited.insert(file.to_owned());
            }
        }
    }
    for message in messages {
        extract_file_ops_from_message(message, &mut file_ops);
    }
    file_ops
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn messages_from_projected_entry_for_compaction(
    entry: &ProjectedSessionEntry,
) -> Vec<AgentMessage> {
    if entry.source_entry["type"] == "compaction" {
        return Vec::new();
    }
    entry
        .messages
        .iter()
        .filter(|message| message["role"] != "system")
        .cloned()
        .collect()
}

pub fn calculate_context_tokens(usage: &Usage) -> i64 {
    if usage.total_tokens != 0 {
        usage.total_tokens
    } else {
        usage.input + usage.output + usage.cache_read + usage.cache_write
    }
}

fn number_or_nan(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}

fn context_tokens_of(usage: &Value) -> f64 {
    let total = number_or_nan(&usage["totalTokens"]);
    if total != 0.0 && !total.is_nan() {
        return total;
    }
    number_or_nan(&usage["input"])
        + number_or_nan(&usage["output"])
        + number_or_nan(&usage["cacheRead"])
        + number_or_nan(&usage["cacheWrite"])
}

fn assistant_usage(message: &Value) -> Option<&Value> {
    if message["role"] != "assistant" {
        return None;
    }
    let usage = message.get("usage").filter(|usage| truthy(usage))?;
    let stop = message["stopReason"].as_str();
    (stop != Some("aborted") && stop != Some("error") && context_tokens_of(usage) > 0.0)
        .then_some(usage)
}

pub fn get_last_assistant_usage(entries: &[SessionEntry]) -> Option<Usage> {
    entries
        .iter()
        .rev()
        .filter(|entry| entry["type"] == "message")
        .find_map(|entry| assistant_usage(&entry["message"]))
        .and_then(|usage| serde_json::from_value(usage.clone()).ok())
}

fn last_assistant_usage_info(messages: &[AgentMessage]) -> Option<(&Value, usize)> {
    messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| assistant_usage(message).map(|usage| (usage, index)))
}

fn to_tokens(value: f64) -> i64 {
    value as i64
}

pub fn estimate_context_tokens(messages: &[AgentMessage]) -> ContextUsageEstimate {
    let Some((usage, index)) = last_assistant_usage_info(messages) else {
        let estimated: i64 = messages
            .iter()
            .map(|message| estimate_tokens(message))
            .sum();
        return ContextUsageEstimate {
            tokens: estimated,
            usage_tokens: 0,
            trailing_tokens: estimated,
            last_usage_index: None,
        };
    };
    let usage_tokens = to_tokens(context_tokens_of(usage));
    let trailing_tokens: i64 = messages[index + 1..]
        .iter()
        .map(|message| estimate_tokens(message))
        .sum();
    ContextUsageEstimate {
        tokens: usage_tokens + trailing_tokens,
        usage_tokens,
        trailing_tokens,
        last_usage_index: Some(index),
    }
}

pub fn estimate_projected_context_tokens(
    projection: &SessionProjection,
    branch_entries: &[SessionEntry],
) -> ContextUsageEstimate {
    let estimate = estimate_context_tokens(&projection.messages);
    if let Some(last_usage_index) = estimate.last_usage_index {
        let mut projected_message_index = 0;
        let mut usage_entry_id = None;
        for entry in &projection.entries {
            let next_message_index = projected_message_index + entry.messages.len();
            if last_usage_index < next_message_index {
                usage_entry_id = nonempty(&entry.source_entry["id"]);
                break;
            }
            projected_message_index = next_message_index;
        }
        let usage_entry_index = usage_entry_id
            .and_then(|id| {
                branch_entries
                    .iter()
                    .position(|entry| entry["id"].as_str() == Some(id))
            })
            .map_or(-1, |index| index as isize);
        let latest_invalidating_entry_index = branch_entries
            .iter()
            .rposition(|entry| {
                matches!(entry["type"].as_str(), Some("context_edit" | "compaction"))
            })
            .map_or(-1, |index| index as isize);
        if usage_entry_index > latest_invalidating_entry_index {
            return estimate;
        }
    }

    let mut tokens =
        current_system_message(&projection.messages).map_or(0, |system| estimate_tokens(&system));
    for message in &projection.messages {
        if message["role"] != "system" {
            tokens += estimate_tokens(message);
        }
    }
    ContextUsageEstimate {
        tokens,
        usage_tokens: 0,
        trailing_tokens: tokens,
        last_usage_index: None,
    }
}

pub fn should_compact(
    context_tokens: i64,
    context_window: i64,
    settings: &CompactionSettings,
) -> bool {
    if !settings.enabled {
        return false;
    }
    context_tokens > context_window - settings.reserve_tokens
}

fn estimate_text_and_image_content_chars(content: &Value) -> usize {
    match content {
        Value::String(text) => js_len(text),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block["type"].as_str() {
                Some("text") => block["text"].as_str().map_or(0, js_len),
                Some("image") => ESTIMATED_IMAGE_CHARS,
                _ => 0,
            })
            .sum(),
        _ => 0,
    }
}

fn json_len(value: &Value) -> usize {
    js_len(&stringify_compact(value).unwrap_or_default())
}

pub fn estimate_tokens(message: &Value) -> i64 {
    let chars = match message["role"].as_str() {
        Some("system") => {
            let mut chars = estimate_text_and_image_content_chars(&message["content"]);
            for section in message["sections"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.values())
            {
                if let Some(section) = section.as_str() {
                    chars += js_len(section);
                }
            }
            if truthy(&message["toolsAdded"]) {
                chars += json_len(&message["toolsAdded"]);
            }
            chars
        }
        Some("user" | "custom" | "toolResult") => {
            estimate_text_and_image_content_chars(&message["content"])
        }
        Some("assistant") => message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|block| match block["type"].as_str() {
                Some("text") => block["text"].as_str().map_or(0, js_len),
                Some("thinking") => block["thinking"].as_str().map_or(0, js_len),
                Some("toolCall") => {
                    block["name"].as_str().map_or(0, js_len) + json_len(&block["arguments"])
                }
                _ => 0,
            })
            .sum(),
        Some("bashExecution") => {
            if truthy(&message["excludeFromContext"]) {
                return 0;
            }
            message["command"].as_str().map_or(0, js_len)
                + message["output"].as_str().map_or(0, js_len)
        }
        Some("branchSummary" | "compactionSummary") => {
            message["summary"].as_str().map_or(0, js_len)
        }
        _ => return 0,
    };
    i64::try_from(chars.div_ceil(4)).unwrap_or(i64::MAX)
}

fn is_cut_point_message(message: &Value) -> bool {
    matches!(
        message["role"].as_str(),
        Some(
            "user"
                | "assistant"
                | "bashExecution"
                | "custom"
                | "branchSummary"
                | "compactionSummary"
        )
    )
}

fn is_turn_start_message(message: &Value) -> bool {
    matches!(
        message["role"].as_str(),
        Some("user" | "bashExecution" | "custom" | "branchSummary" | "compactionSummary")
    )
}

fn is_turn_start_entry(entry: &SessionEntry) -> bool {
    if entry["type"] == "compaction" {
        return false;
    }
    session_entry_to_context_messages(entry)
        .iter()
        .any(|message| is_turn_start_message(message))
}

fn find_valid_cut_points(
    entries: &[SessionEntry],
    start_index: usize,
    end_index: usize,
) -> Vec<usize> {
    (start_index..end_index)
        .filter(|&index| {
            let entry = &entries[index];
            entry["type"] != "compaction"
                && session_entry_to_context_messages(entry)
                    .iter()
                    .any(|message| is_cut_point_message(message))
        })
        .collect()
}

pub fn find_turn_start_index(
    entries: &[SessionEntry],
    entry_index: usize,
    start_index: usize,
) -> Option<usize> {
    (start_index..=entry_index)
        .rev()
        .find(|&index| is_turn_start_entry(&entries[index]))
}

pub fn find_cut_point(
    entries: &[SessionEntry],
    start_index: usize,
    end_index: usize,
    keep_recent_tokens: i64,
) -> CutPointResult {
    let cut_points = find_valid_cut_points(entries, start_index, end_index);
    let Some(&first_cut_point) = cut_points.first() else {
        return CutPointResult {
            first_kept_entry_index: start_index,
            turn_start_index: None,
            is_split_turn: false,
        };
    };

    let mut accumulated_tokens = 0;
    let mut cut_index = first_cut_point;
    for index in (start_index..end_index).rev() {
        let message_tokens: i64 = session_entry_to_context_messages(&entries[index])
            .iter()
            .map(|message| estimate_tokens(message))
            .sum();
        if message_tokens == 0 {
            continue;
        }
        accumulated_tokens += message_tokens;
        if accumulated_tokens >= keep_recent_tokens {
            cut_index = cut_points
                .iter()
                .copied()
                .find(|&candidate| candidate >= index)
                .unwrap_or(cut_points[cut_points.len() - 1]);
            break;
        }
    }

    while cut_index > start_index {
        let previous = &entries[cut_index - 1];
        if previous["type"] == "compaction"
            || !session_entry_to_context_messages(previous).is_empty()
        {
            break;
        }
        cut_index -= 1;
    }

    let starts_turn = is_turn_start_entry(&entries[cut_index]);
    let turn_start_index = if starts_turn {
        None
    } else {
        find_turn_start_index(entries, cut_index, start_index)
    };
    CutPointResult {
        first_kept_entry_index: cut_index,
        turn_start_index,
        is_split_turn: !starts_turn && turn_start_index.is_some(),
    }
}

pub fn get_summarization_failure(response: &AssistantMessage, label: &str) -> Option<String> {
    match response.stop_reason {
        StopReason::Error => Some(format!(
            "{label} failed: {}",
            response
                .error_message
                .as_deref()
                .filter(|message| !message.is_empty())
                .unwrap_or("Unknown error")
        )),
        StopReason::Length => Some(format!(
            "{label} failed: generation hit the token cap and the summary is incomplete"
        )),
        _ => None,
    }
}

fn create_summarization_options(
    model: &Model,
    options: &SummarizationOptions,
) -> SimpleStreamOptions {
    let mut request = SimpleStreamOptions::default();
    request.stream.signal = options.signal.clone();
    request.stream.api_key = options.api_key.clone();
    request.stream.headers = options.headers.clone();
    request.stream.env = options.env.clone();
    request.stream.session_id = options.session_id.clone();
    if model.reasoning
        && let Some(level) = options
            .thinking_level
            .filter(|level| *level != ThinkingLevel::Off)
    {
        request.reasoning = Some(level);
    }
    request
}

fn assistant_text(content: &[AssistantContent]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_tool_call(content: &[AssistantContent]) -> bool {
    content
        .iter()
        .any(|block| matches!(block, AssistantContent::ToolCall(_)))
}

pub async fn complete_summarization(
    model: &Arc<Model>,
    context: &TranscriptContext,
    options: SimpleStreamOptions,
    stream_fn: Option<&StreamFn>,
    retry: Option<&dyn AssistantRetry>,
) -> Result<AssistantMessage, StreamError> {
    let mut request_options = options;
    request_options.stream.cache_retention = Some(CacheRetention::None);
    if request_options.stream.session_id.is_none() {
        request_options.stream.session_id = Some(uuid::Uuid::now_v7().to_string());
    }
    let signal = request_options.stream.signal.clone();
    let produce = || -> BoxFuture<'_, Result<AssistantMessage, StreamError>> {
        Box::pin(produce_summary(model, context, &request_options, stream_fn))
    };
    match retry {
        Some(retry) => retry.call(&produce, signal.as_ref()).await,
        None => produce().await,
    }
}

async fn produce_summary(
    model: &Arc<Model>,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    stream_fn: Option<&StreamFn>,
) -> Result<AssistantMessage, StreamError> {
    let stream = match stream_fn {
        Some(stream_fn) => stream_fn(Arc::clone(model), context.clone(), options.clone()).await?,
        None => super::model_runtime::stream_simple_by_api(
            Arc::clone(model),
            context.clone(),
            options.clone(),
        )?,
    };
    let result = stream.result().await?;
    Ok(result.read(Clone::clone))
}

fn build_summarization_context(prompt_text: String) -> TranscriptContext {
    normalize_context(pixy_ai::types::Context {
        system_prompt: Some(SUMMARIZATION_SYSTEM_PROMPT.to_owned()),
        messages: vec![Message::User(Arc::new(UserMessage {
            content: Content::Blocks(vec![InputContent::Text(TextContent::from(
                prompt_text.as_str(),
            ))]),
            timestamp: now_ms(),
        }))],
        tools: Vec::new(),
    })
}

pub async fn generate_summary(
    current_messages: &[AgentMessage],
    model: &Arc<Model>,
    custom_instructions: Option<&str>,
    previous_summary: Option<&str>,
    options: &SummarizationOptions,
) -> Result<String, CompactionError> {
    Ok(generate_summary_with_usage(
        current_messages,
        model,
        custom_instructions,
        previous_summary,
        options,
    )
    .await?
    .text)
}

pub async fn generate_summary_with_usage(
    current_messages: &[AgentMessage],
    model: &Arc<Model>,
    custom_instructions: Option<&str>,
    previous_summary: Option<&str>,
    options: &SummarizationOptions,
) -> Result<SummaryWithUsage, CompactionError> {
    let previous_summary = previous_summary.filter(|summary| !summary.is_empty());
    let mut base_prompt = if previous_summary.is_some() {
        format!(
            "The messages above are NEW conversation messages to incorporate into the existing summary provided in <previous-summary> tags.\n\n{UPDATE_SUMMARIZATION_INSTRUCTIONS}"
        )
    } else {
        SUMMARIZATION_PROMPT.to_owned()
    };
    if let Some(instructions) = custom_instructions.filter(|text| !text.is_empty()) {
        base_prompt = format!("{base_prompt}\n\nAdditional focus: {instructions}");
    }

    let conversation_text = serialize_conversation(&convert_to_llm(current_messages));
    let mut prompt_text = format!("<conversation>\n{conversation_text}\n</conversation>\n\n");
    if let Some(summary) = previous_summary {
        prompt_text.push_str(&format!(
            "<previous-summary>\n{summary}\n</previous-summary>\n\n"
        ));
    }
    prompt_text.push_str(&base_prompt);

    let response = complete_summarization(
        model,
        &build_summarization_context(prompt_text),
        create_summarization_options(model, options),
        options.stream_fn.as_ref(),
        options.retry.as_deref(),
    )
    .await?;

    if let Some(failure) = get_summarization_failure(&response, "Summarization") {
        return Err(CompactionError::Message(failure));
    }
    if has_tool_call(&response.content) {
        return Err(CompactionError::Message(
            "Summarization attempted to call a tool".to_owned(),
        ));
    }
    Ok(SummaryWithUsage {
        text: assistant_text(&response.content),
        usage: response.usage,
    })
}

struct ProjectedCutPoint {
    first_kept_entry_index: usize,
    turn_start_index: Option<usize>,
    is_split_turn: bool,
}

fn is_projected_turn_start(entry: &ProjectedSessionEntry) -> bool {
    entry.source_entry["type"] != "compaction"
        && entry
            .messages
            .iter()
            .any(|message| is_turn_start_message(message))
}

fn find_projected_turn_start_index(
    entries: &[ProjectedSessionEntry],
    entry_index: usize,
    start_index: usize,
) -> Option<usize> {
    (start_index..=entry_index)
        .rev()
        .find(|&index| is_projected_turn_start(&entries[index]))
}

fn find_projected_cut_point(
    entries: &[ProjectedSessionEntry],
    start_index: usize,
    end_index: usize,
    keep_recent_tokens: i64,
) -> ProjectedCutPoint {
    let cut_points: Vec<usize> = (start_index..end_index)
        .filter(|&index| {
            let entry = &entries[index];
            entry.source_entry["type"] != "compaction"
                && entry
                    .messages
                    .iter()
                    .any(|message| is_cut_point_message(message))
        })
        .collect();
    let Some(&first_cut_point) = cut_points.first() else {
        return ProjectedCutPoint {
            first_kept_entry_index: start_index,
            turn_start_index: None,
            is_split_turn: false,
        };
    };

    let mut accumulated_tokens = 0;
    let mut exceeded_budget = false;
    let mut cut_index = first_cut_point;
    for index in (start_index..end_index).rev() {
        let message_tokens: i64 = entries[index]
            .messages
            .iter()
            .map(|message| estimate_tokens(message))
            .sum();
        if message_tokens == 0 {
            continue;
        }
        accumulated_tokens += message_tokens;
        if accumulated_tokens >= keep_recent_tokens {
            exceeded_budget = true;
            cut_index = cut_points
                .iter()
                .copied()
                .find(|&candidate| candidate >= index)
                .unwrap_or(cut_points[cut_points.len() - 1]);
            break;
        }
    }

    let suffix_start = (cut_index + 1).min(end_index);
    let suffix = &entries[suffix_start..end_index];
    let is_intrinsically_visible = |entry: &ProjectedSessionEntry| {
        entry.source_entry["type"] != "context_edit"
            && !session_entry_to_context_messages(&entry.source_entry).is_empty()
    };
    let is_omitted = |entry: &ProjectedSessionEntry| {
        is_intrinsically_visible(entry) && entry.messages.is_empty()
    };
    let omitted_suffix_ids: HashSet<&str> = suffix
        .iter()
        .filter(|entry| is_omitted(entry))
        .filter_map(|entry| entry.source_entry["id"].as_str())
        .collect();
    let has_external_replacement = suffix.iter().any(|entry| {
        entry.source_entry["type"] == "context_edit"
            && !entry.source_entry["replacement"].is_null()
            && !entry.source_entry["targetId"]
                .as_str()
                .is_some_and(|target| omitted_suffix_ids.contains(target))
    });
    let is_recovery_omission_suffix = exceeded_budget
        && !has_external_replacement
        && suffix.iter().any(|entry| {
            entry.source_entry["type"] == "message"
                && entry.source_entry["message"]["role"] == "assistant"
                && is_omitted(entry)
        })
        && suffix.iter().all(|entry| {
            entry.source_entry["type"] != "compaction"
                && (!is_intrinsically_visible(entry) || is_omitted(entry))
        });
    if is_recovery_omission_suffix {
        cut_index += 1;
    }

    while cut_index > start_index {
        let previous = &entries[cut_index - 1];
        if previous.source_entry["type"] == "compaction" || !previous.messages.is_empty() {
            break;
        }
        cut_index -= 1;
    }
    let starts_turn = is_projected_turn_start(&entries[cut_index]);
    let turn_start_index = if starts_turn {
        None
    } else {
        find_projected_turn_start_index(entries, cut_index, start_index)
    };
    ProjectedCutPoint {
        first_kept_entry_index: cut_index,
        turn_start_index,
        is_split_turn: !starts_turn && turn_start_index.is_some(),
    }
}

pub fn prepare_compaction(
    path_entries: &[SessionEntry],
    settings: CompactionSettings,
) -> Option<CompactionPreparation> {
    if path_entries
        .last()
        .is_some_and(|entry| entry["type"] == "compaction")
    {
        return None;
    }

    let projection = build_session_projection(path_entries, ContextLeaf::Latest);
    let projected_entries = &projection.entries;
    let source_entries: Vec<SessionEntry> = projected_entries
        .iter()
        .map(|entry| Arc::clone(&entry.source_entry))
        .collect();
    let prev_compaction_index = projected_entries
        .iter()
        .position(|entry| entry.source_entry["type"] == "compaction" && !entry.messages.is_empty());

    let mut previous_summary = None;
    let mut boundary_start = 0;
    if let Some(index) = prev_compaction_index {
        previous_summary = projected_entries[index].source_entry["summary"]
            .as_str()
            .map(str::to_owned);
        boundary_start = index + 1;
    }
    let boundary_end = projected_entries.len();
    let tokens_before = estimate_projected_context_tokens(&projection, path_entries).tokens;
    let cut_point = find_projected_cut_point(
        projected_entries,
        boundary_start,
        boundary_end,
        settings.keep_recent_tokens,
    );

    let first_kept_entry = projected_entries.get(cut_point.first_kept_entry_index)?;
    let first_kept_entry_id = nonempty(&first_kept_entry.source_entry["id"])?.to_owned();
    let history_end = match (cut_point.is_split_turn, cut_point.turn_start_index) {
        (true, Some(turn_start)) => turn_start,
        _ => cut_point.first_kept_entry_index,
    };

    let messages_to_summarize: Vec<AgentMessage> = projected_entries[boundary_start..history_end]
        .iter()
        .flat_map(messages_from_projected_entry_for_compaction)
        .collect();
    let turn_prefix_messages: Vec<AgentMessage> =
        match (cut_point.is_split_turn, cut_point.turn_start_index) {
            (true, Some(turn_start)) => projected_entries
                [turn_start..cut_point.first_kept_entry_index]
                .iter()
                .flat_map(messages_from_projected_entry_for_compaction)
                .collect(),
            _ => Vec::new(),
        };

    if messages_to_summarize.is_empty() && turn_prefix_messages.is_empty() {
        return None;
    }

    let mut file_ops = extract_file_operations(
        &messages_to_summarize,
        &source_entries,
        prev_compaction_index,
    );
    if cut_point.is_split_turn {
        for message in &turn_prefix_messages {
            extract_file_ops_from_message(message, &mut file_ops);
        }
    }

    Some(CompactionPreparation {
        first_kept_entry_id,
        messages_to_summarize,
        turn_prefix_messages,
        is_split_turn: cut_point.is_split_turn,
        tokens_before,
        previous_summary,
        file_ops,
        settings,
    })
}

pub fn combine_usage(first: &Usage, second: &Usage) -> Usage {
    let sum = |left: Option<i64>, right: Option<i64>| {
        (left.is_some() || right.is_some()).then(|| left.unwrap_or(0) + right.unwrap_or(0))
    };
    let mut cost = pixy_ai::types::UsageCost {
        input: first.cost.input + second.cost.input,
        output: first.cost.output + second.cost.output,
        cache_read: first.cost.cache_read + second.cost.cache_read,
        cache_write: first.cost.cache_write + second.cost.cache_write,
        total: first.cost.total + second.cost.total,
        total_from_provider: None,
    };
    cost.total_from_provider = Some(
        first.cost.total_from_provider == Some(true)
            && second.cost.total_from_provider == Some(true),
    );
    Usage {
        input: first.input + second.input,
        output: first.output + second.output,
        cache_read: first.cache_read + second.cache_read,
        cache_write: first.cache_write + second.cache_write,
        cache_write_1h: sum(first.cache_write_1h, second.cache_write_1h),
        reasoning: sum(first.reasoning, second.reasoning),
        image_output: sum(first.image_output, second.image_output),
        total_tokens: first.total_tokens + second.total_tokens,
        cost,
    }
}

pub async fn compact(
    preparation: &CompactionPreparation,
    model: &Arc<Model>,
    custom_instructions: Option<&str>,
    options: &SummarizationOptions,
) -> Result<CompactionResult, CompactionError> {
    let CompactionPreparation {
        first_kept_entry_id,
        messages_to_summarize,
        turn_prefix_messages,
        is_split_turn,
        tokens_before,
        previous_summary,
        file_ops,
        ..
    } = preparation;

    let mut summary;
    let summary_usage;
    if *is_split_turn && !turn_prefix_messages.is_empty() {
        let mut history_text = previous_summary
            .clone()
            .unwrap_or_else(|| "No prior history.".to_owned());
        let mut history_usage = None;
        if !messages_to_summarize.is_empty() {
            let history = generate_summary_with_usage(
                messages_to_summarize,
                model,
                custom_instructions,
                previous_summary.as_deref(),
                options,
            )
            .await?;
            history_text = history.text;
            history_usage = Some(history.usage);
        }
        let turn_prefix =
            generate_turn_prefix_summary(turn_prefix_messages, model, options, custom_instructions)
                .await?;
        summary = format!(
            "{history_text}\n\n---\n\n**Turn Context (split turn):**\n\n{}",
            turn_prefix.text
        );
        summary_usage = match history_usage {
            Some(history_usage) => combine_usage(&history_usage, &turn_prefix.usage),
            None => turn_prefix.usage,
        };
    } else {
        let result = generate_summary_with_usage(
            messages_to_summarize,
            model,
            custom_instructions,
            previous_summary.as_deref(),
            options,
        )
        .await?;
        summary = result.text;
        summary_usage = result.usage;
    }

    let lists = compute_file_lists(file_ops);
    summary.push_str(&format_file_operations(
        &lists.read_files,
        &lists.modified_files,
    ));

    if first_kept_entry_id.is_empty() {
        return Err(CompactionError::Message(
            "First kept entry has no UUID - session may need migration".to_owned(),
        ));
    }

    Ok(CompactionResult {
        summary,
        first_kept_entry_id: first_kept_entry_id.clone(),
        tokens_before: *tokens_before,
        estimated_tokens_after: None,
        usage: Some(summary_usage),
        details: Some(json!({
            "readFiles": lists.read_files,
            "modifiedFiles": lists.modified_files,
        })),
    })
}

async fn generate_turn_prefix_summary(
    messages: &[AgentMessage],
    model: &Arc<Model>,
    options: &SummarizationOptions,
    custom_instructions: Option<&str>,
) -> Result<SummaryWithUsage, CompactionError> {
    let conversation_text = serialize_conversation(&convert_to_llm(messages));
    let mut prompt_text = format!(
        "# Conversation\n{conversation_text}\n\n# Instructions\n{TURN_PREFIX_SUMMARIZATION_PROMPT}"
    );
    if let Some(instructions) = custom_instructions.filter(|text| !text.is_empty()) {
        prompt_text = format!("{prompt_text}\n\nAdditional focus: {instructions}");
    }

    let response = complete_summarization(
        model,
        &build_summarization_context(prompt_text),
        create_summarization_options(model, options),
        options.stream_fn.as_ref(),
        options.retry.as_deref(),
    )
    .await?;

    if let Some(failure) = get_summarization_failure(&response, "Turn prefix summarization") {
        return Err(CompactionError::Message(failure));
    }
    if has_tool_call(&response.content) {
        return Err(CompactionError::Message(
            "Turn prefix summarization attempted to call a tool".to_owned(),
        ));
    }
    Ok(SummaryWithUsage {
        text: assistant_text(&response.content),
        usage: response.usage,
    })
}
