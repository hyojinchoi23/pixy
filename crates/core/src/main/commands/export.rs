use std::path::PathBuf;

use crate::{
    core::{
        export_html::{ExportOptions, ExportTheme, export_from_file},
        session_environment::SessionEnvironment,
    },
    main::console::{Console, Style},
};

const SYSTEM_THEME_COLORS: &[(&str, &str)] = &[
    ("accent", "#800080"),
    ("borderAccent", "#800080"),
    ("customMessageLabel", "#800080"),
    ("mdCode", "#800080"),
    ("mdListBullet", "#800080"),
    ("syntaxType", "#800080"),
    ("border", "#000080"),
    ("mdLink", "#000080"),
    ("syntaxKeyword", "#000080"),
    ("syntaxVariable", "#008080"),
    ("success", "#008000"),
    ("mdCodeBlock", "#008000"),
    ("toolDiffAdded", "#008000"),
    ("bashMode", "#008000"),
    ("syntaxNumber", "#800080"),
    ("error", "#800000"),
    ("toolDiffRemoved", "#800000"),
    ("warning", "#808000"),
    ("mdHeading", "#808000"),
    ("syntaxFunction", "#808000"),
    ("syntaxString", "#008000"),
    ("thinkingMinimal", "#000080"),
    ("thinkingLow", "#000080"),
    ("thinkingMedium", "#008080"),
    ("thinkingHigh", "#800080"),
    ("thinkingXhigh", "#ff00ff"),
    ("thinkingMax", "#800000"),
    ("text", "#e5e5e7"),
    ("userMessageText", "#e5e5e7"),
    ("customMessageText", "#727273"),
    ("toolTitle", "#e5e5e7"),
    ("syntaxOperator", "#727273"),
    ("syntaxPunctuation", "#727273"),
    ("muted", "#727273"),
    ("dim", "#727273"),
    ("thinkingText", "#727273"),
    ("toolOutput", "#727273"),
    ("mdLinkUrl", "#727273"),
    ("mdQuote", "#727273"),
    ("mdQuoteBorder", "#727273"),
    ("mdHr", "#727273"),
    ("mdCodeBlockBorder", "#727273"),
    ("toolDiffContext", "#727273"),
    ("syntaxComment", "#727273"),
    ("scrollbarTrack", "#727273"),
    ("scrollbarThumb", "#727273"),
    ("searchMatchText", "#727273"),
    ("borderMuted", "#727273"),
    ("thinkingOff", "#727273"),
    ("selectedBg", "#000000"),
    ("searchMatchBg", "#000000"),
    ("userMessageBg", "#000000"),
    ("customMessageBg", "#000000"),
    ("toolPendingBg", "#000000"),
    ("toolSuccessBg", "#000000"),
    ("toolErrorBg", "#000000"),
];

/// The `system` theme the original falls back to when no terminal colors were reported, which is
/// the case for `--export`: palette slots and default colors, resolved to hex.
fn system_export_theme() -> ExportTheme {
    ExportTheme {
        colors: SYSTEM_THEME_COLORS
            .iter()
            .map(|(name, color)| ((*name).to_owned(), (*color).to_owned()))
            .collect(),
        export: Default::default(),
    }
}

/// `--export <file> [output]`.
pub async fn run_export(
    console: &Console,
    environment: &SessionEnvironment,
    input: &str,
    output: Option<&str>,
) -> i32 {
    let theme = system_export_theme();
    let mut options = ExportOptions::new(&theme);
    options.output_path = output.map(PathBuf::from);
    match export_from_file(environment, std::path::Path::new(input), options).await {
        Ok(path) => {
            let shown = match output {
                Some(output) => output.to_owned(),
                None => path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                ),
            };
            console.log(&format!("Exported to: {shown}"));
            0
        }
        Err(error) => {
            let message = error.to_string();
            console.error_line(
                Style::Red,
                &format!(
                    "Error: {}",
                    if message.is_empty() {
                        "Failed to export session"
                    } else {
                        &message
                    }
                ),
            );
            1
        }
    }
}
