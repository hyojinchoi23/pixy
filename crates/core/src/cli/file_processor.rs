use std::path::Path;

use pixy_ai::types::ImageContent;

use crate::{
    core::{session_environment::SessionEnvironment, tools::path_utils::resolve_read_path},
    utils::{
        image_process::{ProcessImageOptions, ProcessImageResult, process_image},
        mime::detect_supported_image_mime_type_from_file,
        text::strip_bom,
    },
};

#[derive(Debug, Default)]
pub struct ProcessedFiles {
    pub text: String,
    pub images: Vec<ImageContent>,
}

/// Turns `@file` arguments into prompt text and image attachments. The error is the message the
/// caller prints after `Error: `.
pub async fn process_file_arguments(
    file_args: &[String],
    environment: &SessionEnvironment,
    auto_resize_images: bool,
) -> Result<ProcessedFiles, String> {
    let mut processed = ProcessedFiles::default();
    for file_arg in file_args {
        let resolved = resolve_read_path(file_arg, environment.cwd(), environment.home_dir())
            .map_err(|error| format!("Could not read file {file_arg}: {error}"))?;
        let absolute = crate::utils::paths::normalize_components(&if resolved.is_absolute() {
            resolved
        } else {
            environment.cwd().join(resolved)
        });
        let display = absolute.display().to_string();
        let metadata = tokio::fs::metadata(&absolute)
            .await
            .map_err(|_| format!("File not found: {display}"))?;
        if metadata.len() == 0 {
            continue;
        }
        let mime_type = detect_supported_image_mime_type_from_file(&absolute)
            .await
            .map_err(|error| read_error(&display, &error))?;
        if let Some(mime_type) = mime_type {
            append_image(
                &mut processed,
                &absolute,
                &display,
                mime_type,
                auto_resize_images,
            )
            .await?;
        } else {
            let bytes = tokio::fs::read(&absolute)
                .await
                .map_err(|error| read_error(&display, &error))?;
            let content = String::from_utf8_lossy(&bytes);
            processed.text.push_str(&format!(
                "<file name=\"{display}\">\n{}\n</file>\n",
                strip_bom(&content)
            ));
        }
    }
    Ok(processed)
}

fn read_error(display: &str, error: &std::io::Error) -> String {
    format!("Could not read file {display}: {error}")
}

async fn append_image(
    processed: &mut ProcessedFiles,
    absolute: &Path,
    display: &str,
    mime_type: &str,
    auto_resize_images: bool,
) -> Result<(), String> {
    let bytes = tokio::fs::read(absolute)
        .await
        .map_err(|error| read_error(display, &error))?;
    let options = ProcessImageOptions {
        auto_resize_images: Some(auto_resize_images),
        resize_options: None,
    };
    match process_image(&bytes, mime_type, Some(&options)).await {
        ProcessImageResult::Failed { message } => {
            processed
                .text
                .push_str(&format!("<file name=\"{display}\">{message}</file>\n"));
        }
        ProcessImageResult::Ok {
            data,
            mime_type,
            hints,
        } => {
            processed.images.push(ImageContent { mime_type, data });
            processed.text.push_str(&format!(
                "<file name=\"{display}\">{}</file>\n",
                hints.join("\n")
            ));
        }
    }
    Ok(())
}
