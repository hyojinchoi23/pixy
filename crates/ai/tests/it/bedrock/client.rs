use std::{
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use pixy_ai::{
    types::{Model, SimpleStreamOptions},
    utils::{
        http::{Fetch, HttpRequest},
        identity::{UserAgentMode, UserAgentName},
    },
};
use pixy_identity::{APP_VERSION, PROVIDER_USER_AGENT_SHORT, PROVIDER_USER_AGENT_VERSION_PREFIX};

use super::{builtin, collect_simple, hello, ok_script, options, run, with};
use crate::provider_support::{Reply, Script};

const ENV_KEYS: [(&str, &str); 2] = [
    ("AWS_ACCESS_KEY_ID", "AKIAEXAMPLE"),
    ("AWS_SECRET_ACCESS_KEY", "secretexample"),
];

struct AwsDir(PathBuf);

impl AwsDir {
    fn new(name: &str, credentials: &str, config: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let dir = tempfile::env::temp_dir().join(format!(
            "pixy-bedrock-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("credentials"), credentials).expect("credentials");
        std::fs::write(dir.join("config"), config).expect("config");
        Self(dir)
    }

    fn env(&self) -> [(&'static str, String); 2] {
        [
            (
                "AWS_SHARED_CREDENTIALS_FILE",
                self.0.join("credentials").to_string_lossy().into_owned(),
            ),
            (
                "AWS_CONFIG_FILE",
                self.0.join("config").to_string_lossy().into_owned(),
            ),
        ]
    }
}

impl Drop for AwsDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PROFILES: &str = "[explicit-profile]\naws_access_key_id = PROFILEKEY\naws_secret_access_key = profilesecret\n\n[scoped-profile]\naws_access_key_id = SCOPEDKEY\naws_secret_access_key = scopedsecret\n\n[ambient-profile]\naws_access_key_id = AMBIENTKEY\naws_secret_access_key = ambientsecret\n\n[bedrock-profile]\naws_access_key_id = BEDROCKKEY\naws_secret_access_key = bedrocksecret\n\n[scoped-bedrock-profile]\naws_access_key_id = SCOPEDBEDROCKKEY\naws_secret_access_key = scopedbedrocksecret\n";

async fn request(
    model: &Model,
    edit: impl FnOnce(&mut pixy_ai::api::bedrock_converse_stream::BedrockOptions),
) -> HttpRequest {
    let script = ok_script();
    let fetch: Arc<dyn Fetch> = script.clone();
    run(model, hello(), fetch, |options| {
        options.stream.api_key = None;
        edit(options);
    })
    .await;
    script.requests().into_iter().next().expect("request")
}

fn env(
    options: &mut pixy_ai::api::bedrock_converse_stream::BedrockOptions,
    pairs: &[(&str, &str)],
) {
    for (name, value) in pairs {
        options.stream.env.insert((*name).into(), (*value).into());
    }
}

fn session(
    options: &mut pixy_ai::api::bedrock_converse_stream::BedrockOptions,
    pairs: &[(&str, &str)],
) {
    for (name, value) in pairs {
        options
            .stream
            .session_env
            .insert((*name).into(), (*value).into());
    }
}

fn credential(request: &HttpRequest) -> String {
    let authorization = &request.headers["authorization"];
    authorization
        .split("Credential=")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .expect("credential")
        .to_owned()
}

fn access_key(request: &HttpRequest) -> String {
    credential(request)
        .split('/')
        .next()
        .expect("key")
        .to_owned()
}

fn scope_region(request: &HttpRequest) -> String {
    credential(request)
        .split('/')
        .nth(2)
        .expect("region")
        .to_owned()
}

fn host(request: &HttpRequest) -> String {
    reqwest::Url::parse(&request.url)
        .expect("url")
        .host_str()
        .expect("host")
        .to_owned()
}

fn opus() -> Model {
    builtin("us.anthropic.claude-opus-4-8")
}

#[tokio::test]
async fn prefers_explicit_and_scoped_profiles_over_ambient_aws_access_keys() {
    let dir = AwsDir::new("priority", PROFILES, "");
    for (profile, expected) in [
        ("explicit-profile", "PROFILEKEY"),
        ("scoped-profile", "SCOPEDKEY"),
    ] {
        let request = request(&opus(), |options| {
            env(options, &ENV_KEYS);
            for (name, value) in dir.env() {
                options.stream.env.insert(name.into(), value);
            }
            options.profile = Some(profile.into());
        })
        .await;
        assert_eq!(access_key(&request), expected);
    }
}

#[tokio::test]
async fn uses_ambient_aws_access_keys_when_no_profile_is_configured() {
    let request = request(&opus(), |options| env(options, &ENV_KEYS)).await;
    assert_eq!(access_key(&request), "AKIAEXAMPLE");
}

#[tokio::test]
async fn keeps_ambient_aws_access_keys_when_a_proxy_is_set() {
    let request = request(&opus(), |options| {
        env(options, &ENV_KEYS);
        env(options, &[("HTTPS_PROXY", "http://127.0.0.1:9")]);
    })
    .await;
    assert_eq!(access_key(&request), "AKIAEXAMPLE");
}

#[tokio::test]
async fn uses_ambient_aws_access_keys_when_only_an_ambient_profile_is_set() {
    let dir = AwsDir::new(
        "ambient",
        PROFILES,
        "[profile ambient-profile]\nregion = ap-south-1\n",
    );
    let request = request(&opus(), |options| {
        env(options, &ENV_KEYS);
        session(options, &[("AWS_PROFILE", "ambient-profile")]);
        for (name, value) in dir.env() {
            options.stream.env.insert(name.into(), value);
        }
    })
    .await;
    assert_eq!(access_key(&request), "AKIAEXAMPLE");
}

#[tokio::test]
async fn prefers_a_caller_profile_over_static_keys_that_come_from_the_session_environment() {
    let dir = AwsDir::new("session-keys", PROFILES, "");
    let request = request(&opus(), |options| {
        session(options, &ENV_KEYS);
        env(options, &[("AWS_PROFILE", "scoped-profile")]);
        for (name, value) in dir.env() {
            options.stream.env.insert(name.into(), value);
        }
    })
    .await;
    assert_eq!(access_key(&request), "SCOPEDKEY");
}

#[tokio::test]
async fn keeps_the_catalog_region_when_only_a_scoped_profile_is_stored() {
    let model = builtin("eu.anthropic.claude-sonnet-4-5-20250929-v1:0");
    let dir = AwsDir::new("scoped-region", PROFILES, "");
    let request = request(&model, |options| {
        env(options, &[("AWS_PROFILE", "scoped-bedrock-profile")]);
        for (name, value) in dir.env() {
            options.stream.env.insert(name.into(), value);
        }
    })
    .await;
    assert_eq!(host(&request), "bedrock-runtime.eu-central-1.amazonaws.com");
    assert_eq!(access_key(&request), "SCOPEDBEDROCKKEY");
}

#[tokio::test]
async fn uses_the_session_region_for_built_in_models() {
    let model = builtin("eu.anthropic.claude-sonnet-4-5-20250929-v1:0");
    let request = request(&model, |options| {
        env(options, &ENV_KEYS);
        session(options, &[("AWS_REGION", "ap-south-1")]);
    })
    .await;
    assert_eq!(host(&request), "bedrock-runtime.ap-south-1.amazonaws.com");
}

async fn failure(
    edit: impl FnOnce(&mut pixy_ai::api::bedrock_converse_stream::BedrockOptions),
) -> (String, Vec<HttpRequest>) {
    let script = ok_script();
    let fetch: Arc<dyn Fetch> = script.clone();
    let (_, result) = run(&opus(), hello(), fetch, |options| {
        options.stream.api_key = None;
        edit(options);
    })
    .await;
    assert_eq!(result["stopReason"], "error", "{result}");
    (
        result["errorMessage"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        script.requests(),
    )
}

#[tokio::test]
async fn refuses_to_send_container_credentials_to_a_plain_http_remote_host() {
    let (message, requests) = failure(|options| {
        env(
            options,
            &[
                (
                    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                    "http://credentials.example.com/role",
                ),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "container-secret"),
            ],
        );
    })
    .await;
    assert!(message.contains("not accepted"), "{message}");
    assert!(requests.is_empty());
}

#[tokio::test]
async fn sends_container_credentials_requests_only_to_https_loopback_or_container_hosts() {
    for url in [
        "https://credentials.example.com/role",
        "http://127.0.0.1:8080/role",
        "http://localhost/role",
        "http://169.254.170.23/role",
        "http://[::1]/role",
    ] {
        let (_, requests) = failure(|options| {
            env(
                options,
                &[
                    ("AWS_CONTAINER_CREDENTIALS_FULL_URI", url),
                    ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "container-secret"),
                ],
            );
        })
        .await;
        assert_eq!(requests.len(), 1, "{url}");
        assert_eq!(requests[0].url, url);
        assert_eq!(requests[0].headers["authorization"], "container-secret");
    }
}

#[tokio::test]
async fn reads_the_container_authorization_token_from_its_file() {
    let dir = AwsDir::new("token-file", "", "");
    let path = dir.0.join("token");
    std::fs::write(&path, "file-secret\n").expect("token file");
    let path = path.to_string_lossy().into_owned();
    let (_, requests) = failure(|options| {
        env(
            options,
            &[
                (
                    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                    "https://credentials.example.com/role",
                ),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", &path),
            ],
        );
    })
    .await;
    assert_eq!(requests[0].headers["authorization"], "file-secret");
}

#[tokio::test]
async fn prefers_the_container_token_file_over_the_container_token_variable() {
    let dir = AwsDir::new("token-priority", "", "");
    let path = dir.0.join("token");
    std::fs::write(&path, "file-secret\n").expect("token file");
    let path = path.to_string_lossy().into_owned();
    let (_, requests) = failure(|options| {
        env(
            options,
            &[
                (
                    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                    "https://credentials.example.com/role",
                ),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "variable-secret"),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", &path),
            ],
        );
    })
    .await;
    assert_eq!(requests[0].headers["authorization"], "file-secret");
}

#[tokio::test]
async fn rejects_container_credential_responses_that_are_redirects_or_incomplete() {
    for (status, body) in [
        (
            302,
            r#"{"AccessKeyId":"A","SecretAccessKey":"S","Token":"T","Expiration":"2030-01-01T00:00:00Z"}"#,
        ),
        (
            200,
            r#"{"AccessKeyId":"A","SecretAccessKey":"S","Expiration":"2030-01-01T00:00:00Z"}"#,
        ),
    ] {
        let script = Script::new(move |_, _| Reply::with_status(status, body));
        let fetch: Arc<dyn Fetch> = script.clone();
        let (_, result) = run(&opus(), hello(), fetch, |options| {
            options.stream.api_key = None;
            env(
                options,
                &[
                    (
                        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                        "https://credentials.example.com/role",
                    ),
                    ("AWS_REGION", "us-east-1"),
                ],
            );
        })
        .await;
        assert_eq!(result["stopReason"], "error", "{status}");
        assert!(
            result["errorMessage"]
                .as_str()
                .unwrap_or_default()
                .contains("Invalid response received from instance metadata service"),
            "{result}"
        );
        assert_eq!(script.requests().len(), 1, "{status}");
    }
}

#[tokio::test]
async fn does_not_resolve_relative_aws_file_paths_against_the_process_cwd() {
    for variable in ["AWS_CONFIG_FILE", "AWS_SHARED_CREDENTIALS_FILE"] {
        let (message, requests) = failure(|options| {
            env(
                options,
                &[
                    ("AWS_PROFILE", "default"),
                    ("AWS_REGION", "us-east-1"),
                    (variable, "relative/aws-file"),
                ],
            );
        })
        .await;
        assert!(message.contains("must be an absolute path"), "{message}");
        assert!(message.contains(variable), "{message}");
        assert!(requests.is_empty());
    }
}

#[tokio::test]
async fn resolves_role_profiles_through_their_source_profile_instead_of_their_own_static_keys() {
    let dir = AwsDir::new(
        "role",
        "[assumed]\naws_access_key_id = BASEKEY\naws_secret_access_key = basesecret\nrole_arn = arn:aws:iam::1:role/r\nsource_profile = base\n",
        "",
    );
    let (message, requests) = failure(|options| {
        env(
            options,
            &[("AWS_PROFILE", "assumed"), ("AWS_REGION", "us-east-1")],
        );
        for (name, value) in dir.env() {
            options.stream.env.insert(name.into(), value);
        }
    })
    .await;
    assert!(message.contains("[base]"), "{message}");
    assert!(requests.is_empty());
}

#[test]
fn assigns_eu_central_1_runtime_urls_to_built_in_eu_inference_profiles() {
    let model = builtin("eu.anthropic.claude-sonnet-4-5-20250929-v1:0");
    assert_eq!(
        model.base_url,
        "https://bedrock-runtime.eu-central-1.amazonaws.com"
    );
}

#[tokio::test]
async fn does_not_pin_standard_aws_endpoints_when_aws_region_is_configured() {
    let request = request(&opus(), |options| env(options, &ENV_KEYS)).await;
    assert_eq!(host(&request), "bedrock-runtime.us-east-1.amazonaws.com");
    let request = request_with_region(&opus(), "us-east-2").await;
    assert_eq!(host(&request), "bedrock-runtime.us-east-2.amazonaws.com");
    assert_eq!(scope_region(&request), "us-east-2");
}

async fn request_with_region(model: &Model, region: &str) -> HttpRequest {
    let region = region.to_owned();
    request(model, move |options| {
        env(options, &ENV_KEYS);
        env(options, &[("AWS_REGION", &region)]);
    })
    .await
}

#[tokio::test]
async fn derives_region_from_a_built_in_eu_endpoint_when_no_region_or_profile_is_configured() {
    let model = builtin("eu.anthropic.claude-sonnet-4-5-20250929-v1:0");
    let request = request(&model, |options| env(options, &ENV_KEYS)).await;
    assert_eq!(host(&request), "bedrock-runtime.eu-central-1.amazonaws.com");
    assert_eq!(scope_region(&request), "eu-central-1");
}

#[tokio::test]
async fn handles_missing_regions_for_explicit_scoped_and_ambient_profiles() {
    let model = builtin("eu.anthropic.claude-sonnet-4-5-20250929-v1:0");
    let dir = AwsDir::new(
        "regions",
        PROFILES,
        "[profile ambient-bedrock-profile]\nregion = ap-south-1\n",
    );
    for profile in ["bedrock-profile", "scoped-bedrock-profile"] {
        let request = request(&model, |options| {
            for (name, value) in dir.env() {
                options.stream.env.insert(name.into(), value);
            }
            options.profile = Some(profile.into());
        })
        .await;
        assert_eq!(host(&request), "bedrock-runtime.eu-central-1.amazonaws.com");
        assert_eq!(scope_region(&request), "eu-central-1");
    }
    let credentials = format!(
        "{PROFILES}\n[ambient-bedrock-profile]\naws_access_key_id = AMBIENTKEY\naws_secret_access_key = ambientsecret\n"
    );
    let dir = AwsDir::new(
        "ambient-region",
        &credentials,
        "[profile ambient-bedrock-profile]\nregion = ap-south-1\n",
    );
    let request = request(&model, |options| {
        session(options, &[("AWS_PROFILE", "ambient-bedrock-profile")]);
        for (name, value) in dir.env() {
            options.stream.env.insert(name.into(), value);
        }
    })
    .await;
    assert_eq!(host(&request), "bedrock-runtime.ap-south-1.amazonaws.com");
    assert_eq!(scope_region(&request), "ap-south-1");
    assert_eq!(access_key(&request), "AMBIENTKEY");
}

#[tokio::test]
async fn still_passes_custom_bedrock_endpoints_through() {
    let model = Model {
        base_url: "https://bedrock-vpc.example.com".into(),
        ..opus()
    };
    let request = request(&model, |options| {
        env(options, &ENV_KEYS);
        env(options, &[("AWS_REGION", "us-west-2")]);
    })
    .await;
    assert_eq!(host(&request), "bedrock-vpc.example.com");
    assert_eq!(scope_region(&request), "us-west-2");
}

#[tokio::test]
async fn extracts_region_from_inference_profile_arns_regardless_of_aws_region() {
    for (id, region) in [
        (
            "arn:aws:bedrock:us-west-2:123456789012:application-inference-profile/abc123",
            "us-west-2",
        ),
        (
            "arn:aws-us-gov:bedrock:us-gov-west-1:123456789012:application-inference-profile/abc123",
            "us-gov-west-1",
        ),
    ] {
        let model = with(&opus(), id, &opus().name);
        let request = request(&model, |options| {
            env(options, &ENV_KEYS);
            env(options, &[("AWS_REGION", "us-east-1")]);
        })
        .await;
        assert_eq!(scope_region(&request), region, "{id}");
    }
}

#[tokio::test]
async fn preserves_ambient_aws_auth_for_custom_model_ids() {
    let dir = AwsDir::new(
        "custom-id",
        PROFILES,
        "[profile bedrock-profile]\nregion = us-east-1\n",
    );
    let model = with(
        &opus(),
        "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/example",
        &opus().name,
    );
    let request = request(&model, |options| {
        env(options, &[("AWS_PROFILE", "bedrock-profile")]);
        for (name, value) in dir.env() {
            options.stream.env.insert(name.into(), value);
        }
    })
    .await;
    assert_eq!(access_key(&request), "BEDROCKKEY");
    assert!(!request.headers["authorization"].starts_with("Bearer"));
}

#[tokio::test]
async fn sends_a_compact_product_user_agent_and_preserves_overrides() {
    let model = opus();
    let default = format!("{PROVIDER_USER_AGENT_VERSION_PREFIX}{APP_VERSION}");
    for (mode, header, expected) in [
        (None, None, default.as_str()),
        (
            Some(UserAgentMode::Named(UserAgentName::Short)),
            None,
            PROVIDER_USER_AGENT_SHORT,
        ),
        (
            Some(UserAgentMode::Custom {
                custom: "identity-agent".into(),
            }),
            None,
            "identity-agent",
        ),
        (None, Some("caller-agent"), "caller-agent"),
    ] {
        let request = request(&model, |options| {
            options.stream.api_key = Some("test-token".into());
            options.stream.identity.user_agent = mode;
            if let Some(value) = header {
                options
                    .stream
                    .headers
                    .insert("User-Agent".into(), Some(value.into()));
            }
        })
        .await;
        let sent = &request.headers["user-agent"];
        if header.is_some() {
            assert_eq!(sent, expected);
        } else {
            assert_eq!(sent.split_ascii_whitespace().last(), Some(expected));
        }
    }
}

#[tokio::test]
async fn uses_the_generic_api_key_option_as_a_bedrock_bearer_token() {
    let script = ok_script();
    let fetch: Arc<dyn Fetch> = script.clone();
    run(&opus(), hello(), fetch, |options| {
        options.stream.api_key = Some("bedrock-api-key".into());
    })
    .await;
    let request = script.requests().remove(0);
    assert_eq!(request.headers["authorization"], "Bearer bedrock-api-key");
    assert!(!request.headers.contains_key("x-amz-date"));
}

#[tokio::test]
async fn skips_signing_with_dummy_credentials_when_aws_bedrock_skip_auth_is_set() {
    let request = request(&opus(), |options| {
        env(options, &[("AWS_BEDROCK_SKIP_AUTH", "1")]);
        options.stream.api_key = Some("ignored-token".into());
    })
    .await;
    assert_eq!(access_key(&request), "dummy-access-key");
}

#[tokio::test]
async fn fails_without_any_credential_source() {
    let script = ok_script();
    let fetch: Arc<dyn Fetch> = script.clone();
    let (_, result) = run(&opus(), hello(), fetch, |options| {
        options.stream.api_key = None;
        env(options, &[("AWS_EC2_METADATA_DISABLED", "true")]);
    })
    .await;
    assert_eq!(result["stopReason"], "error");
    assert_eq!(
        result["errorMessage"],
        "Could not load credentials from any providers"
    );
    assert!(script.requests().is_empty());
}

fn custom_header_options(
    headers: &[(&str, &str)],
) -> impl FnOnce(&mut pixy_ai::api::bedrock_converse_stream::BedrockOptions) {
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect();
    move |options| {
        env(options, &ENV_KEYS);
        for (name, value) in headers {
            options.stream.headers.insert(name, Some(value));
        }
    }
}

#[tokio::test]
async fn injects_the_caller_header_before_signing() {
    let request = request(&opus(), custom_header_options(&[("x-custom", "v")])).await;
    assert_eq!(request.headers["x-custom"], "v");
    assert!(request.headers["authorization"].contains("x-custom"));
}

#[tokio::test]
async fn skips_reserved_headers_case_insensitively_while_applying_allowed_ones() {
    let request = request(
        &opus(),
        custom_header_options(&[
            ("authorization", "evil"),
            ("x-amz-date", "evil"),
            ("x-allowed", "ok"),
            ("Authorization", "evil2"),
            ("X-Amz-Date", "evil2"),
            ("HOST", "evil3"),
        ]),
    )
    .await;
    assert_eq!(request.headers["x-allowed"], "ok");
    assert!(request.headers["authorization"].starts_with("AWS4-HMAC-SHA256"));
    assert_ne!(request.headers["x-amz-date"], "evil");
    assert!(!request.headers.contains_key("host"));
    assert!(
        request
            .headers
            .keys()
            .all(|name| name == &name.to_lowercase())
    );
}

#[tokio::test]
async fn adds_no_headers_when_none_are_configured() {
    let plain = request(&opus(), custom_header_options(&[])).await;
    let names: Vec<&String> = plain.headers.keys().collect();
    for name in names {
        assert!(!name.starts_with("x-custom"), "{name}");
    }
    let empty = request(&opus(), |options| {
        env(options, &ENV_KEYS);
        options.stream.headers = Default::default();
    })
    .await;
    assert_eq!(
        plain.headers.keys().collect::<Vec<_>>(),
        empty.headers.keys().collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn stream_simple_forwards_headers_end_to_end() {
    let script = ok_script();
    let mut stream = options(|options| {
        env(options, &ENV_KEYS);
        options.stream.api_key = None;
    })
    .stream;
    stream.fetch = Some(script.clone() as Arc<dyn Fetch>);
    stream.headers.insert("x-custom".into(), Some("v".into()));
    let simple = SimpleStreamOptions {
        stream,
        ..Default::default()
    };
    let _ = collect_simple(Arc::new(opus()), hello(), simple).await;
    let request = script.requests().remove(0);
    assert_eq!(request.headers["x-custom"], "v");
    assert!(request.headers["authorization"].contains("x-custom"));
}
