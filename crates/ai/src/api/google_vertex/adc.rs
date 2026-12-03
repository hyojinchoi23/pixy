use std::{path::Path, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    types::{StreamError, StreamOptions},
    utils::{
        credential_http::{
            Reply, absolutize, collect, error_code, form, request, resolve_session_path,
        },
        event_stream::now_ms,
        http::{Fetch, HttpHeaders},
    },
};

mod federation;

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const WELL_KNOWN: &str = "gcloud/application_default_credentials.json";
const METADATA_TIMEOUT: Duration = Duration::from_secs(10);
const METADATA_DEFAULT_HOST: &str = "169.254.169.254";

pub(super) struct AdcToken {
    pub access_token: String,
    pub quota_project: Option<String>,
}

fn env<'a>(options: &'a StreamOptions, name: &str) -> Option<&'a str> {
    [&options.env, &options.session_env]
        .into_iter()
        .find_map(|env| env.get(name).map(String::as_str).filter(|v| !v.is_empty()))
}

fn well_known_path(options: &StreamOptions) -> Option<std::path::PathBuf> {
    let base = if cfg!(windows) {
        env(options, "APPDATA").map(std::path::PathBuf::from)
    } else {
        env(options, "HOME").map(|home| Path::new(home).join(".config"))
    }?;
    absolutize(
        base.join(WELL_KNOWN),
        options.working_dir.as_deref(),
        "gcloud credentials",
    )
    .ok()
}

fn failure(message: impl Into<String>) -> StreamError {
    StreamError::new(message)
}

pub(super) async fn acquire(
    options: &StreamOptions,
    fetch: &dyn Fetch,
) -> Result<AdcToken, StreamError> {
    let signal = options.signal.as_ref();
    let home = env(options, "HOME").or_else(|| env(options, "USERPROFILE"));
    let explicit = match env(options, "GOOGLE_APPLICATION_CREDENTIALS") {
        Some(value) => Some((
            resolve_session_path(
                value,
                home,
                options.working_dir.as_deref(),
                "GOOGLE_APPLICATION_CREDENTIALS",
            )?,
            true,
        )),
        None => well_known_path(options)
            .filter(|path| path.is_file())
            .map(|path| (path, false)),
    };
    let quota_override = env(options, "GOOGLE_CLOUD_QUOTA_PROJECT").map(str::to_owned);
    let Some((path, from_env)) = explicit else {
        let host = env(options, "GCE_METADATA_HOST")
            .or_else(|| env(options, "GCE_METADATA_IP"))
            .unwrap_or(METADATA_DEFAULT_HOST);
        return metadata_token(fetch, host, signal)
            .await
            .map(|access_token| AdcToken {
                access_token,
                quota_project: quota_override,
            })
            .map_err(|error| {
                failure(format!(
                    "Could not load the default credentials. Browse to https://cloud.google.com/docs/authentication/getting-started for more information. ({})",
                    error.message
                ))
            });
    };
    let text = std::fs::read_to_string(&path).map_err(|error| {
        let prefix = if from_env {
            "Unable to read the credential file specified by the GOOGLE_APPLICATION_CREDENTIALS environment variable: "
        } else {
            ""
        };
        failure(format!(
            "{prefix}The file at {} does not exist, or it is not a file. {error}",
            path.display()
        ))
    })?;
    let file: Value = serde_json::from_str(&text).map_err(|error| failure(error.to_string()))?;
    let quota_project = quota_override.or_else(|| {
        file["quota_project_id"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    });
    let access_token = token_for_file(&file, options, fetch, signal).await?;
    Ok(AdcToken {
        access_token,
        quota_project,
    })
}

fn token_error(reply: &Reply) -> StreamError {
    let parsed = reply.json().unwrap_or(Value::Null);
    match error_code(parsed["error"].as_str()) {
        Some(code) => failure(format!("{code} (HTTP {})", reply.status)),
        None => failure(format!("Request failed with status code {}", reply.status)),
    }
}

fn access_token_of(reply: &Reply) -> Result<String, StreamError> {
    if !reply.ok() {
        return Err(token_error(reply));
    }
    reply
        .json()
        .and_then(|value| value["access_token"].as_str().map(str::to_owned))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| failure("Could not refresh access token: response has no access_token"))
}

fn form_headers() -> HttpHeaders {
    HttpHeaders::from([(
        "content-type".to_owned(),
        "application/x-www-form-urlencoded".to_owned(),
    )])
}

async fn authorized_user_token(
    file: &Value,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let field = |name: &str| file[name].as_str().filter(|value| !value.is_empty());
    let (Some(client_id), Some(client_secret), Some(refresh_token)) = (
        field("client_id"),
        field("client_secret"),
        field("refresh_token"),
    ) else {
        return Err(failure(
            "The incoming JSON object does not contain a client_id, client_secret or refresh_token field",
        ));
    };
    let body = form(&[
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ]);
    let reply = collect(
        fetch,
        &request("POST", TOKEN_URL, form_headers(), Some(body)),
        signal,
        None,
    )
    .await?;
    access_token_of(&reply)
}

fn private_key(pem: &str) -> Result<RsaKeyPair, StreamError> {
    let invalid = || failure("Could not parse the service account private key");
    let pkcs1 = pem.contains("BEGIN RSA PRIVATE KEY");
    let body: String = pem
        .lines()
        .filter(|line| !line.trim_start().starts_with("-----"))
        .map(str::trim)
        .collect();
    let der = STANDARD.decode(body).map_err(|_| invalid())?;
    let key = if pkcs1 {
        RsaKeyPair::from_der(&der)
    } else {
        RsaKeyPair::from_pkcs8(&der)
    };
    key.map_err(|_| invalid())
}

pub(super) fn signed_assertion(file: &Value, now_seconds: i64) -> Result<String, StreamError> {
    let (Some(email), Some(key)) = (
        file["client_email"].as_str().filter(|v| !v.is_empty()),
        file["private_key"].as_str().filter(|v| !v.is_empty()),
    ) else {
        return Err(failure(
            "The incoming JSON object does not contain a client_email field",
        ));
    };
    let pair = private_key(key)?;
    let header = URL_SAFE_NO_PAD.encode(json!({"alg": "RS256", "typ": "JWT"}).to_string());
    let claims = URL_SAFE_NO_PAD.encode(
        json!({
            "iss": email, "scope": SCOPE, "aud": TOKEN_URL,
            "exp": now_seconds + 3600, "iat": now_seconds,
        })
        .to_string(),
    );
    let signing_input = format!("{header}.{claims}");
    let mut signature = vec![0; pair.public().modulus_len()];
    pair.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signing_input.as_bytes(),
        &mut signature,
    )
    .map_err(|_| failure("Could not sign the service account assertion"))?;
    Ok(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature)
    ))
}

async fn service_account_token(
    file: &Value,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let assertion = signed_assertion(file, now_ms() / 1000)?;
    let body = form(&[
        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
        ("assertion", &assertion),
    ]);
    let reply = collect(
        fetch,
        &request("POST", TOKEN_URL, form_headers(), Some(body)),
        signal,
        None,
    )
    .await?;
    access_token_of(&reply)
}

async fn metadata_token(
    fetch: &dyn Fetch,
    host: &str,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let url = format!(
        "http://{host}/computeMetadata/v1/instance/service-accounts/default/token?scopes={}",
        url::form_urlencoded::byte_serialize(SCOPE.as_bytes()).collect::<String>()
    );
    let headers = HttpHeaders::from([("metadata-flavor".to_owned(), "Google".to_owned())]);
    let reply = collect(
        fetch,
        &request("GET", &url, headers, None),
        signal,
        Some(METADATA_TIMEOUT),
    )
    .await
    .map_err(|error| failure(format!("Could not refresh access token: {}", error.message)))?;
    match reply.status {
        200..=299 => {}
        403 => {
            return Err(failure(
                "Could not refresh access token: A Forbidden error was returned while attempting to retrieve an access token for the Compute Engine built-in service account.",
            ));
        }
        404 => {
            return Err(failure(
                "Could not refresh access token: A Not Found error was returned while attempting to retrieve an access token for the Compute Engine built-in service account.",
            ));
        }
        status => {
            return Err(failure(format!(
                "Could not refresh access token: Request failed with status code {status}"
            )));
        }
    }
    access_token_of(&reply)
}

async fn token_for_file(
    file: &Value,
    options: &StreamOptions,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    match file["type"].as_str() {
        Some("service_account") => service_account_token(file, fetch, signal).await,
        Some("authorized_user") => authorized_user_token(file, fetch, signal).await,
        Some("impersonated_service_account") => {
            federation::impersonated(file, options, fetch, signal).await
        }
        Some("external_account") => {
            federation::external_account(file, options, fetch, signal).await
        }
        Some(other) => Err(failure(format!(
            "Unsupported Google credential type \"{other}\""
        ))),
        None => Err(failure(
            "The incoming JSON object does not contain a client_email field",
        )),
    }
}
