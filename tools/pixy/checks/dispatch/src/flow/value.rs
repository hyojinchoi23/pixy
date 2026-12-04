use std::collections::BTreeMap;

use syn::Member;

use crate::Hit;

#[derive(Clone, Debug, Default)]
pub(super) enum Value {
    #[default]
    Unknown,
    Record(String),
    RecordFields(BTreeMap<String, Value>),
    Display,
    Constant,
    Name,
    TextConstant,
    FixedText,
    FixedTexts,
    Regex,
    Checks(Vec<Hit>),
    Maybe(Box<Value>, Vec<Hit>),
    Result(Box<Value>, Box<Value>),
    Collection(Box<Value>),
    Tuple(Vec<Value>),
    Callable(Box<Value>),
}

impl Value {
    pub(super) fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, Self::FixedText | Self::FixedTexts)
            | (Self::FixedText | Self::FixedTexts, Self::Unknown) => Self::Unknown,
            (Self::Unknown, known) | (known, Self::Unknown) => known,
            (Self::Record(left), Self::Record(right)) if left == right => Self::Record(left),
            (Self::RecordFields(mut left), Self::RecordFields(right)) => {
                for (name, value) in right {
                    let current = left.entry(name).or_default();
                    *current = std::mem::take(current).join(value);
                }
                Self::RecordFields(left)
            }
            (Self::Display, Self::Display) => Self::Display,
            (Self::Name, Self::Name) => Self::Name,
            (Self::FixedText, Self::FixedText) => Self::FixedText,
            (Self::FixedTexts, Self::FixedTexts) => Self::FixedTexts,
            (Self::Regex, Self::Regex) => Self::Regex,
            (Self::Checks(mut left), Self::Checks(right)) => {
                left.extend(right);
                Self::Checks(left)
            }
            (Self::Maybe(left, mut checks), Self::Maybe(right, other)) => {
                checks.extend(other);
                Self::Maybe(Box::new(left.join(*right)), checks)
            }
            (Self::Result(left_ok, left_err), Self::Result(right_ok, right_err)) => {
                Self::result(left_ok.join(*right_ok), left_err.join(*right_err))
            }
            (Self::Collection(left), Self::Collection(right)) => {
                Self::Collection(Box::new(left.join(*right)))
            }
            (Self::Tuple(left), Self::Tuple(right)) if left.len() == right.len() => Self::Tuple(
                left.into_iter()
                    .zip(right)
                    .map(|(left, right)| left.join(right))
                    .collect(),
            ),
            _ => Self::Unknown,
        }
    }

    pub(super) fn is_display_source(&self) -> bool {
        matches!(self, Self::Display) || matches!(self, Self::Record(name) if error_record(name))
    }

    pub(super) fn fixed_name_comparison(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Name, Self::FixedText) | (Self::FixedText, Self::Name)
        ) || matches!((self, other), (Self::Maybe(left, _), Self::Maybe(right, _))
            if left.fixed_name_comparison(right))
    }

    pub(super) fn has_name_source(&self) -> bool {
        match self {
            Self::Record(record) => name_record(record),
            Self::RecordFields(_) | Self::Name => true,
            Self::Collection(value) | Self::Maybe(value, _) => value.has_name_source(),
            Self::Result(ok, err) => ok.has_name_source() || err.has_name_source(),
            Self::Tuple(values) => values.iter().any(Self::has_name_source),
            _ => false,
        }
    }

    pub(super) fn result(ok: Self, err: Self) -> Self {
        Self::Result(Box::new(ok), Box::new(err))
    }

    pub(super) fn maybe(value: Self) -> Self {
        Self::Maybe(Box::new(value), Vec::new())
    }

    pub(super) fn success(&self) -> Self {
        match self {
            Self::Maybe(_, checks) => Self::Checks(checks.clone()),
            _ => Self::Unknown,
        }
    }

    pub(super) fn unwrap(self) -> Self {
        match self {
            Self::Maybe(value, _) | Self::Result(value, _) => *value,
            _ => Self::Unknown,
        }
    }

    pub(super) fn error(&self) -> Self {
        match self {
            Self::Result(_, value) => (**value).clone(),
            _ => Self::Unknown,
        }
    }

    pub(super) fn element(&self) -> Self {
        match self {
            Self::Collection(value) | Self::Maybe(value, _) => (**value).clone(),
            Self::FixedTexts => Self::FixedText,
            _ => Self::Unknown,
        }
    }

    pub(super) fn variant(&self, variant: &str) -> Self {
        match (self, variant) {
            (Self::Result(_, err), "Err")
            | (Self::Result(err, _), "Ok")
            | (Self::Maybe(err, _), "Some") => (**err).clone(),
            (Self::Record(record), variant) if matches!(record.as_str(), "AnyModel") => {
                let name = match variant {
                    "Chat" => "Model",
                    "Image" => "ImageModel",
                    "Classifier" => "ClassifierModel",
                    _ => return Self::Unknown,
                };
                Self::Record(name.into())
            }
            _ => Self::Unknown,
        }
    }

    pub(super) fn member(&self, member: &Member) -> Self {
        match (self, member) {
            (Self::RecordFields(fields), Member::Named(name)) => {
                fields.get(&name.to_string()).cloned().unwrap_or_default()
            }
            (Self::Tuple(values), Member::Unnamed(index)) => values
                .get(index.index as usize)
                .cloned()
                .unwrap_or_default(),
            (Self::Record(record), Member::Named(name)) => field(record, &name.to_string()),
            (Self::Record(record), Member::Unnamed(index))
                if tuple_display(record) && index.index == 0 =>
            {
                Self::Display
            }
            _ => Self::Unknown,
        }
    }
}

const NAME_RECORD_MODULES: &[(&[&str], &[&str])] = &[
    (
        &["pixy_ai", "types"],
        &[
            "Model",
            "ImageModel",
            "ClassifierModel",
            "AnyModel",
            "Tool",
            "AssistantMessage",
        ],
    ),
    (&["pixy_agent", "types"], &["AgentTool"]),
    (&["pixy_mcp", "protocol", "types"], &["Tool"]),
    (
        &["pixy_codemode", "types"],
        &["CodemodeTool", "CodemodeDeclaredTool"],
    ),
    (&["pixy_codemode", "runtime", "protocol"], &["VmTool"]),
    (&["pixy_core", "core", "model_config"], &["ConfiguredModel"]),
    (&["pixy_core", "core", "agent_session"], &["ToolInfo"]),
    (&["pixy_core", "core", "export_html"], &["ExportToolInfo"]),
    (
        &["pixy_core", "core", "extensions", "types"],
        &["ToolDefinition", "RegisteredTool", "ToolLoadout"],
    ),
    (
        &["pixy_core", "extensions", "codemode", "tool"],
        &["CodemodeToolSpec"],
    ),
];

pub(super) fn name_record(name: &str) -> bool {
    NAME_RECORD_MODULES
        .iter()
        .any(|(_, names)| names.contains(&name))
}

pub(super) fn name_record_declaration(scope: &[String], name: &str) -> bool {
    NAME_RECORD_MODULES
        .iter()
        .any(|(module, names)| names.contains(&name) && *module == scope)
}

pub(super) fn name_record_path(path: &[String]) -> bool {
    let (name, module) = path.split_last().expect("path has a name");
    let parts: Vec<_> = module.iter().map(String::as_str).collect();
    NAME_RECORD_MODULES.iter().any(|(source, names)| {
        if !names.contains(&name.as_str()) {
            return false;
        }
        match parts.as_slice() {
            [] => true,
            ["crate", rest @ ..] => {
                source[1..] == *rest
                    || source.split_last().is_some_and(|(last, parent)| {
                        matches!(*last, "types") && parent[1..] == *rest
                    })
            }
            ["self" | "super", ..] => {
                let relative: Vec<_> = parts
                    .iter()
                    .copied()
                    .skip_while(|part| matches!(part, &"self" | &"super"))
                    .collect();
                source.ends_with(&relative)
            }
            module => {
                *source == module
                    || (matches!(source.last(), Some(&"types"))
                        && source[..source.len() - 1] == *module
                        && !matches!(module, ["pixy_ai"]))
            }
        }
    })
}

pub(super) fn name_accessor(value: &Value, name: &str) -> Option<Value> {
    let Value::Record(record) = value else {
        return None;
    };
    match (record.as_str(), name) {
        ("AnyModel", "id" | "api" | "provider") | ("ToolDefinition", "name") => Some(Value::Name),
        ("AgentTool", "declaration") => Some(Value::Record("Tool".into())),
        _ => None,
    }
}

fn tuple_display(name: &str) -> bool {
    matches!(
        name,
        "AuthCommandError"
            | "ClipboardError"
            | "FrontmatterError"
            | "PhotonError"
            | "ResolveCliModelError"
            | "RpcClientError"
            | "ShellError"
            | "TuiError"
    )
}

fn error_record(name: &str) -> bool {
    tuple_display(name)
        || matches!(
            name,
            "AgentSessionRuntimeDiagnostic"
                | "AgentSessionRuntimeError"
                | "AuthError"
                | "BashExecError"
                | "BedrockError"
                | "CodemodeError"
                | "CodemodeSourceError"
                | "CodemodeUsageError"
                | "CompactionError"
                | "CompactionFailure"
                | "CreateAgentSessionError"
                | "EditDiffError"
                | "ExtensionError"
                | "ExtensionLoadError"
                | "FetchError"
                | "FileError"
                | "GoogleApiError"
                | "McpError"
                | "McpFailure"
                | "OAuthFailure"
                | "McpHttpError"
                | "McpInitializeRejectedError"
                | "ProviderFailure"
                | "RequestError"
                | "ResourceLoaderError"
                | "SessionError"
                | "SettingsError"
                | "StreamError"
                | "ValidationError"
        )
}

pub(super) fn known_record(name: &str) -> bool {
    error_record(name) || matches!(name, "AgentSessionServices")
}

pub(super) fn display_accessor(value: &Value, name: &str) -> bool {
    let Value::Record(record) = value else {
        return false;
    };
    matches!(
        (record.as_str(), name),
        (
            "CodemodeSourceError" | "McpInitializeRejectedError",
            "message" | "name"
        ) | ("McpHttpError", "name")
            | ("BashExecError" | "CompactionFailure", "message")
    )
}

pub(super) fn field(record: &str, name: &str) -> Value {
    match (record, name) {
        ("Model" | "ImageModel" | "ClassifierModel", "id" | "api" | "provider")
        | ("AssistantMessage", "provider" | "api" | "model")
        | (
            "Tool"
            | "ToolInfo"
            | "ExportToolInfo"
            | "CodemodeTool"
            | "CodemodeDeclaredTool"
            | "CodemodeToolSpec"
            | "VmTool",
            "name",
        ) => Value::Name,
        ("ToolDefinition" | "AgentTool", "declaration") => Value::Record("Tool".into()),
        ("RegisteredTool", "definition") => Value::Record("ToolDefinition".into()),
        ("ConfiguredModel", "model") => Value::Record("Model".into()),
        ("ToolLoadout", "declared" | "callable" | "registered") => {
            Value::Collection(Box::new(Value::Record("ToolDefinition".into())))
        }
        ("AgentSessionServices", "diagnostics") => Value::Collection(Box::new(Value::Record(
            "AgentSessionRuntimeDiagnostic".into(),
        ))),
        ("RequestError", "error") => Value::Record("StreamError".into()),
        ("AssistantMessage", "error_message") => Value::maybe(Value::Display),
        ("FetchError", "cause") => Value::maybe(Value::Record("FetchError".into())),
        ("FetchError", "errors") => Value::Collection(Box::new(Value::Record("FetchError".into()))),
        ("StreamError" | "FetchError" | "BedrockError", "name") => Value::Display,
        (record, "message") if error_record(record) => Value::Display,
        _ => Value::Unknown,
    }
}
