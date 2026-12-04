use std::io;

use crate::core::{
    agent_session_services::{AgentSessionRuntimeDiagnostic, RuntimeDiagnosticKind},
    output_guard::OutputGuard,
};

pub(crate) const RED: (&str, &str) = ("\u{1b}[31m", "\u{1b}[39m");
pub(crate) const YELLOW: (&str, &str) = ("\u{1b}[33m", "\u{1b}[39m");
pub(crate) const DIM: (&str, &str) = ("\u{1b}[2m", "\u{1b}[22m");
pub(crate) const GREEN: (&str, &str) = ("\u{1b}[32m", "\u{1b}[39m");
pub(crate) const BOLD: (&str, &str) = ("\u{1b}[1m", "\u{1b}[22m");

pub(crate) fn paint(text: &str, (open, close): (&str, &str)) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut body = if text.contains('\u{1b}') {
        text.replace(close, open)
    } else {
        text.to_owned()
    };
    if body.contains('\n') {
        body = body
            .split('\n')
            .collect::<Vec<_>>()
            .join(&format!("{close}\n{open}"))
            .replace(&format!("\r{close}\n"), &format!("{close}\r\n"));
    }
    format!("{open}{body}{close}")
}

/// Print each diagnostic to stderr as `Error: ...` (red), `Warning: ...` (yellow) or a dim info line.
pub fn write_diagnostics_to_stderr(
    output: &OutputGuard,
    diagnostics: &[AgentSessionRuntimeDiagnostic],
) -> io::Result<()> {
    let color = output.stderr_supports_color();
    for diagnostic in diagnostics {
        let (style, prefix) = match diagnostic.kind {
            RuntimeDiagnosticKind::Error | RuntimeDiagnosticKind::ExtensionLoadFailure => {
                (RED, "Error: ")
            }
            RuntimeDiagnosticKind::Warning => (YELLOW, "Warning: "),
            RuntimeDiagnosticKind::Info => (DIM, ""),
        };
        let line = format!("{prefix}{}", diagnostic.message);
        output.write_stderr_line(&if color { paint(&line, style) } else { line })?;
    }
    Ok(())
}

pub fn write_extension_load_failure_hint(output: &OutputGuard, app_name: &str) -> io::Result<()> {
    let line = format!("Hint: Start without extensions using \"{app_name} -ne\".");
    let color = output.stderr_supports_color();
    output.write_stderr_line(&if color { paint(&line, YELLOW) } else { line })
}
