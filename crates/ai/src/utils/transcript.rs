use std::{collections::HashSet, sync::Arc};

use indexmap::IndexMap;

use super::text::content_text;
use crate::types::{
    Content, Context, Message, SystemMessage, Tool, ToolReference, TranscriptContext,
};

pub fn normalize_context(context: Context) -> TranscriptContext {
    let Context {
        mut messages,
        system_prompt,
        tools,
    } = context;
    let prompt = system_prompt.unwrap_or_default();
    if !prompt.is_empty() || !tools.is_empty() {
        messages.insert(
            0,
            Message::System(Arc::new(SystemMessage {
                content: Content::Text(prompt),
                sections: IndexMap::new(),
                tools_added: tools,
                tools_removed: Vec::new(),
                timestamp: 0,
            })),
        );
    }
    TranscriptContext { messages }
}

pub fn resolve_transcript(
    context: TranscriptContext,
    supports_mid_convo: bool,
) -> TranscriptContext {
    if supports_mid_convo {
        return context;
    }
    let system_messages: Vec<_> = context.messages.iter().filter_map(system_message).collect();
    let Some(first) = system_messages.first() else {
        return context;
    };
    let mut sections = IndexMap::new();
    let mut text = Vec::new();
    for message in &system_messages {
        let content = content_text(&message.content);
        if !content.is_empty() {
            text.push(content);
        }
        for (name, value) in &message.sections {
            if value.is_some() {
                sections.insert(name.clone(), value.clone());
            } else {
                sections.shift_remove(name);
            }
        }
    }
    let head = SystemMessage {
        timestamp: first.timestamp,
        content: Content::Text(text.join("\n\n")),
        tools_added: current_tools(system_messages.iter().copied()),
        tools_removed: Vec::new(),
        sections,
    };
    let mut messages = context.messages;
    messages.retain(|message| !matches!(message, Message::System(_)));
    messages.insert(0, Message::System(Arc::new(head)));
    TranscriptContext { messages }
}

fn system_message(message: &Message) -> Option<&SystemMessage> {
    match message {
        Message::System(system) => Some(system),
        _ => None,
    }
}

pub fn get_current_tools<'a>(messages: impl IntoIterator<Item = &'a Message>) -> Vec<Arc<Tool>> {
    current_tools(messages.into_iter().filter_map(system_message))
}

fn current_tools<'a>(messages: impl IntoIterator<Item = &'a SystemMessage>) -> Vec<Arc<Tool>> {
    let mut tools = IndexMap::new();
    for message in messages {
        for tool in &message.tools_removed {
            tools.shift_remove(tool.name.as_str());
        }
        for tool in &message.tools_added {
            tools.insert(tool.name.as_str(), Arc::clone(tool));
        }
    }
    tools.into_values().collect()
}

pub(crate) fn get_declared_tools(messages: &[Message]) -> Vec<&Tool> {
    let mut tools = IndexMap::new();
    for message in messages.iter().filter_map(system_message) {
        for tool in &message.tools_added {
            tools.insert(tool.name.as_str(), tool.as_ref());
        }
    }
    tools.into_values().collect()
}

pub(crate) struct TranscriptTools {
    pub request_tools: Vec<Arc<Tool>>,
    pub folded_system_messages: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptToolSupport {
    None,
    Additions,
    Changes,
}

impl From<bool> for TranscriptToolSupport {
    fn from(additions: bool) -> Self {
        if additions {
            Self::Additions
        } else {
            Self::None
        }
    }
}

pub(crate) fn resolve_transcript_tools(
    messages: &[Message],
    support: TranscriptToolSupport,
) -> TranscriptTools {
    if support == TranscriptToolSupport::Changes {
        return TranscriptTools {
            request_tools: Vec::new(),
            folded_system_messages: 0,
        };
    }
    let system_messages: Vec<_> = messages.iter().filter_map(system_message).collect();
    let mut folded = system_messages.len();
    if support == TranscriptToolSupport::Additions {
        folded = usize::from(matches!(messages.first(), Some(Message::System(_))));
        let mut declared = HashSet::new();
        for (index, message) in system_messages.iter().enumerate() {
            if !message.tools_removed.is_empty() {
                folded = index + 1;
            }
            for tool in &message.tools_added {
                if !declared.insert(tool.name.as_str()) {
                    folded = index + 1;
                }
            }
        }
    }
    TranscriptTools {
        request_tools: current_tools(system_messages[..folded].iter().copied()),
        folded_system_messages: folded,
    }
}

pub fn to_tool_declaration(tool: &Tool) -> Tool {
    tool.clone()
}

pub fn declarations_equal(left: &Tool, right: &Tool) -> bool {
    serde_json::to_string(&to_tool_declaration(left)).ok()
        == serde_json::to_string(&to_tool_declaration(right)).ok()
}

#[derive(Clone, Debug)]
pub struct ToolStateChanges {
    pub tools_added: Vec<Tool>,
    pub tools_removed: Vec<ToolReference>,
}

pub fn get_tool_state_changes(previous: &[Tool], current: &[Tool]) -> ToolStateChanges {
    let previous_tools: IndexMap<&str, &Tool> = previous
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let current_tools: IndexMap<&str, &Tool> = current
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    ToolStateChanges {
        tools_added: current
            .iter()
            .filter(|tool| {
                previous_tools
                    .get(tool.name.as_str())
                    .is_none_or(|before| !declarations_equal(before, tool))
            })
            .map(to_tool_declaration)
            .collect(),
        tools_removed: previous
            .iter()
            .filter(|tool| {
                current_tools
                    .get(tool.name.as_str())
                    .is_none_or(|after| !declarations_equal(tool, after))
            })
            .map(|tool| ToolReference {
                name: tool.name.clone(),
            })
            .collect(),
    }
}
