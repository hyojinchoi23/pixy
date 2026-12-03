use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use base64::{Engine, engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD};
use pixy_ai::{
    api::google_vertex::{self, GoogleVertexOptions},
    types::StreamOptions,
    utils::http::{Fetch, HttpRequest},
};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use serde_json::{Value, json};

use crate::provider_support::{Reply, Script, collect, user_context, wire};

const TEST_PRIVATE_KEY_PKCS8: &str = "MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQD3rRntaHjmdZZEbSJ2SuuPHyujVELTrz4kdD+OjbXjMMnIZiB6zXFrDlNICODfnoB+g2tkff/mjMv2CjljlU92Mc4qExP0FpjvbmtXwseOlCM48KOqIGH71v7nkApnZHz9pisBNtOoewTre86SiC8F/SehDGvmNmUTLoGk/ATqk0vHGmRydAhMgYFuYjOGx1jNSYH7CnujJA9ekFpba++f3woula+9VZfFZu/ujQxowLM9nbuyMNGipUNkL3XEqojrRxs34WC1/l+ZBIPtjXZkFxIuC6J3NQaZhNNzL6ir6A5fDpZWempJRWoihLTr8aW6MaC86UDfCSbX7KG+kgtxAgMBAAECggEAAUV8EijstNEDtpsRYzikGBFHUxG/PFxiFNquxfwjY+S/y0ki7UMHTCpkhHtvL4RnNeOfGsv1pVafaEZcTepsKUoqvA38uzwvmswxUARy9PJGBJYYzGpZSLRkRAaejekJJhTDAcEEcNpB9X5dWmSk3JTdre2Jrovbgmay2/ZjPBK+DpCtMjPyhxoOc9Bzr5vMLlOE/DeEjP0mcQxaN2P2cE2hUVk19MtKD1xBKwE093YPlKHQrIO6DifgZf18ArDbfbSFfB81N7ccAG3bHobQOqczrTenvJFJxlhIpWHHSriecH38eZTuWZo81HAv6mtqdZ9/CcueIYYc6w/X3poZhQKBgQD91C+ZNvzjUb7u0bUdkH/HqLbCjn83fuTXBfwbpA+jWuhWU5AvdXm6e2wzNTG2ISo/o4CDRDB8ktU90IB9HnQT7oldQRVtryUQyOYNkhQct53Xwfa9Nisl3C0okasBF54Tf3f4wpPo7oaJrjTgyoZoRGBZMQGTuy/jS1ATknY1uwKBgQD5y3FVtI/qrSKSfjPvG72sAegrkY5E86qCqGqgh2ToKtJ3Urz7ATszbrMiKnNh8jvCibmFy0qUMzGLDycW9AmIPBtNEtvjUrGFFO3HtB6orFzucc7Q3Y4FG98DE9oEy0C6ADO4GrYu/Cj4Sjrnx3wubepuPa6Nua0CvJ+K5gR6wwKBgQCaCRk1lowS+zmuPi72GQmiRX1bRhRnvibrYiNjNsWSsYlLUfyvAFB13Y6E6OQZDblQ000a29e80XJ8x7ohs8hnjBtqLyPs4xvQOsp5M8vmvXsZQwkUO/olSJ9S/ktTJ1zzoihRGuudsJqOlNxcCitUvSHnHnlBiJgADGU06223HwKBgQDa7ODxuoR/qyonthASOf/sJueyd6l26Q/B35VECCX6DL3U8mDKpHOcSiMZiJcDeufBQi+lAVzlslBzjd42kb9g9T0AOc0Z2LnY51TWuBg+wIHaQUh/ag40kA7OhbGIjhK2ccLiUhbl6v6FTZl+1ikSECdsYwb/E4J8aZByjdHTPQKBgQDu8H1JAjHn/ffapgNWOUdrBhrrSJD2GXO5MJ+0ibiPznkDndc42ILqVJ+HdQGQD7/R9EdxjTjXjS/3hoLb6lKVZTYrY8jiaY4ln1+bpmdMyxhhYrWYIV9IcT6EDCs8O8fvMWImyHNPtD19ZdffjCemaLlp5Mb6DKzD4k46r88h+A==";
const TEST_PUBLIC_KEY_PKCS1: &str = "MIIBCgKCAQEA960Z7Wh45nWWRG0idkrrjx8ro1RC068+JHQ/jo214zDJyGYges1xaw5TSAjg356AfoNrZH3/5ozL9go5Y5VPdjHOKhMT9BaY725rV8LHjpQjOPCjqiBh+9b+55AKZ2R8/aYrATbTqHsE63vOkogvBf0noQxr5jZlEy6BpPwE6pNLxxpkcnQITIGBbmIzhsdYzUmB+wp7oyQPXpBaW2vvn98KLpWvvVWXxWbv7o0MaMCzPZ27sjDRoqVDZC91xKqI60cbN+Fgtf5fmQSD7Y12ZBcSLguidzUGmYTTcy+oq+gOXw6WVnpqSUVqIoS06/GlujGgvOlA3wkm1+yhvpILcQIDAQAB";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const PROJECT_URL: &str = "https://us-central1-aiplatform.googleapis.com/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse";

fn pem() -> String {
    let body = TEST_PRIVATE_KEY_PKCS8
        .as_bytes()
        .chunks(64)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{} {} {}\n{body}\n{} {} {}\n",
        "-----BEGIN", "PRIVATE", "KEY-----", "-----END", "PRIVATE", "KEY-----"
    )
}

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let dir = tempfile::env::temp_dir().join(format!(
            "pixy-vertex-{name}-{}-{}",
            std::process::id(),
            pixy_ai::utils::event_stream::now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, text).expect("write");
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn generate_response() -> Reply {
    let chunk = json!({
        "responseId": "r",
        "candidates": [{ "content": { "parts": [{ "text": "ok" }] }, "finishReason": "STOP" }],
        "usageMetadata": { "promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2 },
    });
    Reply::sse(format!("data: {chunk}\n\n"))
}

fn router(token_reply: fn() -> Reply) -> Arc<Script> {
    Script::new(move |_, request| {
        if request.url.contains("streamGenerateContent") {
            generate_response()
        } else {
            token_reply()
        }
    })
}

fn token_ok() -> Reply {
    Reply::with_status(
        200,
        json!({"access_token": "adc-token", "expires_in": 3599}).to_string(),
    )
}

fn options(fetch: &Arc<Script>, env: &[(&str, &str)]) -> GoogleVertexOptions {
    let mut stream = StreamOptions {
        fetch: Some(fetch.clone() as Arc<dyn Fetch>),
        ..Default::default()
    };
    stream
        .env
        .insert("GOOGLE_CLOUD_PROJECT".into(), "test-project".into());
    stream
        .env
        .insert("GOOGLE_CLOUD_LOCATION".into(), "us-central1".into());
    for (name, value) in env {
        stream.env.insert((*name).into(), (*value).into());
    }
    GoogleVertexOptions {
        stream,
        ..Default::default()
    }
}

async fn run(options: GoogleVertexOptions) -> Value {
    let model = crate::provider_support::Adapter::Vertex.model(
        "gemini-3-flash-preview",
        json!({"baseUrl": "https://{location}-aiplatform.googleapis.com"}),
    );
    let stream = google_vertex::stream(Arc::new(model), user_context("hello"), options);
    wire(&collect(stream).await.1)
}

fn form(request: &HttpRequest) -> std::collections::BTreeMap<String, String> {
    let body = request.body_bytes.clone().expect("body");
    url::form_urlencoded::parse(&body).into_owned().collect()
}

fn service_account_file() -> String {
    json!({
        "type": "service_account",
        "client_email": "agent@test-project.iam.gserviceaccount.com",
        "private_key": pem(),
        "private_key_id": "kid",
    })
    .to_string()
}

#[tokio::test]
async fn exchanges_a_signed_service_account_assertion_for_a_bearer_token() {
    let home = Home::new("sa");
    home.write("sa.json", &service_account_file());
    let script = router(token_ok);
    let path = home.path().join("sa.json");
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path.to_string_lossy())],
    ))
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    assert_eq!(requests.len(), 2);
    let token_request = &requests[0];
    assert_eq!(token_request.url, TOKEN_URL);
    assert_eq!(token_request.method, "POST");
    let fields = form(token_request);
    assert_eq!(
        fields["grant_type"],
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    let parts: Vec<&str> = fields["assertion"].split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).expect("header"))
        .expect("header json");
    assert_eq!(header["alg"], "RS256");
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).expect("claims"))
        .expect("claims json");
    assert_eq!(claims["iss"], "agent@test-project.iam.gserviceaccount.com");
    assert_eq!(
        claims["scope"],
        "https://www.googleapis.com/auth/cloud-platform"
    );
    assert_eq!(claims["aud"], TOKEN_URL);
    assert_eq!(
        claims["exp"].as_i64().expect("exp") - claims["iat"].as_i64().expect("iat"),
        3600
    );
    let public = STANDARD.decode(TEST_PUBLIC_KEY_PKCS1).expect("public key");
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public)
        .verify(
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
            &URL_SAFE_NO_PAD.decode(parts[2]).expect("signature"),
        )
        .expect("signature verifies");
    assert_eq!(requests[1].url, PROJECT_URL);
    assert_eq!(requests[1].headers["authorization"], "Bearer adc-token");
}

#[tokio::test]
async fn refreshes_an_authorized_user_credential_and_forwards_its_quota_project() {
    let home = Home::new("user");
    home.write(
        "user.json",
        &json!({
            "type": "authorized_user", "client_id": "cid", "client_secret": "csecret",
            "refresh_token": "rtoken", "quota_project_id": "quota-project",
        })
        .to_string(),
    );
    let script = router(token_ok);
    let path = home.path().join("user.json");
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path.to_string_lossy())],
    ))
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    let fields = form(&requests[0]);
    assert_eq!(fields["grant_type"], "refresh_token");
    assert_eq!(fields["refresh_token"], "rtoken");
    assert_eq!(fields["client_id"], "cid");
    assert_eq!(fields["client_secret"], "csecret");
    assert_eq!(requests[1].headers["authorization"], "Bearer adc-token");
    assert_eq!(requests[1].headers["x-goog-user-project"], "quota-project");
}

#[tokio::test]
async fn resolves_a_relative_credentials_path_against_the_session_working_dir() {
    let home = Home::new("relative");
    home.write(
        "creds/user.json",
        &json!({
            "type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "r",
        })
        .to_string(),
    );
    let script = router(token_ok);
    let mut options = options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", "creds/user.json")],
    );
    options.stream.working_dir = Some(home.path().to_owned());
    let message = run(options).await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    assert_eq!(script.requests()[0].url, TOKEN_URL);
}

#[tokio::test]
async fn refuses_a_relative_credentials_path_without_a_session_working_dir() {
    let script = router(token_ok);
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", "creds/user.json")],
    ))
    .await;
    assert_eq!(message["stopReason"], "error");
    assert!(
        message["errorMessage"]
            .as_str()
            .unwrap_or_default()
            .contains("GOOGLE_APPLICATION_CREDENTIALS must be an absolute path"),
        "{message}"
    );
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn reads_the_gcloud_well_known_file_from_the_session_home() {
    let home = Home::new("well-known");
    let well_known = if cfg!(windows) {
        "appdata/gcloud/application_default_credentials.json"
    } else {
        ".config/gcloud/application_default_credentials.json"
    };
    home.write(
        well_known,
        &json!({
            "type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "r",
        })
        .to_string(),
    );
    let script = router(token_ok);
    let mut options = options(&script, &[]);
    options
        .stream
        .session_env
        .insert("HOME".into(), home.path().to_string_lossy().into_owned());
    options.stream.session_env.insert(
        "APPDATA".into(),
        home.path().join("appdata").to_string_lossy().into_owned(),
    );
    let message = run(options).await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    assert_eq!(script.requests()[0].url, TOKEN_URL);
}

#[tokio::test]
async fn falls_back_to_the_metadata_server_without_a_credentials_file() {
    let script = router(token_ok);
    let message = run(options(&script, &[("GCE_METADATA_HOST", "127.0.0.1:9")])).await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].url,
        "http://127.0.0.1:9/computeMetadata/v1/instance/service-accounts/default/token?scopes=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcloud-platform"
    );
    assert_eq!(requests[0].headers["metadata-flavor"], "Google");
    assert_eq!(requests[1].headers["authorization"], "Bearer adc-token");
}

#[tokio::test]
async fn reports_the_oauth_error_when_the_token_exchange_is_rejected() {
    let home = Home::new("rejected");
    home.write(
        "user.json",
        &json!({
            "type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "r",
        })
        .to_string(),
    );
    let script = router(|| {
        Reply::with_status(
            400,
            json!({"error": "invalid_grant", "error_description": "Token SECRET-VALUE revoked."})
                .to_string(),
        )
    });
    let path = home.path().join("user.json");
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path.to_string_lossy())],
    ))
    .await;
    assert_eq!(message["stopReason"], "error");
    assert_eq!(message["errorMessage"], "invalid_grant (HTTP 400)");
    assert!(!message.to_string().contains("SECRET-VALUE"));
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn rejects_credential_types_it_cannot_exchange() {
    let home = Home::new("external");
    home.write(
        "external.json",
        &json!({"type": "mystery_account"}).to_string(),
    );
    let script = router(token_ok);
    let path = home.path().join("external.json");
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path.to_string_lossy())],
    ))
    .await;
    assert_eq!(message["stopReason"], "error");
    assert!(
        message["errorMessage"]
            .as_str()
            .unwrap_or_default()
            .contains("Unsupported Google credential type \"mystery_account\""),
        "{message}"
    );
}

#[tokio::test]
async fn reports_a_missing_credentials_file_and_an_unreachable_metadata_server() {
    let script = router(|| Reply::with_status(404, "not found"));
    let message = run(options(&script, &[("GCE_METADATA_HOST", "127.0.0.1:9")])).await;
    assert_eq!(message["stopReason"], "error");
    assert!(
        message["errorMessage"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Could not load the default credentials."),
        "{message}"
    );
}

fn user_file(home: &Home, name: &str) -> String {
    home.write(
        name,
        &json!({"type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "r"}).to_string(),
    );
    home.path().join(name).to_string_lossy().into_owned()
}

fn by_url(token: fn() -> Reply) -> Arc<Script> {
    Script::new(move |_, request| {
        let url = request.url.as_str();
        if url.contains("streamGenerateContent") {
            generate_response()
        } else if url.contains("generateAccessToken") {
            Reply::with_status(
                200,
                json!({"accessToken": "impersonated-token", "expireTime": "2099-01-01T00:00:00Z"})
                    .to_string(),
            )
        } else if url == "https://subject.example/token" {
            Reply::with_status(200, json!({"jwt": "subject-from-url"}).to_string())
        } else if url == "https://sts.googleapis.com/v1/token" {
            Reply::with_status(
                200,
                json!({"access_token": "sts-token", "expires_in": 3600}).to_string(),
            )
        } else {
            token()
        }
    })
}

#[tokio::test]
async fn impersonates_a_target_service_account_with_the_source_credential() {
    let home = Home::new("impersonated");
    let source = user_file(&home, "source.json");
    let _ = source;
    home.write(
        "imp.json",
        &json!({
            "type": "impersonated_service_account",
            "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/target@test-project.iam.gserviceaccount.com:generateAccessToken",
            "delegates": ["chain@test-project.iam.gserviceaccount.com"],
            "source_credentials": {"type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "r"},
        })
        .to_string(),
    );
    let script = by_url(token_ok);
    let path = home.path().join("imp.json");
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path.to_string_lossy())],
    ))
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    assert_eq!(requests[0].url, TOKEN_URL);
    let iam = &requests[1];
    assert_eq!(
        iam.url,
        "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/target@test-project.iam.gserviceaccount.com:generateAccessToken"
    );
    assert_eq!(iam.headers["authorization"], "Bearer adc-token");
    let body: Value = serde_json::from_slice(&iam.body_bytes.clone().expect("body")).expect("json");
    assert_eq!(
        body["scope"],
        json!(["https://www.googleapis.com/auth/cloud-platform"])
    );
    assert_eq!(body["lifetime"], "3600s");
    assert_eq!(
        body["delegates"],
        json!(["chain@test-project.iam.gserviceaccount.com"])
    );
    assert_eq!(
        requests[2].headers["authorization"],
        "Bearer impersonated-token"
    );
}

#[tokio::test]
async fn reports_impersonation_failures_with_status_and_code_only() {
    let home = Home::new("impersonation-denied");
    home.write(
        "imp.json",
        &json!({
            "type": "impersonated_service_account",
            "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/t@x.iam.gserviceaccount.com:generateAccessToken",
            "source_credentials": {"type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "r"},
        })
        .to_string(),
    );
    let script = Script::new(|_, request| {
        if request.url.contains("generateAccessToken") {
            Reply::with_status(
                403,
                json!({"error": {"status": "PERMISSION_DENIED", "message": "echo SECRET-VALUE"}})
                    .to_string(),
            )
        } else {
            token_ok()
        }
    });
    let path = home.path().join("imp.json");
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path.to_string_lossy())],
    ))
    .await;
    assert_eq!(message["stopReason"], "error");
    assert_eq!(
        message["errorMessage"],
        "unable to impersonate: PERMISSION_DENIED (HTTP 403)"
    );
}

fn external_file(home: &Home, source: Value, extra: Value) -> String {
    let mut file = json!({
        "type": "external_account",
        "audience": "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/p/providers/q",
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "token_url": "https://sts.googleapis.com/v1/token",
        "credential_source": source,
    });
    for (key, value) in extra.as_object().into_iter().flatten() {
        file[key] = value.clone();
    }
    home.write("external.json", &file.to_string());
    home.path()
        .join("external.json")
        .to_string_lossy()
        .into_owned()
}

#[tokio::test]
async fn exchanges_a_file_subject_token_through_sts_and_impersonates() {
    let home = Home::new("external-file");
    home.write("subject.txt", "subject-from-file");
    let path = external_file(
        &home,
        json!({"file": "subject.txt"}),
        json!({
            "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/t@x.iam.gserviceaccount.com:generateAccessToken",
            "service_account_impersonation": {"token_lifetime_seconds": 1800},
            "client_id": "cid", "client_secret": "csecret",
        }),
    );
    let script = by_url(token_ok);
    let mut options = options(&script, &[("GOOGLE_APPLICATION_CREDENTIALS", &path)]);
    options.stream.working_dir = Some(home.path().to_owned());
    let message = run(options).await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    let sts = &requests[0];
    assert_eq!(sts.url, "https://sts.googleapis.com/v1/token");
    assert_eq!(
        sts.headers["authorization"],
        format!("Basic {}", STANDARD.encode("cid:csecret"))
    );
    let fields = form(sts);
    assert_eq!(
        fields["grant_type"],
        "urn:ietf:params:oauth:grant-type:token-exchange"
    );
    assert_eq!(fields["subject_token"], "subject-from-file");
    assert_eq!(
        fields["requested_token_type"],
        "urn:ietf:params:oauth:token-type:access_token"
    );
    assert_eq!(
        fields["scope"],
        "https://www.googleapis.com/auth/cloud-platform"
    );
    let iam: Value =
        serde_json::from_slice(&requests[1].body_bytes.clone().expect("body")).expect("json");
    assert_eq!(requests[1].headers["authorization"], "Bearer sts-token");
    assert_eq!(iam["lifetime"], "1800s");
    assert_eq!(
        requests[2].headers["authorization"],
        "Bearer impersonated-token"
    );
}

#[tokio::test]
async fn reads_a_json_subject_token_from_a_url_and_sends_the_workforce_user_project() {
    let home = Home::new("external-url");
    let path = external_file(
        &home,
        json!({"url": "https://subject.example/token", "headers": {"X-Test": "1"},
            "format": {"type": "json", "subject_token_field_name": "jwt"}}),
        json!({
            "audience": "//iam.googleapis.com/locations/global/workforcePools/pool/providers/prov",
            "workforce_pool_user_project": "billing-project",
        }),
    );
    let script = by_url(token_ok);
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path)],
    ))
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    assert_eq!(requests[0].url, "https://subject.example/token");
    assert_eq!(requests[0].headers["x-test"], "1");
    let fields = form(&requests[1]);
    assert_eq!(fields["subject_token"], "subject-from-url");
    assert_eq!(fields["options"], "{\"userProject\":\"billing-project\"}");
    assert!(!requests[1].headers.contains_key("authorization"));
    assert_eq!(requests[2].headers["authorization"], "Bearer sts-token");
}

#[cfg(unix)]
fn executable(home: &Home, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    home.write("provider.sh", &format!("#!/bin/sh\n{body}\n"));
    let path = home.path().join("provider.sh");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path.to_string_lossy().into_owned()
}

#[cfg(unix)]
#[tokio::test]
async fn runs_an_allowed_executable_with_the_session_environment_and_working_dir() {
    let home = Home::new("external-exec");
    let program = executable(
        &home,
        "printf '{\"version\":1,\"success\":true,\"token_type\":\"urn:ietf:params:oauth:token-type:jwt\",\"id_token\":\"%s|%s|%s\"}' \"$GOOGLE_EXTERNAL_ACCOUNT_AUDIENCE\" \"${MARKER:-unset}\" \"${HOME:-nohome}\"",
    );
    let path = external_file(
        &home,
        json!({"executable": {"command": program, "timeout_millis": 5000}}),
        json!({}),
    );
    let script = by_url(token_ok);
    let mut options = options(
        &script,
        &[
            ("GOOGLE_APPLICATION_CREDENTIALS", &path),
            ("GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES", "1"),
            ("MARKER", "from-session"),
        ],
    );
    options.stream.working_dir = Some(home.path().to_owned());
    options.stream.spawn_env = Some(Arc::new(vec![("PATH".into(), "/usr/bin:/bin".into())]));
    let message = run(options).await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let fields = form(&script.requests()[0]);
    assert_eq!(
        fields["subject_token"],
        "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/p/providers/q|from-session|nohome"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_executables_unless_explicitly_allowed_and_reports_only_the_exit_code() {
    let home = Home::new("external-denied");
    let program = executable(&home, "echo SECRET-VALUE; exit 3");
    let path = external_file(
        &home,
        json!({"executable": {"command": program}}),
        json!({}),
    );
    let script = by_url(token_ok);
    let denied = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path)],
    ))
    .await;
    assert!(
        denied["errorMessage"]
            .as_str()
            .unwrap_or_default()
            .contains("GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES"),
        "{denied}"
    );
    let failed = run(options(
        &script,
        &[
            ("GOOGLE_APPLICATION_CREDENTIALS", &path),
            ("GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES", "1"),
        ],
    ))
    .await;
    assert_eq!(
        failed["errorMessage"],
        "The executable failed with exit code: 3."
    );
    assert!(script.requests().is_empty());
}

fn aws_file(home: &Home) -> String {
    external_file(
        home,
        json!({
            "environment_id": "aws1",
            "region_url": "http://169.254.169.254/latest/meta-data/placement/availability-zone",
            "url": "http://169.254.169.254/latest/meta-data/iam/security-credentials",
            "regional_cred_verification_url": "https://sts.{region}.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15",
            "imdsv2_session_token_url": "http://169.254.169.254/latest/api/token",
        }),
        json!({"subject_token_type": "urn:ietf:params:aws:token-type:aws4_request"}),
    )
}

fn decode_aws_subject(token: &str) -> Value {
    let decoded = url::form_urlencoded::parse(format!("x={token}").as_bytes())
        .next()
        .map(|(_, value)| value.into_owned())
        .expect("decoded");
    serde_json::from_str(&decoded).expect("json")
}

fn header<'a>(subject: &'a Value, name: &str) -> &'a str {
    subject["headers"]
        .as_array()
        .expect("headers")
        .iter()
        .find(|entry| entry["key"] == name)
        .and_then(|entry| entry["value"].as_str())
        .unwrap_or_else(|| panic!("missing {name}"))
}

#[tokio::test]
async fn serializes_a_signed_get_caller_identity_request_from_session_environment_keys() {
    let home = Home::new("external-aws-env");
    let path = aws_file(&home);
    let script = by_url(token_ok);
    let message = run(options(
        &script,
        &[
            ("GOOGLE_APPLICATION_CREDENTIALS", &path),
            ("AWS_REGION", "eu-west-1"),
            ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
            (
                "AWS_SECRET_ACCESS_KEY",
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            ),
            ("AWS_SESSION_TOKEN", "session-token"),
        ],
    ))
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    let sts = &requests[0];
    assert_eq!(sts.url, "https://sts.googleapis.com/v1/token");
    let fields = form(sts);
    assert_eq!(
        fields["subject_token_type"],
        "urn:ietf:params:aws:token-type:aws4_request"
    );
    let subject = decode_aws_subject(&fields["subject_token"]);
    assert_eq!(subject["method"], "POST");
    assert_eq!(
        subject["url"],
        "https://sts.eu-west-1.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15"
    );
    assert_eq!(header(&subject, "host"), "sts.eu-west-1.amazonaws.com");
    assert_eq!(header(&subject, "x-amz-security-token"), "session-token");
    assert_eq!(
        header(&subject, "x-goog-cloud-target-resource"),
        "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/p/providers/q"
    );
    let authorization = header(&subject, "authorization");
    assert!(
        authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"),
        "{authorization}"
    );
    assert!(authorization.contains("/eu-west-1/sts/aws4_request"));
    assert!(authorization.contains("SignedHeaders=host;x-amz-date;x-amz-security-token,"));
    assert_eq!(requests.len(), 2);
}

#[tokio::test]
async fn reads_the_aws_region_and_credentials_from_instance_metadata_with_an_imdsv2_token() {
    let home = Home::new("external-aws-imds");
    let path = aws_file(&home);
    let script = Script::new(|_, request| {
        let url = request.url.as_str();
        let authorized = request
            .headers
            .get("x-aws-ec2-metadata-token")
            .is_some_and(|token| token == "imds-session");
        if url.ends_with("/latest/api/token") {
            Reply::with_status(200, "imds-session")
        } else if url.contains("169.254.169.254") && !authorized {
            Reply::with_status(401, "Unauthorized")
        } else if url.ends_with("/availability-zone") {
            Reply::with_status(200, "us-east-2b")
        } else if url.ends_with("/security-credentials") {
            Reply::with_status(200, "role-name")
        } else if url.ends_with("/security-credentials/role-name") {
            Reply::with_status(200, json!({"AccessKeyId": "ASIAIMDS", "SecretAccessKey": "secret", "Token": "imds-token"}).to_string())
        } else if url.contains("streamGenerateContent") {
            generate_response()
        } else {
            Reply::with_status(
                200,
                json!({"access_token": "sts-token", "expires_in": 3600}).to_string(),
            )
        }
    });
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path)],
    ))
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let requests = script.requests();
    assert_eq!(requests[0].method, "PUT");
    assert_eq!(
        requests[0].headers["x-aws-ec2-metadata-token-ttl-seconds"],
        "300"
    );
    assert_eq!(
        requests[1].headers["x-aws-ec2-metadata-token"],
        "imds-session"
    );
    let sts = requests
        .iter()
        .find(|request| request.url == "https://sts.googleapis.com/v1/token")
        .expect("sts");
    let subject = decode_aws_subject(&form(sts)["subject_token"]);
    assert_eq!(
        subject["url"],
        "https://sts.us-east-2.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15"
    );
    assert!(header(&subject, "authorization").contains("Credential=ASIAIMDS/"));
    assert_eq!(header(&subject, "x-amz-security-token"), "imds-token");
}

#[tokio::test]
async fn rejects_unsupported_aws_versions_and_missing_verification_urls() {
    let home = Home::new("external-aws-bad");
    for (source, expected) in [
        (
            json!({"environment_id": "aws2", "regional_cred_verification_url": "https://sts.{region}.amazonaws.com"}),
            "aws version \"2\" is not supported in the current build.",
        ),
        (
            json!({"environment_id": "aws1"}),
            "No valid AWS \"credential_source\" provided",
        ),
    ] {
        let path = external_file(&home, source, json!({}));
        let script = by_url(token_ok);
        let message = run(options(
            &script,
            &[("GOOGLE_APPLICATION_CREDENTIALS", &path)],
        ))
        .await;
        assert_eq!(message["errorMessage"], expected);
        assert!(script.requests().is_empty());
    }
}

#[tokio::test]
async fn reads_camel_case_aws_credential_source_fields() {
    let home = Home::new("external-aws-camel");
    let path = external_file(
        &home,
        json!({
            "environmentId": "aws1",
            "regionalCredVerificationUrl": "https://sts.{region}.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15",
        }),
        json!({"subject_token_type": "urn:ietf:params:aws:token-type:aws4_request"}),
    );
    let script = by_url(token_ok);
    let message = run(options(
        &script,
        &[
            ("GOOGLE_APPLICATION_CREDENTIALS", &path),
            ("AWS_REGION", "eu-west-1"),
            ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
            ("AWS_SECRET_ACCESS_KEY", "secret"),
        ],
    ))
    .await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    let subject = decode_aws_subject(&form(&script.requests()[0])["subject_token"]);
    assert_eq!(
        subject["url"],
        "https://sts.eu-west-1.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15"
    );
}

#[tokio::test]
async fn fails_when_the_instance_metadata_credentials_have_no_usable_keys() {
    let home = Home::new("external-aws-empty-keys");
    let path = aws_file(&home);
    let script = Script::new(|_, request| {
        let url = request.url.as_str();
        if url.ends_with("/latest/api/token") {
            Reply::with_status(200, "t")
        } else if url.ends_with("/availability-zone") {
            Reply::with_status(200, "us-east-2b")
        } else if url.ends_with("/security-credentials") {
            Reply::with_status(200, "role-name")
        } else {
            Reply::with_status(
                200,
                json!({"Token": "only-token", "AccessKeyId": ""}).to_string(),
            )
        }
    });
    let message = run(options(
        &script,
        &[("GOOGLE_APPLICATION_CREDENTIALS", &path)],
    ))
    .await;
    assert_eq!(message["stopReason"], "error");
    let text = message["errorMessage"].as_str().unwrap_or_default();
    assert!(text.contains("no usable access key"), "{text}");
    assert!(!text.contains("only-token"));
    assert!(
        script
            .requests()
            .iter()
            .all(|request| !request.url.contains("sts.googleapis.com"))
    );
}

#[tokio::test]
async fn treats_an_empty_environment_id_as_a_non_aws_source() {
    let home = Home::new("external-aws-empty-id");
    home.write("subject.txt", "plain-subject");
    let path = external_file(
        &home,
        json!({"environment_id": "", "file": "subject.txt"}),
        json!({}),
    );
    let script = by_url(token_ok);
    let mut options = options(&script, &[("GOOGLE_APPLICATION_CREDENTIALS", &path)]);
    options.stream.working_dir = Some(home.path().to_owned());
    let message = run(options).await;
    assert_eq!(message["stopReason"], "stop", "{message}");
    assert_eq!(
        form(&script.requests()[0])["subject_token"],
        "plain-subject"
    );
}
