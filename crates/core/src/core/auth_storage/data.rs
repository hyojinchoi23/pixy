use pixy_ai::auth::types::{AuthError, AuthErrorKind, AuthResultValue, Credential, CredentialInfo};
use serde_json::{Map, Value};

use crate::utils::{
    json::{ordered, stringify_object},
    text::strip_bom,
};

pub(super) type AuthStorageData = Map<String, Value>;

pub(super) fn parse(content: Option<&str>) -> AuthResultValue<AuthStorageData> {
    match content {
        None | Some("") => Ok(Map::new()),
        Some(content) => parse_object(content),
    }
}

fn parse_object(content: &str) -> AuthResultValue<AuthStorageData> {
    let value: Value = serde_json::from_str(strip_bom(content)).map_err(|error| {
        AuthError::with_cause(AuthErrorKind::Io, "Failed to read auth.json", error)
    })?;
    match value {
        Value::Object(value) => Ok(value),
        _ => Err(AuthError::new(
            AuthErrorKind::Io,
            "Invalid auth.json: expected an object",
        )),
    }
}

pub(super) fn parse_read_only(content: Option<&str>) -> AuthResultValue<AuthStorageData> {
    let Some(content) = content else {
        return Ok(Map::new());
    };
    let data = parse_object(content)?;
    for (provider, value) in &data {
        if value.get("type").and_then(Value::as_str) == Some("api_key")
            && (value.get("key").is_some_and(|key| !key.is_string())
                || value.get("env").is_some_and(|env| {
                    !env.as_object()
                        .is_some_and(|env| env.values().all(Value::is_string))
                }))
        {
            return Err(invalid_credential(provider));
        }
        decode(provider, value)?;
    }
    Ok(data)
}

fn invalid_credential(provider: &str) -> AuthError {
    AuthError::new(
        AuthErrorKind::Io,
        format!("Invalid auth.json credential for provider \"{provider}\""),
    )
}

fn decode(provider: &str, value: &Value) -> AuthResultValue<Credential> {
    serde_json::from_value(value.clone()).map_err(|_| invalid_credential(provider))
}

pub(super) fn credential(
    data: &AuthStorageData,
    provider: &str,
) -> AuthResultValue<Option<Credential>> {
    data.get(provider)
        .map(|value| decode(provider, value))
        .transpose()
}

pub(super) fn list(data: &AuthStorageData) -> AuthResultValue<Vec<CredentialInfo>> {
    ordered(data)
        .into_iter()
        .map(|(provider, value)| {
            let auth_type = value
                .get("type")
                .and_then(|kind| serde_json::from_value(kind.clone()).ok())
                .ok_or_else(|| invalid_credential(provider))?;
            Ok(CredentialInfo {
                provider_id: provider.clone(),
                auth_type,
            })
        })
        .collect()
}

pub(super) fn encode(credential: &Credential) -> AuthResultValue<Value> {
    let mut value = serde_json::to_value(credential).map_err(serialization_error)?;
    if let Credential::OAuth(_) = credential
        && let Some(fields) = value.as_object_mut()
    {
        let mut ordered = Map::new();
        for key in ["type", "access", "refresh", "expires"] {
            if let Some(value) = fields.shift_remove(key) {
                ordered.insert(key.into(), value);
            }
        }
        ordered.append(fields);
        *fields = ordered;
    }
    Ok(value)
}

pub(super) fn stringify(data: &AuthStorageData) -> AuthResultValue<String> {
    let mut output = stringify_object(data).map_err(serialization_error)?;
    output.push('\n');
    Ok(output)
}

fn serialization_error(error: serde_json::Error) -> AuthError {
    AuthError::with_cause(AuthErrorKind::Io, "Failed to serialize auth.json", error)
}
