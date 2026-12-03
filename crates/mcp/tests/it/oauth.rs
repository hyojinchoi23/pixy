use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_mcp::abort::AbortController;
use pixy_mcp::auth_provider::{McpHttpRequest, SharedFetch, UnauthorizedContext};
use pixy_mcp::client::{McpClient, McpClientOptions, McpRequestOptions};
use pixy_mcp::oauth::{
    AuthorizationServerDiscoveryOptions, AuthorizationServerMetadata, FormParams, InvalidateKind,
    McpOAuthProvider, McpOAuthProviderOptions, McpOAuthStateStore, MemoryOAuthStateStore,
    OAuthCallbackPage, OAuthCallbackServer, OAuthCallbackServerOptions, OAuthClientInformation,
    OAuthClientMetadata, OAuthClientProvider, OAuthDiscoveryState, OAuthFailure, OAuthFlowOptions,
    OAuthFlowResult, OAuthTokens, RegisterClientOptions, StartAuthorizationOptions,
    adapt_oauth_provider, authorize_mcp, discover_authorization_server_metadata, ignore_redirect,
    register_client, start_authorization,
};
use pixy_mcp::protocol::jsonrpc::McpFailure;
use pixy_mcp::transports::streamable_http::{
    StreamableHttpTransport, StreamableHttpTransportOptions,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::oauth_support::{
    HandlerFetch, Reply, Request, empty_reply, handler, json_reply, query, reply,
};
use crate::support::{lock, wait_for};

const ORIGIN: &str = "http://127.0.0.1:4200";

struct TestState {
    client: Option<OAuthClientInformation>,
    tokens: Option<OAuthTokens>,
    verifier: Option<String>,
    discovery: Option<OAuthDiscoveryState>,
    authorization_url: Option<Url>,
}

struct TestOAuthProvider {
    redirect_url: String,
    state: Mutex<TestState>,
}

impl TestOAuthProvider {
    fn new(redirect_url: &str) -> Arc<Self> {
        Arc::new(Self {
            redirect_url: redirect_url.to_owned(),
            state: Mutex::new(TestState {
                client: None,
                tokens: None,
                verifier: None,
                discovery: None,
                authorization_url: None,
            }),
        })
    }

    fn with(self: &Arc<Self>, change: impl FnOnce(&mut TestState)) -> Arc<Self> {
        change(&mut lock(&self.state));
        self.clone()
    }

    fn tokens_now(&self) -> Option<OAuthTokens> {
        lock(&self.state).tokens.clone()
    }

    fn authorization_url(&self) -> Option<Url> {
        lock(&self.state).authorization_url.clone()
    }
}

impl OAuthClientProvider for TestOAuthProvider {
    fn redirect_url(&self) -> String {
        self.redirect_url.clone()
    }

    fn client_metadata(&self) -> OAuthClientMetadata {
        OAuthClientMetadata {
            redirect_uris: vec![self.redirect_url.clone()],
            client_name: Some("pi-mcp-test".into()),
            grant_types: Some(vec!["authorization_code".into(), "refresh_token".into()]),
            response_types: Some(vec!["code".into()]),
            token_endpoint_auth_method: Some("none".into()),
            ..OAuthClientMetadata::default()
        }
    }

    fn state(&self) -> BoxFuture<'_, Result<Option<String>, McpFailure>> {
        Box::pin(async { Ok(Some("expected-state".to_owned())) })
    }

    fn client_information(
        &self,
    ) -> BoxFuture<'_, Result<Option<OAuthClientInformation>, McpFailure>> {
        Box::pin(async move { Ok(lock(&self.state).client.clone()) })
    }

    fn save_client_information(
        &self,
        information: OAuthClientInformation,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            lock(&self.state).client = Some(information);
            Ok(())
        })
    }

    fn tokens(&self) -> BoxFuture<'_, Result<Option<OAuthTokens>, McpFailure>> {
        Box::pin(async move { Ok(self.tokens_now()) })
    }

    fn save_tokens(&self, tokens: OAuthTokens) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            lock(&self.state).tokens = Some(tokens);
            Ok(())
        })
    }

    fn redirect_to_authorization(&self, url: Url) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            lock(&self.state).authorization_url = Some(url);
            Ok(())
        })
    }

    fn save_code_verifier(&self, verifier: String) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            lock(&self.state).verifier = Some(verifier);
            Ok(())
        })
    }

    fn code_verifier(&self) -> BoxFuture<'_, Result<String, McpFailure>> {
        Box::pin(async move {
            lock(&self.state)
                .verifier
                .clone()
                .ok_or_else(|| McpFailure::other("Missing code verifier"))
        })
    }

    fn invalidate_credentials(
        &self,
        kind: InvalidateKind,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            let mut state = lock(&self.state);
            if matches!(kind, InvalidateKind::All | InvalidateKind::Client) {
                state.client = None;
            }
            if matches!(kind, InvalidateKind::All | InvalidateKind::Tokens) {
                state.tokens = None;
            }
            if matches!(kind, InvalidateKind::All | InvalidateKind::Verifier) {
                state.verifier = None;
            }
            if matches!(kind, InvalidateKind::All | InvalidateKind::Discovery) {
                state.discovery = None;
            }
            Ok(())
        })
    }

    fn save_discovery_state(
        &self,
        discovery: OAuthDiscoveryState,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            lock(&self.state).discovery = Some(discovery);
            Ok(())
        })
    }

    fn discovery_state(&self) -> BoxFuture<'_, Result<Option<OAuthDiscoveryState>, McpFailure>> {
        Box::pin(async move { Ok(lock(&self.state).discovery.clone()) })
    }
}

fn metadata(extra: Value) -> Value {
    let mut base = json!({
        "issuer": ORIGIN,
        "authorization_endpoint": format!("{ORIGIN}/authorize"),
        "token_endpoint": format!("{ORIGIN}/token"),
        "response_types_supported": ["code"],
    });
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    base
}

fn server_metadata() -> AuthorizationServerMetadata {
    serde_json::from_value(metadata(json!({}))).expect("metadata")
}

fn unauthorized(
    status: u16,
    challenge: &str,
    token: &str,
    fetch: SharedFetch,
) -> UnauthorizedContext {
    UnauthorizedContext {
        status,
        www_authenticate: Some(challenge.to_owned()),
        server_url: Url::parse(&format!("{ORIGIN}/mcp")).expect("server url"),
        fetch,
        token: Some(token.to_owned()),
    }
}

fn form(request: &Request) -> FormParams {
    FormParams::parse(&request.body)
}

fn rpc_reply(request: &Request) -> Reply {
    if request.method == "GET" {
        return empty_reply(405);
    }
    if request.method == "DELETE" {
        return empty_reply(200);
    }
    let message: Value = serde_json::from_str(&request.body).expect("rpc body");
    if message.get("id").is_none() {
        return empty_reply(202);
    }
    let result = if message["method"] == json!("initialize") {
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "oauth-test", "version": "1.0.0"},
        })
    } else {
        json!({"tools": [{"name": "issues", "inputSchema": {"type": "object"}}]})
    };
    json_reply(
        200,
        &json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
    )
}

fn transport(
    fetch: &SharedFetch,
    provider: &Arc<TestOAuthProvider>,
) -> Arc<StreamableHttpTransport> {
    let mut options =
        StreamableHttpTransportOptions::new(Url::parse(&format!("{ORIGIN}/mcp")).expect("url"));
    let mut headers = IndexMap::new();
    headers.insert(
        "Authorization".to_owned(),
        "Bearer caller-supplied-stale-token".to_owned(),
    );
    options.headers = Some(headers);
    options.fetch = Some(fetch.clone());
    options.auth_provider = Some(adapt_oauth_provider(provider.clone()));
    options.open_get_stream = Some(false);
    Arc::new(StreamableHttpTransport::new(options).expect("transport"))
}

fn client() -> McpClient {
    McpClient::new(McpClientOptions::new("oauth-test", "1.0.0"))
}

#[tokio::test]
async fn discovers_registers_authorizes_with_pkce_and_refreshes_on_401() {
    let expected_challenge: Arc<Mutex<Option<String>>> = Arc::default();
    let refreshes = Arc::new(AtomicUsize::new(0));
    let challenge = expected_challenge.clone();
    let refresh_count = refreshes.clone();
    let fetch: SharedFetch = HandlerFetch::shared(handler(move |request| {
        let challenge = challenge.clone();
        let refresh_count = refresh_count.clone();
        async move {
            let path = request.url.path().to_owned();
            match path.as_str() {
                "/.well-known/oauth-protected-resource/mcp" => json_reply(
                    200,
                    &json!({
                        "resource": format!("{ORIGIN}/mcp"),
                        "authorization_servers": [ORIGIN],
                        "scopes_supported": ["org:read"],
                    }),
                ),
                "/.well-known/oauth-authorization-server" => json_reply(
                    200,
                    &metadata(json!({
                        "registration_endpoint": format!("{ORIGIN}/register"),
                        "grant_types_supported": ["authorization_code", "refresh_token"],
                        "token_endpoint_auth_methods_supported": ["none"],
                        "code_challenge_methods_supported": ["S256"],
                    })),
                ),
                "/register" => {
                    let mut registered: Value = serde_json::from_str(&request.body).expect("body");
                    registered["client_id"] = json!("test-client");
                    registered["client_secret"] = json!("");
                    json_reply(201, &registered)
                }
                "/authorize" => {
                    let params = query(&request.url);
                    *lock(&challenge) = params.get("code_challenge").map(str::to_owned);
                    let mut redirect = Url::parse(params.get("redirect_uri").unwrap_or_default())
                        .expect("redirect");
                    redirect
                        .query_pairs_mut()
                        .append_pair("code", "test-code")
                        .append_pair("state", params.get("state").unwrap_or_default());
                    reply(302, &[("location", redirect.as_str())], "")
                }
                "/token" => {
                    let params = form(&request);
                    if params.get("grant_type") == Some("refresh_token") {
                        refresh_count.fetch_add(1, Ordering::SeqCst);
                        return json_reply(
                            200,
                            &json!({
                                "access_token": "refreshed-token",
                                "token_type": "Bearer",
                                "refresh_token": "",
                                "expires_in": null,
                            }),
                        );
                    }
                    let verifier = URL_SAFE_NO_PAD.encode(Sha256::digest(
                        params.get("code_verifier").unwrap_or_default().as_bytes(),
                    ));
                    if params.get("code") != Some("test-code")
                        || lock(&challenge).as_deref() != Some(verifier.as_str())
                    {
                        return json_reply(400, &json!({"error": "invalid_grant"}));
                    }
                    json_reply(
                        200,
                        &json!({
                            "access_token": "first-token",
                            "refresh_token": "refresh-token",
                            "token_type": "Bearer",
                            "scope": "",
                        }),
                    )
                }
                "/mcp" => {
                    let authorization = request.headers.get("authorization").cloned();
                    if request.method == "POST"
                        && authorization.as_deref() != Some("Bearer first-token")
                        && authorization.as_deref() != Some("Bearer refreshed-token")
                    {
                        return reply(
                            401,
                            &[(
                                "www-authenticate",
                                &format!(
                                    "Bearer resource_metadata=\"{ORIGIN}/.well-known/oauth-protected-resource/mcp\", scope=\"\""
                                ),
                            )],
                            "Unauthorized",
                        );
                    }
                    rpc_reply(&request)
                }
                _ => empty_reply(404),
            }
        }
    }));

    let callback = OAuthCallbackServer::listen(OAuthCallbackServerOptions::default())
        .await
        .expect("listen");
    let provider = TestOAuthProvider::new(&callback.redirect_url);
    let first_client = client();
    let error = first_client
        .connect(transport(&fetch, &provider))
        .await
        .expect_err("authorization required");
    assert_eq!(error.as_oauth(), Some(&OAuthFailure::AuthorizationRequired));
    let authorization_url = provider.authorization_url().expect("authorization url");
    let params = query(&authorization_url);
    assert_eq!(params.get("scope"), Some("org:read"));
    let resource = format!("{ORIGIN}/mcp");
    assert_eq!(params.get("resource"), Some(resource.as_str()));

    let callback_result = callback
        .wait_for_callback("expected-state", None)
        .expect("wait");
    let authorization = fetch
        .fetch(McpHttpRequest {
            method: "GET".into(),
            url: authorization_url,
            headers: IndexMap::new(),
            body: None,
            signal: None,
        })
        .await
        .expect("authorize");
    let location = authorization
        .header("location")
        .expect("location")
        .to_owned();
    reqwest::get(location).await.expect("callback request");
    let received = callback_result.await.expect("callback");
    let result = authorize_mcp(
        provider.as_ref(),
        &OAuthFlowOptions {
            server_url: format!("{ORIGIN}/mcp"),
            authorization_code: Some(received.code),
            fetch: Some(fetch.clone()),
            ..OAuthFlowOptions::default()
        },
    )
    .await
    .expect("exchange");
    assert_eq!(result, OAuthFlowResult::Authorized);

    let signed_in = client();
    signed_in
        .connect(transport(&fetch, &provider))
        .await
        .expect("connect");
    let tools = signed_in
        .list_tools(&McpRequestOptions::default())
        .await
        .expect("tools");
    assert_eq!(
        serde_json::to_value(tools).expect("json"),
        json!([{"name": "issues", "inputSchema": {"type": "object"}}])
    );
    signed_in.close().await;

    let stale = provider.tokens_now().expect("tokens");
    provider.with(|state| {
        state.tokens = Some(OAuthTokens {
            access_token: "stale-token".into(),
            ..stale
        });
    });
    let refreshed_client = client();
    refreshed_client
        .connect(transport(&fetch, &provider))
        .await
        .expect("connect");
    assert_eq!(
        provider.tokens_now(),
        Some(OAuthTokens {
            access_token: "refreshed-token".into(),
            refresh_token: Some("refresh-token".into()),
            token_type: "Bearer".into(),
            scope: Some("org:read".into()),
            ..OAuthTokens::default()
        })
    );
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    refreshed_client.close().await;
    callback.close().await;
}

#[tokio::test]
async fn shares_one_refresh_between_concurrent_401s_when_refresh_tokens_rotate() {
    let grants: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = grants.clone();
    let fetch: SharedFetch = HandlerFetch::shared(handler(move |request| {
        let recorded = recorded.clone();
        async move {
            match request.url.path() {
                "/.well-known/oauth-protected-resource/mcp" => json_reply(
                    200,
                    &json!({"resource": format!("{ORIGIN}/mcp"), "authorization_servers": ["not a url"]}),
                ),
                "/.well-known/oauth-authorization-server" => json_reply(200, &metadata(json!({}))),
                "/token" => {
                    let params = form(&request);
                    let refresh_token = params.get("refresh_token").unwrap_or_default().to_owned();
                    lock(&recorded).push(refresh_token.clone());
                    if refresh_token != "r1" {
                        return json_reply(400, &json!({"error": "invalid_grant"}));
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    json_reply(
                        200,
                        &json!({"access_token": "a2", "refresh_token": "r2", "token_type": "Bearer", "expires_in": 3600}),
                    )
                }
                _ => empty_reply(404),
            }
        }
    }));
    let store = Arc::new(MemoryOAuthStateStore::new());
    let provider = Arc::new(
        McpOAuthProvider::new(McpOAuthProviderOptions {
            server_url: format!("{ORIGIN}/mcp"),
            redirect_url: "http://127.0.0.1/callback".into(),
            client_metadata: OAuthClientMetadata {
                client_name: Some("test".into()),
                ..OAuthClientMetadata::default()
            },
            client_metadata_document: None,
            client_id: Some("client".into()),
            client_secret: None,
            store: Some(store.clone()),
            on_redirect: ignore_redirect(),
        })
        .expect("provider"),
    );
    provider
        .save_tokens(OAuthTokens {
            access_token: "a1".into(),
            refresh_token: Some("r1".into()),
            token_type: "Bearer".into(),
            ..OAuthTokens::default()
        })
        .await
        .expect("save");
    let auth = adapt_oauth_provider(provider.clone());
    let context = || unauthorized(401, "Bearer", "a1", fetch.clone());
    let (first, second) = tokio::join!(
        auth.on_unauthorized(context()),
        auth.on_unauthorized(context())
    );
    first.expect("first");
    second.expect("second");
    auth.on_unauthorized(context()).await.expect("late");
    assert_eq!(*lock(&grants), ["r1"]);
    assert_eq!(auth.token().await.as_deref(), Some("a2"));
    let state = store.load().await.expect("load").expect("state");
    assert_eq!(
        state.tokens.expect("tokens").refresh_token.as_deref(),
        Some("r2")
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs_f64()
        * 1000.0;
    assert!(state.tokens_expire_at.expect("expiry") > now + 3_500_000.0);
}

#[tokio::test]
async fn asks_for_authorization_instead_of_refreshing_when_the_server_needs_more_scope() {
    let provider = TestOAuthProvider::new("http://127.0.0.1/callback").with(|state| {
        state.client = Some(OAuthClientInformation::new("client"));
        state.tokens = Some(OAuthTokens {
            access_token: "a1".into(),
            refresh_token: Some("r1".into()),
            token_type: "Bearer".into(),
            scope: Some("repo read:org".into()),
            ..OAuthTokens::default()
        });
    });
    let fetch: SharedFetch = HandlerFetch::shared(handler(|request| async move {
        match request.url.path() {
            "/.well-known/oauth-authorization-server" => json_reply(200, &metadata(json!({}))),
            "/token" => empty_reply(500),
            _ => empty_reply(404),
        }
    }));
    let auth = adapt_oauth_provider(provider.clone());
    let error = auth
        .on_unauthorized(unauthorized(
            403,
            r#"Bearer error="insufficient_scope", scope="repo admin""#,
            "a1",
            fetch,
        ))
        .await
        .expect_err("authorization required");
    assert_eq!(error.as_oauth(), Some(&OAuthFailure::AuthorizationRequired));
    let url = provider.authorization_url().expect("authorization url");
    assert_eq!(query(&url).get("scope"), Some("repo read:org admin"));
    assert_eq!(
        provider
            .tokens_now()
            .map(|tokens| tokens.access_token)
            .as_deref(),
        Some("a1")
    );
}

fn provider_for(server_url: &str, store: Arc<MemoryOAuthStateStore>) -> McpOAuthProvider {
    McpOAuthProvider::new(McpOAuthProviderOptions {
        server_url: server_url.into(),
        redirect_url: "http://127.0.0.1/callback".into(),
        client_metadata: OAuthClientMetadata {
            client_name: Some("test".into()),
            ..OAuthClientMetadata::default()
        },
        client_metadata_document: None,
        client_id: None,
        client_secret: None,
        store: Some(store),
        on_redirect: ignore_redirect(),
    })
    .expect("provider")
}

#[tokio::test]
async fn binds_persisted_credentials_to_the_exact_mcp_server_url() {
    let store = Arc::new(MemoryOAuthStateStore::new());
    let first = provider_for("https://one.example/mcp", store.clone());
    first
        .save_tokens(OAuthTokens {
            access_token: "secret".into(),
            token_type: "Bearer".into(),
            ..OAuthTokens::default()
        })
        .await
        .expect("save");
    assert_eq!(
        first
            .tokens()
            .await
            .expect("tokens")
            .map(|tokens| tokens.access_token)
            .as_deref(),
        Some("secret")
    );

    let second = provider_for("https://two.example/mcp", store);
    assert_eq!(second.tokens().await.expect("tokens"), None);
}

#[tokio::test]
async fn registers_with_an_application_type_derived_from_the_redirect_uris_unless_one_is_set() {
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::default();
    let recorded = bodies.clone();
    let fetch: SharedFetch = HandlerFetch::shared(handler(move |request| {
        let recorded = recorded.clone();
        async move {
            let mut registered: Value = serde_json::from_str(&request.body).expect("body");
            lock(&recorded).push(registered.clone());
            registered["client_id"] = json!("client");
            json_reply(201, &registered)
        }
    }));
    let register = |redirect_uris: &[&str], application_type: Option<&str>| {
        let fetch = fetch.clone();
        let client_metadata = OAuthClientMetadata {
            redirect_uris: redirect_uris.iter().map(|uri| (*uri).to_owned()).collect(),
            application_type: application_type.map(str::to_owned),
            ..OAuthClientMetadata::default()
        };
        async move {
            register_client(
                ORIGIN,
                &RegisterClientOptions {
                    metadata: None,
                    client_metadata: &client_metadata,
                    scope: None,
                    fetch: &fetch,
                    signal: None,
                },
            )
            .await
            .expect("register");
        }
    };
    register(&["http://127.0.0.1:1234/callback"], None).await;
    register(&["http://[::1]/callback"], None).await;
    register(&["com.example.app:/callback"], None).await;
    register(&["https://app.example/callback"], None).await;
    register(&["http://localhost/callback"], Some("web")).await;
    let types: Vec<Value> = lock(&bodies)
        .iter()
        .map(|body| body["application_type"].clone())
        .collect();
    assert_eq!(
        types,
        [
            json!("native"),
            json!("native"),
            json!("native"),
            json!("web"),
            json!("web")
        ]
    );
}

#[tokio::test]
async fn rejects_authorization_metadata_whose_issuer_does_not_match_discovery() {
    let fetch: SharedFetch = HandlerFetch::shared(handler(|request| async move {
        if request.url.path() == "/.well-known/oauth-authorization-server" {
            return json_reply(
                200,
                &metadata(json!({"issuer": "https://attacker.example"})),
            );
        }
        empty_reply(404)
    }));
    let error = discover_authorization_server_metadata(
        ORIGIN,
        &fetch,
        &AuthorizationServerDiscoveryOptions::default(),
    )
    .await
    .expect_err("issuer mismatch");
    assert!(matches!(
        error.as_oauth(),
        Some(OAuthFailure::IssuerMismatch { .. })
    ));
}

#[tokio::test]
async fn rejects_non_http_authorization_endpoints_which_the_platform_url_handler_would_launch() {
    let endpoint: Arc<Mutex<String>> = Arc::default();
    let current = endpoint.clone();
    let fetch: SharedFetch = HandlerFetch::shared(handler(move |_request| {
        let current = current.clone();
        async move {
            json_reply(
                200,
                &metadata(json!({"authorization_endpoint": lock(&current).clone()})),
            )
        }
    }));
    for value in [
        "file://attacker.example/share/x.exe",
        "search-ms:query=x",
        "ms-msdt:/id",
    ] {
        value.clone_into(&mut lock(&endpoint));
        let error = discover_authorization_server_metadata(
            ORIGIN,
            &fetch,
            &AuthorizationServerDiscoveryOptions::default(),
        )
        .await
        .expect_err("invalid endpoint");
        assert!(error.message().contains("Invalid authorization endpoint"));
        let rejected = AuthorizationServerMetadata {
            authorization_endpoint: value.to_owned(),
            ..server_metadata()
        };
        let client = OAuthClientInformation::new("client");
        let error = start_authorization(
            ORIGIN,
            &StartAuthorizationOptions {
                metadata: Some(&rejected),
                client_information: &client,
                redirect_url: "http://127.0.0.1/callback",
                scope: None,
                state: None,
                resource: None,
            },
        )
        .expect_err("invalid endpoint");
        assert!(error.message().contains("Invalid authorization endpoint"));
    }
}

#[tokio::test]
async fn uses_a_configured_authorization_server_metadata_document_as_is() {
    let fetch: SharedFetch = HandlerFetch::shared(handler(|request| async move {
        match request.url.path() {
            "/.well-known/oauth-protected-resource/mcp" => json_reply(
                200,
                &json!({"resource": format!("{ORIGIN}/mcp"), "authorization_servers": [ORIGIN]}),
            ),
            "/idp/metadata.json" => json_reply(
                200,
                &json!({
                    "issuer": "https://idp.example",
                    "authorization_endpoint": format!("{ORIGIN}/idp/authorize"),
                    "token_endpoint": format!("{ORIGIN}/idp/token"),
                    "response_types_supported": ["code"],
                }),
            ),
            _ => empty_reply(404),
        }
    }));
    let provider = TestOAuthProvider::new("http://127.0.0.1/callback")
        .with(|state| state.client = Some(OAuthClientInformation::new("client")));
    let options = OAuthFlowOptions {
        server_url: format!("{ORIGIN}/mcp"),
        authorization_server_metadata_url: Some(
            Url::parse(&format!("{ORIGIN}/idp/metadata.json")).expect("url"),
        ),
        fetch: Some(fetch),
        ..OAuthFlowOptions::default()
    };
    assert_eq!(
        authorize_mcp(provider.as_ref(), &options)
            .await
            .expect("flow"),
        OAuthFlowResult::Redirect
    );
    let url = provider.authorization_url().expect("authorization url");
    assert_eq!(
        format!("{}{}", url.origin().ascii_serialization(), url.path()),
        format!("{ORIGIN}/idp/authorize")
    );
    let resource = format!("{ORIGIN}/mcp");
    assert_eq!(query(&url).get("resource"), Some(resource.as_str()));

    let insecure = OAuthFlowOptions {
        authorization_server_metadata_url: Some(
            Url::parse("http://idp.example/metadata.json").expect("url"),
        ),
        ..options
    };
    let error = authorize_mcp(provider.as_ref(), &insecure)
        .await
        .expect_err("insecure");
    assert!(matches!(
        error.as_oauth(),
        Some(OAuthFailure::InsecureEndpoint { .. })
    ));
}

#[tokio::test]
async fn exchanges_a_code_only_when_its_iss_parameter_names_the_authorization_server() {
    let codes: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = codes.clone();
    let fetch: SharedFetch = HandlerFetch::shared(handler(move |request| {
        let recorded = recorded.clone();
        async move {
            if request.method != "POST" {
                return empty_reply(404);
            }
            lock(&recorded).push(form(&request).get("code").unwrap_or_default().to_owned());
            json_reply(
                200,
                &json!({"access_token": "token", "token_type": "Bearer"}),
            )
        }
    }));
    let exchange = |code: &str, iss: Option<&str>, iss_supported: bool, with_metadata: bool| {
        let fetch = fetch.clone();
        let code = code.to_owned();
        let iss = iss.map(str::to_owned);
        async move {
            let provider = TestOAuthProvider::new("http://127.0.0.1/callback").with(|state| {
                state.client = Some(OAuthClientInformation::new("client"));
                state.verifier = Some("verifier".into());
                state.discovery = Some(OAuthDiscoveryState {
                    authorization_server_url: ORIGIN.into(),
                    authorization_server_metadata: with_metadata.then(|| {
                        AuthorizationServerMetadata {
                            authorization_response_iss_parameter_supported: Some(iss_supported),
                            ..server_metadata()
                        }
                    }),
                    resource_metadata: None,
                    resource_metadata_url: None,
                });
            });
            authorize_mcp(
                provider.as_ref(),
                &OAuthFlowOptions {
                    server_url: format!("{ORIGIN}/mcp"),
                    authorization_code: Some(code),
                    iss,
                    fetch: Some(fetch),
                    ..OAuthFlowOptions::default()
                },
            )
            .await
        }
    };
    let mismatch = |result: Result<OAuthFlowResult, McpFailure>| {
        matches!(
            result.expect_err("mismatch").as_oauth(),
            Some(OAuthFailure::IssuerMismatch { .. })
        )
    };
    assert!(mismatch(
        exchange("other", Some("https://attacker.example"), false, true).await
    ));
    assert!(mismatch(exchange("missing", None, true, true).await));
    assert_eq!(
        exchange("matching", Some(ORIGIN), true, true)
            .await
            .expect("matching"),
        OAuthFlowResult::Authorized
    );
    assert_eq!(
        exchange("omitted", None, false, true)
            .await
            .expect("omitted"),
        OAuthFlowResult::Authorized
    );
    assert!(mismatch(
        exchange(
            "unverifiable",
            Some("https://attacker.example"),
            false,
            false
        )
        .await
    ));
    assert_eq!(
        exchange("no-metadata", None, false, false)
            .await
            .expect("no metadata"),
        OAuthFlowResult::Authorized
    );
    assert_eq!(*lock(&codes), ["matching", "omitted", "no-metadata"]);
}

struct Stalled {
    paths: Arc<Mutex<Vec<String>>>,
    fetch: SharedFetch,
}

fn stalled() -> Stalled {
    let paths: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = paths.clone();
    let fetch = HandlerFetch::shared(handler(move |request| {
        let recorded = recorded.clone();
        async move {
            lock(&recorded).push(request.url.path().to_owned());
            std::future::pending::<Reply>().await
        }
    }));
    Stalled { paths, fetch }
}

async fn run_until_aborted(
    stalled: &Stalled,
    provider: &Arc<TestOAuthProvider>,
) -> (McpFailure, Option<String>) {
    let controller = AbortController::new();
    let count = lock(&stalled.paths).len();
    let flow_provider = provider.clone();
    let options = OAuthFlowOptions {
        server_url: format!("{ORIGIN}/mcp"),
        fetch: Some(stalled.fetch.clone()),
        signal: Some(controller.signal()),
        ..OAuthFlowOptions::default()
    };
    let flow = tokio::spawn(async move { authorize_mcp(flow_provider.as_ref(), &options).await });
    let paths = stalled.paths.clone();
    assert!(wait_for(|| lock(&paths).len() == count + 1).await);
    controller.abort();
    let error = flow.await.expect("flow task").expect_err("aborted");
    assert!(provider.authorization_url().is_none());
    let last = lock(&stalled.paths).last().cloned();
    (error, last)
}

#[tokio::test]
async fn stops_when_its_signal_aborts_without_falling_back_to_a_redirect() {
    let stalled = stalled();
    let (error, last) = run_until_aborted(
        &stalled,
        &TestOAuthProvider::new("http://127.0.0.1/callback"),
    )
    .await;
    assert_eq!(error.name(), "AbortError");
    assert_eq!(
        last.as_deref(),
        Some("/.well-known/oauth-protected-resource/mcp")
    );

    let refreshing = TestOAuthProvider::new("http://127.0.0.1/callback").with(|state| {
        state.client = Some(OAuthClientInformation::new("client"));
        state.tokens = Some(OAuthTokens {
            access_token: "a1".into(),
            refresh_token: Some("r1".into()),
            token_type: "Bearer".into(),
            ..OAuthTokens::default()
        });
        state.discovery = Some(OAuthDiscoveryState {
            authorization_server_url: ORIGIN.into(),
            authorization_server_metadata: Some(server_metadata()),
            resource_metadata: None,
            resource_metadata_url: None,
        });
    });
    let (error, last) = run_until_aborted(&stalled, &refreshing).await;
    assert_eq!(error.name(), "AbortError");
    assert_eq!(last.as_deref(), Some("/token"));
}

async fn listening(options: OAuthCallbackServerOptions) -> OAuthCallbackServer {
    OAuthCallbackServer::listen(options).await.expect("listen")
}

#[tokio::test]
async fn renders_plain_text_by_default() {
    let callback = listening(OAuthCallbackServerOptions::default()).await;
    let pending = callback.wait_for_callback("s1", None).expect("wait");
    let response = reqwest::get(format!("{}?code=abc&state=s1", callback.redirect_url))
        .await
        .expect("request");
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        response.text().await.expect("body"),
        "Authorization complete. You may close this window."
    );
    assert_eq!(pending.await.expect("callback").code, "abc");
    callback.close().await;
}

#[tokio::test]
async fn closes_while_the_browser_keeps_an_unused_connection_open() {
    let callback = listening(OAuthCallbackServerOptions::default()).await;
    let url = Url::parse(&callback.redirect_url).expect("url");
    let spare = tokio::net::TcpStream::connect((
        url.host_str().unwrap_or_default(),
        url.port().unwrap_or(0),
    ))
    .await
    .expect("connect");
    let pending = callback.wait_for_callback("s1", None).expect("wait");
    let response = reqwest::get(format!("{}?code=abc&state=s1", callback.redirect_url))
        .await
        .expect("request");
    assert_eq!(
        response.text().await.expect("body"),
        "Authorization complete. You may close this window."
    );
    assert_eq!(pending.await.expect("callback").code, "abc");
    let closed = tokio::time::timeout(Duration::from_secs(2), callback.close()).await;
    assert!(closed.is_ok(), "close timed out");
    drop(spare);
}

#[tokio::test]
async fn rejects_a_response_on_another_path_than_the_expected_one() {
    let callback = listening(OAuthCallbackServerOptions {
        extra_paths: vec!["/callback/server-id".into()],
        ..OAuthCallbackServerOptions::default()
    })
    .await;
    let origin = Url::parse(&callback.redirect_url)
        .expect("url")
        .origin()
        .ascii_serialization();
    let mixed_up = callback
        .wait_for_callback("s1", Some("/callback/server-id"))
        .expect("wait");
    let wrong = reqwest::get(format!("{origin}/callback?code=abc&state=s1"))
        .await
        .expect("request");
    assert_eq!(wrong.status().as_u16(), 400);
    let error = mixed_up.await.expect_err("another redirect URI");
    assert!(error.message().contains("arrived on another redirect URI"));

    let pending = callback
        .wait_for_callback("s2", Some("/callback/server-id"))
        .expect("wait");
    let right = reqwest::get(format!("{origin}/callback/server-id?code=abc&state=s2"))
        .await
        .expect("request");
    assert_eq!(right.status().as_u16(), 200);
    assert_eq!(pending.await.expect("callback").code, "abc");
    callback.close().await;
}

#[tokio::test]
async fn renders_pages_through_render_page() {
    let pages: Arc<Mutex<Vec<OAuthCallbackPage>>> = Arc::default();
    let recorded = pages.clone();
    let callback = listening(OAuthCallbackServerOptions {
        render_page: Some(Arc::new(move |page| {
            lock(&recorded).push(page.clone());
            match page {
                OAuthCallbackPage::Ok => "<p>ok</p>".to_owned(),
                OAuthCallbackPage::Failed { message, .. } => format!("<p>{message}</p>"),
            }
        })),
        ..OAuthCallbackServerOptions::default()
    })
    .await;
    let denied = callback.wait_for_callback("s1", None).expect("wait");
    let failure = reqwest::get(format!(
        "{}?error=access_denied&error_description=Denied&state=s1",
        callback.redirect_url
    ))
    .await
    .expect("request");
    assert_eq!(
        failure
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let error = denied.await.expect_err("denied");
    assert_eq!(error.message(), "Denied");
    assert_eq!(
        lock(&pages).last().cloned(),
        Some(OAuthCallbackPage::Failed {
            message: "Authorization failed. You may close this window.".into(),
            details: Some("Denied".into()),
        })
    );

    let pending = callback.wait_for_callback("s2", None).expect("wait");
    let success = reqwest::get(format!("{}?code=abc&state=s2", callback.redirect_url))
        .await
        .expect("request");
    assert_eq!(success.text().await.expect("body"), "<p>ok</p>");
    assert_eq!(pending.await.expect("callback").code, "abc");
    callback.close().await;
}
