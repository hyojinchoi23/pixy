use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::{FutureExt, future::BoxFuture};
use pixy_core::{
    core::auth_storage::InMemoryAuthStorageBackend,
    extensions::mcp::oauth::{
        McpAuthProviderParams, McpOAuthCredentialStore, McpSignInPrompt, SignInMcpServerOptions,
        create_pi_mcp_auth_provider, sign_in_mcp_server,
    },
};
use pixy_mcp::{
    abort::{AbortController, AbortSignal},
    auth_provider::{AuthProvider, UnauthorizedContext},
    oauth::{
        ClientRegistration, McpOAuthServerStore, McpOAuthSettings, McpOAuthState,
        McpOAuthStateStore, OAuthChallenge, OAuthFailure, OAuthFlowResult,
    },
    protocol::jsonrpc::McpFailure,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::mcp_oauth_support::{AuthorizationServer, ServerOptions};

const SERVER_URL: &str = "https://mcp.example.com/mcp";

fn state(access_token: &str) -> McpOAuthState {
    serde_json::from_value(json!({
        "serverUrl": SERVER_URL,
        "tokens": { "access_token": access_token, "token_type": "Bearer" },
    }))
    .unwrap()
}

fn token_of(state: Option<McpOAuthState>) -> Option<String> {
    state?.tokens.map(|tokens| tokens.access_token)
}

fn stored_keys(backend: &InMemoryAuthStorageBackend) -> Vec<String> {
    use pixy_core::core::auth_storage::{AuthStorageBackend, LockResult};
    let content = backend
        .with_lock(|input| {
            Ok(LockResult {
                result: input.content.unwrap_or_else(|| "{}".to_owned()),
                next: None,
            })
        })
        .unwrap();
    serde_json::from_str::<serde_json::Map<String, Value>>(&content)
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

fn seed_legacy(backend: &InMemoryAuthStorageBackend) {
    use pixy_core::core::auth_storage::{AuthStorageBackend, LockResult};
    backend
        .with_lock(|_| {
            Ok(LockResult {
                result: (),
                next: Some(json!({ SERVER_URL: state("legacy-token") }).to_string()),
            })
        })
        .unwrap();
}

#[tokio::test]
async fn keeps_separate_credentials_for_servers_sharing_a_server_url() {
    let store = Arc::new(McpOAuthCredentialStore::in_memory());
    store
        .for_server("work", SERVER_URL)
        .save(state("work-token"))
        .await
        .unwrap();
    store
        .for_server("personal", SERVER_URL)
        .save(state("personal-token"))
        .await
        .unwrap();

    assert_eq!(
        token_of(store.for_server("work", SERVER_URL).load().await.unwrap()).as_deref(),
        Some("work-token")
    );
    assert_eq!(
        token_of(
            store
                .for_server("personal", SERVER_URL)
                .load()
                .await
                .unwrap()
        )
        .as_deref(),
        Some("personal-token")
    );
    assert!(store.remove("work", SERVER_URL).unwrap());
    assert!(
        store
            .for_server("work", SERVER_URL)
            .load()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .tokens("personal", SERVER_URL)
            .map(|tokens| tokens.access_token)
            .as_deref(),
        Some("personal-token")
    );
}

#[tokio::test]
async fn moves_credentials_stored_by_server_url_to_the_first_server_that_loads_them() {
    let backend = Arc::new(InMemoryAuthStorageBackend::default());
    seed_legacy(&backend);
    let store = Arc::new(McpOAuthCredentialStore::with_shared_backend(
        backend.clone(),
        None,
    ));

    assert_eq!(
        store
            .tokens("work", SERVER_URL)
            .map(|tokens| tokens.access_token)
            .as_deref(),
        Some("legacy-token")
    );
    assert_eq!(stored_keys(&backend), [SERVER_URL]);

    assert_eq!(
        token_of(
            store
                .for_server("my_work", SERVER_URL)
                .load()
                .await
                .unwrap()
        )
        .as_deref(),
        Some("legacy-token")
    );
    assert_eq!(
        store
            .tokens("my-work", SERVER_URL)
            .map(|tokens| tokens.access_token)
            .as_deref(),
        Some("legacy-token")
    );
    assert!(
        store
            .for_server("personal", SERVER_URL)
            .load()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        stored_keys(&backend),
        [format!("mcp__my_work|{SERVER_URL}")]
    );
}

#[test]
fn signs_out_of_credentials_stored_by_server_url() {
    let backend = Arc::new(InMemoryAuthStorageBackend::default());
    seed_legacy(&backend);
    let store = McpOAuthCredentialStore::with_shared_backend(backend.clone(), None);
    assert!(store.remove("work", SERVER_URL).unwrap());
    assert!(stored_keys(&backend).is_empty());
    assert!(!store.remove("work", SERVER_URL).unwrap());
}

struct Browser {
    server: Arc<AuthorizationServer>,
    opened: Arc<parking_lot::Mutex<Vec<url::Url>>>,
}

impl McpSignInPrompt for Browser {
    fn show_authorization_url(&self, url: &url::Url) {
        self.opened.lock().push(url.clone());
        let server = self.server.clone();
        let url = url.to_string();
        tokio::spawn(async move {
            let location = server.authorize_in_browser(&url).await;
            let _ = reqwest::get(location).await;
        });
    }

    fn prompt_for_redirect_url(&self, signal: AbortSignal) -> BoxFuture<'static, Option<String>> {
        async move {
            signal.cancelled().await;
            None
        }
        .boxed()
    }
}

fn browser(server: &Arc<AuthorizationServer>) -> Arc<Browser> {
    Arc::new(Browser {
        server: server.clone(),
        opened: Arc::default(),
    })
}

fn options(
    server: &AuthorizationServer,
    store: Arc<dyn McpOAuthServerStore>,
    prompt: Arc<dyn McpSignInPrompt>,
    settings: McpOAuthSettings,
) -> SignInMcpServerOptions {
    SignInMcpServerOptions {
        server_url: server.server_url(),
        store,
        settings,
        challenge: None,
        prompt,
        signal: None,
        app_name: "pi".to_owned(),
        fetch: Some(server.fetch()),
    }
}

fn refresh_count(server: &AuthorizationServer) -> usize {
    server
        .grant_types()
        .iter()
        .filter(|grant| *grant == "refresh_token")
        .count()
}

struct SignedIn {
    server: Arc<AuthorizationServer>,
    lock_dir: tempfile::TempDir,
    backend: Arc<InMemoryAuthStorageBackend>,
}

impl SignedIn {
    fn process(
        &self,
    ) -> (
        Arc<dyn McpOAuthServerStore>,
        Arc<pixy_mcp::oauth::McpAuthProvider>,
    ) {
        let store = Arc::new(McpOAuthCredentialStore::with_shared_backend(
            self.backend.clone(),
            Some(self.lock_dir.path().to_owned()),
        ));
        let server_store = store.for_server("test", &self.server.server_url());
        let provider = create_pi_mcp_auth_provider(McpAuthProviderParams {
            server_url: self.server.server_url(),
            store: server_store.clone(),
            settings: Arc::new(|| Ok(McpOAuthSettings::default())),
            on_challenge: Arc::new(|_| {}),
            app_name: "pi".to_owned(),
            fetch: Some(self.server.fetch()),
        });
        (server_store, provider)
    }

    fn unauthorized(&self, token: &str) -> UnauthorizedContext {
        UnauthorizedContext {
            status: 401,
            www_authenticate: None,
            server_url: url::Url::parse(&self.server.server_url()).unwrap(),
            fetch: self.server.fetch(),
            token: Some(token.to_owned()),
        }
    }
}

async fn signed_in() -> SignedIn {
    let server = Arc::new(AuthorizationServer::start(ServerOptions::default()));
    let signed = SignedIn {
        server: server.clone(),
        lock_dir: tempfile::tempdir().unwrap(),
        backend: Arc::new(InMemoryAuthStorageBackend::default()),
    };
    let (store, _) = signed.process();
    sign_in_mcp_server(options(
        &server,
        store,
        browser(&server),
        McpOAuthSettings::default(),
    ))
    .await
    .unwrap();
    signed
}

fn lock_dir_entries(signed: &SignedIn) -> usize {
    std::fs::read_dir(signed.lock_dir.path())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_none_or(|ext| ext != "guard")
        })
        .count()
}

#[tokio::test]
async fn refreshes_once_when_several_processes_find_the_same_token_rejected() {
    let signed = signed_in().await;
    let processes = [signed.process(), signed.process(), signed.process()];
    let results = futures::future::join_all(
        processes
            .iter()
            .map(|(_, provider)| provider.on_unauthorized(signed.unauthorized("access-1"))),
    )
    .await;
    for result in results {
        result.unwrap();
    }
    assert_eq!(refresh_count(&signed.server), 1);
    for (_, provider) in &processes {
        assert_eq!(provider.token().await.as_deref(), Some("access-2"));
    }
    assert_eq!(lock_dir_entries(&signed), 0);
}

struct Recording {
    inner: Arc<dyn McpOAuthServerStore>,
    finished: Arc<AtomicBool>,
}

impl McpOAuthStateStore for Recording {
    fn load(&self) -> BoxFuture<'_, Result<Option<McpOAuthState>, McpFailure>> {
        self.inner.load()
    }

    fn save(&self, state: McpOAuthState) -> BoxFuture<'_, Result<(), McpFailure>> {
        self.inner.save(state)
    }
}

impl McpOAuthServerStore for Recording {
    fn with_refresh_lock<'a>(
        &'a self,
        task: BoxFuture<'a, Result<OAuthFlowResult, McpFailure>>,
    ) -> BoxFuture<'a, Result<OAuthFlowResult, McpFailure>> {
        async move {
            let result = self.inner.with_refresh_lock(task).await;
            self.finished.store(true, Ordering::SeqCst);
            result
        }
        .boxed()
    }
}

#[tokio::test]
async fn cancels_a_sign_in_that_waits_for_another_process_s_refresh() {
    let signed = signed_in().await;
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let (holder, _) = signed.process();
    let held = tokio::spawn(async move {
        holder
            .with_refresh_lock(
                async move {
                    let _ = released.await;
                    Ok(OAuthFlowResult::Authorized)
                }
                .boxed(),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (store, _) = signed.process();
    let finished = Arc::new(AtomicBool::new(false));
    let recording: Arc<dyn McpOAuthServerStore> = Arc::new(Recording {
        inner: store,
        finished: finished.clone(),
    });
    let controller = AbortController::new();
    let mut sign_in = options(
        &signed.server,
        recording,
        browser(&signed.server),
        McpOAuthSettings::default(),
    );
    sign_in.signal = Some(controller.signal());
    let timer = controller.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        timer.abort();
    });
    let error = sign_in_mcp_server(sign_in).await.err().unwrap();
    assert!(
        matches!(error, McpFailure::OAuth(OAuthFailure::SignInCancelled)),
        "{error}"
    );

    let _ = release.send(());
    held.await.unwrap().unwrap();
    for _ in 0..200 {
        if finished.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(finished.load(Ordering::SeqCst));
    assert_eq!(refresh_count(&signed.server), 0);
    assert_eq!(lock_dir_entries(&signed), 0);
}

#[tokio::test]
async fn waits_for_a_running_refresh_to_save_the_new_tokens() {
    let signed = signed_in().await;
    let (store, provider) = signed.process();
    let running = {
        let provider = provider.clone();
        let context = signed.unauthorized("access-1");
        tokio::spawn(async move { provider.on_unauthorized(context).await })
    };
    tokio::time::sleep(Duration::from_millis(0)).await;
    provider.settled().await;
    running.await.unwrap().unwrap();
    assert_eq!(
        token_of(store.load().await.unwrap()).as_deref(),
        Some("access-2")
    );
}

async fn sign_in_with(
    server_options: ServerOptions,
    settings: impl Fn(&str) -> McpOAuthSettings,
) -> Result<(), McpFailure> {
    let server = Arc::new(AuthorizationServer::start(server_options));
    let store = Arc::new(McpOAuthCredentialStore::in_memory());
    let server_store = store.for_server("test", &server.server_url());
    sign_in_mcp_server(options(
        &server,
        server_store,
        browser(&server),
        settings(&server.server_url()),
    ))
    .await
}

#[tokio::test]
async fn rejects_an_authorization_response_from_another_issuer() {
    let error = sign_in_with(
        ServerOptions {
            iss_parameter: true,
            iss: Some("https://attacker.example"),
            ..ServerOptions::default()
        },
        |_| McpOAuthSettings::default(),
    )
    .await
    .err()
    .unwrap();
    assert!(
        matches!(
            &error,
            McpFailure::OAuth(OAuthFailure::IssuerMismatch { .. })
        ),
        "{error}"
    );
}

#[tokio::test]
async fn keeps_the_granted_scope_when_the_server_asks_for_more() {
    let server = Arc::new(AuthorizationServer::start(ServerOptions::default()));
    let store = Arc::new(McpOAuthCredentialStore::in_memory());
    let server_store = store.for_server("test", &server.server_url());
    let prompt = browser(&server);
    let sign_in_with = |challenge: OAuthChallenge| {
        let mut sign_in = options(
            &server,
            server_store.clone(),
            prompt.clone(),
            McpOAuthSettings::default(),
        );
        sign_in.challenge = Some(challenge);
        sign_in_mcp_server(sign_in)
    };
    sign_in_with(OAuthChallenge {
        scope: Some("issues:read".to_owned()),
        ..OAuthChallenge::default()
    })
    .await
    .unwrap();
    let loaded = server_store.load().await.unwrap().unwrap();
    assert_eq!(loaded.tokens.unwrap().scope.as_deref(), Some("issues:read"));
    sign_in_with(OAuthChallenge {
        error: Some("insufficient_scope".to_owned()),
        scope: Some("issues:write".to_owned()),
        ..OAuthChallenge::default()
    })
    .await
    .unwrap();
    let scopes: Vec<Option<String>> = prompt
        .opened
        .lock()
        .iter()
        .map(|url| {
            url.query_pairs()
                .find(|(key, _)| key == "scope")
                .map(|(_, value)| value.into_owned())
        })
        .collect();
    assert_eq!(
        scopes,
        [
            Some("issues:read".to_owned()),
            Some("issues:read issues:write".to_owned())
        ]
    );
    let loaded = server_store.load().await.unwrap().unwrap();
    assert_eq!(
        loaded.tokens.unwrap().scope.as_deref(),
        Some("issues:read issues:write")
    );
}

#[tokio::test]
async fn uses_the_configured_authorization_server_metadata_url() {
    let error = sign_in_with(ServerOptions::default(), |server_url| McpOAuthSettings {
        auth_server_metadata_url: Some(
            url::Url::parse(server_url)
                .unwrap()
                .join("/missing")
                .unwrap(),
        ),
        ..McpOAuthSettings::default()
    })
    .await
    .err()
    .unwrap();
    assert!(
        error
            .message()
            .contains("HTTP 404 loading authorization server metadata"),
        "{}",
        error.message()
    );
}

struct Documents {
    server: Arc<AuthorizationServer>,
    store: Arc<dyn McpOAuthServerStore>,
}

impl Documents {
    fn start(options: ServerOptions) -> Self {
        let server = Arc::new(AuthorizationServer::start(options));
        let store =
            Arc::new(McpOAuthCredentialStore::in_memory()).for_server("test", &server.server_url());
        Self { server, store }
    }

    async fn sign_in(&self, settings: McpOAuthSettings) -> Result<(), McpFailure> {
        self.sign_in_with(settings, browser(&self.server)).await
    }

    async fn sign_in_with(
        &self,
        settings: McpOAuthSettings,
        prompt: Arc<dyn McpSignInPrompt>,
    ) -> Result<(), McpFailure> {
        sign_in_mcp_server(options(&self.server, self.store.clone(), prompt, settings)).await
    }
}

fn dcr() -> McpOAuthSettings {
    McpOAuthSettings {
        client_registration: Some(ClientRegistration::Dcr),
        ..McpOAuthSettings::default()
    }
}

fn cimd() -> McpOAuthSettings {
    McpOAuthSettings {
        client_registration: Some(ClientRegistration::Cimd),
        ..McpOAuthSettings::default()
    }
}

fn param(params: &pixy_mcp::oauth::FormParams, name: &str) -> String {
    params.get(name).unwrap_or_default().to_owned()
}

#[tokio::test]
async fn registers_dynamically_with_dcr_even_when_the_server_supports_documents() {
    let documents = Documents::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
        ..ServerOptions::default()
    });
    documents.sign_in(dcr()).await.unwrap();
    assert_eq!(documents.server.registrations().len(), 1);
    assert_eq!(
        param(&documents.server.authorizations()[0], "client_id"),
        "client-1"
    );
}

#[tokio::test]
async fn uses_pi_s_document_by_default_when_authorization_responses_name_their_issuer() {
    let documents = Documents::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
        ..ServerOptions::default()
    });
    documents
        .sign_in(McpOAuthSettings::default())
        .await
        .unwrap();
    let authorization = documents.server.authorizations()[0].clone();
    assert_eq!(
        param(&authorization, "client_id"),
        "https://pi.dev/oauth/client.json"
    );
    let redirect = url::Url::parse(&param(&authorization, "redirect_uri")).unwrap();
    assert_eq!(
        format!("{}{}", redirect.host_str().unwrap(), redirect.path()),
        "127.0.0.1/callback"
    );
    assert!(redirect.port().is_some());
    assert!(documents.server.registrations().is_empty());
    let requests = documents.server.token_requests();
    assert_eq!(
        param(&requests[0], "client_id"),
        "https://pi.dev/oauth/client.json"
    );
    assert_eq!(param(&requests[0], "redirect_uri"), redirect.as_str());
    assert!(
        documents
            .store
            .load()
            .await
            .unwrap()
            .unwrap()
            .client_information
            .is_none()
    );
    documents
        .sign_in(McpOAuthSettings::default())
        .await
        .unwrap();
    assert_eq!(documents.server.authorizations().len(), 1);
    let requests = documents.server.token_requests();
    assert_eq!(param(&requests[1], "grant_type"), "refresh_token");
    assert_eq!(
        param(&requests[1], "client_id"),
        "https://pi.dev/oauth/client.json"
    );
}

#[tokio::test]
async fn registers_dynamically_by_default_when_the_server_does_not_support_documents() {
    let documents = Documents::start(ServerOptions {
        cimd: false,
        iss_parameter: true,
        ..ServerOptions::default()
    });
    documents
        .sign_in(McpOAuthSettings::default())
        .await
        .unwrap();
    assert_eq!(documents.server.registrations().len(), 1);
    assert_eq!(
        param(&documents.server.authorizations()[0], "client_id"),
        "client-1"
    );
}

#[tokio::test]
async fn registers_dynamically_by_default_with_a_client_name() {
    let documents = Documents::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
        ..ServerOptions::default()
    });
    documents
        .sign_in(McpOAuthSettings {
            client_name: Some("Claude Code".to_owned()),
            ..McpOAuthSettings::default()
        })
        .await
        .unwrap();
    assert_eq!(
        documents.server.registrations()[0]["client_name"],
        "Claude Code"
    );
}

#[tokio::test]
async fn keeps_a_registered_client_by_default() {
    let documents = Documents::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
        ..ServerOptions::default()
    });
    documents.sign_in(dcr()).await.unwrap();
    documents
        .sign_in(McpOAuthSettings::default())
        .await
        .unwrap();
    assert_eq!(documents.server.authorizations().len(), 1);
    let requests = documents.server.token_requests();
    assert_eq!(param(&requests[1], "grant_type"), "refresh_token");
    assert_eq!(param(&requests[1], "client_id"), "client-1");
    let loaded = documents.store.load().await.unwrap().unwrap();
    assert_eq!(loaded.client_information.unwrap().client_id, "client-1");
}

#[tokio::test]
async fn uses_a_document_and_callback_path_specific_to_the_mcp_server_without_the_iss_parameter() {
    let documents = Documents::start(ServerOptions {
        cimd: true,
        iss_parameter: false,
        ..ServerOptions::default()
    });
    documents.sign_in(cimd()).await.unwrap();
    let digest = Sha256::digest(documents.server.server_url().as_bytes());
    let id = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        &digest[..9],
    );
    let authorization = documents.server.authorizations()[0].clone();
    assert_eq!(
        param(&authorization, "client_id"),
        format!("https://pi.dev/oauth/{id}/client.json")
    );
    let redirect = url::Url::parse(&param(&authorization, "redirect_uri")).unwrap();
    assert_eq!(redirect.path(), format!("/callback/{id}"));
    assert!(documents.server.registrations().is_empty());
    assert_eq!(
        param(&documents.server.token_requests()[0], "redirect_uri"),
        redirect.as_str()
    );
}

#[tokio::test]
async fn replaces_a_registered_client_when_switching_to_the_document() {
    let documents = Documents::start(ServerOptions {
        cimd: true,
        iss_parameter: true,
        ..ServerOptions::default()
    });
    documents.sign_in(dcr()).await.unwrap();
    assert_eq!(
        documents
            .store
            .load()
            .await
            .unwrap()
            .unwrap()
            .client_information
            .unwrap()
            .client_id,
        "client-1"
    );
    documents.sign_in(cimd()).await.unwrap();
    let ids: Vec<String> = documents
        .server
        .authorizations()
        .iter()
        .map(|authorization| param(authorization, "client_id"))
        .collect();
    assert_eq!(ids, ["client-1", "https://pi.dev/oauth/client.json"]);
    assert!(
        documents
            .store
            .load()
            .await
            .unwrap()
            .unwrap()
            .client_information
            .is_none()
    );
}

#[tokio::test]
async fn fails_instead_of_registering_when_the_server_does_not_support_documents() {
    let documents = Documents::start(ServerOptions {
        cimd: false,
        iss_parameter: true,
        ..ServerOptions::default()
    });
    let error = documents.sign_in(cimd()).await.err().unwrap();
    assert!(
        error
            .message()
            .contains("does not support Client ID Metadata Documents"),
        "{}",
        error.message()
    );
    assert!(documents.server.registrations().is_empty());
}

#[tokio::test]
async fn accepts_the_authorization_response_only_on_the_server_specific_redirect_uri() {
    let documents = Documents::start(ServerOptions {
        cimd: true,
        redirect_path: Some("/callback"),
        ..ServerOptions::default()
    });
    let error = documents.sign_in(cimd()).await.err().unwrap();
    assert!(
        error.message().contains("arrived on another redirect URI"),
        "{}",
        error.message()
    );

    struct Paste {
        shown: parking_lot::Mutex<Option<url::Url>>,
    }
    impl McpSignInPrompt for Paste {
        fn show_authorization_url(&self, url: &url::Url) {
            *self.shown.lock() = Some(url.clone());
        }

        fn prompt_for_redirect_url(
            &self,
            _signal: AbortSignal,
        ) -> BoxFuture<'static, Option<String>> {
            let shown = self.shown.lock().clone().unwrap();
            async move {
                let pair = |name: &str| {
                    shown
                        .query_pairs()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.into_owned())
                        .unwrap_or_default()
                };
                let mut redirect = url::Url::parse(&pair("redirect_uri")).unwrap();
                redirect.set_path("/callback");
                redirect.set_query(Some(&format!("code=code-1&state={}", pair("state"))));
                Some(redirect.to_string())
            }
            .boxed()
        }
    }
    let by_paste = Documents::start(ServerOptions {
        cimd: true,
        ..ServerOptions::default()
    });
    let error = by_paste
        .sign_in_with(
            cimd(),
            Arc::new(Paste {
                shown: parking_lot::Mutex::new(None),
            }),
        )
        .await
        .err()
        .unwrap();
    assert!(
        error
            .message()
            .contains("does not match this sign-in's redirect URI"),
        "{}",
        error.message()
    );
}

struct FailingWrites {
    inner: InMemoryAuthStorageBackend,
    fail: Arc<AtomicBool>,
}

impl pixy_core::core::auth_storage::AuthStorageBackend for FailingWrites {
    fn with_lock<T>(
        &self,
        operation: impl FnOnce(
            pixy_core::core::auth_storage::LockInput,
        ) -> pixy_ai::auth::types::AuthResultValue<
            pixy_core::core::auth_storage::LockResult<T>,
        >,
    ) -> pixy_ai::auth::types::AuthResultValue<T> {
        let fail = self.fail.load(Ordering::SeqCst);
        self.inner.with_lock(|input| {
            let outcome = operation(input)?;
            if fail && outcome.next.is_some() {
                return Err(pixy_ai::auth::types::AuthError::new(
                    pixy_ai::auth::types::AuthErrorKind::Io,
                    "disk full",
                ));
            }
            Ok(outcome)
        })
    }

    fn with_lock_async<T, F, Fut>(
        &self,
        options: pixy_ai::auth::types::AuthOperationOptions,
        operation: F,
    ) -> impl std::future::Future<Output = pixy_ai::auth::types::AuthResultValue<T>> + Send
    where
        T: Send + 'static,
        F: FnOnce(pixy_core::core::auth_storage::LockInput) -> Fut + Send + 'static,
        Fut: std::future::Future<
                Output = pixy_ai::auth::types::AuthResultValue<
                    pixy_core::core::auth_storage::LockResult<T>,
                >,
            > + Send,
    {
        self.inner.with_lock_async(options, operation)
    }
}

#[tokio::test]
async fn reports_a_failed_credential_removal_instead_of_success() {
    let fail = Arc::new(AtomicBool::new(false));
    let store = Arc::new(McpOAuthCredentialStore::with_backend(
        FailingWrites {
            inner: InMemoryAuthStorageBackend::default(),
            fail: fail.clone(),
        },
        None,
    ));
    store
        .for_server("work", SERVER_URL)
        .save(state("work-token"))
        .await
        .unwrap();
    fail.store(true, Ordering::SeqCst);
    let error = store.remove("work", SERVER_URL).unwrap_err();
    assert!(error.contains("disk full"), "{error}");
    fail.store(false, Ordering::SeqCst);
    assert!(store.tokens("work", SERVER_URL).is_some());
}

#[tokio::test]
async fn leaves_a_refresh_lock_alone_once_another_process_took_it_over() {
    let signed = signed_in().await;
    let (store, _) = signed.process();
    let (hold, held) = tokio::sync::oneshot::channel::<()>();
    let (entered, running) = tokio::sync::oneshot::channel::<()>();
    let lock_dir = signed.lock_dir.path().to_owned();
    let task = tokio::spawn(async move {
        store
            .with_refresh_lock(
                async move {
                    let _ = entered.send(());
                    let _ = held.await;
                    Ok(OAuthFlowResult::Authorized)
                }
                .boxed(),
            )
            .await
    });
    running.await.unwrap();
    let lock = std::fs::read_dir(&lock_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "lock"))
        .unwrap();
    std::fs::write(lock.join("owner"), "another-process").unwrap();
    let _ = hold.send(());
    task.await.unwrap().unwrap();
    assert!(lock.join("owner").exists());
    assert_eq!(
        std::fs::read_to_string(lock.join("owner")).unwrap(),
        "another-process"
    );
}

#[tokio::test]
async fn fails_instead_of_reclaiming_when_the_lock_guard_cannot_be_opened() {
    let signed = signed_in().await;
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let (holder, _) = signed.process();
    let held = tokio::spawn(async move {
        holder
            .with_refresh_lock(
                async move {
                    let _ = released.await;
                    Ok(OAuthFlowResult::Authorized)
                }
                .boxed(),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let lock = std::fs::read_dir(signed.lock_dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "lock"))
        .unwrap();
    let mut guard = lock.clone().into_os_string();
    guard.push(".guard");
    let _ = std::fs::remove_file(&guard);
    std::fs::create_dir(&guard).unwrap();
    let (waiter, _) = signed.process();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        waiter.with_refresh_lock(async { Ok(OAuthFlowResult::Authorized) }.boxed()),
    )
    .await
    .expect("must fail without waiting out the retry budget");
    assert!(result.is_err());
    assert!(lock.exists());
    let _ = release.send(());
    let _ = held.await.unwrap();
}
