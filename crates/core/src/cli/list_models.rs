use std::{path::Path, sync::Arc};

use pixy_ai::types::InputModality;
use pixy_tui::fuzzy::fuzzy_filter;

use crate::{
    core::{
        auth_guidance::format_no_models_available_message, model_config::ConfiguredModel,
        model_runtime::ModelRuntime,
    },
    extensions::codemode::tool::locale_compare,
    main::console::Console,
};

fn format_token_count(count: i64) -> String {
    for (unit, suffix) in [(1_000_000, "M"), (1_000, "K")] {
        if count >= unit {
            let scaled = count as f64 / unit as f64;
            return if scaled.fract() == 0.0 {
                format!("{scaled}{suffix}")
            } else {
                format!("{scaled:.1}{suffix}")
            };
        }
    }
    count.to_string()
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn pad(text: &str, width: usize) -> String {
    let length = text.encode_utf16().count();
    format!("{text}{}", " ".repeat(width.saturating_sub(length)))
}

/// `--list-models [search]`: prints the models that have configured auth.
pub async fn list_models(
    console: &Console,
    runtime: &mut ModelRuntime,
    search: Option<&str>,
    docs_path: &Path,
) -> Result<(), String> {
    let models = runtime
        .get_available(None, Default::default())
        .await
        .map_err(|error| error.to_string())?;
    if models.is_empty() {
        console.log(&format_no_models_available_message(docs_path));
        return Ok(());
    }
    let mut filtered: Vec<Arc<ConfiguredModel>> = match search.filter(|text| !text.is_empty()) {
        Some(pattern) => {
            let texts = models
                .into_iter()
                .map(|model| (format!("{} {}", model.provider, model.id), model))
                .collect();
            fuzzy_filter(texts, pattern, |(text, _)| text.as_str())
                .into_iter()
                .map(|(_, model)| model)
                .collect()
        }
        None => models,
    };
    if filtered.is_empty() {
        console.log(&format!(
            "No models matching \"{}\"",
            search.unwrap_or_default()
        ));
        return Ok(());
    }
    filtered.sort_by(|a, b| {
        locale_compare(&a.provider, &b.provider).then_with(|| locale_compare(&a.id, &b.id))
    });
    let headers = [
        "provider", "model", "context", "max-out", "thinking", "images",
    ]
    .map(str::to_owned);
    let mut rows: Vec<[String; 6]> = vec![headers];
    rows.extend(filtered.iter().map(|model| {
        [
            model.provider.clone(),
            model.id.clone(),
            format_token_count(model.context_window),
            format_token_count(model.max_tokens),
            yes_no(model.reasoning).to_owned(),
            yes_no(model.input.contains(&InputModality::Image)).to_owned(),
        ]
    }));
    let widths: Vec<usize> = (0..6)
        .map(|column| {
            rows.iter()
                .map(|row| row[column].encode_utf16().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for row in &rows {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(text, width)| pad(text, *width))
            .collect();
        console.log(&line.join("  "));
    }
    Ok(())
}
