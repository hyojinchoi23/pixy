use std::io::{self, Write};

use indexmap::IndexMap;
use pixy_ai::types::ThinkingLevel;

use pixy_identity::{
    CLI_UPDATE_COMMAND, CLI_UPDATE_SELF_DESCRIPTION, CLI_UPDATE_SELF_DESCRIPTION_LOWERCASE,
    CLI_UPDATE_TARGETS_USAGE, ENV_OFFLINE, ENV_SELF_UPDATE_COMMAND, EnvKey,
    product_env::current_env_name,
};

use crate::{
    config::AppConfig,
    core::{settings_manager::get_tool_list_error, settings_schema::TuiMode},
    utils::text::trim_js,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Text,
    Json,
    Rpc,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlagValue {
    Boolean(bool),
    String(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListModels {
    All,
    Search(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Option<Vec<String>>,
    pub thinking: Option<ThinkingLevel>,
    pub continue_session: bool,
    pub resume: bool,
    pub help: bool,
    pub version: bool,
    pub mode: Option<Mode>,
    pub name: Option<String>,
    pub no_session: bool,
    pub session: Option<String>,
    pub session_id: Option<String>,
    pub fork: Option<String>,
    pub session_dir: Option<String>,
    pub models: Option<Vec<String>>,
    pub tools: Option<Vec<String>>,
    pub exclude_tools: Option<Vec<String>>,
    pub no_tools: bool,
    pub no_builtin_tools: bool,
    pub extensions: Option<Vec<String>>,
    pub no_extensions: bool,
    pub no_mcp: bool,
    pub print: bool,
    pub export_session: Option<String>,
    pub no_skills: bool,
    pub skills: Option<Vec<String>>,
    pub prompt_templates: Option<Vec<String>>,
    pub no_prompt_templates: bool,
    pub themes: Option<Vec<String>>,
    pub use_theme: Option<String>,
    pub no_themes: bool,
    pub no_context_files: bool,
    pub list_models: Option<ListModels>,
    pub offline: bool,
    pub tui_mode: Option<TuiMode>,
    pub verbose: bool,
    pub project_trust_override: Option<bool>,
    pub messages: Vec<String>,
    pub file_args: Vec<String>,
    pub unknown_flags: IndexMap<String, FlagValue>,
    pub resume_flags: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}

const THINKING_LEVELS: [(&str, ThinkingLevel); 7] = [
    ("off", ThinkingLevel::Off),
    ("minimal", ThinkingLevel::Minimal),
    ("low", ThinkingLevel::Low),
    ("medium", ThinkingLevel::Medium),
    ("high", ThinkingLevel::High),
    ("xhigh", ThinkingLevel::Xhigh),
    ("max", ThinkingLevel::Max),
];

fn parse_thinking_level(level: &str) -> Option<ThinkingLevel> {
    THINKING_LEVELS
        .iter()
        .find_map(|(name, value)| (*name == level).then_some(*value))
}

pub fn is_valid_thinking_level(level: &str) -> bool {
    parse_thinking_level(level).is_some()
}

pub fn normalize_session_name(value: &str) -> Option<&str> {
    let name = trim_js(value);
    (!name.is_empty()).then_some(name)
}

const RESUME_FLAGS: &[&str] = &[
    "--tools",
    "-t",
    "--exclude-tools",
    "-xt",
    "--no-tools",
    "-nt",
    "--no-builtin-tools",
    "-nbt",
    "--extension",
    "-e",
    "--no-extensions",
    "-ne",
    "--no-mcp",
    "--skill",
    "--no-skills",
    "-ns",
    "--prompt-template",
    "--no-prompt-templates",
    "-np",
    "--theme",
    "--no-themes",
    "--no-context-files",
    "-nc",
    "--system-prompt",
    "--append-system-prompt",
    "--approve",
    "-a",
    "--no-approve",
    "-na",
    "--models",
];

fn split_list(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(trim_js)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Args {
    fn diagnostic(&mut self, kind: DiagnosticKind, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            kind,
            message: message.into(),
        });
    }

    fn positional(&mut self, arg: &str) {
        if let Some(path) = arg.strip_prefix('@') {
            self.file_args.push(path.to_owned());
        } else {
            self.messages.push(arg.to_owned());
        }
    }

    fn set_mode(&mut self, mode: Option<&str>) {
        let mode = match mode {
            Some("text") => Mode::Text,
            Some("json") => Mode::Json,
            Some("rpc") => Mode::Rpc,
            Some(mode) => {
                self.diagnostic(
                    DiagnosticKind::Error,
                    format!("Invalid mode \"{mode}\". Valid values: text, json, rpc"),
                );
                return;
            }
            None => {
                self.diagnostic(DiagnosticKind::Error, "--mode requires text, json, or rpc");
                return;
            }
        };
        self.mode = Some(mode);
    }

    fn set_tui_mode(&mut self, mode: Option<&str>) {
        match mode {
            Some(mode) => {
                if let Some(mode) = TuiMode::parse(mode) {
                    self.tui_mode = Some(mode);
                } else {
                    self.diagnostic(
                        DiagnosticKind::Error,
                        format!("Invalid TUI mode \"{mode}\". Valid values: regular, fullscreen"),
                    );
                }
            }
            None => self.diagnostic(
                DiagnosticKind::Error,
                "--tui-mode requires regular or fullscreen",
            ),
        }
    }
}

pub fn parse_args(args: &[impl AsRef<str>]) -> Args {
    let mut parsed = Args::default();
    let mut i = 0;
    while i < args.len() {
        let start = i;
        let arg = args[i].as_ref();
        i += 1;
        let next = args.get(i).map(AsRef::as_ref);
        let mut take = |value: Option<&str>| {
            i += usize::from(value.is_some());
            value.map(str::to_owned)
        };
        let value = next.filter(|value| !value.starts_with('-'));
        let search = value.filter(|value| !value.starts_with('@'));
        match arg {
            "--" => {
                for arg in &args[i..] {
                    parsed.positional(arg.as_ref());
                }
                break;
            }
            "--help" | "-h" => parsed.help = true,
            "--version" | "-v" => parsed.version = true,
            "--mode" => parsed.set_mode(take(value).as_deref()),
            "--continue" | "-c" => parsed.continue_session = true,
            "--resume" | "-r" => parsed.resume = true,
            "--provider" if next.is_some() => parsed.provider = take(next),
            "--model" if next.is_some() => parsed.model = take(next),
            "--api-key" if next.is_some() => parsed.api_key = take(next),
            "--system-prompt" if next.is_some() => parsed.system_prompt = take(next),
            "--append-system-prompt" if next.is_some() => parsed
                .append_system_prompt
                .get_or_insert_default()
                .extend(take(next)),
            "--name" | "-n" => {
                if let Some(name) = take(next) {
                    parsed.name = Some(name);
                } else {
                    parsed.diagnostic(DiagnosticKind::Error, "--name requires a value");
                }
            }
            "--no-session" => parsed.no_session = true,
            "--session" if next.is_some() => parsed.session = take(next),
            "--session-id" if next.is_some() => parsed.session_id = take(next),
            "--fork" if next.is_some() => parsed.fork = take(next),
            "--session-dir" if next.is_some() => parsed.session_dir = take(next),
            "--models" if next.is_some() => parsed.models = take(next).as_deref().map(split_list),
            "--no-tools" | "-nt" => parsed.no_tools = true,
            "--no-builtin-tools" | "-nbt" => parsed.no_builtin_tools = true,
            "--tools" | "-t" if next.is_some() => {
                if let Some(tools) = take(next).as_deref().map(split_list) {
                    if let Some(error) = get_tool_list_error(&tools) {
                        parsed.diagnostic(DiagnosticKind::Error, format!("{arg}: {error}"));
                    } else {
                        parsed.tools = Some(tools);
                    }
                }
            }
            "--exclude-tools" | "-xt" if next.is_some() => {
                parsed.exclude_tools = take(next).as_deref().map(split_list)
            }
            "--thinking" if next.is_some() => {
                if let Some(level) = take(next) {
                    if let Some(level) = parse_thinking_level(&level) {
                        parsed.thinking = Some(level);
                    } else {
                        let names = THINKING_LEVELS.map(|(name, _)| name).join(", ");
                        parsed.diagnostic(
                            DiagnosticKind::Warning,
                            format!("Invalid thinking level \"{level}\". Valid values: {names}"),
                        );
                    }
                }
            }
            "--print" | "-p" => {
                parsed.print = true;
                parsed.messages.extend(take(next.filter(|next| {
                    !next.starts_with('@') && (!next.starts_with('-') || next.starts_with("---"))
                })));
            }
            "--export" if next.is_some() => parsed.export_session = take(next),
            "--extension" | "-e" if next.is_some() => {
                parsed.extensions.get_or_insert_default().extend(take(next))
            }
            "--no-extensions" | "-ne" => parsed.no_extensions = true,
            "--no-mcp" => parsed.no_mcp = true,
            "--skill" if next.is_some() => parsed.skills.get_or_insert_default().extend(take(next)),
            "--prompt-template" if next.is_some() => parsed
                .prompt_templates
                .get_or_insert_default()
                .extend(take(next)),
            "--theme" if next.is_some() => parsed.themes.get_or_insert_default().extend(take(next)),
            "--use-theme" => {
                if let Some(theme) = take(value) {
                    parsed.use_theme = Some(theme);
                } else {
                    parsed.diagnostic(DiagnosticKind::Error, "--use-theme requires a theme name");
                }
            }
            "--no-skills" | "-ns" => parsed.no_skills = true,
            "--no-prompt-templates" | "-np" => parsed.no_prompt_templates = true,
            "--no-themes" => parsed.no_themes = true,
            "--no-context-files" | "-nc" => parsed.no_context_files = true,
            "--list-models" => {
                parsed.list_models = Some(take(search).map_or(ListModels::All, ListModels::Search))
            }
            "--tui-mode" => parsed.set_tui_mode(take(value).as_deref()),
            "--verbose" => parsed.verbose = true,
            "--approve" | "-a" => parsed.project_trust_override = Some(true),
            "--no-approve" | "-na" => parsed.project_trust_override = Some(false),
            "--offline" => parsed.offline = true,
            arg if arg.starts_with("--") => {
                let flag = &arg[2..];
                let (name, value) = flag.split_once('=').map_or_else(
                    || {
                        (
                            flag,
                            take(search).map_or(FlagValue::Boolean(true), FlagValue::String),
                        )
                    },
                    |(name, value)| (name, FlagValue::String(value.to_owned())),
                );
                parsed.unknown_flags.insert(name.to_owned(), value);
            }
            arg if arg.starts_with('-') => {
                parsed.diagnostic(DiagnosticKind::Error, format!("Unknown option: {arg}"))
            }
            arg => parsed.positional(arg),
        }
        if RESUME_FLAGS.contains(&arg) {
            parsed
                .resume_flags
                .extend(args[start..i].iter().map(|arg| arg.as_ref().to_owned()));
        }
    }
    parsed
}

pub struct ExtensionFlag<'a> {
    pub name: &'a str,
    pub takes_value: bool,
    pub description: Option<&'a str>,
    pub extension_path: &'a str,
}

pub fn print_help(
    mut output: impl Write,
    config: &AppConfig,
    extension_flags: &[ExtensionFlag<'_>],
) -> io::Result<()> {
    use std::fmt::Write as _;

    let app_name = config.app_name();
    let config_dir = config.config_dir_name();
    let env_agent_dir = config.env_agent_dir();
    let env_session_dir = config.env_session_dir();
    let mut extension_flags_text = String::new();
    if !extension_flags.is_empty() {
        extension_flags_text.push_str("\nExtension CLI Flags:\n");
        for flag in extension_flags {
            let value = if flag.takes_value { " <value>" } else { "" };
            let label = format!("  --{}{value}", flag.name);
            let fallback;
            let description = if let Some(description) = flag.description {
                description
            } else {
                fallback = format!("Registered by {}", flag.extension_path);
                &fallback
            };
            // INFALLIBLE: Formatting into a String cannot fail.
            writeln!(extension_flags_text, "{label:<30}{description}").expect("write to String");
        }
    }
    writeln!(
        output,
        concat!(
            "{app_name} - AI coding assistant with read, bash, edit, write tools\n",
            "\n",
            "Usage:\n",
            "  {app_name} [options] [--] [@files...] [messages...]\n",
            "\n",
            "Commands:\n",
            "  {app_name} install <source> [-l]     Install extension source and add to settings\n",
            "  {app_name} remove <source> [-l]      Remove extension source from settings\n",
            "  {app_name} uninstall <source> [-l]   Alias for remove\n",
            "  {app_name} update {update_targets}   {update_self}, extensions, or model catalogs\n",
            "  {app_name} list                      List installed extensions from settings\n",
            "  {app_name} config [-l]               Open TUI to enable/disable package resources (Tab switches scope)\n",
            "  {app_name} auth <command>            Log in or out, print credentials, or check provider readiness\n",
            "  {app_name} mcp <command>             Manage MCP servers\n",
            "  {app_name} <command> --help          Show help for install/remove/uninstall/update/list/config/auth/mcp\n",
            "\n",
            "Options:\n",
            "  --provider <name>              Provider to search for --model (requires --model)\n",
            "  --model <pattern>              Model pattern or ID (supports \"provider/id\" and optional \":<thinking>\")\n",
            "  --api-key <key>                API key (defaults to env vars)\n",
            "  --system-prompt <text>         System prompt (default: coding assistant prompt)\n",
            "  --append-system-prompt <text>  Append text or file contents to the system prompt (can be used multiple times)\n",
            "  --mode <mode>                  Output mode: text (default), json, or rpc\n",
            "  --print, -p                    Non-interactive mode: process prompt and exit\n",
            "  --continue, -c                 Continue the most recent session for the current directory\n",
            "  --resume, -r                   Pick a session to resume\n",
            "  --session <path|id>            Open a session by file path or full/partial ID\n",
            "  --session-id <id>              Use the current directory's existing session with the ID, creating it otherwise\n",
            "  --fork <path|id>               Fork a session by file path or full/partial ID into the current directory\n",
            "  --session-dir <dir>            Directory for session storage and lookup (overrides {env_session_dir} and the sessionDir setting)\n",
            "  --agent-dir <dir>              Config directory for settings, auth, and resources (overrides {env_agent_dir})\n",
            "  --no-session                   Don't save session (ephemeral)\n",
            "  --name, -n <name>              Set session display name\n",
            "  --models <patterns>            Comma-separated model patterns for Ctrl+P cycling\n",
            "                                 Supports globs (anthropic/*, *sonnet*) and fuzzy matching\n",
            "  --no-tools, -nt                Disable all tools by default (built-in and extension)\n",
            "  --no-builtin-tools, -nbt       Disable built-in tools by default but keep extension/custom tools enabled\n",
            "  --tools, -t <tools>            Comma-separated allowlist of tool names or patterns (*) to enable\n",
            "                                 Keeps MCP tools unless an entry starts with mcp__\n",
            "                                 Only +name/-name entries add to or remove from the defaults\n",
            "  --exclude-tools, -xt <tools>   Comma-separated denylist of tool names or patterns (*) to disable\n",
            "                                 Applies to all tools, MCP tools included\n",
            "  --thinking <level>             Set thinking level: off, minimal, low, medium, high, xhigh, max\n",
            "  --extension, -e <path>         Load an extension file or builtin:<name> (can be used multiple times)\n",
            "  --no-extensions, -ne           Disable extension discovery and built-in extensions (explicit -e paths still work)\n",
            "  --no-mcp                       Disable built-in MCP support: no servers connect and no MCP tools\n",
            "  --skill <path>                 Load a skill file or directory (can be used multiple times)\n",
            "  --no-skills, -ns               Disable skills discovery and loading\n",
            "  --prompt-template <path>       Load a prompt template file or directory (can be used multiple times)\n",
            "  --no-prompt-templates, -np     Disable prompt template discovery and loading\n",
            "  --theme <path>                 Load a theme file or directory (can be used multiple times)\n",
            "  --use-theme <name[/name]>      Set the initial interactive theme for this run\n",
            "  --no-themes                    Disable theme discovery and loading\n",
            "  --no-context-files, -nc        Disable AGENTS.md and CLAUDE.md discovery and loading\n",
            "  --export <file> [output]       Export session file to HTML and exit\n",
            "  --list-models [search]         List available models (with optional fuzzy search)\n",
            "  --verbose                      Force verbose startup (overrides quietStartup setting)\n",
            "  --tui-mode <mode>              TUI mode: fullscreen (default) or regular\n",
            "  --approve, -a                  Trust project-local files for this run\n",
            "  --no-approve, -na              Ignore project-local files for this run\n",
            "  --offline                      Disable startup network operations (same as {env_offline}=1)\n",
            "  --                             End option parsing; treat remaining arguments as messages/files\n",
            "  --help, -h                     Show this help\n",
            "  --version, -v                  Show version number\n",
            "\n",
            "Extensions can register additional flags (e.g., --plan from plan-mode extension).{extension_flags_text}\n",
            "\n",
            "Examples:\n",
            "  # Print a provider API key for an external client\n",
            "  {app_name} auth print-api-key --provider openai\n",
            "\n",
            "  # Print an OAuth bearer token for an external client (refreshes if expired)\n",
            "  {app_name} auth print-bearer-token --provider openai-codex\n",
            "\n",
            "  # Interactive mode\n",
            "  {app_name}\n",
            "\n",
            "  # Interactive mode with initial prompt\n",
            "  {app_name} \"List all .ts files in src/\"\n",
            "\n",
            "  # Include files in initial message\n",
            "  {app_name} @prompt.md @image.png \"What color is the sky?\"\n",
            "\n",
            "  # Non-interactive mode (process and exit)\n",
            "  {app_name} -p \"List all .ts files in src/\"\n",
            "\n",
            "  # Prompt beginning with a dash\n",
            "  {app_name} -p -- \"- Summarize these points\"\n",
            "\n",
            "  # Multiple messages (interactive)\n",
            "  {app_name} \"Read package.json\" \"What dependencies do we have?\"\n",
            "\n",
            "  # Continue previous session\n",
            "  {app_name} --continue \"What did we discuss?\"\n",
            "\n",
            "  # Start a named session\n",
            "  {app_name} --name \"Refactor auth module\"\n",
            "\n",
            "  # Use different model\n",
            "  {app_name} --provider openai --model gpt-4o-mini \"Help me refactor this code\"\n",
            "\n",
            "  # Use model with provider prefix (no --provider needed)\n",
            "  {app_name} --model openai/gpt-4o \"Help me refactor this code\"\n",
            "\n",
            "  # Use model with thinking level shorthand\n",
            "  {app_name} --model sonnet:high \"Solve this complex problem\"\n",
            "\n",
            "  # Limit model cycling to specific models\n",
            "  {app_name} --models claude-sonnet,claude-haiku,gpt-4o\n",
            "\n",
            "  # Limit to a specific provider with glob pattern\n",
            "  {app_name} --models \"github-copilot/*\"\n",
            "\n",
            "  # Cycle models with fixed thinking levels\n",
            "  {app_name} --models sonnet:high,haiku:low\n",
            "\n",
            "  # Start with a specific thinking level\n",
            "  {app_name} --thinking high \"Solve this complex problem\"\n",
            "\n",
            "  # Read-only mode (no file modifications possible)\n",
            "  {app_name} --tools read,grep,find,ls -p \"Review the code in src/\"\n",
            "\n",
            "  # Add codemode to the default tools\n",
            "  {app_name} --tools +codemode\n",
            "\n",
            "  # Codemode with only the tools of one MCP server\n",
            "  {app_name} --tools read,bash,codemode,'mcp__radius__*'\n",
            "\n",
            "  # Disable one tool while keeping the rest available\n",
            "  {app_name} --exclude-tools ask_question\n",
            "\n",
            "  # Export a session file to HTML\n",
            "  {app_name} --export ~/{config_dir}/agent/sessions/--path--/session.jsonl\n",
            "  {app_name} --export session.jsonl output.html\n",
            "\n",
            "Environment Variables:\n",
            "  ANTHROPIC_AUTH_TOKEN             - Anthropic bearer auth token\n",
            "  ANTHROPIC_API_KEY                - Anthropic Claude API key\n",
            "  ANTHROPIC_OAUTH_TOKEN            - Anthropic OAuth token (alternative to API key)\n",
            "  ANT_LING_API_KEY                 - Ant Ling API key\n",
            "  OPENAI_API_KEY                   - OpenAI GPT API key\n",
            "  AZURE_OPENAI_API_KEY             - Azure OpenAI API key\n",
            "  AZURE_OPENAI_BASE_URL            - Azure OpenAI/Cognitive Services base URL (e.g. https://{{resource}}.openai.azure.com)\n",
            "  AZURE_OPENAI_RESOURCE_NAME       - Azure OpenAI resource name (alternative to base URL)\n",
            "  AZURE_OPENAI_API_VERSION         - Azure OpenAI API version (default: v1)\n",
            "  AZURE_OPENAI_DEPLOYMENT_NAME_MAP - Azure OpenAI model=deployment map (comma-separated)\n",
            "  DEEPSEEK_API_KEY                 - DeepSeek API key\n",
            "  NVIDIA_API_KEY                   - NVIDIA NIM API key\n",
            "  GEMINI_API_KEY                   - Google Gemini API key\n",
            "  GROQ_API_KEY                     - Groq API key\n",
            "  CEREBRAS_API_KEY                 - Cerebras API key\n",
            "  XAI_API_KEY                      - xAI Grok API key\n",
            "  FIREWORKS_API_KEY                - Fireworks API key\n",
            "  TOGETHER_API_KEY                 - Together AI API key\n",
            "  BASETEN_API_KEY                  - Baseten API key\n",
            "  OPENROUTER_API_KEY               - OpenRouter API key\n",
            "  AI_GATEWAY_API_KEY               - Vercel AI Gateway API key\n",
            "  ZAI_API_KEY                      - ZAI Coding Plan API key (Global)\n",
            "  ZAI_CODING_CN_API_KEY            - ZAI Coding Plan API key (China)\n",
            "  MISTRAL_API_KEY                  - Mistral API key\n",
            "  MINIMAX_API_KEY                  - MiniMax API key\n",
            "  MOONSHOT_API_KEY                 - Moonshot AI API key\n",
            "  OPENCODE_API_KEY                 - OpenCode Zen/OpenCode Go API key\n",
            "  KIMI_API_KEY                     - Kimi For Coding API key\n",
            "  META_API_KEY                     - Meta Model API key\n",
            "  CLOUDFLARE_API_KEY               - Cloudflare API token (Workers AI and AI Gateway)\n",
            "  CLOUDFLARE_ACCOUNT_ID            - Cloudflare account id (required for both)\n",
            "  CLOUDFLARE_GATEWAY_ID            - Cloudflare AI Gateway slug (required for AI Gateway)\n",
            "  QWEN_TOKEN_PLAN_TEAM_API_KEY     - Qwen Token Plan Team API key (international region)\n",
            "  QWEN_TOKEN_PLAN_TEAM_CN_API_KEY  - Qwen Token Plan Team API key (China region)\n",
            "  QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY - Qwen Token Plan Individual API key (international region)\n",
            "  QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY - Qwen Token Plan Individual API key (China region)\n",
            "  XIAOMI_API_KEY                   - Xiaomi MiMo API key (api.xiaomimimo.com billing)\n",
            "  XIAOMI_TOKEN_PLAN_CN_API_KEY     - Xiaomi MiMo Token Plan API key (China region)\n",
            "  XIAOMI_TOKEN_PLAN_AMS_API_KEY    - Xiaomi MiMo Token Plan API key (Amsterdam region)\n",
            "  XIAOMI_TOKEN_PLAN_SGP_API_KEY    - Xiaomi MiMo Token Plan API key (Singapore region)\n",
            "  AWS_PROFILE                      - AWS profile for Amazon Bedrock\n",
            "  AWS_ACCESS_KEY_ID                - AWS access key for Amazon Bedrock\n",
            "  AWS_SECRET_ACCESS_KEY            - AWS secret key for Amazon Bedrock\n",
            "  AWS_BEARER_TOKEN_BEDROCK         - Bedrock API key (bearer token)\n",
            "  AWS_REGION                       - AWS region for Amazon Bedrock (e.g., us-east-1)\n",
            "  {env_agent_dir:<32} - Config directory (default: ~/{config_dir}/agent, overridden by --agent-dir)\n",
            "  {env_session_dir:<32} - Session storage directory (overridden by --session-dir)\n",
            "  {env_package_dir}                   - Override package directory (for Nix/Guix store paths)\n",
            "  {env_offline}                       - Disable startup network operations when set to 1/true/yes\n",
            "  {env_self_update}           - Command {update_command} runs to {update_self_lowercase} ({{packageName}}, {{version}}, {{installSpec}})\n",
            "  PI_SHARE_VIEWER_URL              - Base URL for /share command (default: https://pi.dev/session/)\n",
            "\n",
            "Built-in Tool Names:\n",
            "  read       - Read file contents\n",
            "  bash       - Execute bash commands\n",
            "  powershell - Execute PowerShell commands on Windows\n",
            "  edit       - Edit files with find/replace\n",
            "  write      - Write files (creates/overwrites)\n",
            "  grep       - Search file contents (read-only, off by default)\n",
            "  find       - Find files by glob pattern (read-only, off by default)\n",
            "  ls         - List directory contents (read-only, off by default)\n",
        ),
        app_name = app_name,
        config_dir = config_dir,
        env_agent_dir = env_agent_dir,
        env_session_dir = env_session_dir,
        env_package_dir = current_env_name(EnvKey::PackageDir),
        env_offline = ENV_OFFLINE,
        env_self_update = ENV_SELF_UPDATE_COMMAND,
        update_targets = CLI_UPDATE_TARGETS_USAGE,
        update_self = CLI_UPDATE_SELF_DESCRIPTION,
        update_command = CLI_UPDATE_COMMAND,
        update_self_lowercase = CLI_UPDATE_SELF_DESCRIPTION_LOWERCASE,
        extension_flags_text = extension_flags_text
    )
}
