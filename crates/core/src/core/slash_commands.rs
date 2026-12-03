pub use super::extensions::SlashCommandInfo;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlashCommandSource {
    Extension,
    Prompt,
    Skill,
}

impl SlashCommandSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extension => "extension",
            Self::Prompt => "prompt",
            Self::Skill => "skill",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuiltinSlashCommand {
    pub name: &'static str,
    pub description: String,
    pub argument_hint: Option<&'static str>,
}

fn command(
    name: &'static str,
    description: String,
    argument_hint: Option<&'static str>,
) -> BuiltinSlashCommand {
    BuiltinSlashCommand {
        name,
        description,
        argument_hint,
    }
}

/// The interactive mode's built-in commands, in the order the command list shows them.
pub fn builtin_slash_commands(app_name: &str) -> Vec<BuiltinSlashCommand> {
    vec![
        command("settings", "Open settings menu".to_owned(), None),
        command(
            "model",
            "Select model (opens selector UI)".to_owned(),
            Some("<provider/model>"),
        ),
        command(
            "tree",
            "Navigate session tree (switch branches)".to_owned(),
            None,
        ),
        command("thinking", "Set thinking level".to_owned(), Some("<level>")),
        command(
            "scoped-models",
            "Enable/disable models for Ctrl+P cycling".to_owned(),
            None,
        ),
        command(
            "export",
            "Export session (HTML default, or specify path: .html/.jsonl)".to_owned(),
            None,
        ),
        command(
            "import",
            "Import a JSONL session, preserving its ID and working directory".to_owned(),
            None,
        ),
        command(
            "share",
            "Share session via a Radius artifact or a GitHub gist".to_owned(),
            None,
        ),
        command(
            "bug",
            "Report a bug to the Pi developers".to_owned(),
            Some("<description>"),
        ),
        command(
            "copy",
            "Copy last agent message to clipboard".to_owned(),
            None,
        ),
        command("name", "Set session display name".to_owned(), None),
        command("session", "Show session info and stats".to_owned(), None),
        command("changelog", "Show changelog entries".to_owned(), None),
        command("hotkeys", "Show all keyboard shortcuts".to_owned(), None),
        command(
            "fork",
            "Create a new fork from a previous user message".to_owned(),
            None,
        ),
        command(
            "clone",
            "Duplicate the current session at the current position".to_owned(),
            None,
        ),
        command(
            "trust",
            "Save project trust decision for future sessions".to_owned(),
            None,
        ),
        command(
            "login",
            "Configure provider authentication".to_owned(),
            Some("<provider>"),
        ),
        command("logout", "Remove provider authentication".to_owned(), None),
        command("new", "Start a new session".to_owned(), None),
        command(
            "compact",
            "Manually compact the session context".to_owned(),
            None,
        ),
        command("resume", "Resume another session".to_owned(), None),
        command(
            "reload",
            "Reload keybindings, extensions, skills, prompts, themes, and context files".to_owned(),
            None,
        ),
        command("quit", format!("Quit {app_name}"), None),
    ]
}
