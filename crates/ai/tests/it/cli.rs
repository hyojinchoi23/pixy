use std::{
    io::{Cursor, Write},
    sync::{Arc, Mutex},
};

use pixy_ai::{
    auth::types::{
        AuthEvent, AuthFuture, AuthInteraction, AuthPrompt, AuthPromptOption, Credential,
        LoginOptions, ModelAuth, OAuthAuth, OAuthCredential, ProviderAuth,
    },
    cli::{CliContext, run},
    models::Provider,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::support::models::TestProvider;

struct ScriptedOAuth;

impl OAuthAuth for ScriptedOAuth {
    fn name(&self) -> &str {
        "Scripted"
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let device = options.get_device_id.map(|make| make()).unwrap_or_default();
            interaction.notify(AuthEvent::AuthUrl {
                url: "https://auth.example/start".into(),
                instructions: Some("Paste the code".into()),
            });
            interaction.notify(AuthEvent::DeviceCode {
                user_code: "ABCD".into(),
                verification_uri: "https://auth.example/device".into(),
                open_browser_on_confirm: None,
                copy_code_on_confirm: None,
                interval_seconds: None,
                expires_in_seconds: None,
            });
            interaction.notify(AuthEvent::Progress {
                message: "waiting".into(),
            });
            let plan = interaction
                .prompt(
                    AuthPrompt::Select {
                        message: "Pick a plan".into(),
                        options: vec![
                            AuthPromptOption {
                                id: "free".into(),
                                label: "Free".into(),
                                description: None,
                            },
                            AuthPromptOption {
                                id: "pro".into(),
                                label: "Pro".into(),
                                description: None,
                            },
                        ],
                    },
                    signal.clone(),
                )
                .await?;
            let code = interaction
                .prompt(
                    AuthPrompt::ManualCode {
                        message: "Code".into(),
                        placeholder: "123".into(),
                    },
                    signal.clone(),
                )
                .await?;
            Ok(OAuthCredential {
                refresh: format!("refresh-{code}"),
                access: format!("access-{plan}"),
                expires: 1.0,
                extra: serde_json::Map::from_iter([("deviceLen".to_owned(), json!(device.len()))]),
            })
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        _: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        let credential = credential.clone();
        Box::pin(async move { Ok(credential) })
    }

    fn to_auth<'a>(&'a self, _: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async { Ok(ModelAuth::default()) })
    }
}

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("sink").extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn providers() -> Vec<Arc<dyn Provider>> {
    let mut oauth = TestProvider::new("scripted");
    oauth.auth = ProviderAuth {
        api_key: None,
        oauth: Some(Arc::new(ScriptedOAuth)),
    };
    vec![oauth.build(), TestProvider::new("plain").build()]
}

async fn invoke(args: &[&str], input: &str, dir: &std::path::Path) -> (Result<(), String>, String) {
    let sink = Sink::default();
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let result = run(
        &args,
        CliContext {
            providers: providers(),
            input: Box::new(Cursor::new(input.as_bytes().to_vec())),
            output: Box::new(sink.clone()),
            auth_file: dir.join("auth.json"),
        },
    )
    .await;
    let text = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("utf8");
    (result, text)
}

#[tokio::test]
async fn help_and_list_show_only_oauth_providers() {
    let dir = tempfile::tempdir().expect("dir");
    let (result, text) = invoke(&[], "", dir.path()).await;
    result.expect("help");
    assert!(text.starts_with(&format!(
        "Usage: {} <command> [provider]",
        pixy_identity::CLI_AI_USAGE_COMMAND
    )));
    assert!(text.contains("  scripted             scripted"));
    assert!(!text.contains("plain"));
    let (result, text) = invoke(&["list"], "", dir.path()).await;
    result.expect("list");
    assert_eq!(text, "scripted             scripted\n");
}

#[tokio::test]
async fn login_prints_prompts_and_saves_credentials_with_private_permissions() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(
        dir.path().join("auth.json"),
        r#"{"other": {"access": "keep"}}"#,
    )
    .expect("seed");
    let (result, text) = invoke(&["login", "scripted"], "2\nthe-code\n", dir.path()).await;
    result.expect("login");
    assert!(text.contains(
        "\nOpen this URL in your browser:\nhttps://auth.example/start\nPaste the code\n"
    ));
    assert!(text.contains(
        "Open this URL in your browser:\nhttps://auth.example/device\nEnter code: ABCD\n"
    ));
    assert!(text.contains("waiting\n"));
    assert!(text.contains("\nPick a plan\n  1. Free\n  2. Pro\nEnter number (1-2): "));
    assert!(text.contains("Code (123): "));
    assert!(text.ends_with("\nCredentials saved to auth.json\n"));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("auth.json")).expect("auth"))
            .expect("json");
    assert_eq!(saved["other"]["access"], "keep");
    assert_eq!(saved["scripted"]["access"], "access-pro");
    assert_eq!(saved["scripted"]["refresh"], "refresh-the-code");
    assert_eq!(saved["scripted"]["deviceLen"], 36);
    let Credential::OAuth(credential) =
        serde_json::from_value::<Credential>(saved["scripted"].clone()).expect("read credential")
    else {
        panic!("expected an OAuth credential");
    };
    assert_eq!(credential.access, "access-pro");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("auth.json"))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn login_without_a_provider_asks_for_a_number() {
    let dir = tempfile::tempdir().expect("dir");
    let (result, text) = invoke(&["login"], "1\n1\ncode\n", dir.path()).await;
    result.expect("login");
    assert!(text.starts_with("  1. scripted\nEnter number (1-1): "));
    assert!(dir.path().join("auth.json").exists());
}

#[tokio::test]
async fn rejects_unknown_commands_providers_and_selections() {
    let dir = tempfile::tempdir().expect("dir");
    assert_eq!(
        invoke(&["nope"], "", dir.path()).await.0,
        Err("Unknown command: nope".into())
    );
    assert_eq!(
        invoke(&["login", "plain"], "", dir.path()).await.0,
        Err("Unknown provider: plain".into())
    );
    assert_eq!(
        invoke(&["login", "missing"], "", dir.path()).await.0,
        Err("Unknown provider: missing".into())
    );
    assert_eq!(
        invoke(&["login"], "9\n", dir.path()).await.0,
        Err("Unknown provider: ".into())
    );
    assert_eq!(
        invoke(&["login", "scripted"], "9\n", dir.path()).await.0,
        Err("Invalid selection".into())
    );
    assert!(!dir.path().join("auth.json").exists());
}

fn snapshot(env: &[(&str, &str)], cwd: &std::path::Path) -> pixy_ai::cli::EnvironmentSnapshot {
    pixy_ai::cli::EnvironmentSnapshot {
        env: env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        cwd: cwd.to_path_buf(),
    }
}

#[test]
fn applies_proxy_and_extra_ca_from_the_entry_environment_snapshot() {
    let dir = tempfile::tempdir().expect("dir");
    let certificate =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("certificate");
    std::fs::write(dir.path().join("extra.pem"), certificate.cert.pem()).expect("pem");

    let context = pixy_ai::cli::environment_context(snapshot(
        &[
            ("HTTPS_PROXY", "http://127.0.0.1:3128"),
            ("NODE_EXTRA_CA_CERTS", "extra.pem"),
            ("HOME", "/home/test"),
        ],
        dir.path(),
    ));

    let config = context.http_config().expect("http config");
    let target = reqwest::Url::parse("https://api.example.com/").expect("url");
    assert_eq!(
        config.proxy.proxy_for(&target).map(reqwest::Url::as_str),
        Some("http://127.0.0.1:3128/")
    );
    assert_eq!(config.extra_ca_der.len(), 1);
    assert_eq!(
        context.env("HTTPS_PROXY").as_deref(),
        Some("http://127.0.0.1:3128")
    );
    assert!(context.env("MISSING").is_none());
}

#[test]
fn leaves_http_unconfigured_when_the_snapshot_has_no_proxy_or_ca() {
    let dir = tempfile::tempdir().expect("dir");
    let context = pixy_ai::cli::environment_context(snapshot(&[], dir.path()));
    let config = context.http_config().expect("http config");
    assert!(config.proxy.is_empty());
    assert!(config.extra_ca_der.is_empty());
}

#[test]
fn resolves_the_home_directory_from_the_snapshot() {
    let dir = tempfile::tempdir().expect("dir");
    let home = tempfile::tempdir().expect("home");
    std::fs::write(home.path().join("marker"), "x").expect("marker");
    let context = pixy_ai::cli::environment_context(snapshot(
        &[("HOME", home.path().to_str().expect("utf8"))],
        dir.path(),
    ));
    assert!(context.file_exists("~/marker"));
    assert!(!context.file_exists("~/missing"));
}
