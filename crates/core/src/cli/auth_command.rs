use pixy_ai::auth::types::AuthResult;
use pixy_identity::{CLI_AUTH_COMMAND, CLI_AUTH_CREDENTIALS_PATH};

use crate::{cli::args::Args, utils::text::trim_js};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthCommandKind {
    Check,
    ApiKey,
    BearerToken,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthCommand {
    pub kind: AuthCommandKind,
    pub args: Vec<String>,
    pub json: bool,
    pub credentials: bool,
    pub no_refresh: bool,
    pub min_expiry_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct AuthCommandError(pub String);

impl From<&str> for AuthCommandError {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

impl From<String> for AuthCommandError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

pub fn get_auth_command_name(kind: AuthCommandKind) -> &'static str {
    match kind {
        AuthCommandKind::Check => "auth check",
        AuthCommandKind::ApiKey => "auth print-api-key",
        AuthCommandKind::BearerToken => "auth print-bearer-token",
    }
}

pub fn get_auth_command_usage(kind: AuthCommandKind, app: &str) -> String {
    match kind {
        AuthCommandKind::Check => {
            format!(
                "{app} auth check --provider <provider> [--json] [--credentials] [--no-refresh]"
            )
        }
        AuthCommandKind::ApiKey => {
            format!("{app} auth print-api-key --provider <provider> [--model <model>]")
        }
        AuthCommandKind::BearerToken => format!(
            "{app} auth print-bearer-token --provider <provider> [--model <model>] [--min-expiry <duration>]"
        ),
    }
}

pub fn is_auth_command_help(args: &[String]) -> bool {
    args.first().is_some_and(|arg| arg == "auth")
        && (args.get(1).is_none_or(|arg| arg == "help")
            || args.iter().any(|arg| arg == "--help" || arg == "-h"))
}

pub fn auth_command_help() -> String {
    format!(
        "Usage:
  {CLI_AUTH_COMMAND} login <provider> [--api-key] [--no-browser]
  {CLI_AUTH_COMMAND} logout <provider>
  {CLI_AUTH_COMMAND} print-api-key [--provider <provider>] [--model <model>]
  {CLI_AUTH_COMMAND} print-bearer-token [--provider <provider>] [--model <model>] [--min-expiry <duration>]
  {CLI_AUTH_COMMAND} check [--provider <provider>] [--model <model>] [--json] [--credentials] [--no-refresh]

Log in to and out of model providers, print their credentials for external clients, or check that they are ready.
Credentials are stored in {CLI_AUTH_CREDENTIALS_PATH}.

Commands:
  login <provider>        Sign in with an account in the browser, or save an API key, then exit
  logout <provider>       Remove the stored credentials; environment variables and models.json stay
  print-api-key           Print the resolved API key
  print-bearer-token      Print a resolved OAuth bearer token (refreshes if expired)
  check                   Print ready, not_ready, or invalid; exit with 0, 1, or 2

Options for print-api-key, print-bearer-token, and check (at least one is required):
  --provider <provider>   Resolve credentials for a provider
  --model <model>         Resolve credentials from a model

Options for login:
  --api-key               Save an API key instead of signing in with an account
  --no-browser            Do not open a browser; use another sign-in method, e.g. device code

Other options:
  --min-expiry <duration> Minimum remaining token lifetime for print-bearer-token, e.g. 30m or 1h
  --json                  Print the check result as JSON
  --credentials           Emit the credential from check, or include it in JSON output
  --no-refresh            Do not refresh expired OAuth credentials during check"
    )
}

fn parse_duration_ms(value: &str) -> Option<u64> {
    let split = value.find(|ch: char| !ch.is_ascii_digit())?;
    let (digits, unit) = value.split_at(split);
    if digits.is_empty() {
        return None;
    }
    let amount: u64 = digits.parse().ok()?;
    let factor = match unit.to_ascii_lowercase().as_str() {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    Some(amount * factor)
}

pub fn parse_auth_command(
    args: &[String],
    app: &str,
) -> Result<Option<AuthCommand>, AuthCommandError> {
    if args.first().is_none_or(|arg| arg != "auth") {
        return Ok(None);
    }
    let kind = match args.get(1).map(String::as_str) {
        Some("check") => AuthCommandKind::Check,
        Some("print-api-key") => AuthCommandKind::ApiKey,
        Some("print-bearer-token") => AuthCommandKind::BearerToken,
        other => {
            return Err(AuthCommandError(format!(
                "Unknown auth command \"{}\". Use \"{app} auth login\", \"{app} auth logout\", \"{app} auth print-api-key\", \"{app} auth print-bearer-token\", or \"{app} auth check\".",
                other.unwrap_or_default()
            )));
        }
    };
    let mut command = AuthCommand {
        kind,
        args: Vec::new(),
        json: false,
        credentials: false,
        no_refresh: false,
        min_expiry_ms: None,
    };
    let mut index = 2;
    while index < args.len() {
        let arg = args[index].as_str();
        index += 1;
        match arg {
            "--min-expiry" => {
                if kind != AuthCommandKind::BearerToken {
                    return Err("--min-expiry is only supported by print-bearer-token".into());
                }
                let value = args.get(index);
                index += 1;
                command.min_expiry_ms = Some(
                    value
                        .and_then(|value| parse_duration_ms(value))
                        .ok_or("--min-expiry must use a duration such as 30m or 1h")?,
                );
            }
            "--json" | "--credentials" | "--no-refresh" => {
                if kind != AuthCommandKind::Check {
                    return Err(format!("{arg} is only supported by auth check").into());
                }
                match arg {
                    "--json" => command.json = true,
                    "--credentials" => command.credentials = true,
                    _ => command.no_refresh = true,
                }
            }
            _ => command.args.push(arg.to_owned()),
        }
    }
    Ok(Some(command))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RequestedAuth {
    pub provider: Option<String>,
    pub model: Option<String>,
}

pub fn validate_auth_command_args(
    parsed: &Args,
    kind: AuthCommandKind,
) -> Result<RequestedAuth, AuthCommandError> {
    let clean = |value: &Option<String>| {
        value
            .as_deref()
            .map(trim_js)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let provider = clean(&parsed.provider);
    let model = clean(&parsed.model);
    if let Some(option) = parsed.unknown_flags.keys().next() {
        return Err(AuthCommandError(format!(
            "Unknown option --{option} for \"{}\".",
            get_auth_command_name(kind)
        )));
    }
    if parsed.api_key.is_some() || !parsed.messages.is_empty() || !parsed.file_args.is_empty() {
        return Err("Auth commands only accept --provider and --model".into());
    }
    if provider.is_none() && model.is_none() {
        return Err(if kind == AuthCommandKind::Check {
            "Auth checks require --provider <provider> or --model <model>"
        } else {
            "Credential printing requires --provider <provider> or --model <model>"
        }
        .into());
    }
    Ok(RequestedAuth { provider, model })
}

pub fn get_auth_credential(auth: Option<&AuthResult>) -> Option<String> {
    let auth = auth?;
    if let Some(key) = auth.auth.api_key.as_ref().filter(|key| !key.is_empty()) {
        return Some(key.clone());
    }
    let (_, value) = auth
        .auth
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))?;
    let value = value.as_deref()?;
    let (scheme, token) = value.split_once(|ch: char| ch.is_whitespace())?;
    (scheme.eq_ignore_ascii_case("bearer") && !trim_js(token).is_empty())
        .then(|| trim_js(token).to_owned())
}
