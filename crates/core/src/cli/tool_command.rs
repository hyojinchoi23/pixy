use std::{
    collections::HashSet,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const SOCKET_ENV: &str = "PIXY_TOOL_SOCKET";
pub const CALL_ENV: &str = "PIXY_TOOL_CALL";
#[cfg(windows)]
pub(crate) const COMMAND_ARG: &str = "--pixy-tool-command";
pub(crate) const LIST: &str = "--list";
pub(crate) const DESCRIBE: &str = "--describe";
pub(crate) const SEARCH: &str = "--search";
pub(crate) const MCP_LIST: &str = "--mcp-list";
pub(crate) const MCP_DESCRIBE: &str = "--mcp-describe";
pub(crate) const MCP_CALL: &str = "--mcp-call";
pub(crate) const TASK: &str = "--task";
pub(crate) const TASK_USAGE: &str = "Usage: pixy task list | output ID [--all] | wait ID [--match REGEX] [--timeout SECONDS] | kill ID";
const PIXY_USAGE: &str = "Usage: pixy tool --list | --search TERM | --describe NAME | NAME [--help | --pretty] [JSON | --option VALUE ...]";
const WEBFETCH_USAGE: &str = "Usage: webfetch URL [--offset N]";
const MCP_USAGE: &str = "Usage: mcp [list] | search TERM | describe SERVER TOOL | call SERVER TOOL [--help | --pretty] [JSON | --option VALUE ...]";

#[derive(Clone, Copy)]
pub enum ToolCommand {
    Pixy,
    Task,
    Webfetch,
    Mcp,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Request {
    pub call: String,
    #[serde(flatten)]
    pub invocation: Invocation,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Invocation {
    pub tool: String,
    pub args: Value,
    #[serde(default)]
    pub options: CallOptions,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct CallOptions {
    pub help: bool,
    pub pretty: bool,
    pub named: Vec<(String, Option<String>)>,
}

impl CallOptions {
    pub fn arguments(self, json: Value, schema: &Value) -> Result<Value, String> {
        if self.named.is_empty() {
            return Ok(json);
        }
        let fields = schema.get("properties").and_then(Value::as_object);
        let mut args = Map::new();
        for (name, raw) in self.named {
            let Some(field) = fields.and_then(|fields| fields.get(&name)) else {
                let mut valid = fields
                    .into_iter()
                    .flat_map(Map::keys)
                    .map(|name| format!("--{name}"))
                    .collect::<Vec<_>>();
                valid.sort_unstable();
                let valid = if valid.is_empty() {
                    "(none)".to_owned()
                } else {
                    valid.join(", ")
                };
                return Err(format!("Unknown option --{name}. Valid options: {valid}"));
            };
            let raw = raw.ok_or_else(|| format!("Option --{name} requires a value; use --{name}=VALUE for values starting with --"))?;
            let kind = option_schema(schema, field).get("type");
            let value = if kind.is_some_and(|kind| {
                kind == "string"
                    || kind
                        .as_array()
                        .is_some_and(|kinds| kinds.as_slice() == ["string"])
            }) {
                Value::String(raw)
            } else {
                serde_json::from_str(&raw)
                    .map_err(|error| format!("Invalid JSON for --{name}: {error}"))?
            };
            args.insert(name, value);
        }
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for name in required.iter().filter_map(Value::as_str) {
                if !args.contains_key(name) {
                    return Err(format!("Missing required option --{name}"));
                }
            }
        }
        Ok(Value::Object(args))
    }
}

fn option_schema<'a>(schema: &'a Value, mut field: &'a Value) -> &'a Value {
    let mut seen = HashSet::new();
    while field.get("type").is_none()
        && let Some(pointer) = field
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| reference.strip_prefix('#'))
        && seen.insert(pointer)
        && let Some(target) = schema.pointer(pointer)
    {
        field = target;
    }
    field
}

pub(crate) fn tool_help(
    command: &str,
    description: &str,
    schema: &Value,
    output_schema: Option<&Value>,
    mcp: bool,
) -> Result<String, serde_json::Error> {
    let mut lines = vec![
        format!("Usage: {command} [--pretty] [JSON | --option VALUE ...]"),
        description.to_owned(),
        String::new(),
        "Options:".to_owned(),
    ];
    if let Some(fields) = schema.get("properties").and_then(Value::as_object) {
        let mut fields = fields.iter().collect::<Vec<_>>();
        fields.sort_unstable_by_key(|(name, _)| *name);
        let required = schema.get("required").and_then(Value::as_array);
        for (name, field) in fields {
            let resolved = option_schema(schema, field);
            let kind = option_kind(resolved);
            let presence =
                if required.is_some_and(|fields| fields.iter().any(|field| field == name)) {
                    "required"
                } else {
                    "optional"
                };
            let mut line = format!("  --{name} ({kind}, {presence})");
            if let Some(description) = field
                .get("description")
                .and_then(Value::as_str)
                .or_else(|| resolved.get("description").and_then(Value::as_str))
            {
                line.push_str(" - ");
                line.push_str(description);
            }
            lines.push(line);
            lines.extend(nested_fields(schema, resolved));
        }
    }
    lines.extend([
        "  --help - Show this help".to_owned(),
        "  --pretty - Indent MCP JSON output".to_owned(),
        "  Use -- before fields named help or pretty, and --name=VALUE for values starting with --.".to_owned(),
        "  A JSON object can also be passed as an argument or on stdin.".to_owned(),
        String::new(),
        "Output:".to_owned(),
    ]);
    lines.push(if mcp {
        "  structuredContent when present (including null), otherwise the content array or unannotated single text block."
    } else {
        "  Tool text with image attachments when present."
    }.to_owned());
    if let Some(schema) = output_schema {
        lines.push(serde_json::to_string_pretty(schema)?);
    }
    Ok(lines.join("\n"))
}

fn option_kind(field: &Value) -> String {
    if let Some(values) = field.get("enum").and_then(Value::as_array) {
        return values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    match field.get("type") {
        Some(Value::String(kind)) => kind.clone(),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" | "),
        _ => "JSON".to_owned(),
    }
}

fn nested_fields(schema: &Value, field: &Value) -> Vec<String> {
    let Some(properties) = field.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let required = field.get("required").and_then(Value::as_array);
    let mut names = properties.keys().collect::<Vec<_>>();
    names.sort_unstable();
    names
        .into_iter()
        .map(|name| {
            let presence =
                if required.is_some_and(|fields| fields.iter().any(|field| field == name)) {
                    "required"
                } else {
                    "optional"
                };
            format!(
                "      .{name} ({}, {presence})",
                option_kind(option_schema(schema, &properties[name]))
            )
        })
        .collect()
}

/// The schema of what a call prints: an MCP tool prints its structured content, so its result envelope is not shown.
pub(crate) fn printed_output_schema(output_schema: Option<&Value>, mcp: bool) -> Option<&Value> {
    if !mcp {
        return output_schema;
    }
    output_schema?
        .pointer("/properties/structuredContent")
        .filter(|schema| schema.get("type").is_some() || schema.get("properties").is_some())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Response {
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verbatim: bool,
}

impl Response {
    pub fn success(text: String) -> Self {
        Self {
            ok: true,
            text,
            error: None,
            verbatim: false,
        }
    }

    pub fn failure(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            text: String::new(),
            error: Some(error.into()),
            verbatim: false,
        }
    }
}

impl ToolCommand {
    pub fn from_argv(argv: &[OsString]) -> Option<(Self, &[OsString])> {
        let (program, args) = argv.split_first()?;
        #[cfg(windows)]
        if let [flag, name, tail @ ..] = args
            && flag == COMMAND_ARG
        {
            return match (name.to_str(), tail) {
                (Some("pixy"), [subcommand, args @ ..]) if subcommand == "tool" => {
                    Some((Self::Pixy, args))
                }
                (Some("pixy"), [subcommand, args @ ..]) if subcommand == "task" => {
                    Some((Self::Task, args))
                }
                (Some("webfetch"), _) => Some((Self::Webfetch, tail)),
                (Some("mcp"), _) => Some((Self::Mcp, tail)),
                _ => None,
            };
        }
        match Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
        {
            Some("webfetch") => Some((Self::Webfetch, args)),
            Some("mcp") => Some((Self::Mcp, args)),
            _ => match args {
                [subcommand, tail @ ..] if subcommand == "tool" => Some((Self::Pixy, tail)),
                [subcommand, tail @ ..] if subcommand == "task" => Some((Self::Task, tail)),
                _ => None,
            },
        }
    }

    fn parse_args(self, args: &[OsString], stdin: &mut impl Read) -> Result<Invocation, String> {
        let args = args
            .iter()
            .map(|arg| arg.to_str().ok_or("Arguments must be valid UTF-8"))
            .collect::<Result<Vec<_>, _>>()?;
        match self {
            Self::Pixy => parse_pixy_args(&args, stdin),
            Self::Task => parse_task_args(&args),
            Self::Webfetch => parse_webfetch_args(&args),
            Self::Mcp => parse_mcp_args(&args, stdin),
        }
    }

    pub fn run(self, args: &[OsString], socket: Option<&Path>, call: Option<&str>) -> u8 {
        let result = run_command(
            self,
            args,
            socket,
            call,
            &mut io::stdin().lock(),
            &mut io::stdout().lock(),
        );
        match result {
            Ok(code) => code,
            Err((code, message)) => {
                let command = match self {
                    Self::Pixy => "pixy tool",
                    Self::Task => "pixy task",
                    Self::Webfetch => "webfetch",
                    Self::Mcp => "mcp",
                };
                eprintln!("{command}: {message}");
                code
            }
        }
    }
}

fn read_json(arg: Option<&str>, stdin: &mut impl Read) -> Result<Value, String> {
    let mut input = String::new();
    let json = match arg {
        Some(json) => json,
        None => {
            stdin
                .read_to_string(&mut input)
                .map_err(|err| err.to_string())?;
            if input.trim().is_empty() {
                return Ok(json!({}));
            }
            &input
        }
    };
    serde_json::from_str::<serde_json::Map<String, Value>>(json)
        .map(Value::Object)
        .map_err(|err| format!("Invalid JSON: {err}"))
}

impl Invocation {
    fn new(tool: &str, args: Value) -> Self {
        Self {
            tool: tool.to_owned(),
            args,
            options: CallOptions::default(),
        }
    }
}

fn parse_call(tool: &str, args: &[&str], stdin: &mut impl Read) -> Result<Invocation, String> {
    let mut invocation = Invocation::new(tool, Value::Null);
    let mut positional = None;
    let mut command_options = true;
    let mut args = args.iter().copied().peekable();
    while let Some(arg) = args.next() {
        match arg {
            "--" if command_options => command_options = false,
            "--help" if command_options => invocation.options.help = true,
            "--pretty" if command_options => invocation.options.pretty = true,
            _ => match arg.strip_prefix("--") {
                Some(option) => {
                    let (name, value) = match option.split_once('=') {
                        Some((name, value)) => (name, Some(value)),
                        None => (option, args.next_if(|value| !value.starts_with("--"))),
                    };
                    invocation
                        .options
                        .named
                        .push((name.to_owned(), value.map(str::to_owned)));
                }
                None if positional.is_none() => positional = Some(arg),
                None => return Err("Expected one JSON object or named options".to_owned()),
            },
        }
    }
    if positional.is_some() && !invocation.options.named.is_empty() {
        return Err("Pass either one JSON object or named options".to_owned());
    }
    if !invocation.options.help && invocation.options.named.is_empty() {
        invocation.args = read_json(positional, stdin)?;
    }
    Ok(invocation)
}

fn parse_pixy_args(args: &[&str], stdin: &mut impl Read) -> Result<Invocation, String> {
    match args {
        [LIST] => Ok(Invocation::new(LIST, Value::Null)),
        [SEARCH, term] => Ok(Invocation::new(SEARCH, json!(term))),
        [DESCRIBE, name] if !name.is_empty() && !name.starts_with('-') => {
            Ok(Invocation::new(DESCRIBE, json!(name)))
        }
        [name, tail @ ..] if !name.is_empty() && !name.starts_with('-') => {
            parse_call(name, tail, stdin)
        }
        _ => Err(PIXY_USAGE.to_owned()),
    }
}

pub(crate) fn task_match_regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|error| format!("Invalid --match regex: {error}"))
}

fn parse_task_args(args: &[&str]) -> Result<Invocation, String> {
    let args = match args {
        ["--help"] => json!({"action": "help"}),
        ["list"] => json!({"action": "list"}),
        [action @ ("output" | "kill"), id] => json!({"action": action, "id": id}),
        ["output", id, "--all"] => json!({"action": "output", "id": id, "all": true}),
        ["wait", id, tail @ ..] => {
            let (pattern, timeout) = match tail {
                [] => (None, None),
                ["--match", pattern] => (Some(*pattern), None),
                ["--timeout", timeout] => (None, Some(*timeout)),
                ["--match", pattern, "--timeout", timeout]
                | ["--timeout", timeout, "--match", pattern] => (Some(*pattern), Some(*timeout)),
                _ => return Err(TASK_USAGE.to_owned()),
            };
            let mut args = json!({"action": "wait", "id": id});
            if let Some(pattern) = pattern {
                task_match_regex(pattern)?;
                args["match"] = json!(pattern);
            }
            if let Some(timeout) = timeout {
                let timeout = timeout
                    .parse::<f64>()
                    .ok()
                    .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                    .ok_or("Task wait timeout must be a finite non-negative number of seconds")?;
                args["timeout"] = json!(timeout);
            }
            args
        }
        _ => return Err(TASK_USAGE.to_owned()),
    };
    Ok(Invocation::new(TASK, args))
}

fn parse_webfetch_args(args: &[&str]) -> Result<Invocation, String> {
    let args = match args {
        [url] if !url.is_empty() => json!({"url": url}),
        [url, "--offset", offset] if !url.is_empty() => {
            let offset = offset
                .parse::<u64>()
                .map_err(|_| "Offset must be a non-negative integer")?;
            json!({"url": url, "offset": offset})
        }
        _ => return Err(WEBFETCH_USAGE.to_owned()),
    };
    Ok(Invocation::new("webfetch", args))
}

fn parse_mcp_args(args: &[&str], stdin: &mut impl Read) -> Result<Invocation, String> {
    match args {
        [] | ["list"] => Ok(Invocation::new(MCP_LIST, Value::Null)),
        ["search", term] => Ok(Invocation::new(SEARCH, json!(term))),
        ["describe", server, tool] if !server.is_empty() && !tool.is_empty() => Ok(
            Invocation::new(MCP_DESCRIBE, json!({"server": server, "tool": tool})),
        ),
        ["call", server, tool, tail @ ..] if !server.is_empty() && !tool.is_empty() => {
            let mut invocation = parse_call(MCP_CALL, tail, stdin)?;
            invocation.args = json!({"server": server, "tool": tool, "args": invocation.args});
            Ok(invocation)
        }
        _ => Err(MCP_USAGE.to_owned()),
    }
}

fn exchange(socket: &Path, request: Request) -> io::Result<Response> {
    #[cfg(unix)]
    let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
    #[cfg(windows)]
    let mut stream = open_pipe(socket)?;
    let mut line = serde_json::to_vec(&request)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    Ok(serde_json::from_str(&reply)?)
}

#[cfg(windows)]
fn open_pipe(socket: &Path) -> io::Result<std::fs::File> {
    use std::{
        os::windows::fs::OpenOptionsExt,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::ERROR_PIPE_BUSY, Storage::FileSystem::SECURITY_IDENTIFICATION,
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION);
    loop {
        match options.open(socket) {
            Err(error)
                if error
                    .raw_os_error()
                    .and_then(|code| u32::try_from(code).ok())
                    == Some(ERROR_PIPE_BUSY)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

fn run_command(
    command: ToolCommand,
    args: &[OsString],
    socket: Option<&Path>,
    call: Option<&str>,
    stdin: &mut impl Read,
    stdout: &mut impl Write,
) -> Result<u8, (u8, String)> {
    if matches!(command, ToolCommand::Task)
        && matches!(args, [flag] if flag == "--help")
        && socket.is_none()
        && call.is_none()
    {
        return write_response(Response::success(TASK_USAGE.to_owned()), stdout);
    }
    let socket = socket
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| {
            (
                2,
                format!("{SOCKET_ENV} is not set. Run this command inside a Pixy Bash tool call."),
            )
        })?;
    let call = call.filter(|call| !call.is_empty()).ok_or_else(|| {
        (
            2,
            format!("{CALL_ENV} is not set. Run this command inside a Pixy Bash tool call."),
        )
    })?;
    let invocation = command
        .parse_args(args, stdin)
        .map_err(|error| (2, error))?;
    let response = exchange(
        socket,
        Request {
            call: call.to_owned(),
            invocation,
        },
    )
    .map_err(|error| (1, format!("Tool bridge request failed: {error}")))?;
    write_response(response, stdout)
}

pub(crate) fn write_response(
    response: Response,
    stdout: &mut impl Write,
) -> Result<u8, (u8, String)> {
    if !response.ok
        && let Some(error) = response.error
    {
        return Err((1, error));
    }
    let code = u8::from(!response.ok);
    if response.text.is_empty() {
        return Ok(code);
    }
    stdout
        .write_all(response.text.as_bytes())
        .and_then(|()| {
            if response.verbatim || response.text.ends_with('\n') {
                Ok(())
            } else {
                stdout.write_all(b"\n")
            }
        })
        .map_err(|error| (1, error.to_string()))?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bash_commands_parse_task_requests() {
        for (tail, expected) in [
            (&["list"][..], json!({"action": "list"})),
            (
                &["output", "t1"][..],
                json!({"action": "output", "id": "t1"}),
            ),
            (&["wait", "t1"][..], json!({"action": "wait", "id": "t1"})),
            (
                &["wait", "t1", "--timeout", "0.5"][..],
                json!({"action": "wait", "id": "t1", "timeout": 0.5}),
            ),
            (
                &["output", "t1", "--all"][..],
                json!({"action": "output", "id": "t1", "all": true}),
            ),
            (
                &["wait", "t1", "--match", "^ready$", "--timeout", "2"][..],
                json!({"action": "wait", "id": "t1", "match": "^ready$", "timeout": 2.0}),
            ),
            (&["kill", "t1"][..], json!({"action": "kill", "id": "t1"})),
        ] {
            #[cfg(windows)]
            let prefix = ["pixy.exe", COMMAND_ARG, "pixy", "task"];
            #[cfg(not(windows))]
            let prefix = ["pixy", "task"];
            let argv = prefix
                .into_iter()
                .chain(tail.iter().copied())
                .map(OsString::from)
                .collect::<Vec<_>>();
            let (command, args) = ToolCommand::from_argv(&argv).expect("task bridge command");
            let invocation = command.parse_args(args, &mut io::empty()).unwrap();
            assert_eq!(invocation.tool, "--task");
            assert_eq!(invocation.args, expected);
        }
    }

    #[test]
    fn bash_commands_task_help_and_invalid_regex_are_handled_by_the_client() {
        let mut output = Vec::new();
        assert_eq!(
            run_command(
                ToolCommand::Task,
                &[OsString::from("--help")],
                None,
                None,
                &mut io::empty(),
                &mut output,
            ),
            Ok(0)
        );
        let help = String::from_utf8(output).unwrap();
        assert!(help.contains("output ID [--all]"));
        assert!(help.contains("wait ID [--match REGEX] [--timeout SECONDS]"));

        let args = ["wait", "t1", "--match", "["].map(OsString::from);
        let (code, error) = run_command(
            ToolCommand::Task,
            &args,
            Some(Path::new("unused")),
            Some("unused"),
            &mut io::empty(),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(code, 2);
        assert!(error.starts_with("Invalid --match regex: "));
    }

    #[test]
    fn bash_client_dispatches_by_argv_zero() {
        for (argv, stdin, tool, expected) in [
            (
                &["/private/path/webfetch", "https://example.org"][..],
                "",
                "webfetch",
                json!({"url": "https://example.org"}),
            ),
            (
                &["webfetch", "https://example.org", "--offset", "42"][..],
                "",
                "webfetch",
                json!({"url": "https://example.org", "offset": 42}),
            ),
            (&["/private/path/mcp"][..], "", "--mcp-list", Value::Null),
            (&["mcp", "list"][..], "", "--mcp-list", Value::Null),
            (
                &["mcp", "describe", "issue-tracker", "list_issues"][..],
                "",
                "--mcp-describe",
                json!({"server": "issue-tracker", "tool": "list_issues"}),
            ),
            (
                &[
                    "mcp",
                    "call",
                    "issue_tracker",
                    "get_issue",
                    r#"{"id":"OR-11"}"#,
                ][..],
                "unused",
                "--mcp-call",
                json!({"server": "issue_tracker", "tool": "get_issue", "args": {"id": "OR-11"}}),
            ),
            (
                &["mcp", "call", "issue_tracker", "get_issue"][..],
                r#"{"id":"OR-11"}"#,
                "--mcp-call",
                json!({"server": "issue_tracker", "tool": "get_issue", "args": {"id": "OR-11"}}),
            ),
            (
                &["/private/path/pixy", "tool", "--list"][..],
                "",
                "--list",
                Value::Null,
            ),
        ] {
            let argv = argv.iter().map(OsString::from).collect::<Vec<_>>();
            let (command, args) = ToolCommand::from_argv(&argv).unwrap();
            let invocation = command.parse_args(args, &mut stdin.as_bytes()).unwrap();
            assert_eq!(invocation.tool, tool);
            assert_eq!(invocation.args, expected);
        }
        let argv = ["pixy", "mcp", "list"].map(OsString::from);
        assert!(ToolCommand::from_argv(&argv).is_none());
    }

    #[test]
    fn bash_client_rejects_invalid_alias_arguments() {
        for (argv, error) in [
            (&["webfetch"][..], "Usage: webfetch"),
            (
                &["webfetch", "https://example.org", "--offset", "-1"][..],
                "Offset must be a non-negative integer",
            ),
            (&["mcp", "describe", "issue_tracker"][..], "Usage: mcp"),
            (
                &["mcp", "call", "issue_tracker", "get_issue", "wrong"][..],
                "Invalid JSON:",
            ),
        ] {
            let argv = argv.iter().map(OsString::from).collect::<Vec<_>>();
            let (command, args) = ToolCommand::from_argv(&argv).unwrap();
            let message = command.parse_args(args, &mut io::empty()).unwrap_err();
            assert!(message.starts_with(error), "{message}");
        }
    }

    fn option_schema() -> Value {
        json!({
            "type": "object",
            "$defs": {"searchText": {"type":"string", "description":"Search text."}},
            "properties": {
                "query": {"$ref":"#/$defs/searchText"},
                "limit": {"type":"integer", "description":"Maximum rows."},
                "threshold": {"type":"number"},
                "exact": {"type":"boolean"},
                "cursor": {"type":"null"},
                "tags": {"type":"array"},
                "filter": {"type":"object"},
                "help": {"type":"string"},
                "pretty": {"type":"string"},
            },
            "required": ["query"],
        })
    }

    #[test]
    fn bash_clients_accept_schema_options_for_both_call_styles() {
        for command in [
            &["mcp", "call", "tracker", "find"][..],
            &["pixy", "tool", "mcp__tracker__find"][..],
        ] {
            let argv = command
                .iter()
                .copied()
                .chain([
                    "--query",
                    "  {\"keep\":\"me\"}  ",
                    "--limit=1",
                    "--threshold",
                    "-1.5",
                    "--exact",
                    "true",
                    "--cursor",
                    "null",
                    "--tags",
                    "[\"fix\"]",
                    "--filter={\"open\":true}",
                    "--pretty",
                    "--",
                    "--help=--literal",
                    "--pretty",
                    "yes",
                ])
                .map(OsString::from)
                .collect::<Vec<_>>();
            let (command, args) = ToolCommand::from_argv(&argv).unwrap();
            let invocation = command.parse_args(args, &mut io::empty()).unwrap();
            assert!(!invocation.options.help);
            assert!(invocation.options.pretty);
            assert_eq!(
                invocation
                    .options
                    .arguments(Value::Null, &option_schema())
                    .unwrap(),
                json!({
                    "query":"  {\"keep\":\"me\"}  ", "limit":1, "threshold":-1.5, "exact":true,
                    "cursor":null, "tags":["fix"], "filter":{"open":true}, "help":"--literal", "pretty":"yes",
                })
            );
        }
    }

    #[test]
    fn bash_named_options_report_unknown_and_missing_fields() {
        for (args, expected) in [
            (
                &["--unknown"][..],
                "Unknown option --unknown. Valid options: --cursor, --exact, --filter, --help, --limit, --pretty, --query, --tags, --threshold",
            ),
            (&["--limit=1"][..], "Missing required option --query"),
            (
                &["--query", "--pretty"][..],
                "Option --query requires a value; use --query=VALUE for values starting with --",
            ),
        ] {
            let invocation = parse_mcp_args(
                &[&["call", "tracker", "find"], args].concat(),
                &mut io::empty(),
            )
            .unwrap();
            assert_eq!(
                invocation
                    .options
                    .arguments(Value::Null, &option_schema())
                    .unwrap_err(),
                expected
            );
        }
    }

    #[test]
    fn bash_help_and_search_parse_without_consuming_stdin() {
        for (command, argv, search) in [
            (
                ToolCommand::Mcp,
                &["call", "tracker", "find", "--help"][..],
                false,
            ),
            (
                ToolCommand::Pixy,
                &["mcp__tracker__find", "--help"][..],
                false,
            ),
            (ToolCommand::Mcp, &["search", "ISSUE"][..], true),
            (ToolCommand::Pixy, &["--search", "ISSUE"][..], true),
        ] {
            let mut stdin = b"untouched".as_slice();
            let argv = argv.iter().map(OsString::from).collect::<Vec<_>>();
            let invocation = command.parse_args(&argv, &mut stdin).unwrap();
            assert_eq!(stdin, b"untouched");
            if search {
                assert_eq!(invocation.tool, SEARCH);
                assert_eq!(invocation.args, "ISSUE");
            } else {
                assert!(invocation.options.help);
            }
        }
        let output = json!({"properties":{"structuredContent":{"type":"array"}}});
        let help = tool_help(
            "mcp call tracker find",
            "Find issues.",
            &option_schema(),
            Some(&output),
            true,
        )
        .unwrap();
        for expected in [
            "Usage: mcp call tracker find",
            "Find issues.",
            "--query (string, required) - Search text.",
            "--limit (integer, optional) - Maximum rows.",
            "Output:",
            "structuredContent when present (including null)",
            "\"type\": \"array\"",
        ] {
            assert!(help.contains(expected), "{help}");
        }
    }

    #[test]
    fn bash_help_shows_nested_fields_enum_values_and_only_printed_output() {
        let schema = json!({
            "type": "object",
            "properties": {
                "filter": {
                    "type": "object",
                    "properties": {
                        "team": {"type": "string", "enum": ["orchard", "loom"]},
                        "open": {"type": "boolean"},
                    },
                    "required": ["team"],
                },
                "mode": {"enum": ["a", "b"]},
            },
        });
        let envelope = json!({"type": "object", "properties": {"content": {"type": "array"}, "structuredContent": {}}});
        assert_eq!(printed_output_schema(Some(&envelope), true), None);
        assert_eq!(
            printed_output_schema(Some(&envelope), false),
            Some(&envelope)
        );
        let typed = json!({"properties": {"structuredContent": {"type": "array"}}});
        assert_eq!(
            printed_output_schema(Some(&typed), true),
            Some(&json!({"type": "array"}))
        );
        let help = tool_help(
            "mcp call tracker find",
            "Find issues.",
            &schema,
            printed_output_schema(Some(&envelope), true),
            true,
        )
        .unwrap();
        let lines = help.lines().collect::<Vec<_>>();
        let filter = lines
            .iter()
            .position(|line| *line == "  --filter (object, optional)")
            .unwrap();
        assert_eq!(
            lines[filter + 1..filter + 3],
            [
                "      .open (boolean, optional)",
                "      .team (orchard | loom, required)"
            ]
        );
        assert!(lines.contains(&"  --mode (a | b, optional)"), "{help}");
        assert!(!help.contains("\"content\""), "{help}");
    }
}
