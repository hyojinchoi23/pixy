use pixy_ai::auth::types::{AuthOperationOptions, AuthType};
use tokio_util::sync::CancellationToken;

use crate::{
    cli::auth_terminal::AuthOutput,
    core::{
        model_runtime::{
            CredentialOperationError, ModelRuntime, list_credentials_shared, logout_shared,
        },
        provider_matching::find_matching_providers,
    },
};

pub struct AuthLogoutOptions<'a> {
    pub runtime: &'a parking_lot::Mutex<ModelRuntime>,
    pub terminal: &'a dyn AuthOutput,
    pub app_name: &'a str,
    pub signal: CancellationToken,
}

pub fn logout_failure_message(provider_name: &str, error: &CredentialOperationError) -> String {
    match error {
        CredentialOperationError::Synchronization(error) => format!(
            "Credentials removed for {provider_name}, but local model state could not be synchronized: {error}"
        ),
        CredentialOperationError::Auth(error) => format!("Logout failed: {}", error.message),
    }
}

/// `auth logout <provider>`: removes the credential `auth login` or /login stored and returns the
/// exit code. Environment variables and models.json config stay, as with /logout.
pub async fn run_auth_logout(args: &[String], options: AuthLogoutOptions<'_>) -> i32 {
    let terminal = options.terminal;
    let [provider_ref] = args else {
        terminal.error(&format!(
            "Usage: {} auth logout <provider>",
            options.app_name
        ));
        return 1;
    };
    if provider_ref.starts_with('-') {
        terminal.error(&format!(
            "Usage: {} auth logout <provider>",
            options.app_name
        ));
        return 1;
    }
    let listed = list_credentials_shared(
        options.runtime,
        AuthOperationOptions {
            signal: Some(options.signal.clone()),
        },
    )
    .await;
    let stored = match listed {
        Ok(stored) => stored,
        Err(error) => {
            terminal.error(&format!("Could not read stored credentials: {error}"));
            return 1;
        }
    };
    let provider = {
        let runtime = options.runtime.lock();
        let providers: Vec<_> = runtime.get_providers().collect();
        find_matching_providers(
            &providers,
            provider_ref,
            |provider| &provider.id,
            |provider| &provider.name,
        )
        .first()
        .map(|provider| (provider.id.clone(), provider.name.clone()))
    };
    let id = provider
        .as_ref()
        .map_or(provider_ref.as_str(), |(id, _)| id.as_str());
    let credential = stored.iter().find(|info| info.provider_id == id);
    if provider.is_none() && credential.is_none() {
        terminal.error(&format!(
            "Unknown provider \"{}\".",
            pixy_tui::utils::replace_control_characters(provider_ref)
        ));
        let mut ids: Vec<&str> = stored
            .iter()
            .map(|info| info.provider_id.as_str())
            .collect();
        ids.sort_unstable();
        terminal.error(&format!(
            "Stored credentials: {}",
            if ids.is_empty() {
                "none".to_owned()
            } else {
                ids.join(", ")
            }
        ));
        return 1;
    }
    let name = provider
        .as_ref()
        .map_or(provider_ref.as_str(), |(_, name)| name.as_str())
        .to_owned();
    let Some(credential) = credential else {
        terminal.write(&format!(
            "No stored credentials for {name}. Environment variables and models.json config are unchanged."
        ));
        return 0;
    };
    let auth_type = credential.auth_type;
    if let Err(error) =
        logout_shared(options.runtime, &credential.provider_id, &options.signal).await
    {
        terminal.error(&logout_failure_message(&name, &error));
        return 1;
    }
    terminal.write(&if auth_type == AuthType::OAuth {
        format!("Logged out of {name}.")
    } else {
        format!(
            "Removed stored API key for {name}. Environment variables and models.json config are unchanged."
        )
    });
    0
}
