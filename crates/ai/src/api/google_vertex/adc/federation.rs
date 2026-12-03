use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use indexmap::IndexMap;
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
        provider_retry::abortable,
    },
};

use super::{SCOPE, env, failure};

const STS_URL: &str = "https://sts.googleapis.com/v1/token";
const STS_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const STS_REQUESTED: &str = "urn:ietf:params:oauth:token-type:access_token";
const IAM_ENDPOINT: &str = "https://iamcredentials.googleapis.com";
const SAML_TYPE: &str = "urn:ietf:params:oauth:token-type:saml2";
const OIDC_TYPES: [&str; 2] = [
    "urn:ietf:params:oauth:token-type:id_token",
    "urn:ietf:params:oauth:token-type:jwt",
];
const DEFAULT_LIFETIME: u64 = 3600;

fn json_headers(token: &str) -> HttpHeaders {
    HttpHeaders::from([
        ("content-type".to_owned(), "application/json".to_owned()),
        ("authorization".to_owned(), format!("Bearer {token}")),
    ])
}

fn http_failure(what: &str, reply: &Reply) -> StreamError {
    let code = reply.json().and_then(|body| {
        error_code(
            body["error"]
                .as_str()
                .or_else(|| body["error"]["status"].as_str()),
        )
    });
    match code {
        Some(code) => failure(format!("{what}: {code} (HTTP {})", reply.status)),
        None => failure(format!(
            "{what}: request failed with status code {}",
            reply.status
        )),
    }
}

pub(super) async fn impersonated(
    file: &Value,
    options: &StreamOptions,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let Some(source) = file
        .get("source_credentials")
        .filter(|value| value.is_object())
    else {
        return Err(failure(
            "The incoming JSON object does not contain a source_credentials field",
        ));
    };
    let Some(url) = file["service_account_impersonation_url"]
        .as_str()
        .filter(|url| !url.is_empty())
    else {
        return Err(failure(
            "The incoming JSON object does not contain a service_account_impersonation_url field",
        ));
    };
    if url.len() > 256 {
        return Err(failure("Target principal is too long"));
    }
    let principal = url
        .rsplit_once('/')
        .map(|(_, last)| last)
        .and_then(|last| {
            last.strip_suffix(":generateAccessToken")
                .or_else(|| last.strip_suffix(":generateIdToken"))
        })
        .filter(|principal| !principal.is_empty())
        .ok_or_else(|| {
            failure("Cannot extract target principal from service_account_impersonation_url")
        })?;
    let source_token = Box::pin(super::token_for_file(source, options, fetch, signal)).await?;
    let delegates = file["delegates"].clone();
    let body = json!({
        "delegates": if delegates.is_array() { delegates } else { json!([]) },
        "scope": [SCOPE],
        "lifetime": format!("{DEFAULT_LIFETIME}s"),
    });
    let endpoint =
        format!("{IAM_ENDPOINT}/v1/projects/-/serviceAccounts/{principal}:generateAccessToken");
    let reply = collect(
        fetch,
        &request(
            "POST",
            &endpoint,
            json_headers(&source_token),
            Some(Bytes::from(body.to_string())),
        ),
        signal,
        None,
    )
    .await?;
    if !reply.ok() {
        return Err(http_failure("unable to impersonate", &reply));
    }
    reply
        .json()
        .and_then(|body| body["accessToken"].as_str().map(str::to_owned))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| failure("unable to impersonate: response has no accessToken"))
}

pub(super) async fn external_account(
    file: &Value,
    options: &StreamOptions,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let field = |name: &str| file[name].as_str().filter(|value| !value.is_empty());
    let (Some(audience), Some(subject_type)) = (field("audience"), field("subject_token_type"))
    else {
        return Err(failure(
            "The external account credentials must contain audience and subject_token_type",
        ));
    };
    let subject_token = subject_token(file, audience, subject_type, options, fetch, signal).await?;
    let impersonation_url = field("service_account_impersonation_url");
    let scopes: Vec<String> = match file["scopes"].as_array() {
        Some(list) if !list.is_empty() => list
            .iter()
            .filter_map(|scope| scope.as_str().map(str::to_owned))
            .collect(),
        _ => vec![SCOPE.to_owned()],
    };
    let scope = if impersonation_url.is_some() {
        SCOPE.to_owned()
    } else {
        scopes.join(" ")
    };
    let client_id = field("client_id");
    let mut pairs = vec![
        ("grant_type", STS_GRANT.to_owned()),
        ("audience", audience.to_owned()),
        ("scope", scope),
        ("requested_token_type", STS_REQUESTED.to_owned()),
        ("subject_token", subject_token),
        ("subject_token_type", subject_type.to_owned()),
    ];
    if client_id.is_none()
        && let Some(project) = field("workforce_pool_user_project")
    {
        pairs.push(("options", json!({"userProject": project}).to_string()));
    }
    let borrowed: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let mut headers = HttpHeaders::from([
        (
            "content-type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        ),
        (
            "x-goog-api-client".to_owned(),
            format!(
                "google-byoid-sdk source/{} sa-impersonation/{} config-lifetime/{}",
                source_kind(file),
                impersonation_url.is_some(),
                file["service_account_impersonation"]["token_lifetime_seconds"].is_number()
            ),
        ),
    ]);
    if let Some(id) = client_id {
        let secret = field("client_secret").unwrap_or_default();
        headers.insert(
            "authorization".into(),
            format!("Basic {}", STANDARD.encode(format!("{id}:{secret}"))),
        );
    }
    let reply = collect(
        fetch,
        &request(
            "POST",
            field("token_url").unwrap_or(STS_URL),
            headers,
            Some(form(&borrowed)),
        ),
        signal,
        None,
    )
    .await?;
    if !reply.ok() {
        return Err(http_failure("Error code", &reply));
    }
    let token = reply
        .json()
        .and_then(|body| body["access_token"].as_str().map(str::to_owned))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| failure("The token exchange response has no access_token"))?;
    let Some(url) = impersonation_url else {
        return Ok(token);
    };
    let lifetime = file["service_account_impersonation"]["token_lifetime_seconds"]
        .as_u64()
        .unwrap_or(DEFAULT_LIFETIME);
    let body = json!({"scope": scopes, "lifetime": format!("{lifetime}s")});
    let reply = collect(
        fetch,
        &request(
            "POST",
            url,
            json_headers(&token),
            Some(Bytes::from(body.to_string())),
        ),
        signal,
        None,
    )
    .await?;
    if !reply.ok() {
        return Err(http_failure("unable to impersonate", &reply));
    }
    reply
        .json()
        .and_then(|body| body["accessToken"].as_str().map(str::to_owned))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| failure("unable to impersonate: response has no accessToken"))
}

fn is_aws(source: &Value) -> bool {
    aws_field(source, "environment_id").is_some()
}

fn aws_field<'a>(source: &'a Value, snake: &str) -> Option<&'a str> {
    let mut camel = String::new();
    let mut upper = false;
    for character in snake.chars() {
        if character == '_' {
            upper = true;
        } else if upper {
            camel.extend(character.to_uppercase());
            upper = false;
        } else {
            camel.push(character);
        }
    }
    source[snake]
        .as_str()
        .or_else(|| source[camel.as_str()].as_str())
        .filter(|value| !value.is_empty())
}

fn source_kind(file: &Value) -> &'static str {
    let source = &file["credential_source"];
    if is_aws(source) {
        "aws"
    } else if source["file"].is_string() {
        "file"
    } else if source["url"].is_string() {
        "url"
    } else if source["executable"].is_object() {
        "executable"
    } else {
        "unknown"
    }
}

fn pick(text: &str, format: &Value, origin: &str) -> Result<String, StreamError> {
    let kind = format["type"].as_str().unwrap_or("text");
    let token = match kind {
        "text" => Some(text.to_owned()),
        "json" => {
            let field = format["subject_token_field_name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    failure("Missing subject_token_field_name for JSON credential_source format")
                })?;
            serde_json::from_str::<Value>(text)
                .ok()
                .and_then(|body| body[field].as_str().map(str::to_owned))
        }
        other => {
            return Err(failure(format!(
                "Invalid credential_source format \"{other}\""
            )));
        }
    };
    token.filter(|token| !token.is_empty()).ok_or_else(|| {
        failure(format!(
            "Unable to parse the subject_token from the credential_source {origin}"
        ))
    })
}

async fn subject_token(
    file: &Value,
    audience: &str,
    subject_type: &str,
    options: &StreamOptions,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let source = &file["credential_source"];
    if is_aws(source) {
        return aws_subject_token(source, audience, options, fetch, signal).await;
    }
    let format = &source["format"];
    if let Some(path) = source["file"].as_str().filter(|path| !path.is_empty()) {
        let home = env(options, "HOME").or_else(|| env(options, "USERPROFILE"));
        let path = resolve_session_path(
            path,
            home,
            options.working_dir.as_deref(),
            "credential_source.file",
        )?;
        let text = std::fs::read_to_string(&path).map_err(|error| {
            failure(format!(
                "The file at {} does not exist, or it is not a file. {error}",
                path.display()
            ))
        })?;
        return pick(&text, format, "file");
    }
    if let Some(url) = source["url"].as_str().filter(|url| !url.is_empty()) {
        let headers: HttpHeaders = source["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| Some((name.to_lowercase(), value.as_str()?.to_owned())))
            .collect();
        let reply = collect(fetch, &request("GET", url, headers, None), signal, None).await?;
        if !reply.ok() {
            return Err(failure(format!(
                "Unable to retrieve the subject_token from the credential_source URL: HTTP {}",
                reply.status
            )));
        }
        return pick(&reply.text(), format, "URL");
    }
    if let Some(executable) = source["executable"].as_object() {
        return executable_token(
            &Value::Object(executable.clone()),
            audience,
            subject_type,
            file,
            options,
            signal,
        )
        .await;
    }
    Err(failure(
        "No valid external account \"credential_source\" provided, must be either file, url, or executable.",
    ))
}

fn parse_command(command: &str) -> Result<Vec<String>, StreamError> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut any = false;
    for character in command.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            space if space.is_whitespace() && !quoted => {
                if any {
                    parts.push(std::mem::take(&mut current));
                    any = false;
                }
            }
            other => {
                current.push(other);
                any = true;
            }
        }
    }
    if any {
        parts.push(current);
    }
    if parts.is_empty() {
        return Err(failure(format!(
            "Provided command: \"{command}\" could not be parsed."
        )));
    }
    Ok(parts)
}

struct ExecutableOutput {
    success: bool,
    expiration: Option<i64>,
    token: Option<String>,
    code: Option<String>,
}

fn parse_response(body: &Value) -> Result<ExecutableOutput, StreamError> {
    if body["version"].as_i64().unwrap_or(0) == 0 {
        return Err(failure(
            "Executable response must contain a 'version' field.",
        ));
    }
    if body["version"].as_i64().unwrap_or(0) > 1 {
        return Err(failure(
            "Version of executable is not currently supported, maximum supported version is 1.",
        ));
    }
    let Some(success) = body["success"].as_bool() else {
        return Err(failure(
            "Executable response must contain a 'success' field.",
        ));
    };
    let expiration = body["expiration_time"].as_i64();
    if success {
        let token_type = body["token_type"].as_str().unwrap_or_default();
        let field = if token_type == SAML_TYPE {
            "saml_response"
        } else if OIDC_TYPES.contains(&token_type) {
            "id_token"
        } else {
            return Err(failure(format!(
                "Executable response must contain a 'token_type' field when successful and it must be one of {}, {}, or {SAML_TYPE}.",
                OIDC_TYPES[0], OIDC_TYPES[1]
            )));
        };
        let token = body[field]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                failure(format!(
                    "Executable response must contain a '{field}' field when token_type={token_type}."
                ))
            })?;
        Ok(ExecutableOutput {
            success,
            expiration,
            token: Some(token.to_owned()),
            code: None,
        })
    } else {
        if body["code"].as_str().is_none_or(str::is_empty) {
            return Err(failure(
                "Executable response must contain a 'code' field when unsuccessful.",
            ));
        }
        if body["message"].as_str().is_none_or(str::is_empty) {
            return Err(failure(
                "Executable response must contain a 'message' field when unsuccessful.",
            ));
        }
        Ok(ExecutableOutput {
            success,
            expiration,
            token: None,
            code: body["code"].as_str().map(str::to_owned),
        })
    }
}

fn expired(expiration: Option<i64>) -> bool {
    expiration.is_some_and(|at| at < (now_ms() + 500) / 1000)
}

async fn executable_token(
    executable: &Value,
    audience: &str,
    subject_type: &str,
    file: &Value,
    options: &StreamOptions,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    if env(options, "GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES") != Some("1") {
        return Err(failure(
            "Pluggable Auth executables need to be explicitly allowed to run by setting the GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES environment Variable to 1.",
        ));
    }
    let command = executable["command"]
        .as_str()
        .filter(|command| !command.is_empty())
        .ok_or_else(|| failure("No valid Pluggable Auth \"credential_source\" provided."))?;
    let timeout = match executable["timeout_millis"].as_u64() {
        None => 30_000,
        Some(millis) if (5_000..=120_000).contains(&millis) => millis,
        Some(_) => {
            return Err(failure(
                "Timeout must be between 5000 and 120000 milliseconds.",
            ));
        }
    };
    let output_file = executable["output_file"]
        .as_str()
        .filter(|path| !path.is_empty());
    let home = env(options, "HOME").or_else(|| env(options, "USERPROFILE"));
    let output_path = output_file
        .map(|path| resolve_session_path(path, home, options.working_dir.as_deref(), "output_file"))
        .transpose()?;
    let mut response = None;
    if let Some(path) = &output_path
        && let Ok(text) = std::fs::read_to_string(path)
        && !text.is_empty()
    {
        let parsed = serde_json::from_str::<Value>(&text)
            .map_err(|_| failure("The output file contained an invalid response"))?;
        let cached = parse_response(&parsed)?;
        if cached.success && !expired(cached.expiration) {
            response = Some(cached);
        }
    }
    let response = match response {
        Some(response) => response,
        None => {
            let mut variables = vec![
                ("GOOGLE_EXTERNAL_ACCOUNT_AUDIENCE", audience.to_owned()),
                (
                    "GOOGLE_EXTERNAL_ACCOUNT_TOKEN_TYPE",
                    subject_type.to_owned(),
                ),
                ("GOOGLE_EXTERNAL_ACCOUNT_INTERACTIVE", "0".to_owned()),
            ];
            if let Some(path) = output_file {
                variables.push(("GOOGLE_EXTERNAL_ACCOUNT_OUTPUT_FILE", path.to_owned()));
            }
            if let Some(email) = file["service_account_impersonation_url"]
                .as_str()
                .and_then(|url| url.rsplit_once("serviceAccounts/"))
                .and_then(|(_, rest)| rest.strip_suffix(":generateAccessToken"))
            {
                variables.push((
                    "GOOGLE_EXTERNAL_ACCOUNT_IMPERSONATED_EMAIL",
                    email.to_owned(),
                ));
            }
            run_executable(command, &variables, timeout, options, signal).await?
        }
    };
    if !response.success {
        return Err(failure(format!(
            "The executable failed with exit code: {}.",
            response.code.unwrap_or_default()
        )));
    }
    if output_file.is_some() && response.expiration.is_none() {
        return Err(failure(
            "The executable response must contain the `expiration_time` field for successful responses when an output_file has been specified in the configuration.",
        ));
    }
    if expired(response.expiration) {
        return Err(failure("Executable response is expired."));
    }
    response
        .token
        .ok_or_else(|| failure("Executable response has no subject token"))
}

async fn run_executable(
    command: &str,
    variables: &[(&str, String)],
    timeout_ms: u64,
    options: &StreamOptions,
    signal: Option<&CancellationToken>,
) -> Result<ExecutableOutput, StreamError> {
    let parts = parse_command(command)?;
    let mut environment: IndexMap<String, String> = options
        .spawn_env
        .iter()
        .flat_map(|vars| vars.iter().cloned())
        .collect();
    for source in [&options.env, &options.session_env] {
        for (name, value) in source {
            environment.insert(name.clone(), value.clone());
        }
    }
    for (name, value) in variables {
        environment.insert((*name).to_owned(), value.clone());
    }
    let mut child = std::process::Command::new(&parts[0]);
    child
        .args(&parts[1..])
        .env_clear()
        .envs(&environment)
        .stdin(std::process::Stdio::null());
    if let Some(dir) = options.working_dir.as_deref() {
        child.current_dir(absolutize(dir.to_owned(), None, "working directory")?);
    }
    let mut child = tokio::process::Command::from(child);
    child.kill_on_drop(true);
    let run = tokio::time::timeout(Duration::from_millis(timeout_ms), child.output());
    let output = abortable(signal, run)
        .await?
        .map_err(|_| failure("The executable failed to finish within the timeout specified."))?
        .map_err(|error| failure(error.to_string()))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        return Err(failure(format!(
            "The executable failed with exit code: {}.",
            output.status.code().unwrap_or(-1)
        )));
    }
    let parsed = serde_json::from_str::<Value>(&text)
        .map_err(|_| failure("The executable returned an invalid response"))?;
    parse_response(&parsed)
}

fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

struct AwsKeys {
    access_key_id: String,
    secret_access_key: String,
    token: Option<String>,
}

fn hmac(key: &[u8], message: &str) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    // INFALLIBLE: HMAC accepts keys of any length
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).expect("hmac key");
    mac.update(message.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn signed_verification_request(
    url: &str,
    region: &str,
    keys: &AwsKeys,
    now: i64,
) -> Result<Value, StreamError> {
    use sha2::{Digest, Sha256};
    let parsed =
        reqwest::Url::parse(url).map_err(|_| failure("Invalid regional_cred_verification_url"))?;
    let host = match (parsed.host_str(), parsed.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_owned(),
        _ => return Err(failure("Invalid regional_cred_verification_url")),
    };
    let amz_date = crate::api::bedrock_converse_stream::sigv4::amz_date(now);
    let date_stamp = &amz_date[..8];
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("host".to_owned(), host.clone());
    headers.insert("x-amz-date".to_owned(), amz_date.clone());
    if let Some(token) = &keys.token {
        headers.insert("x-amz-security-token".to_owned(), token.clone());
    }
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let signed_headers = headers.keys().cloned().collect::<Vec<_>>().join(";");
    let service = host.split('.').next().unwrap_or_default();
    let canonical_request = format!(
        "POST\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{}",
        parsed.path(),
        parsed.query().unwrap_or_default(),
        hex::encode(Sha256::digest(b""))
    );
    let scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );
    let mut key = hmac(
        format!("AWS4{}", keys.secret_access_key).as_bytes(),
        date_stamp,
    );
    for part in [region, service, "aws4_request"] {
        key = hmac(&key, part);
    }
    let signature = hex::encode(hmac(&key, &to_sign));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        keys.access_key_id
    );
    headers.insert("authorization".to_owned(), authorization);
    Ok(json!({"url": url, "method": "POST", "headers": headers}))
}

async fn aws_subject_token(
    source: &Value,
    audience: &str,
    options: &StreamOptions,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let environment_id = aws_field(source, "environment_id").unwrap_or_default();
    let verification = aws_field(source, "regional_cred_verification_url");
    let version = environment_id
        .strip_prefix("aws")
        .filter(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()));
    let (Some(version), Some(verification)) = (version, verification) else {
        return Err(failure("No valid AWS \"credential_source\" provided"));
    };
    if version.parse::<u32>().ok() != Some(1) {
        return Err(failure(format!(
            "aws version \"{version}\" is not supported in the current build."
        )));
    }
    let metadata_headers = |token: &Option<String>| {
        let mut headers = HttpHeaders::new();
        if let Some(token) = token {
            headers.insert("x-aws-ec2-metadata-token".into(), token.clone());
        }
        headers
    };
    let region = match env(options, "AWS_REGION").or_else(|| env(options, "AWS_DEFAULT_REGION")) {
        Some(region) => region.to_owned(),
        None => {
            let token = imds_token_again(source, fetch, signal).await?;
            let url = aws_field(source, "region_url").ok_or_else(|| {
                failure("Unable to determine AWS region due to missing \"options.credential_source.region_url\"")
            })?;
            let reply = collect(
                fetch,
                &request("GET", url, metadata_headers(&token), None),
                signal,
                None,
            )
            .await?;
            if !reply.ok() {
                return Err(failure(format!(
                    "Unable to retrieve the AWS region: HTTP {}",
                    reply.status
                )));
            }
            let text = reply.text();
            text.get(..text.len().saturating_sub(1))
                .unwrap_or_default()
                .to_owned()
        }
    };
    if !crate::utils::credential_http::valid_host_label(&region) {
        return Err(failure(
            "AWS region not accepted: it must be a valid host label",
        ));
    }
    let keys = match (
        env(options, "AWS_ACCESS_KEY_ID"),
        env(options, "AWS_SECRET_ACCESS_KEY"),
    ) {
        (Some(id), Some(secret)) => AwsKeys {
            access_key_id: id.to_owned(),
            secret_access_key: secret.to_owned(),
            token: env(options, "AWS_SESSION_TOKEN").map(str::to_owned),
        },
        _ => {
            let token = imds_token_again(source, fetch, signal).await?;
            let base = aws_field(source, "url").ok_or_else(|| {
                failure("Unable to determine AWS role name due to missing \"options.credential_source.url\"")
            })?;
            let role = collect(
                fetch,
                &request("GET", base, metadata_headers(&token), None),
                signal,
                None,
            )
            .await?;
            if !role.ok() {
                return Err(failure(format!(
                    "Unable to retrieve the AWS role name: HTTP {}",
                    role.status
                )));
            }
            let reply = collect(
                fetch,
                &request(
                    "GET",
                    &format!("{base}/{}", role.text()),
                    metadata_headers(&token),
                    None,
                ),
                signal,
                None,
            )
            .await?;
            let body = reply.json().filter(|_| reply.ok()).ok_or_else(|| {
                failure(format!(
                    "Unable to retrieve the AWS security credentials: HTTP {}",
                    reply.status
                ))
            })?;
            let text = |name: &str| {
                body[name]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            };
            let (Some(access_key_id), Some(secret_access_key)) =
                (text("AccessKeyId"), text("SecretAccessKey"))
            else {
                return Err(failure(
                    "Unable to retrieve the AWS security credentials: the response has no usable access key",
                ));
            };
            AwsKeys {
                access_key_id,
                secret_access_key,
                token: text("Token"),
            }
        }
    };
    let url = verification.replace("{region}", &region);
    let signed = signed_verification_request(&url, &region, &keys, now_ms())?;
    let mut headers: std::collections::BTreeMap<String, String> = signed["headers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect();
    headers.insert("x-goog-cloud-target-resource".into(), audience.to_owned());
    let list: Vec<Value> = headers
        .into_iter()
        .map(|(key, value)| json!({"key": key, "value": value}))
        .collect();
    Ok(encode_uri_component(
        &json!({"url": url, "method": "POST", "headers": list}).to_string(),
    ))
}

async fn imds_token_again(
    source: &Value,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
) -> Result<Option<String>, StreamError> {
    let Some(url) = aws_field(source, "imdsv2_session_token_url") else {
        return Ok(None);
    };
    let headers = HttpHeaders::from([(
        "x-aws-ec2-metadata-token-ttl-seconds".to_owned(),
        "300".to_owned(),
    )]);
    let reply = collect(fetch, &request("PUT", url, headers, None), signal, None).await?;
    if !reply.ok() {
        return Err(failure(format!(
            "Unable to retrieve the IMDSv2 session token: HTTP {}",
            reply.status
        )));
    }
    Ok(Some(reply.text()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_the_verification_request_with_the_expected_signature() {
        let keys = AwsKeys {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            token: Some("session-token".into()),
        };
        let signed = signed_verification_request(
            "https://sts.eu-west-1.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15",
            "eu-west-1",
            &keys,
            1_440_938_160_000,
        )
        .expect("signed");
        assert_eq!(
            signed["headers"]["authorization"],
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/eu-west-1/sts/aws4_request, SignedHeaders=host;x-amz-date;x-amz-security-token, Signature=13986fb3266755e89411e818ccc15de97604b187410070015d1e6ed6938626a0"
        );
        assert_eq!(signed["headers"]["x-amz-date"], "20150830T123600Z");
    }

    #[test]
    fn reads_snake_case_before_camel_case_and_ignores_empty_environment_ids() {
        let source =
            json!({"region_url": "snake", "regionUrl": "camel", "imdsv2SessionTokenUrl": "token"});
        assert_eq!(aws_field(&source, "region_url"), Some("snake"));
        assert_eq!(
            aws_field(&source, "imdsv2_session_token_url"),
            Some("token")
        );
        assert!(!is_aws(&json!({"environment_id": ""})));
        assert!(is_aws(&json!({"environment_id": "aws1"})));
    }
}
