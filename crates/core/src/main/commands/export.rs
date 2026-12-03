use std::path::PathBuf;

use crate::{
    core::{
        export_html::{ExportOptions, export_from_file},
        session_environment::SessionEnvironment,
    },
    main::console::{Console, Style},
    modes::interactive::theme::system_export_theme,
};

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
