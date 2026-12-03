use std::{path::PathBuf, time::Duration};

use bytes::Bytes;
use indexmap::IndexMap;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio_util::sync::CancellationToken;

use crate::utils::{
    credential_http::{
        Reply, collect, error_code, form, request, resolve_session_path, valid_host_label,
    },
    event_stream::now_ms,
    http::{Fetch, HttpHeaders},
};

use super::{
    error::BedrockError,
    request::Environments,
    sigv4::{SigningKeys, SigningRequest, SigningScope, sign},
};

const REFRESH_MESSAGE: &str =
    "To refresh this SSO session run 'aws sso login' with the corresponding profile.";
const LEGACY_REFRESH_MESSAGE: &str =
    "To refresh this SSO session run aws sso login with the corresponding profile.";
const SSO_REFRESH_WINDOW_MS: i64 = 5 * 60 * 1000;
const IMDS_TIMEOUT: Duration = Duration::from_secs(5);
const STS_VERSION: &str = "2011-06-15";

type Settings = IndexMap<String, String>;

pub(super) struct Context<'a> {
    pub resources: &'a crate::session_resources::SessionResources,
    pub env: &'a Environments<'a>,
    pub fetch: &'a dyn Fetch,
    pub signal: Option<&'a CancellationToken>,
    pub region: Option<&'a str>,
}

struct Profiles {
    profiles: IndexMap<String, Settings>,
    sessions: IndexMap<String, Settings>,
}

fn failure(message: impl Into<String>) -> BedrockError {
    BedrockError::plain(message)
}

fn home(env: &Environments<'_>) -> Option<String> {
    env.value("HOME")
        .or_else(|| env.value("USERPROFILE"))
        .map(str::to_owned)
}

pub(super) fn absolute(
    env: &Environments<'_>,
    variable: &str,
    path: &str,
) -> Result<PathBuf, BedrockError> {
    resolve_session_path(path, home(env).as_deref(), env.working_dir, variable)
        .map_err(BedrockError::from)
}

fn aws_file(
    env: &Environments<'_>,
    variable: &str,
    name: &str,
) -> Result<Option<PathBuf>, BedrockError> {
    if let Some(path) = env.value(variable) {
        return absolute(env, variable, path).map(Some);
    }
    let Some(home) = env.value("HOME").or_else(|| env.value("USERPROFILE")) else {
        return Ok(None);
    };
    Ok(Some(absolute(env, "HOME", home)?.join(".aws").join(name)))
}

fn read_ini(path: Option<PathBuf>, config: bool) -> IndexMap<String, Settings> {
    let mut sections = IndexMap::new();
    let Some(text) = path.and_then(|path| std::fs::read_to_string(path).ok()) else {
        return sections;
    };
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let header = header.trim();
            let name = if config {
                header.strip_prefix("profile ").map_or(header, str::trim)
            } else {
                header
            };
            current = Some(name.to_owned());
            sections
                .entry(name.to_owned())
                .or_insert_with(Settings::new);
        } else if let (Some(section), Some((key, value))) = (&current, line.split_once('=')) {
            sections
                .entry(section.clone())
                .or_insert_with(Settings::new)
                .insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    sections
}

fn load_profiles(env: &Environments<'_>) -> Result<Profiles, BedrockError> {
    let config = read_ini(aws_file(env, "AWS_CONFIG_FILE", "config")?, true);
    let credentials = read_ini(
        aws_file(env, "AWS_SHARED_CREDENTIALS_FILE", "credentials")?,
        false,
    );
    let mut profiles: IndexMap<String, Settings> = IndexMap::new();
    let mut sessions: IndexMap<String, Settings> = IndexMap::new();
    for (name, settings) in config {
        match name.strip_prefix("sso-session ") {
            Some(session) => {
                sessions.insert(session.trim().to_owned(), settings);
            }
            None => {
                profiles.insert(name, settings);
            }
        }
    }
    for (name, settings) in credentials {
        profiles.entry(name).or_default().extend(settings);
    }
    Ok(Profiles { profiles, sessions })
}

pub(super) fn profile_region(env: &Environments<'_>, profile: Option<&str>) -> Option<String> {
    let profiles = load_profiles(env).ok()?;
    profiles
        .profiles
        .get(profile.unwrap_or("default"))?
        .get("region")
        .filter(|region| !region.is_empty())
        .cloned()
}

fn non_empty<'a>(settings: &'a Settings, key: &str) -> Option<&'a str> {
    settings
        .get(key)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
}

fn static_keys(settings: &Settings) -> Option<SigningKeys> {
    Some(SigningKeys {
        access_key_id: settings.get("aws_access_key_id")?.clone(),
        secret_access_key: settings.get("aws_secret_access_key")?.clone(),
        session_token: settings.get("aws_session_token").cloned(),
    })
}

fn is_assume_role(settings: &Settings) -> bool {
    settings.contains_key("role_arn")
        && (settings.contains_key("source_profile") != settings.contains_key("credential_source"))
}

fn is_credential_source_without_role(settings: &Settings) -> bool {
    !settings.contains_key("role_arn") && settings.contains_key("credential_source")
}

const SSO_KEYS: [&str; 5] = [
    "sso_start_url",
    "sso_account_id",
    "sso_session",
    "sso_region",
    "sso_role_name",
];

pub(super) async fn profile_keys(
    cx: &Context<'_>,
    profile: &str,
) -> Result<Option<SigningKeys>, BedrockError> {
    let profiles = load_profiles(cx.env)?;
    let mut visited = vec![profile.to_owned()];
    Box::pin(resolve_profile(cx, &profiles, profile, &mut visited, false)).await
}

async fn resolve_profile(
    cx: &Context<'_>,
    profiles: &Profiles,
    name: &str,
    visited: &mut Vec<String>,
    assume_recursive: bool,
) -> Result<Option<SigningKeys>, BedrockError> {
    let Some(settings) = profiles.profiles.get(name) else {
        return Ok(None);
    };
    if visited.len() > 1
        && let Some(keys) = static_keys(settings)
    {
        return Ok(Some(keys));
    }
    if assume_recursive || is_assume_role(settings) {
        return assume_role_profile(cx, profiles, name, settings, visited)
            .await
            .map(Some);
    }
    if let Some(keys) = static_keys(settings) {
        return Ok(Some(keys));
    }
    if let (Some(file), Some(role)) = (
        non_empty(settings, "web_identity_token_file"),
        non_empty(settings, "role_arn"),
    ) {
        let session = non_empty(settings, "role_session_name");
        return web_identity(cx, file, role, session).await.map(Some);
    }
    if let Some(command) = settings.get("credential_process") {
        return process_credentials(cx, name, command).await.map(Some);
    }
    if SSO_KEYS.iter().any(|key| settings.contains_key(*key)) {
        return sso_credentials(cx, profiles, name, settings)
            .await
            .map(Some);
    }
    Ok(None)
}

async fn assume_role_profile(
    cx: &Context<'_>,
    profiles: &Profiles,
    name: &str,
    settings: &Settings,
    visited: &mut Vec<String>,
) -> Result<SigningKeys, BedrockError> {
    let source = if let Some(source_profile) = settings.get("source_profile") {
        if visited.iter().any(|seen| seen == source_profile) {
            return Err(failure(format!(
                "Detected a cycle attempting to resolve credentials for profile {}. Profiles visited: {}",
                visited[0],
                visited.join(", ")
            )));
        }
        visited.push(source_profile.clone());
        let recursive = profiles
            .profiles
            .get(source_profile)
            .is_some_and(is_credential_source_without_role);
        let resolved = Box::pin(resolve_profile(
            cx,
            profiles,
            source_profile,
            visited,
            recursive,
        ))
        .await?;
        resolved.ok_or_else(|| {
            failure(format!(
                "Could not resolve credentials using profile: [{source_profile}] in configuration/credentials file(s)."
            ))
        })?
    } else {
        let credential_source = non_empty(settings, "credential_source").unwrap_or_default();
        credential_source_keys(cx, name, credential_source, settings).await?
    };
    let Some(role_arn) = non_empty(settings, "role_arn") else {
        return Ok(source);
    };
    if settings.contains_key("mfa_serial") {
        return Err(failure(format!(
            "Profile {name} requires multi-factor authentication, but no MFA code callback was provided."
        )));
    }
    let session_name = non_empty(settings, "role_session_name")
        .map_or_else(|| format!("aws-sdk-js-{}", now_ms()), str::to_owned);
    let duration = non_empty(settings, "duration_seconds")
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(3600)
        .to_string();
    let mut params = vec![
        ("Action", "AssumeRole".to_owned()),
        ("Version", STS_VERSION.to_owned()),
        ("RoleArn", role_arn.to_owned()),
        ("RoleSessionName", session_name),
        ("DurationSeconds", duration),
    ];
    if let Some(external) = non_empty(settings, "external_id") {
        params.push(("ExternalId", external.to_owned()));
    }
    let region = non_empty(settings, "region")
        .or(cx.region)
        .or_else(|| cx.env.value("AWS_REGION"))
        .unwrap_or("us-east-1");
    sts_call(cx, region, &params, Some(&source)).await
}

async fn credential_source_keys(
    cx: &Context<'_>,
    profile: &str,
    source: &str,
    settings: &Settings,
) -> Result<SigningKeys, BedrockError> {
    match source {
        "Environment" => match (
            cx.env.value("AWS_ACCESS_KEY_ID"),
            cx.env.value("AWS_SECRET_ACCESS_KEY"),
        ) {
            (Some(access_key_id), Some(secret_access_key)) => Ok(SigningKeys {
                access_key_id: access_key_id.into(),
                secret_access_key: secret_access_key.into(),
                session_token: cx.env.value("AWS_SESSION_TOKEN").map(str::to_owned),
            }),
            _ => Err(failure("Unable to find environment variable credentials.")),
        },
        "EcsContainer" => container_keys(cx)
            .await?
            .ok_or_else(|| failure("Could not load credentials from any providers")),
        "Ec2InstanceMetadata" => imds_keys(cx, v1_disabled(cx, Some(settings))).await,
        other => Err(failure(format!(
            "Unsupported credential source in profile {profile}. Got {other}, expected EcsContainer or Ec2InstanceMetadata or Environment."
        ))),
    }
}

pub(super) async fn environment_web_identity(
    cx: &Context<'_>,
) -> Result<Option<SigningKeys>, BedrockError> {
    let (Some(file), Some(role)) = (
        cx.env.value("AWS_WEB_IDENTITY_TOKEN_FILE"),
        cx.env.value("AWS_ROLE_ARN"),
    ) else {
        return Ok(None);
    };
    web_identity(cx, file, role, cx.env.value("AWS_ROLE_SESSION_NAME"))
        .await
        .map(Some)
}

async fn web_identity(
    cx: &Context<'_>,
    token_file: &str,
    role_arn: &str,
    session_name: Option<&str>,
) -> Result<SigningKeys, BedrockError> {
    let path = absolute(cx.env, "AWS_WEB_IDENTITY_TOKEN_FILE", token_file)?;
    let token = std::fs::read_to_string(&path)
        .map_err(|error| failure(format!("Could not read web identity token file: {error}")))?;
    let session =
        session_name.map_or_else(|| format!("aws-sdk-js-session-{}", now_ms()), str::to_owned);
    let params = [
        ("Action", "AssumeRoleWithWebIdentity".to_owned()),
        ("Version", STS_VERSION.to_owned()),
        ("RoleArn", role_arn.to_owned()),
        ("RoleSessionName", session),
        ("WebIdentityToken", token),
    ];
    let region = cx
        .region
        .or_else(|| cx.env.value("AWS_REGION"))
        .unwrap_or("us-east-1");
    sts_call(cx, region, &params, None).await
}

fn checked_region(region: &str) -> Result<&str, BedrockError> {
    if valid_host_label(region) {
        Ok(region)
    } else {
        Err(failure(
            "Region not accepted: it must be a valid host label",
        ))
    }
}

fn partition_suffix(region: &str) -> &'static str {
    if region.starts_with("cn-") { ".cn" } else { "" }
}

fn service_endpoint(
    cx: &Context<'_>,
    service_variable: &str,
    default_host: impl FnOnce() -> String,
) -> String {
    cx.env
        .value(service_variable)
        .or_else(|| cx.env.value("AWS_ENDPOINT_URL"))
        .map_or_else(default_host, |endpoint| {
            endpoint.trim_end_matches('/').to_owned()
        })
}

fn xml_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))?;
    Some(&xml[start..start + end])
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

async fn sts_call(
    cx: &Context<'_>,
    region: &str,
    params: &[(&str, String)],
    signer: Option<&SigningKeys>,
) -> Result<SigningKeys, BedrockError> {
    let region = checked_region(region)?;
    let endpoint = service_endpoint(cx, "AWS_ENDPOINT_URL_STS", || {
        format!(
            "https://sts.{region}.amazonaws.com{}",
            partition_suffix(region)
        )
    });
    let url = reqwest::Url::parse(&endpoint)
        .map_err(|_| failure(format!("Invalid endpoint: {endpoint}")))?;
    let pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let body = form(&pairs);
    let mut headers = HttpHeaders::from([(
        "content-type".to_owned(),
        "application/x-www-form-urlencoded; charset=utf-8".to_owned(),
    )]);
    if let Some(keys) = signer {
        let host = match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            _ => String::new(),
        };
        headers = sign(
            &SigningRequest {
                method: "POST",
                host: &host,
                path: if url.path().is_empty() {
                    "/"
                } else {
                    url.path()
                },
                query: None,
                headers: &headers,
                body: &body,
            },
            keys,
            &SigningScope {
                region,
                service: "sts",
                now_ms: now_ms(),
            },
        )
        .headers;
    }
    let reply = collect(
        cx.fetch,
        &request("POST", url.as_str(), headers, Some(body)),
        cx.signal,
        None,
    )
    .await?;
    let text = reply.text();
    if !reply.ok() {
        let message = match error_code(xml_text(&text, "Code")) {
            Some(code) => format!("{code} (HTTP {})", reply.status),
            None => format!("Request failed with status code {}", reply.status),
        };
        return Err(failure(message));
    }
    let (Some(access_key_id), Some(secret_access_key), Some(session_token)) = (
        xml_text(&text, "AccessKeyId"),
        xml_text(&text, "SecretAccessKey"),
        xml_text(&text, "SessionToken"),
    ) else {
        return Err(failure(
            "Invalid response received from the security token service.",
        ));
    };
    Ok(SigningKeys {
        access_key_id: xml_unescape(access_key_id),
        secret_access_key: xml_unescape(secret_access_key),
        session_token: Some(xml_unescape(session_token)),
    })
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(super) fn parse_iso8601_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, rest) = text.split_once(['T', ' '])?;
    let mut date_parts = date.splitn(3, '-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    let split = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(split);
    let mut clock_parts = clock.splitn(3, ':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let minute: i64 = clock_parts.next().unwrap_or("0").parse().ok()?;
    let seconds: f64 = clock_parts.next().unwrap_or("0").parse().ok()?;
    let offset_minutes = match zone.chars().next() {
        None | Some('Z' | 'z') => 0,
        Some(sign @ ('+' | '-')) => {
            let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            let hours: i64 = digits.get(0..2)?.parse().ok()?;
            let minutes: i64 = digits.get(2..4).unwrap_or("00").parse().ok()?;
            let total = hours * 60 + minutes;
            if sign == '+' { total } else { -total }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let whole = (days * 86_400 + hour * 3600 + minute * 60 - offset_minutes * 60) * 1000;
    Some(whole + (seconds * 1000.0).round() as i64)
}

fn sha1_hex(text: &str) -> String {
    hex::encode(Sha1::digest(text.as_bytes()))
}

fn sso_cache_file(env: &Environments<'_>, id: &str) -> Result<PathBuf, BedrockError> {
    let home =
        home(env).ok_or_else(|| failure("Cannot find the AWS SSO cache: no home directory"))?;
    Ok(absolute(env, "HOME", &home)?
        .join(".aws")
        .join("sso")
        .join("cache")
        .join(format!("{}.json", sha1_hex(id))))
}

fn read_sso_token(env: &Environments<'_>, id: &str) -> Option<Value> {
    let path = sso_cache_file(env, id).ok()?;
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

async fn sso_credentials(
    cx: &Context<'_>,
    profiles: &Profiles,
    name: &str,
    settings: &Settings,
) -> Result<SigningKeys, BedrockError> {
    let mut merged = settings.clone();
    let session_name = non_empty(settings, "sso_session").map(str::to_owned);
    if let Some(session_name) = &session_name {
        let session = profiles.sessions.get(session_name).ok_or_else(|| {
            failure(format!(
                "Sso session '{session_name}' could not be found in shared credentials file."
            ))
        })?;
        for key in ["sso_start_url", "sso_region"] {
            let value = non_empty(session, key).ok_or_else(|| {
                failure(format!(
                    "Sso session '{session_name}' is missing required property '{key}'."
                ))
            })?;
            merged.insert(key.to_owned(), value.to_owned());
        }
    }
    let required = [
        "sso_start_url",
        "sso_account_id",
        "sso_region",
        "sso_role_name",
    ];
    let value = |key: &str| non_empty(&merged, key).map(str::to_owned);
    let (Some(start_url), Some(account_id), Some(sso_region), Some(role_name)) = (
        value(required[0]),
        value(required[1]),
        value(required[2]),
        value(required[3]),
    ) else {
        return Err(failure(format!(
            "Profile is configured with invalid SSO credentials. Required parameters \"sso_account_id\", \"sso_region\", \"sso_role_name\", \"sso_start_url\". Got {}\nReference: https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sso.html",
            settings.keys().cloned().collect::<Vec<_>>().join(", ")
        )));
    };
    let access_token = match &session_name {
        Some(session_name) => session_token(cx, name, session_name, &sso_region).await?,
        None => {
            let invalid = || {
                failure(format!(
                    "The SSO session associated with this profile is invalid. {LEGACY_REFRESH_MESSAGE}"
                ))
            };
            let token = read_sso_token(cx.env, &start_url).ok_or_else(invalid)?;
            let expires = token["expiresAt"]
                .as_str()
                .and_then(parse_iso8601_ms)
                .ok_or_else(invalid)?;
            if expires - now_ms() <= 0 {
                return Err(failure(format!(
                    "The SSO session associated with this profile has expired. {LEGACY_REFRESH_MESSAGE}"
                )));
            }
            token["accessToken"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(invalid)?
        }
    };
    let sso_region = checked_region(&sso_region)?.to_owned();
    let endpoint = service_endpoint(cx, "AWS_ENDPOINT_URL_SSO", || {
        format!(
            "https://portal.sso.{sso_region}.amazonaws.com{}",
            partition_suffix(&sso_region)
        )
    });
    let mut url = reqwest::Url::parse(&format!("{endpoint}/federation/credentials"))
        .map_err(|_| failure(format!("Invalid endpoint: {endpoint}")))?;
    url.query_pairs_mut()
        .append_pair("account_id", &account_id)
        .append_pair("role_name", &role_name);
    let headers = HttpHeaders::from([("x-amz-sso_bearer_token".to_owned(), access_token)]);
    let reply = collect(
        cx.fetch,
        &request("GET", url.as_str(), headers, None),
        cx.signal,
        None,
    )
    .await?;
    if !reply.ok() {
        let message = match error_code(
            reply
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("x-amzn-errortype"))
                .map(|(_, value)| value.split([':', '#']).next().unwrap_or_default()),
        ) {
            Some(code) => format!("{code} (HTTP {})", reply.status),
            None => format!("Request failed with status code {}", reply.status),
        };
        return Err(failure(message));
    }
    let credentials = reply.json().map(|body| body["roleCredentials"].clone());
    let field = |key: &str| {
        credentials
            .as_ref()
            .and_then(|value| value[key].as_str())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let expiration = credentials
        .as_ref()
        .is_some_and(|value| value["expiration"].as_i64().is_some_and(|ms| ms != 0));
    match (
        field("accessKeyId"),
        field("secretAccessKey"),
        field("sessionToken"),
        expiration,
    ) {
        (Some(access_key_id), Some(secret_access_key), Some(session_token), true) => {
            Ok(SigningKeys {
                access_key_id,
                secret_access_key,
                session_token: Some(session_token),
            })
        }
        _ => Err(failure("SSO returns an invalid temporary credential.")),
    }
}

async fn session_token(
    cx: &Context<'_>,
    profile: &str,
    session_name: &str,
    sso_region: &str,
) -> Result<String, BedrockError> {
    let missing = || {
        failure(format!(
            "The SSO session token associated with profile={profile} was not found or is invalid. {REFRESH_MESSAGE}"
        ))
    };
    let lock = cx
        .resources
        .sso_lock(&sso_cache_file(cx.env, session_name)?);
    let _guard = lock.lock().await;
    let token = read_sso_token(cx.env, session_name).ok_or_else(missing)?;
    let access_token = token["accessToken"].as_str().ok_or_else(missing)?;
    let expires = token["expiresAt"]
        .as_str()
        .and_then(parse_iso8601_ms)
        .ok_or_else(missing)?;
    if expires - now_ms() > SSO_REFRESH_WINDOW_MS {
        return Ok(access_token.to_owned());
    }
    let required = |key: &str| {
        token[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                failure(format!(
                    "Value not present for '{key}' in SSO Token. Cannot refresh. {REFRESH_MESSAGE}"
                ))
            })
    };
    let client_id = required("clientId")?;
    let client_secret = required("clientSecret")?;
    let refresh_token = required("refreshToken")?;
    let expired = || failure(format!("Token is expired. {REFRESH_MESSAGE}"));
    let still_valid = |expires: i64| {
        if expires < now_ms() {
            Err(expired())
        } else {
            Ok(access_token.to_owned())
        }
    };
    let refreshed =
        refresh_session_token(cx, sso_region, &client_id, &client_secret, &refresh_token).await;
    let Some(refreshed) = refreshed else {
        return still_valid(expires);
    };
    let (new_access, expires_in, new_refresh) = refreshed;
    let mut updated = token.clone();
    updated["accessToken"] = json!(new_access);
    updated["expiresAt"] = json!(iso8601(now_ms() + expires_in * 1000));
    if let Some(new_refresh) = new_refresh {
        updated["refreshToken"] = json!(new_refresh);
    }
    write_atomically(
        &sso_cache_file(cx.env, session_name)?,
        updated.to_string().as_bytes(),
    )
    .map_err(|error| failure(format!("Could not update the SSO token cache: {error}")))?;
    Ok(new_access)
}

fn iso8601(ms: i64) -> String {
    let amz = super::sigv4::amz_date(ms);
    format!(
        "{}-{}-{}T{}:{}:{}.{:03}Z",
        &amz[0..4],
        &amz[4..6],
        &amz[6..8],
        &amz[9..11],
        &amz[11..13],
        &amz[13..15],
        ms.rem_euclid(1000)
    )
}

async fn refresh_session_token(
    cx: &Context<'_>,
    sso_region: &str,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Option<(String, i64, Option<String>)> {
    let sso_region = checked_region(sso_region).ok()?;
    let endpoint = service_endpoint(cx, "AWS_ENDPOINT_URL_SSO_OIDC", || {
        format!(
            "https://oidc.{sso_region}.amazonaws.com{}",
            partition_suffix(sso_region)
        )
    });
    let body = Bytes::from(
        json!({
            "clientId": client_id, "clientSecret": client_secret,
            "refreshToken": refresh_token, "grantType": "refresh_token",
        })
        .to_string(),
    );
    let headers = HttpHeaders::from([("content-type".to_owned(), "application/json".to_owned())]);
    let reply: Reply = collect(
        cx.fetch,
        &request("POST", &format!("{endpoint}/token"), headers, Some(body)),
        cx.signal,
        None,
    )
    .await
    .ok()?;
    if !reply.ok() {
        return None;
    }
    let parsed = reply.json()?;
    let access = parsed["accessToken"].as_str()?.to_owned();
    let expires_in = parsed["expiresIn"].as_i64()?;
    Some((
        access,
        expires_in,
        parsed["refreshToken"].as_str().map(str::to_owned),
    ))
}

fn v1_disabled(cx: &Context<'_>, settings: Option<&Settings>) -> bool {
    cx.env.value("AWS_EC2_METADATA_V1_DISABLED") == Some("true")
        || settings
            .and_then(|settings| non_empty(settings, "ec2_metadata_v1_disabled"))
            .is_some_and(|value| value == "true")
}

pub(super) async fn imds_default(cx: &Context<'_>) -> Option<SigningKeys> {
    let profiles = load_profiles(cx.env).ok()?;
    let name = cx.env.value("AWS_PROFILE").unwrap_or("default");
    imds_keys(cx, v1_disabled(cx, profiles.profiles.get(name)))
        .await
        .ok()
}

async fn imds_keys(cx: &Context<'_>, v1_disabled: bool) -> Result<SigningKeys, BedrockError> {
    if cx.env.value("AWS_EC2_METADATA_DISABLED") == Some("true") {
        return Err(failure("EC2 Instance Metadata Service access disabled"));
    }
    let endpoint = cx
        .env
        .value("AWS_EC2_METADATA_SERVICE_ENDPOINT")
        .unwrap_or("http://169.254.169.254")
        .trim_end_matches('/')
        .to_owned();
    let token_headers = HttpHeaders::from([(
        "x-aws-ec2-metadata-token-ttl-seconds".to_owned(),
        "21600".to_owned(),
    )]);
    let token = collect(
        cx.fetch,
        &request(
            "PUT",
            &format!("{endpoint}/latest/api/token"),
            token_headers,
            None,
        ),
        cx.signal,
        Some(IMDS_TIMEOUT),
    )
    .await
    .ok()
    .filter(Reply::ok)
    .map(|reply| reply.text());
    if token.is_none() && v1_disabled {
        return Err(failure(
            "Failed to retrieve an IMDSv2 token and the IMDSv1 fallback is disabled",
        ));
    }
    let headers = || {
        let mut headers = HttpHeaders::new();
        if let Some(token) = &token {
            headers.insert("x-aws-ec2-metadata-token".into(), token.clone());
        }
        headers
    };
    let get = |path: String| {
        let request = request("GET", &format!("{endpoint}{path}"), headers(), None);
        async move {
            collect(cx.fetch, &request, cx.signal, Some(IMDS_TIMEOUT))
                .await
                .map_err(BedrockError::from)
        }
    };
    let role = match cx.env.value("AWS_EC2_INSTANCE_PROFILE_NAME") {
        Some(name) => name.to_owned(),
        None => {
            let reply = get("/latest/meta-data/iam/security-credentials/".into()).await?;
            if !reply.ok() {
                return Err(failure(
                    "Invalid response received from instance metadata service.",
                ));
            }
            reply
                .text()
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned()
        }
    };
    let reply = get(format!("/latest/meta-data/iam/security-credentials/{role}")).await?;
    let invalid = || failure("Invalid response received from instance metadata service.");
    let parsed = reply.json().filter(|_| reply.ok()).ok_or_else(invalid)?;
    match (
        parsed["AccessKeyId"].as_str(),
        parsed["SecretAccessKey"].as_str(),
        parsed["Token"].as_str(),
    ) {
        (Some(access_key_id), Some(secret_access_key), Some(token)) => Ok(SigningKeys {
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token: Some(token.into()),
        }),
        _ => Err(invalid()),
    }
}

fn container_url_allowed(url: &reqwest::Url) -> bool {
    use url::Host;
    if url.scheme() == "https" {
        return true;
    }
    if url.scheme() != "http" {
        return false;
    }
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => {
            address.is_loopback()
                || address == std::net::Ipv4Addr::new(169, 254, 170, 2)
                || address == std::net::Ipv4Addr::new(169, 254, 170, 23)
        }
        Some(Host::Ipv6(address)) => {
            address.is_loopback()
                || address == std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x23)
        }
        None => false,
    }
}

pub(super) async fn container_keys(cx: &Context<'_>) -> Result<Option<SigningKeys>, BedrockError> {
    let env = cx.env;
    let url = if let Some(relative) = env.value("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI") {
        format!("http://169.254.170.2{relative}")
    } else if let Some(full) = env.value("AWS_CONTAINER_CREDENTIALS_FULL_URI") {
        full.to_owned()
    } else {
        return Ok(None);
    };
    let parsed = reqwest::Url::parse(&url)
        .map_err(|_| failure(format!("Invalid container credentials URL: {url}")))?;
    if !container_url_allowed(&parsed) {
        return Err(failure(
            "Container credentials URL not accepted: it must be HTTPS or a loopback or ECS/EKS container address",
        ));
    }
    let mut headers = HttpHeaders::new();
    if let Some(file) = env.value("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE") {
        let path = absolute(env, "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", file)?;
        let token = std::fs::read_to_string(&path)
            .map_err(|_| failure("Could not read AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"))?;
        headers.insert("authorization".into(), token.trim().to_owned());
    } else if let Some(token) = env.value("AWS_CONTAINER_AUTHORIZATION_TOKEN") {
        headers.insert("authorization".into(), token.into());
    }
    let reply = collect(
        cx.fetch,
        &request("GET", &url, headers, None),
        cx.signal,
        None,
    )
    .await?;
    let invalid = || failure("Invalid response received from instance metadata service.");
    if reply.status != 200 {
        return Err(invalid());
    }
    let parsed = reply.json().ok_or_else(invalid)?;
    let (Some(access_key_id), Some(secret_access_key), Some(token), Some(_)) = (
        parsed["AccessKeyId"].as_str(),
        parsed["SecretAccessKey"].as_str(),
        parsed["Token"].as_str(),
        parsed["Expiration"].as_str(),
    ) else {
        return Err(invalid());
    };
    Ok(Some(SigningKeys {
        access_key_id: access_key_id.into(),
        secret_access_key: secret_access_key.into(),
        session_token: Some(token.to_owned()),
    }))
}

fn shell_command(command: &str) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut shell = std::process::Command::new("cmd.exe");
        shell
            .args(["/d", "/s", "/c"])
            .raw_arg(format!("\"{command}\""));
        shell
    }
    #[cfg(not(windows))]
    {
        let mut shell = std::process::Command::new("/bin/sh");
        shell.args(["-c", command]);
        shell
    }
}

async fn process_credentials(
    cx: &Context<'_>,
    profile: &str,
    command: &str,
) -> Result<SigningKeys, BedrockError> {
    let mut environment: IndexMap<String, String> =
        cx.env.spawn_env.into_iter().flatten().cloned().collect();
    for source in [cx.env.explicit, cx.env.session] {
        for (name, value) in source {
            environment.insert(name.clone(), value.clone());
        }
    }
    let mut shell = shell_command(command);
    shell
        .env_clear()
        .envs(&environment)
        .stdin(std::process::Stdio::null());
    if let Some(dir) = cx.env.working_dir {
        shell.current_dir(dir);
    }
    let mut shell = tokio::process::Command::from(shell);
    shell.kill_on_drop(true);
    let output = crate::utils::provider_retry::abortable(cx.signal, shell.output())
        .await?
        .map_err(|error| failure(error.to_string()))?;
    if !output.status.success() {
        return Err(failure(format!(
            "Command failed: {command}\n{}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let data: Value = serde_json::from_slice(output.stdout.trim_ascii()).map_err(|_| {
        failure(format!(
            "Profile {profile} credential_process returned invalid JSON."
        ))
    })?;
    if data["Version"] != json!(1) {
        return Err(failure(format!(
            "Profile {profile} credential_process did not return Version 1."
        )));
    }
    let (Some(access_key_id), Some(secret_access_key)) = (
        data["AccessKeyId"].as_str(),
        data["SecretAccessKey"].as_str(),
    ) else {
        return Err(failure(format!(
            "Profile {profile} credential_process returned invalid credentials."
        )));
    };
    if let Some(expiration) = data["Expiration"].as_str().filter(|text| !text.is_empty())
        && parse_iso8601_ms(expiration).is_some_and(|expires| expires < now_ms())
    {
        return Err(failure(format!(
            "Profile {profile} credential_process returned expired credentials."
        )));
    }
    Ok(SigningKeys {
        access_key_id: access_key_id.into(),
        secret_access_key: secret_access_key.into(),
        session_token: data["SessionToken"]
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_owned),
    })
}

fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let suffix: u64 = rand::random();
    let temporary = path.with_extension(format!("tmp-{}-{suffix:x}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}
