pub mod product_env;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const APP_EXECUTABLE: &str = "pixy";
pub const APP_FALLBACK_EXECUTABLE: &str = "pixy";
pub const APP_DISPLAY_NAME: &str = "Pixy";
pub const APP_FALLBACK_DISPLAY_NAME: &str = "Pixy";
pub const APP_ENVIRONMENT_PREFIX: &str = "PIXY";
pub const APP_CONFIG_DIR: &str = ".pixy";
pub const APP_FALLBACK_CONFIG_DIR: &str = ".pixy";
pub const APP_BIN_KEY: &str = "pixy";
pub const APP_PACKAGE_NAME: &str = "pixy";
pub const APP_REPOSITORY_URL: &str = "git+https://github.com/hyojinchoi23/pixy.git";
pub const APP_PACKAGE_CONFIG: &str = "pixyConfig";
pub const CLI_UPDATE_SELF_TARGET: &str = "pixy";
pub const ENV_OFFLINE: &str = "PIXY_OFFLINE";
pub const ENV_PACKAGE_DIR: &str = "PIXY_PACKAGE_DIR";
pub const ENV_SELF_UPDATE_COMMAND: &str = "PIXY_SELF_UPDATE_COMMAND";
pub const ENV_STARTUP_BENCHMARK: &str = "PIXY_STARTUP_BENCHMARK";
pub const ENV_TIMING: &str = "PIXY_TIMING";
pub const ENV_EXPERIMENTAL: &str = "PIXY_EXPERIMENTAL";
pub const ENV_CODING_AGENT: &str = "PIXY_CODING_AGENT";
pub const ENV_AI_AGENT: &str = "AI_AGENT";
pub const ENV_CODING_AGENT_DIR: &str = "PIXY_CODING_AGENT_DIR";
pub const ENV_CODING_AGENT_SESSION_DIR: &str = "PIXY_CODING_AGENT_SESSION_DIR";
pub const ENV_SESSION_ID: &str = "PIXY_SESSION_ID";
pub const ENV_SESSION_FILE: &str = "PIXY_SESSION_FILE";
pub const ENV_PROVIDER: &str = "PIXY_PROVIDER";
pub const ENV_MODEL: &str = "PIXY_MODEL";
pub const ENV_REASONING_LEVEL: &str = "PIXY_REASONING_LEVEL";
pub const ENV_BASH_COMMAND: &str = "PIXY_BASH_COMMAND";
pub const ENV_CACHE_RETENTION: &str = "PIXY_CACHE_RETENTION";
pub const ENV_OAUTH_CALLBACK_HOST: &str = "PIXY_OAUTH_CALLBACK_HOST";
pub const ENV_CODEMODE_MAX_WORKERS: &str = "PIXY_CODEMODE_MAX_WORKERS";
pub const ENV_CLEAR_ON_SHRINK: &str = "PIXY_CLEAR_ON_SHRINK";
pub const ENV_HARDWARE_CURSOR: &str = "PIXY_HARDWARE_CURSOR";
pub const ENV_CLIPBOARD_OSC52: &str = "PIXY_CLIPBOARD_OSC52";
pub const ENV_PROGRAM_STATUS: &str = "PIXY_PROGRAM_STATUS";
pub const ENV_TUI_ESC_TIMEOUT: &str = "PIXY_TUI_ESC_TIMEOUT";
pub const ENV_TUI_WRITE_LOG: &str = "PIXY_TUI_WRITE_LOG";
pub const ENV_HYPERLINKS: &str = "PIXY_HYPERLINKS";
pub const ENV_IMAGE_PROTOCOL: &str = "PIXY_IMAGE_PROTOCOL";
pub const ENV_TRUE_COLOR: &str = "PIXY_TRUE_COLOR";
pub const ENV_TUI_DEBUG: &str = "PIXY_TUI_DEBUG";
pub const ENV_TUI_DEBUG_REDRAW: &str = "PIXY_TUI_DEBUG_REDRAW";
pub const ENV_SHELL_TEST_VALUE: &str = "TEST_VALUE";
pub const CLI_AI_AGENT_VALUE: &str = "pixy";
pub const CLI_CODING_AGENT_VALUE: &str = "true";
pub const PROVIDER_USER_AGENT_SHORT: &str = "pixy";
pub const PROVIDER_USER_AGENT_VERSION_PREFIX: &str = "pixy/";
pub const PROVIDER_ATTRIBUTION_NAME: &str = "pixy";
pub const PROVIDER_ATTRIBUTION_DISPLAY_NAME: &str = "Pixy";
pub const PROVIDER_ATTRIBUTION_CATEGORY: &str = "cli-agent";
pub const PROVIDER_DEFAULT_ORIGINATOR: &str = "pixy";
pub const PROVIDER_ATTRIBUTION_URL: &str = "https://github.com/hyojinchoi23/pixy";
pub const CATALOG_BASE_URL: &str = "https://pi.dev";
pub const OAUTH_CODEX_ORIGINATOR: &str = "pixy";
pub const OAUTH_CHAT_GPT_AGENT_NAME_HINT: &str = "Pixy";
pub const PROVIDER_USER_AGENT_MODULE: &str = "product_user_agent";
pub const PROVIDER_USER_AGENT_FUNCTION: &str = "product_user_agent";
pub const PROVIDER_AI_VERSION_CONSTANT: &str = "PIXY_AI_VERSION";
pub const PROVIDER_ATTRIBUTION_NAME_CONSTANT: &str = "PRODUCT_ATTRIBUTION_NAME";
pub const PROVIDER_ATTRIBUTION_URL_CONSTANT: &str = "PRODUCT_ATTRIBUTION_URL";
pub const PROVIDER_ATTRIBUTION_CATEGORY_CONSTANT: &str = "PRODUCT_ATTRIBUTION_CATEGORY";
pub const MCP_CLIENT_NAME: &str = "pixy";
pub const MCP_OAUTH_SETTINGS_FUNCTION: &str = "app_mcp_oauth_settings";
pub const MCP_OAUTH_PROVIDER_FUNCTION: &str = "create_app_mcp_auth_provider";
pub const PROVIDER_TOOL_LOAD_CALL_ID_PREFIX: &str = "pixy_tool_load_";
pub const PROVIDER_DEFERRED_TOOL_PLACEHOLDER: &str = "__pixy_deferred_placeholder__";
pub const CLI_UPDATE_TARGETS_USAGE: &str = "[source|self|pixy]";
pub const CLI_UPDATE_SELF_DESCRIPTION: &str = "Update pixy";
pub const CLI_UPDATE_SELF_DESCRIPTION_LOWERCASE: &str = "update pixy itself";
pub const CLI_UPDATE_COMMAND: &str = "pixy update";
pub const CLI_AUTH_COMMAND: &str = "pixy auth";
pub const CLI_AI_USAGE_COMMAND: &str = "pixy-ai";
pub const CLI_CONFIG_COMMAND: &str = "pixy config";
pub const CLI_BUG_REPORT_AUDIENCE: &str = "Pixy developers";
pub const PROMPT_HARNESS: &str = "inside Pixy";
pub const PROMPT_DOCUMENTATION_TITLE: &str = "Bundled upstream documentation";
pub const PROMPT_DOCUMENTATION_READING: &str = "reading the bundled upstream docs";
pub const PROMPT_SESSION_ENVIRONMENT: &str =
    "You can inspect PIXY_* environment variables for current model and session details.";
pub const OAUTH_CHAT_GPT_CALLBACK_CONFLICT: &str = "another Pixy session";
pub const SHELL_COMMAND_ERROR_PREFIX: &str = "pixy:";
pub const CLI_AUTH_CREDENTIALS_PATH: &str = "~/.pixy/agent/auth.json";
pub const MCP_CONFIG_PATH: &str = ".pixy/mcp.json";
pub const ENV_PRODUCT_KEY_PATTERN: &str = "PIXY_*";
pub const TEMP_BASH_PREFIX: &str = "pixy-bash";
pub const TEMP_POWERSHELL_PREFIX: &str = "pixy-powershell";
pub const TEMP_OUTPUT_PREFIX: &str = "pixy-output";
pub const TEMP_MCP_PREFIX: &str = "pixy-mcp";
pub const TEMP_CODEMODE_PREFIX: &str = "pixy-codemode";
pub const TEMP_WSL_CLIPBOARD_PREFIX: &str = "pixy-wsl-clip";
pub const WINDOWS_NATIVE_QUARANTINE_DIR: &str = ".pixy-native-quarantine";
pub const EXTENSION_AI_API_FILE: &str = "ai_api.js";
pub const EXTENSION_CODING_AGENT_API_FILE: &str = "coding_agent_api.js";
pub const TUI_DEBUG_LOG: &str = "pixy-tui-debug.log";
pub const TUI_CRASH_LOG: &str = "pixy-tui-crash.log";
pub const TUI_CURSOR_MARKER: &str = "\u{1b}_pixy:c\u{7}";
pub const TUI_FAKE_CURSOR_START: &str = "\u{1b}_pixy:fc\u{7}";
pub const TUI_FAKE_CURSOR_END: &str = "\u{1b}_pixy:/fc\u{7}";
pub const EXTENSION_PACKAGE_MANIFEST: &str = "pixy";
pub const EXTENSION_MANIFEST_TYPE: &str = "PixyManifest";
pub const EXTENSION_MANIFEST_READER: &str = "read_pixy_manifest";
pub const EXTENSION_MANIFEST_MODULE: &str = "pixy_manifest";
pub const EXTENSION_AGENT_CORE_MODULE: &str = "pixy-agent-core";
pub const EXTENSION_AI_MODULE: &str = "pixy-ai";
pub const EXTENSION_CODING_AGENT_MODULE: &str = "pixy-coding-agent";
pub const EXTENSION_TUI_MODULE: &str = "pixy-tui";
pub const DISTRIBUTION_MODULE_PREFIX: &str = "pixy-";
pub const DISTRIBUTION_LEGACY_MODULE_PREFIX: &str = "pixy-";
pub const EXTENSION_FACTORY_PARAMETER: &str = "pixy";
pub const EXTENSION_NATIVE_API_FIELD: &str = "extension_api";
pub const EXTENSION_NATIVE_COMMAND_API: &str = "command_extension_api";
pub const EXTENSION_BRIDGE_FUNCTION: &str = "extension_call";
pub const EXTENSION_AI_API_SOURCE: &str = "AI_API_SOURCE";
pub const EXTENSION_CODING_AGENT_API_SOURCE: &str = "CODING_AGENT_API_SOURCE";
pub const EXTENSION_VIRTUAL_MODEL_API: &str = "pixy-virtual";
pub const EXTENSION_ON_USAGE: &str = "pixy.on";
pub const EXTENSION_REGISTER_COMMAND_USAGE: &str = "pixy.registerCommand";
pub const EXTENSION_FS_USAGE: &str = "pixy.fs";
pub const EXTENSION_HTTP_USAGE: &str = "pixy.http";
pub const EXTENSION_BRIDGE_PREFIX: &str = "extension.";
pub const EXTENSION_BRIDGE_FS_PREFIX: &str = "extension.fs.";
pub const EXTENSION_BRIDGE_APPEND_ENTRY: &str = "extension.appendEntry";
pub const EXTENSION_BRIDGE_APPEND_USAGE: &str = "extension.appendUsage";
pub const EXTENSION_BRIDGE_EVENTS_EMIT: &str = "extension.events.emit";
pub const EXTENSION_BRIDGE_EVENTS_ON: &str = "extension.events.on";
pub const EXTENSION_BRIDGE_EXEC: &str = "extension.exec";
pub const EXTENSION_BRIDGE_FS_EXISTS: &str = "extension.fs.exists";
pub const EXTENSION_BRIDGE_FS_MKDIR: &str = "extension.fs.mkdir";
pub const EXTENSION_BRIDGE_FS_READ_FILE: &str = "extension.fs.readFile";
pub const EXTENSION_BRIDGE_FS_READDIR: &str = "extension.fs.readdir";
pub const EXTENSION_BRIDGE_FS_RM: &str = "extension.fs.rm";
pub const EXTENSION_BRIDGE_FS_STAT: &str = "extension.fs.stat";
pub const EXTENSION_BRIDGE_FS_WRITE_FILE: &str = "extension.fs.writeFile";
pub const EXTENSION_BRIDGE_GET_ACTIVE_TOOLS: &str = "extension.getActiveTools";
pub const EXTENSION_BRIDGE_GET_ALL_TOOLS: &str = "extension.getAllTools";
pub const EXTENSION_BRIDGE_GET_COMMANDS: &str = "extension.getCommands";
pub const EXTENSION_BRIDGE_GET_FLAG: &str = "extension.getFlag";
pub const EXTENSION_BRIDGE_GET_MCP_SERVERS: &str = "extension.getMcpServers";
pub const EXTENSION_BRIDGE_GET_SESSION_NAME: &str = "extension.getSessionName";
pub const EXTENSION_BRIDGE_GET_SETTINGS: &str = "extension.getSettings";
pub const EXTENSION_BRIDGE_GET_THINKING_LEVEL: &str = "extension.getThinkingLevel";
pub const EXTENSION_BRIDGE_HTTP_FETCH: &str = "extension.http.fetch";
pub const EXTENSION_BRIDGE_OFF: &str = "extension.off";
pub const EXTENSION_BRIDGE_ON: &str = "extension.on";
pub const EXTENSION_BRIDGE_REGISTER_COMMAND: &str = "extension.registerCommand";
pub const EXTENSION_BRIDGE_REGISTER_COMPONENT_HOST: &str = "extension.registerComponentHost";
pub const EXTENSION_BRIDGE_REGISTER_ENTRY_RENDERER: &str = "extension.registerEntryRenderer";
pub const EXTENSION_BRIDGE_REGISTER_FLAG: &str = "extension.registerFlag";
pub const EXTENSION_BRIDGE_REGISTER_MARKDOWN_TRANSFORMER: &str =
    "extension.registerMarkdownTransformer";
pub const EXTENSION_BRIDGE_REGISTER_MCP_SERVER: &str = "extension.registerMcpServer";
pub const EXTENSION_BRIDGE_REGISTER_MESSAGE_RENDERER: &str = "extension.registerMessageRenderer";
pub const EXTENSION_BRIDGE_REGISTER_PROVIDER: &str = "extension.registerProvider";
pub const EXTENSION_BRIDGE_REGISTER_SHORTCUT: &str = "extension.registerShortcut";
pub const EXTENSION_BRIDGE_REGISTER_TOOL: &str = "extension.registerTool";
pub const EXTENSION_BRIDGE_REGISTER_TOOL_RENDERER: &str = "extension.registerToolRenderer";
pub const EXTENSION_BRIDGE_REGISTER_VIRTUAL_MODEL: &str = "extension.registerVirtualModel";
pub const EXTENSION_BRIDGE_REPORT_ERROR: &str = "extension.reportError";
pub const EXTENSION_BRIDGE_SEND_MESSAGE: &str = "extension.sendMessage";
pub const EXTENSION_BRIDGE_SEND_USER_MESSAGE: &str = "extension.sendUserMessage";
pub const EXTENSION_BRIDGE_SET_ACTIVE_TOOLS: &str = "extension.setActiveTools";
pub const EXTENSION_BRIDGE_SET_LABEL: &str = "extension.setLabel";
pub const EXTENSION_BRIDGE_SET_MODEL: &str = "extension.setModel";
pub const EXTENSION_BRIDGE_SET_SESSION_NAME: &str = "extension.setSessionName";
pub const EXTENSION_BRIDGE_SET_THINKING_LEVEL: &str = "extension.setThinkingLevel";
pub const EXTENSION_BRIDGE_UNREGISTER_MCP_SERVER: &str = "extension.unregisterMcpServer";
pub const EXTENSION_BRIDGE_UNREGISTER_PROVIDER: &str = "extension.unregisterProvider";
pub const EXTENSION_BRIDGE_UNREGISTER_VIRTUAL_MODEL: &str = "extension.unregisterVirtualModel";
pub const SESSION_VIRTUAL_MODEL_STATE: &str = "pixy.virtual-model-state";
pub const SESSION_MEMORY_SCOPE: &str = "pixy-memory-scope";
pub const SESSION_MEMORY_SPAN: &str = "pixy-memory-span";
pub const SESSION_MEMORY_TRACE: &str = "pixy-memory-trace";
pub const TELEMETRY_AI_BLOCK: &str = "pixy.ai.block";
pub const TELEMETRY_AI_COST: &str = "pixy.ai.cost";
pub const TELEMETRY_AI_FIRST_CHUNK: &str = "pixy.ai.first_chunk";
pub const TELEMETRY_AI_FIRST_CHUNK_DURATION: &str = "pixy.ai.first_chunk.duration";
pub const TELEMETRY_AI_POLL: &str = "pixy.ai.poll";
pub const TELEMETRY_AI_REQUEST: &str = "pixy.ai.request";
pub const TELEMETRY_AI_REQUEST_DURATION: &str = "pixy.ai.request.duration";
pub const TELEMETRY_AI_TOKENS: &str = "pixy.ai.tokens";
pub const EXPORT_SIDEBAR_WIDTH_STORAGE_KEY: &str = "pixy-export:v1:sidebar-width";
pub const EXTERNAL_XAI_OAUTH_REFERRER: &str = "pixy";
pub const EXTERNAL_CATALOG_VERSION_QUERY: &str = "pi-version";

pub const EXTENSION_BRIDGE_TAGS: &[(&str, &str)] = &[
    ("appendEntry", EXTENSION_BRIDGE_APPEND_ENTRY),
    ("appendUsage", EXTENSION_BRIDGE_APPEND_USAGE),
    ("events.emit", EXTENSION_BRIDGE_EVENTS_EMIT),
    ("events.on", EXTENSION_BRIDGE_EVENTS_ON),
    ("exec", EXTENSION_BRIDGE_EXEC),
    ("fs.exists", EXTENSION_BRIDGE_FS_EXISTS),
    ("fs.mkdir", EXTENSION_BRIDGE_FS_MKDIR),
    ("fs.readFile", EXTENSION_BRIDGE_FS_READ_FILE),
    ("fs.readdir", EXTENSION_BRIDGE_FS_READDIR),
    ("fs.rm", EXTENSION_BRIDGE_FS_RM),
    ("fs.stat", EXTENSION_BRIDGE_FS_STAT),
    ("fs.writeFile", EXTENSION_BRIDGE_FS_WRITE_FILE),
    ("getActiveTools", EXTENSION_BRIDGE_GET_ACTIVE_TOOLS),
    ("getAllTools", EXTENSION_BRIDGE_GET_ALL_TOOLS),
    ("getCommands", EXTENSION_BRIDGE_GET_COMMANDS),
    ("getFlag", EXTENSION_BRIDGE_GET_FLAG),
    ("getMcpServers", EXTENSION_BRIDGE_GET_MCP_SERVERS),
    ("getSessionName", EXTENSION_BRIDGE_GET_SESSION_NAME),
    ("getSettings", EXTENSION_BRIDGE_GET_SETTINGS),
    ("getThinkingLevel", EXTENSION_BRIDGE_GET_THINKING_LEVEL),
    ("http.fetch", EXTENSION_BRIDGE_HTTP_FETCH),
    ("off", EXTENSION_BRIDGE_OFF),
    ("on", EXTENSION_BRIDGE_ON),
    ("registerCommand", EXTENSION_BRIDGE_REGISTER_COMMAND),
    (
        "registerComponentHost",
        EXTENSION_BRIDGE_REGISTER_COMPONENT_HOST,
    ),
    (
        "registerEntryRenderer",
        EXTENSION_BRIDGE_REGISTER_ENTRY_RENDERER,
    ),
    ("registerFlag", EXTENSION_BRIDGE_REGISTER_FLAG),
    (
        "registerMarkdownTransformer",
        EXTENSION_BRIDGE_REGISTER_MARKDOWN_TRANSFORMER,
    ),
    ("registerMcpServer", EXTENSION_BRIDGE_REGISTER_MCP_SERVER),
    (
        "registerMessageRenderer",
        EXTENSION_BRIDGE_REGISTER_MESSAGE_RENDERER,
    ),
    ("registerProvider", EXTENSION_BRIDGE_REGISTER_PROVIDER),
    ("registerShortcut", EXTENSION_BRIDGE_REGISTER_SHORTCUT),
    ("registerTool", EXTENSION_BRIDGE_REGISTER_TOOL),
    (
        "registerToolRenderer",
        EXTENSION_BRIDGE_REGISTER_TOOL_RENDERER,
    ),
    (
        "registerVirtualModel",
        EXTENSION_BRIDGE_REGISTER_VIRTUAL_MODEL,
    ),
    ("reportError", EXTENSION_BRIDGE_REPORT_ERROR),
    ("sendMessage", EXTENSION_BRIDGE_SEND_MESSAGE),
    ("sendUserMessage", EXTENSION_BRIDGE_SEND_USER_MESSAGE),
    ("setActiveTools", EXTENSION_BRIDGE_SET_ACTIVE_TOOLS),
    ("setLabel", EXTENSION_BRIDGE_SET_LABEL),
    ("setModel", EXTENSION_BRIDGE_SET_MODEL),
    ("setSessionName", EXTENSION_BRIDGE_SET_SESSION_NAME),
    ("setThinkingLevel", EXTENSION_BRIDGE_SET_THINKING_LEVEL),
    (
        "unregisterMcpServer",
        EXTENSION_BRIDGE_UNREGISTER_MCP_SERVER,
    ),
    ("unregisterProvider", EXTENSION_BRIDGE_UNREGISTER_PROVIDER),
    (
        "unregisterVirtualModel",
        EXTENSION_BRIDGE_UNREGISTER_VIRTUAL_MODEL,
    ),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnvKey {
    Offline,
    PackageDir,
    SelfUpdateCommand,
    StartupBenchmark,
    Timing,
    Experimental,
    CodingAgent,
    AiAgent,
    CodingAgentDir,
    CodingAgentSessionDir,
    SessionId,
    SessionFile,
    Provider,
    Model,
    ReasoningLevel,
    BashCommand,
    CacheRetention,
    OauthCallbackHost,
    CodemodeMaxWorkers,
    ClearOnShrink,
    HardwareCursor,
    ClipboardOsc52,
    ProgramStatus,
    TuiEscTimeout,
    TuiWriteLog,
    Hyperlinks,
    ImageProtocol,
    TrueColor,
    TuiDebug,
    TuiDebugRedraw,
    ShellTestValue,
}

impl EnvKey {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Offline => ENV_OFFLINE,
            Self::PackageDir => ENV_PACKAGE_DIR,
            Self::SelfUpdateCommand => ENV_SELF_UPDATE_COMMAND,
            Self::StartupBenchmark => ENV_STARTUP_BENCHMARK,
            Self::Timing => ENV_TIMING,
            Self::Experimental => ENV_EXPERIMENTAL,
            Self::CodingAgent => ENV_CODING_AGENT,
            Self::AiAgent => ENV_AI_AGENT,
            Self::CodingAgentDir => ENV_CODING_AGENT_DIR,
            Self::CodingAgentSessionDir => ENV_CODING_AGENT_SESSION_DIR,
            Self::SessionId => ENV_SESSION_ID,
            Self::SessionFile => ENV_SESSION_FILE,
            Self::Provider => ENV_PROVIDER,
            Self::Model => ENV_MODEL,
            Self::ReasoningLevel => ENV_REASONING_LEVEL,
            Self::BashCommand => ENV_BASH_COMMAND,
            Self::CacheRetention => ENV_CACHE_RETENTION,
            Self::OauthCallbackHost => ENV_OAUTH_CALLBACK_HOST,
            Self::CodemodeMaxWorkers => ENV_CODEMODE_MAX_WORKERS,
            Self::ClearOnShrink => ENV_CLEAR_ON_SHRINK,
            Self::HardwareCursor => ENV_HARDWARE_CURSOR,
            Self::ClipboardOsc52 => ENV_CLIPBOARD_OSC52,
            Self::ProgramStatus => ENV_PROGRAM_STATUS,
            Self::TuiEscTimeout => ENV_TUI_ESC_TIMEOUT,
            Self::TuiWriteLog => ENV_TUI_WRITE_LOG,
            Self::Hyperlinks => ENV_HYPERLINKS,
            Self::ImageProtocol => ENV_IMAGE_PROTOCOL,
            Self::TrueColor => ENV_TRUE_COLOR,
            Self::TuiDebug => ENV_TUI_DEBUG,
            Self::TuiDebugRedraw => ENV_TUI_DEBUG_REDRAW,
            Self::ShellTestValue => ENV_SHELL_TEST_VALUE,
        }
    }
}
