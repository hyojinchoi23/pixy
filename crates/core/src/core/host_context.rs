use indexmap::IndexMap;
use serde_json::{Value, json};

use super::{
    messages::AgentMessage,
    system_prompt::{
        ENVIRONMENT_SECTION, NormalizedBuildSystemPromptOptions, SystemPromptSections,
        diff_system_prompt_sections, render_context_file,
    },
};

pub(crate) const HOST_CONTEXT_ROLE: &str = "hostContext";
pub(crate) const ENVIRONMENT_GROUP: &str = ENVIRONMENT_SECTION;
pub(crate) const HARNESS_GROUP: &str = "harness";

pub(crate) fn environment_host_sections(
    options: &NormalizedBuildSystemPromptOptions,
    shell: &str,
    date: &str,
) -> SystemPromptSections {
    let cwd = options.cwd.replace('\\', "/");
    let environment =
        format!("<environment>\nWorking directory: {cwd}\nShell: {shell}\n{date}\n</environment>");
    std::iter::once((ENVIRONMENT_SECTION.to_owned(), environment))
        .chain(
            options
                .context_files
                .iter()
                .map(|file| (file.path.clone(), render_context_file(file))),
        )
        .collect()
}

fn delivered_sections<'a>(
    messages: impl IntoIterator<Item = &'a Value>,
    group: &str,
) -> (IndexMap<String, Option<String>>, i64) {
    let mut sections = IndexMap::new();
    let mut timestamp = 0;
    for message in messages {
        if message["role"] != HOST_CONTEXT_ROLE {
            continue;
        }
        let delivered_group =
            message["group"]
                .as_str()
                .or_else(|| match message["llmRole"].as_str() {
                    Some("user") => Some(ENVIRONMENT_GROUP),
                    Some("developer") => Some(HARNESS_GROUP),
                    _ => None,
                });
        if delivered_group != Some(group) {
            continue;
        }
        timestamp = message["timestamp"].as_i64().unwrap_or_default();
        if let Some(patch) = message["sections"].as_object() {
            for (name, value) in patch {
                if let Some(text) = value.as_str() {
                    sections.insert(name.clone(), Some(text.to_owned()));
                } else {
                    sections.shift_remove(name);
                }
            }
        }
    }
    (sections, timestamp)
}

fn host_context_message(
    group: &str,
    sections: IndexMap<String, Option<String>>,
    previous: &IndexMap<String, Option<String>>,
    timestamp: i64,
) -> Value {
    let mut content = String::from("<host_context>\n");
    for (name, text) in &sections {
        if previous.contains_key(name) {
            content.push_str(&format!("Supersedes the earlier revision of {name}.\n"));
        }
        match text {
            Some(text) => content.push_str(text),
            None => content.push_str(&format!("{name} is no longer active.")),
        }
        content.push_str("\n\n");
    }
    content.truncate(content.len() - 1);
    content.push_str("</host_context>");
    json!({
        "role": HOST_CONTEXT_ROLE,
        "group": group,
        "content": content,
        "sections": sections,
        "timestamp": timestamp,
    })
}

pub(crate) fn host_context_update<'a>(
    messages: impl IntoIterator<Item = &'a Value>,
    group: &str,
    sections: &SystemPromptSections,
    timestamp: i64,
) -> Option<AgentMessage> {
    let (previous, _) = delivered_sections(messages, group);
    let patch = diff_system_prompt_sections(&previous, sections)?;
    Some(AgentMessage::new(host_context_message(
        group, patch, &previous, timestamp,
    )))
}

pub(crate) fn host_context_snapshot(messages: &[AgentMessage]) -> Option<Value> {
    let snapshot: Vec<Value> = [ENVIRONMENT_GROUP, HARNESS_GROUP]
        .into_iter()
        .filter_map(|group| {
            let (sections, timestamp) =
                delivered_sections(messages.iter().map(|message| &**message), group);
            (!sections.is_empty())
                .then(|| host_context_message(group, sections, &IndexMap::new(), timestamp))
        })
        .collect();
    (!snapshot.is_empty()).then(|| json!(snapshot))
}
