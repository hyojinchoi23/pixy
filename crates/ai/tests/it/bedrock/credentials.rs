use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use pixy_ai::{
    api::bedrock_converse_stream::BedrockOptions,
    utils::http::{Fetch, HttpRequest},
};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::{builtin, event, hello, reply, run};
use crate::provider_support::{Reply, Script};

const ASSUMED_XML: &str = "<AssumeRoleResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><AssumeRoleResult><Credentials><AccessKeyId>ASIAASSUMED</AccessKeyId><SecretAccessKey>assumedsecret</SecretAccessKey><SessionToken>assumedtoken</SessionToken><Expiration>2030-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleResult></AssumeRoleResponse>";
const WEB_IDENTITY_XML: &str = "<AssumeRoleWithWebIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>ASIAWEBID</AccessKeyId><SecretAccessKey>webidsecret</SecretAccessKey><SessionToken>webidtoken</SessionToken><Expiration>2030-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>";
const START_URL: &str = "https://example.awsapps.com/start";

struct Aws(PathBuf);

impl Aws {
    fn new(name: &str, config: &str, credentials: &str) -> Self {
        let dir = tempfile::env::temp_dir().join(format!(
            "pixy-bedrock-cred-{name}-{}-{}",
            std::process::id(),
            pixy_ai::utils::event_stream::now_ms()
        ));
        std::fs::create_dir_all(dir.join("home")).expect("dirs");
        std::fs::write(dir.join("config"), config).expect("config");
        std::fs::write(dir.join("credentials"), credentials).expect("credentials");
        Self(dir)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, text).expect("write");
    }

    fn sso_cache(&self, id: &str) -> PathBuf {
        self.0
            .join("home/.aws/sso/cache")
            .join(format!("{}.json", hex::encode(Sha1::digest(id.as_bytes()))))
    }

    fn dir(&self) -> &Path {
        &self.0
    }

    fn apply(&self, options: &mut BedrockOptions, profile: Option<&str>) {
        let env = &mut options.stream.env;
        env.insert(
            "AWS_CONFIG_FILE".into(),
            self.0.join("config").to_string_lossy().into_owned(),
        );
        env.insert(
            "AWS_SHARED_CREDENTIALS_FILE".into(),
            self.0.join("credentials").to_string_lossy().into_owned(),
        );
        env.insert(
            "HOME".into(),
            self.0.join("home").to_string_lossy().into_owned(),
        );
        env.insert("AWS_REGION".into(), "us-east-1".into());
        options.profile = profile.map(str::to_owned);
    }
}

impl Drop for Aws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn router(sts: &'static str, sso: Value) -> Arc<Script> {
    Script::new(move |_, request| {
        if request.url.contains("sts.") {
            Reply::with_status(200, sts)
        } else if request.url.contains("portal.sso") {
            Reply::with_status(200, sso.to_string())
        } else if request.url.contains("oidc.") {
            Reply::with_status(
                200,
                json!({"accessToken": "fresh-access", "expiresIn": 3600, "refreshToken": "fresh-refresh"})
                    .to_string(),
            )
        } else {
            reply(vec![
                event("messageStart", json!({"role": "assistant"})),
                event("messageStop", json!({"stopReason": "end_turn"})),
            ])
        }
    })
}

fn sso_credentials() -> Value {
    json!({"roleCredentials": {
        "accessKeyId": "ASIASSO", "secretAccessKey": "ssosecret",
        "sessionToken": "ssotoken", "expiration": 4_102_444_800_000_i64,
    }})
}

async fn invoke(script: &Arc<Script>, edit: impl FnOnce(&mut BedrockOptions)) -> Value {
    let fetch: Arc<dyn Fetch> = script.clone();
    let model = builtin("us.anthropic.claude-opus-4-8");
    run(&model, hello(), fetch, |options| {
        options.stream.api_key = None;
        edit(options);
    })
    .await
    .1
}

fn access_key(request: &HttpRequest) -> String {
    request.headers["authorization"]
        .split("Credential=")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default()
        .to_owned()
}

fn form(request: &HttpRequest) -> std::collections::BTreeMap<String, String> {
    url::form_urlencoded::parse(&request.body_bytes.clone().expect("body"))
        .into_owned()
        .collect()
}

fn error_text(result: &Value) -> String {
    assert_eq!(result["stopReason"], "error", "{result}");
    result["errorMessage"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn assumes_a_role_through_its_source_profile_with_signed_sts_credentials() {
    let aws = Aws::new(
        "role",
        "[profile app]\nrole_arn = arn:aws:iam::123456789012:role/app\nsource_profile = base\nregion = us-west-2\nrole_session_name = pixy-test\nexternal_id = ext-1\nduration_seconds = 900\n",
        "[base]\naws_access_key_id = BASEKEY\naws_secret_access_key = basesecret\n",
    );
    let script = router(ASSUMED_XML, Value::Null);
    let result = invoke(&script, |options| aws.apply(options, Some("app"))).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    assert_eq!(requests.len(), 2);
    let sts = &requests[0];
    assert_eq!(sts.url, "https://sts.us-west-2.amazonaws.com/");
    assert_eq!(access_key(sts), "BASEKEY");
    assert!(sts.headers["authorization"].contains("/us-west-2/sts/aws4_request"));
    let fields = form(sts);
    assert_eq!(fields["Action"], "AssumeRole");
    assert_eq!(fields["Version"], "2011-06-15");
    assert_eq!(fields["RoleArn"], "arn:aws:iam::123456789012:role/app");
    assert_eq!(fields["RoleSessionName"], "pixy-test");
    assert_eq!(fields["ExternalId"], "ext-1");
    assert_eq!(fields["DurationSeconds"], "900");
    assert_eq!(access_key(&requests[1]), "ASIAASSUMED");
    assert_eq!(requests[1].headers["x-amz-security-token"], "assumedtoken");
}

#[tokio::test]
async fn assumes_a_role_from_the_environment_credential_source() {
    let aws = Aws::new(
        "env-source",
        "[profile app]\nrole_arn = arn:aws:iam::1:role/app\ncredential_source = Environment\n",
        "",
    );
    let script = router(ASSUMED_XML, Value::Null);
    let result = invoke(&script, |options| {
        aws.apply(options, Some("app"));
        options
            .stream
            .env
            .insert("AWS_ACCESS_KEY_ID".into(), "ENVKEY".into());
        options
            .stream
            .env
            .insert("AWS_SECRET_ACCESS_KEY".into(), "envsecret".into());
    })
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    assert_eq!(access_key(&requests[0]), "ENVKEY");
    assert_eq!(access_key(&requests[1]), "ASIAASSUMED");
}

#[tokio::test]
async fn reports_a_cycle_between_source_profiles() {
    let aws = Aws::new(
        "cycle",
        "[profile a]\nrole_arn = arn:aws:iam::1:role/a\nsource_profile = b\n[profile b]\nrole_arn = arn:aws:iam::1:role/b\nsource_profile = a\n",
        "",
    );
    let script = router(ASSUMED_XML, Value::Null);
    let result = invoke(&script, |options| aws.apply(options, Some("a"))).await;
    assert!(
        error_text(&result)
            .starts_with("Detected a cycle attempting to resolve credentials for profile a."),
        "{result}"
    );
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn reports_sts_rejections_with_the_service_message() {
    let aws = Aws::new(
        "denied",
        "[profile app]\nrole_arn = arn:aws:iam::1:role/app\nsource_profile = base\n",
        "[base]\naws_access_key_id = BASEKEY\naws_secret_access_key = basesecret\n",
    );
    let script = Script::new(|_, _| {
        Reply::with_status(
            403,
            "<ErrorResponse><Error><Code>AccessDenied</Code><Message>User is not authorized to perform: sts:AssumeRole</Message></Error></ErrorResponse>",
        )
    });
    let result = invoke(&script, |options| aws.apply(options, Some("app"))).await;
    assert_eq!(error_text(&result), "AccessDenied (HTTP 403)");
    assert!(!format!("{result}").contains("not authorized"));
}

#[tokio::test]
async fn resolves_legacy_sso_profiles_from_the_cached_token() {
    let aws = Aws::new(
        "sso-legacy",
        &format!(
            "[profile sso]\nsso_start_url = {START_URL}\nsso_region = us-east-1\nsso_account_id = 123456789012\nsso_role_name = Example\n"
        ),
        "",
    );
    aws.write(
        &format!(
            "home/.aws/sso/cache/{}.json",
            hex::encode(Sha1::digest(START_URL.as_bytes()))
        ),
        &json!({"startUrl": START_URL, "region": "us-east-1", "accessToken": "cached-token", "expiresAt": "2099-01-01T00:00:00Z"}).to_string(),
    );
    let script = router(ASSUMED_XML, sso_credentials());
    let result = invoke(&script, |options| aws.apply(options, Some("sso"))).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    let portal = &requests[0];
    assert_eq!(
        portal.url,
        "https://portal.sso.us-east-1.amazonaws.com/federation/credentials?account_id=123456789012&role_name=Example"
    );
    assert_eq!(portal.headers["x-amz-sso_bearer_token"], "cached-token");
    assert_eq!(access_key(&requests[1]), "ASIASSO");
    assert_eq!(requests[1].headers["x-amz-security-token"], "ssotoken");
}

#[tokio::test]
async fn honours_an_sso_endpoint_override_from_the_environment() {
    let aws = Aws::new(
        "sso-endpoint",
        &format!(
            "[profile sso]\nsso_start_url = {START_URL}\nsso_region = us-east-1\nsso_account_id = 1\nsso_role_name = R\n"
        ),
        "",
    );
    aws.write(
        &format!(
            "home/.aws/sso/cache/{}.json",
            hex::encode(Sha1::digest(START_URL.as_bytes()))
        ),
        &json!({"accessToken": "t", "expiresAt": "2099-01-01T00:00:00Z"}).to_string(),
    );
    let script = router(ASSUMED_XML, sso_credentials());
    invoke(&script, |options| {
        aws.apply(options, Some("sso"));
        options
            .stream
            .env
            .insert("AWS_ENDPOINT_URL_SSO".into(), "https://sso.invalid".into());
    })
    .await;
    assert!(
        script.requests()[0]
            .url
            .starts_with("https://sso.invalid/federation/credentials?")
    );
}

#[tokio::test]
async fn refreshes_a_near_expiry_sso_session_token_and_rewrites_the_cache() {
    let aws = Aws::new(
        "sso-session",
        &format!(
            "[profile sso]\nsso_session = corp\nsso_account_id = 123456789012\nsso_role_name = Example\n[sso-session corp]\nsso_start_url = {START_URL}\nsso_region = eu-west-1\n"
        ),
        "",
    );
    let soon = pixy_ai::utils::event_stream::now_ms() + 60_000;
    let expires = format!("{}Z", format_iso(soon));
    std::fs::create_dir_all(aws.sso_cache("corp").parent().expect("cache dir")).expect("cache dir");
    std::fs::write(
        aws.sso_cache("corp"),
        json!({
            "accessToken": "stale-access", "expiresAt": expires, "clientId": "cid",
            "clientSecret": "csecret", "refreshToken": "old-refresh",
        })
        .to_string(),
    )
    .expect("cache");
    let script = router(ASSUMED_XML, sso_credentials());
    let result = invoke(&script, |options| aws.apply(options, Some("sso"))).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    assert_eq!(
        requests[0].url,
        "https://oidc.eu-west-1.amazonaws.com/token"
    );
    let refresh: Value =
        serde_json::from_slice(&requests[0].body_bytes.clone().expect("body")).expect("json");
    assert_eq!(refresh["grantType"], "refresh_token");
    assert_eq!(refresh["refreshToken"], "old-refresh");
    assert_eq!(
        requests[1].headers["x-amz-sso_bearer_token"],
        "fresh-access"
    );
    assert!(
        requests[1]
            .url
            .starts_with("https://portal.sso.eu-west-1.amazonaws.com/")
    );
    let rewritten: Value =
        serde_json::from_str(&std::fs::read_to_string(aws.sso_cache("corp")).expect("cache"))
            .expect("json");
    assert_eq!(rewritten["accessToken"], "fresh-access");
    assert_eq!(rewritten["refreshToken"], "fresh-refresh");
    assert_eq!(rewritten["clientId"], "cid");
}

fn format_iso(ms: i64) -> String {
    let seconds = ms.div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let in_day = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        in_day / 3600,
        (in_day % 3600) / 60,
        in_day % 60
    )
}

#[tokio::test]
async fn reports_expired_and_missing_sso_tokens() {
    let aws = Aws::new(
        "sso-expired",
        &format!(
            "[profile sso]\nsso_start_url = {START_URL}\nsso_region = us-east-1\nsso_account_id = 1\nsso_role_name = R\n"
        ),
        "",
    );
    let script = router(ASSUMED_XML, sso_credentials());
    let missing = invoke(&script, |options| aws.apply(options, Some("sso"))).await;
    assert!(
        error_text(&missing)
            .starts_with("The SSO session associated with this profile is invalid."),
        "{missing}"
    );
    aws.write(
        &format!(
            "home/.aws/sso/cache/{}.json",
            hex::encode(Sha1::digest(START_URL.as_bytes()))
        ),
        &json!({"accessToken": "t", "expiresAt": "2001-01-01T00:00:00Z"}).to_string(),
    );
    let expired = invoke(&script, |options| aws.apply(options, Some("sso"))).await;
    assert!(
        error_text(&expired)
            .starts_with("The SSO session associated with this profile has expired."),
        "{expired}"
    );
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn exchanges_a_web_identity_token_file_named_by_a_profile() {
    let aws = Aws::new(
        "web-profile",
        "[profile irsa]\nweb_identity_token_file = tokens/oidc\nrole_arn = arn:aws:iam::1:role/irsa\nrole_session_name = pixy-web\n",
        "",
    );
    aws.write("work/tokens/oidc", "jwt-from-file");
    let script = router(WEB_IDENTITY_XML, Value::Null);
    let work = aws.dir().join("work");
    let result = invoke(&script, |options| {
        aws.apply(options, Some("irsa"));
        options.stream.working_dir = Some(work);
    })
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    let sts = &requests[0];
    assert!(!sts.headers.contains_key("authorization"));
    let fields = form(sts);
    assert_eq!(fields["Action"], "AssumeRoleWithWebIdentity");
    assert_eq!(fields["WebIdentityToken"], "jwt-from-file");
    assert_eq!(fields["RoleSessionName"], "pixy-web");
    assert_eq!(access_key(&requests[1]), "ASIAWEBID");
}

#[tokio::test]
async fn exchanges_the_ambient_web_identity_token_from_the_session_environment() {
    let aws = Aws::new("web-env", "", "");
    let token = aws.dir().join("oidc-token");
    std::fs::write(&token, "ambient-jwt").expect("token");
    let script = router(WEB_IDENTITY_XML, Value::Null);
    let result = invoke(&script, |options| {
        aws.apply(options, None);
        let session = &mut options.stream.session_env;
        session.insert(
            "AWS_WEB_IDENTITY_TOKEN_FILE".into(),
            token.to_string_lossy().into_owned(),
        );
        session.insert("AWS_ROLE_ARN".into(), "arn:aws:iam::1:role/pod".into());
    })
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    let fields = form(&requests[0]);
    assert_eq!(fields["RoleArn"], "arn:aws:iam::1:role/pod");
    assert_eq!(fields["WebIdentityToken"], "ambient-jwt");
    assert_eq!(access_key(&requests[1]), "ASIAWEBID");
}

#[tokio::test]
async fn resolves_relative_aws_file_paths_against_the_session_working_dir() {
    let aws = Aws::new("relative", "", "");
    aws.write(
        "work/aws/credentials",
        "[dev]\naws_access_key_id = RELKEY\naws_secret_access_key = relsecret\n",
    );
    let script = router(ASSUMED_XML, Value::Null);
    let work = aws.dir().join("work");
    let result = invoke(&script, |options| {
        aws.apply(options, Some("dev"));
        options.stream.env.insert(
            "AWS_SHARED_CREDENTIALS_FILE".into(),
            "aws/credentials".into(),
        );
        options.stream.working_dir = Some(work);
    })
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(access_key(&script.requests()[0]), "RELKEY");
}

#[tokio::test]
async fn prefers_the_default_profile_over_container_credentials() {
    let aws = Aws::new(
        "default-first",
        "",
        "[default]\naws_access_key_id = DEFAULTKEY\naws_secret_access_key = defaultsecret\n",
    );
    let script = router(ASSUMED_XML, Value::Null);
    let result = invoke(&script, |options| {
        aws.apply(options, None);
        options.stream.env.insert(
            "AWS_CONTAINER_CREDENTIALS_FULL_URI".into(),
            "https://credentials.example.com/role".into(),
        );
    })
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(access_key(&requests[0]), "DEFAULTKEY");
}

fn imds_script(token_status: u16) -> Arc<Script> {
    Script::new(move |_, request| {
        let url = request.url.as_str();
        if url.ends_with("/latest/api/token") {
            Reply::with_status(token_status, "imds-token")
        } else if url.ends_with("/security-credentials/") {
            Reply::with_status(200, "instance-role\n")
        } else if url.ends_with("/security-credentials/instance-role") {
            Reply::with_status(
                200,
                json!({"AccessKeyId": "ASIAIMDS", "SecretAccessKey": "imdssecret", "Token": "imdstoken",
                    "Expiration": "2099-01-01T00:00:00Z"})
                .to_string(),
            )
        } else {
            reply(vec![
                event("messageStart", json!({"role": "assistant"})),
                event("messageStop", json!({"stopReason": "end_turn"})),
            ])
        }
    })
}

#[tokio::test]
async fn ends_the_default_chain_with_instance_metadata() {
    let aws = Aws::new("imds-chain", "", "");
    let script = imds_script(200);
    let result = invoke(&script, |options| aws.apply(options, None)).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    let last = requests.last().expect("request");
    assert_eq!(access_key(last), "ASIAIMDS");
    assert_eq!(
        requests[1].headers["x-aws-ec2-metadata-token"],
        "imds-token"
    );
}

#[tokio::test]
async fn skips_instance_metadata_when_the_session_disables_it() {
    let aws = Aws::new("imds-disabled", "", "");
    let script = imds_script(200);
    let result = invoke(&script, |options| {
        aws.apply(options, None);
        options
            .stream
            .env
            .insert("AWS_EC2_METADATA_DISABLED".into(), "true".into());
    })
    .await;
    assert!(error_text(&result).starts_with("Could not load credentials"));
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn refuses_imds_v1_when_the_environment_or_profile_forbids_it() {
    for (config, env_flag) in [
        (
            "[profile app]\nrole_arn = arn:aws:iam::1:role/app\ncredential_source = Ec2InstanceMetadata\n",
            true,
        ),
        (
            "[profile app]\nrole_arn = arn:aws:iam::1:role/app\ncredential_source = Ec2InstanceMetadata\nec2_metadata_v1_disabled = true\n",
            false,
        ),
    ] {
        let aws = Aws::new("imds-v1", config, "");
        let script = imds_script(403);
        let result = invoke(&script, |options| {
            aws.apply(options, Some("app"));
            if env_flag {
                options
                    .stream
                    .env
                    .insert("AWS_EC2_METADATA_V1_DISABLED".into(), "true".into());
            }
        })
        .await;
        assert!(
            error_text(&result).contains("IMDSv1 fallback is disabled"),
            "{result}"
        );
        assert_eq!(script.requests().len(), 1);
    }
}

#[tokio::test]
async fn rejects_regions_that_are_not_host_labels_before_sending_credentials() {
    let aws = Aws::new(
        "bad-region",
        &format!(
            "[profile sso]\nsso_session = corp\nsso_account_id = 1\nsso_role_name = R\n[sso-session corp]\nsso_start_url = {START_URL}\nsso_region = evil.example/x#\n"
        ),
        "",
    );
    let soon = pixy_ai::utils::event_stream::now_ms() + 60_000;
    std::fs::create_dir_all(aws.sso_cache("corp").parent().expect("dir")).expect("dir");
    std::fs::write(
        aws.sso_cache("corp"),
        json!({"accessToken": "a", "expiresAt": format!("{}Z", format_iso(soon)),
            "clientId": "c", "clientSecret": "s", "refreshToken": "r"})
        .to_string(),
    )
    .expect("cache");
    let script = router(ASSUMED_XML, sso_credentials());
    let result = invoke(&script, |options| aws.apply(options, Some("sso"))).await;
    assert!(
        error_text(&result).contains("Region not accepted"),
        "{result}"
    );
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn serializes_concurrent_sso_refreshes_of_the_same_cache() {
    let aws = Aws::new(
        "sso-concurrent",
        &format!(
            "[profile sso]\nsso_session = corp\nsso_account_id = 1\nsso_role_name = R\n[sso-session corp]\nsso_start_url = {START_URL}\nsso_region = eu-west-1\n"
        ),
        "",
    );
    let soon = pixy_ai::utils::event_stream::now_ms() + 60_000;
    std::fs::create_dir_all(aws.sso_cache("corp").parent().expect("dir")).expect("dir");
    std::fs::write(
        aws.sso_cache("corp"),
        json!({"accessToken": "stale", "expiresAt": format!("{}Z", format_iso(soon)),
            "clientId": "c", "clientSecret": "s", "refreshToken": "old"})
        .to_string(),
    )
    .expect("cache");
    let script = router(ASSUMED_XML, sso_credentials());
    let resources = Arc::new(pixy_ai::session_resources::SessionResources::default());
    let call = || {
        invoke(&script, |options| {
            aws.apply(options, Some("sso"));
            options.stream.session_resources = Some(resources.clone());
        })
    };
    let (first, second) = tokio::join!(call(), call());
    assert_eq!(first["stopReason"], "stop", "{first}");
    assert_eq!(second["stopReason"], "stop", "{second}");
    let refreshes = script
        .requests()
        .iter()
        .filter(|request| request.url.contains("oidc."))
        .count();
    assert_eq!(refreshes, 1);
    let leftovers = std::fs::read_dir(aws.sso_cache("corp").parent().expect("dir"))
        .expect("dir")
        .count();
    assert_eq!(leftovers, 1);
}

#[tokio::test]
async fn expands_a_relative_session_home_against_the_working_dir() {
    let aws = Aws::new(
        "relative-home",
        &format!(
            "[profile sso]\nsso_start_url = {START_URL}\nsso_region = us-east-1\nsso_account_id = 1\nsso_role_name = R\n"
        ),
        "",
    );
    aws.write(
        &format!(
            "work/rel-home/.aws/sso/cache/{}.json",
            hex::encode(Sha1::digest(START_URL.as_bytes()))
        ),
        &json!({"accessToken": "t", "expiresAt": "2099-01-01T00:00:00Z"}).to_string(),
    );
    let script = router(ASSUMED_XML, sso_credentials());
    let work = aws.dir().join("work");
    let result = invoke(&script, |options| {
        aws.apply(options, Some("sso"));
        options.stream.env.insert("HOME".into(), "rel-home".into());
        options.stream.working_dir = Some(work);
    })
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(access_key(&script.requests()[1]), "ASIASSO");
}

#[cfg(unix)]
fn process_profile(body: &str) -> String {
    format!("[profile proc]\ncredential_process = {body}\n")
}

#[cfg(unix)]
#[tokio::test]
async fn runs_credential_process_with_the_session_environment_and_working_dir() {
    let aws = Aws::new(
        "process",
        &process_profile(
            r#"printf '{"Version":1,"AccessKeyId":"PROC-%s","SecretAccessKey":"procsecret","SessionToken":"proctoken","Expiration":"2099-01-01T00:00:00Z"}' "$(basename "$PWD")-${MARKER:-unset}-${HOME:-nohome}""#,
        ),
        "",
    );
    aws.write("work/.keep", "");
    let work = aws.dir().join("work");
    let script = router(ASSUMED_XML, Value::Null);
    let result = invoke(&script, |options| {
        aws.apply(options, Some("proc"));
        options.stream.env.shift_remove("HOME");
        options.stream.working_dir = Some(work);
        options
            .stream
            .session_env
            .insert("MARKER".into(), "session".into());
        options.stream.spawn_env = Some(Arc::new(vec![("PATH".into(), "/usr/bin:/bin".into())]));
    })
    .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let requests = script.requests();
    assert_eq!(access_key(&requests[0]), "PROC-work-session-nohome");
    assert_eq!(requests[0].headers["x-amz-security-token"], "proctoken");
}

#[cfg(unix)]
#[tokio::test]
async fn validates_credential_process_output_like_the_sdk() {
    let cases = [
        (
            "printf 'nope'",
            "Profile proc credential_process returned invalid JSON.",
        ),
        (
            r#"printf '{"Version":2,"AccessKeyId":"a","SecretAccessKey":"b"}'"#,
            "Profile proc credential_process did not return Version 1.",
        ),
        (
            r#"printf '{"Version":1,"AccessKeyId":"a"}'"#,
            "Profile proc credential_process returned invalid credentials.",
        ),
        (
            r#"printf '{"Version":1,"AccessKeyId":"a","SecretAccessKey":"b","Expiration":"2001-01-01T00:00:00Z"}'"#,
            "Profile proc credential_process returned expired credentials.",
        ),
    ];
    for (command, expected) in cases {
        let aws = Aws::new("process-invalid", &process_profile(command), "");
        let script = router(ASSUMED_XML, Value::Null);
        let result = invoke(&script, |options| aws.apply(options, Some("proc"))).await;
        assert_eq!(error_text(&result), expected, "{command}");
    }
    let aws = Aws::new(
        "process-fail",
        &process_profile("echo oops >&2; exit 4"),
        "",
    );
    let script = router(ASSUMED_XML, Value::Null);
    let result = invoke(&script, |options| aws.apply(options, Some("proc"))).await;
    assert!(error_text(&result).starts_with("Command failed: echo oops >&2; exit 4"));
}

#[tokio::test]
async fn resolves_profile_credentials_through_the_configured_proxy() {
    use std::sync::Mutex;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let targets: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = targets.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0_u8; 4096];
                let Ok(read) = stream.read(&mut buffer).await else {
                    return;
                };
                let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
                if let Some(target) = text
                    .strip_prefix("CONNECT ")
                    .and_then(|rest| rest.split_whitespace().next())
                {
                    seen.lock().expect("targets").push(target.to_owned());
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n")
                    .await;
            });
        }
    });

    let aws = Aws::new(
        "sso-proxy",
        &format!(
            "[profile sso]\nsso_start_url = {START_URL}\nsso_region = us-east-1\nsso_account_id = 123456789012\nsso_role_name = Example\n"
        ),
        "",
    );
    aws.write(
        &format!(
            "home/.aws/sso/cache/{}.json",
            hex::encode(Sha1::digest(START_URL.as_bytes()))
        ),
        &json!({"startUrl": START_URL, "region": "us-east-1", "accessToken": "example-token", "expiresAt": "2099-01-01T00:00:00Z"}).to_string(),
    );
    let mut options = BedrockOptions::default();
    aws.apply(&mut options, Some("sso"));
    options.stream.cache_retention = Some(pixy_ai::types::CacheRetention::None);
    options
        .stream
        .env
        .insert("AWS_ENDPOINT_URL_SSO".into(), "https://sso.invalid".into());
    options
        .stream
        .env
        .insert("HTTPS_PROXY".into(), format!("http://127.0.0.1:{port}"));
    let model = std::sync::Arc::new(builtin("us.anthropic.claude-opus-4-8"));
    let stream = pixy_ai::api::bedrock_converse_stream::stream(model, hello(), options);
    let result = crate::provider_support::wire(&stream.result().await.expect("result"));
    assert_eq!(result["stopReason"], "error");
    assert!(
        targets
            .lock()
            .expect("targets")
            .contains(&"sso.invalid:443".to_owned())
    );
}
