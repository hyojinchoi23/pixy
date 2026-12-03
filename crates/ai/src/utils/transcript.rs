use std::{collections::HashSet, sync::Arc};

use indexmap::IndexMap;

use super::text::content_text;
use crate::types::{Content, Context, Message, SystemMessage, Tool, TranscriptContext};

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

pub(crate) fn resolve_transcript_tools(messages: &[Message], additions: bool) -> TranscriptTools {
    let system_messages: Vec<_> = messages.iter().filter_map(system_message).collect();
    let mut folded = system_messages.len();
    if additions {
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
