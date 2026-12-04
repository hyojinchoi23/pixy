use std::path::Path;

pub fn get_provider_login_help(docs_path: &Path) -> String {
    [
        "Use /login to log into a provider via OAuth or API key. See:".to_owned(),
        format!("  {}", docs_path.join("providers.md").display()),
        format!("  {}", docs_path.join("models.md").display()),
    ]
    .join("\n")
}

pub fn format_no_models_available_message(docs_path: &Path) -> String {
    format!(
        "No models available. {}",
        get_provider_login_help(docs_path)
    )
}

pub fn format_no_model_selected_message(docs_path: &Path) -> String {
    format!(
        "No model selected.\n\n{}\n\nThen use /model to select a model.",
        get_provider_login_help(docs_path)
    )
}

pub fn format_no_api_key_found_message(provider: Option<&str>, docs_path: &Path) -> String {
    let provider_display = match provider {
        Some("unknown") | None => "the selected model",
        Some(provider) => provider,
    };
    format!(
        "No API key found for {provider_display}.\n\n{}",
        get_provider_login_help(docs_path)
    )
}
