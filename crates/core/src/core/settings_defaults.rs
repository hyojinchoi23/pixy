use serde_json::Value;

use super::settings_schema::TuiMode;

pub const TRANSPORT: &str = "auto";
pub const SESSION_SHARE_DESTINATION: &str = "auto";
pub const STEERING_MODE: &str = "one-at-a-time";
pub const FOLLOW_UP_MODE: &str = "one-at-a-time";
pub const COMPACTION_ENABLED: bool = true;
pub const COMPACTION_RESERVE_TOKENS: u64 = 16_384;
pub const COMPACTION_KEEP_RECENT_TOKENS: u64 = 20_000;
pub const BRANCH_SUMMARY_RESERVE_TOKENS: u64 = 16_384;
pub const BRANCH_SUMMARY_SKIP_PROMPT: bool = false;
pub const RETRY_ENABLED: bool = true;
pub const RETRY_MAX_RETRIES: u64 = 3;
pub const RETRY_BASE_DELAY_MS: u64 = 2_000;
pub const RETRY_MAX_AGENT_DELAY_MS: u64 = 60_000;
pub const PROVIDER_MAX_RETRY_DELAY_MS: u64 = 60_000;
pub const HIDE_THINKING_BLOCK: bool = false;
pub const QUIET_STARTUP: bool = false;
pub const DEFAULT_PROJECT_TRUST: &str = "ask";
pub const COLLAPSE_CHANGELOG: bool = false;
pub const ENABLE_ANALYTICS: bool = false;
pub const ENABLE_SKILL_COMMANDS: bool = true;
pub const SHOW_IMAGES: bool = true;
pub const IMAGE_WIDTH_CELLS: u64 = 60;
pub const CLEAR_ON_SHRINK: bool = false;
pub const SHOW_TERMINAL_PROGRESS: bool = false;
pub const IMAGE_AUTO_RESIZE: bool = true;
pub const BLOCK_IMAGES: bool = false;
pub const DOUBLE_ESCAPE_ACTION: &str = "tree";
pub const TREE_FILTER_MODE: &str = "default";
pub const EDITOR_PADDING_X: u64 = 0;
pub const OUTPUT_PAD: u8 = 1;
pub const AUTOCOMPLETE_MAX_VISIBLE: u64 = 5;
pub const CODE_BLOCK_INDENT: &str = "  ";
pub const MERMAID_RENDERING_MODE: &str = "streaming";
pub const WARN_ANTHROPIC_EXTRA_USAGE: bool = true;
pub const NOTICE_KEYS: [&str; 4] = [
    "cacheMisses",
    "cacheWarming",
    "compactionCosts",
    "reasoningDrops",
];
pub const CODEMODE_MODE: &str = "on";
pub const CODEMODE_INLINE_BUDGET: u64 = 3_000;
pub const CACHE_WARMING: &str = "idle";
pub const TUI_MODE: TuiMode = TuiMode::Fullscreen;
pub const FULLSCREEN_EXIT_OUTPUT: &str = "transcript";
pub const FULLSCREEN_SCROLLBAR: &str = "auto";
pub const FULLSCREEN_COPY_ON_SELECT: bool = true;
pub const FULLSCREEN_WHEEL_SCROLL_LINES: &str = "auto";

pub fn notices() -> super::settings_schema::Settings {
    NOTICE_KEYS
        .into_iter()
        .map(|key| (key.to_owned(), Value::Bool(false)))
        .collect()
}
