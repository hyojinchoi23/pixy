use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream;
use indexmap::IndexMap;
use pixy_mcp::abort::DEFAULT_ABORT_REASON;
use pixy_mcp::auth_provider::{McpFetch, McpHttpRequest, McpHttpResponse, SharedFetch};
use pixy_mcp::oauth::FormParams;
use pixy_mcp::protocol::jsonrpc::McpFailure;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Debug)]
pub struct Request {
    pub url: Url,
    pub body: String,
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub fn reply(status: u16, headers: &[(&str, &str)], body: &str) -> Reply {
    Reply {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body: body.to_owned(),
    }
}

pub fn json_reply(status: u16, body: &Value) -> Reply {
    reply(
        status,
        &[("content-type", "application/json")],
        &body.to_string(),
    )
}

pub fn empty_reply(status: u16) -> Reply {
    reply(status, &[], "")
}

pub type Handler = Arc<dyn Fn(Request) -> BoxFuture<'static, Reply> + Send + Sync>;

pub struct HandlerFetch {
    handler: Handler,
}

impl HandlerFetch {
    pub fn shared(handler: Handler) -> SharedFetch {
        Arc::new(Self { handler })
    }
}

impl McpFetch for HandlerFetch {
    fn fetch(
        &self,
        request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>> {
        let handler = self.handler.clone();
        Box::pin(async move {
            let signal = request.signal.clone();
            let answer = handler(Request {
                url: request.url,
                body: request.body.unwrap_or_default(),
            });
            let reply = match &signal {
                Some(signal) => tokio::select! {
                    () = signal.cancelled() => return Err(McpFailure::Abort(
                        signal.reason().unwrap_or_else(|| DEFAULT_ABORT_REASON.into()),
                    )),
                    reply = answer => reply,
                },
                None => answer.await,
            };
            let mut headers = IndexMap::new();
            for (name, value) in reply.headers {
                headers.insert(name, value);
            }
            Ok(McpHttpResponse {
                status: reply.status,
                headers,
                body: Some(Box::pin(stream::iter(vec![Ok(Bytes::from(reply.body))]))),
            })
        })
    }
}

pub fn handler<F, Fut>(function: F) -> Handler
where
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Reply> + Send + 'static,
{
    Arc::new(move |request| Box::pin(function(request)))
}

pub fn query(url: &Url) -> FormParams {
    FormParams::parse(url.query().unwrap_or(""))
}

type RequestHook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

#[derive(Default)]
struct ServerState {
    registrations: Vec<Value>,
    authorizations: Vec<FormParams>,
    token_requests: Vec<FormParams>,
    challenges: HashMap<String, String>,
    refresh_tokens: HashSet<String>,
    stall: HashSet<String>,
    refresh_failure: Option<(String, Option<RequestHook>)>,
    issued: usize,
}

#[derive(Clone, Copy, Default)]
pub struct ServerOptions {
    pub cimd: bool,
    pub iss_parameter: bool,
    pub iss: Option<&'static str>,
    pub redirect_path: Option<&'static str>,
}

/// Authorization server of an MCP server at `<origin>/mcp`: discovery, dynamic client registration,
/// PKCE, and rotating refresh tokens. Token responses name no scope. `cimd` advertises Client ID
/// Metadata Documents, `iss_parameter` the `iss` parameter of authorization responses. Paths in `stall`
/// never answer.
pub struct AuthorizationServer {
    origin: String,
    state: Arc<Mutex<ServerState>>,
    fetch: SharedFetch,
}

impl AuthorizationServer {
    pub fn start(options: ServerOptions) -> Self {
        let origin = "http://127.0.0.1:4100".to_owned();
        let state: Arc<Mutex<ServerState>> = Arc::default();
        let handler_state = state.clone();
        let handler_origin = origin.clone();
        let fetch = HandlerFetch::shared(handler(move |request| {
            serve(
                handler_state.clone(),
                handler_origin.clone(),
                options,
                request,
            )
        }));
        Self {
            origin,
            state,
            fetch,
        }
    }

    pub fn server_url(&self) -> String {
        format!("{}/mcp", self.origin)
    }

    pub fn fetch(&self) -> SharedFetch {
        self.fetch.clone()
    }

    pub fn registrations(&self) -> Vec<Value> {
        lock(&self.state).registrations.clone()
    }

    pub fn authorizations(&self) -> Vec<FormParams> {
        lock(&self.state).authorizations.clone()
    }

    pub fn token_requests(&self) -> Vec<FormParams> {
        lock(&self.state).token_requests.clone()
    }

    pub fn grant_types(&self) -> Vec<String> {
        self.token_requests()
            .iter()
            .map(|request| request.get("grant_type").unwrap_or_default().to_owned())
            .collect()
    }

    /// Follows the authorization URL like a browser, up to the redirect back to the application.
    pub async fn authorize_in_browser(&self, authorization_url: &str) -> String {
        let response = self
            .fetch
            .fetch(McpHttpRequest {
                method: "GET".into(),
                url: Url::parse(authorization_url).expect("authorization url"),
                headers: IndexMap::new(),
                body: None,
                signal: None,
            })
            .await
            .expect("authorization request");
        response.header("location").unwrap_or_default().to_owned()
    }
}

async fn serve(
    state: Arc<Mutex<ServerState>>,
    origin: String,
    options: ServerOptions,
    request: Request,
) -> Reply {
    let path = request.url.path().to_owned();
    if lock(&state).stall.contains(&path) {
        std::future::pending::<()>().await;
    }
    match path.as_str() {
        "/.well-known/oauth-protected-resource/mcp" => json_reply(
            200,
            &json!({"resource": format!("{origin}/mcp"), "authorization_servers": [origin]}),
        ),
        "/.well-known/oauth-authorization-server" => {
            let mut metadata = json!({
                "issuer": origin,
                "authorization_endpoint": format!("{origin}/authorize"),
                "token_endpoint": format!("{origin}/token"),
                "registration_endpoint": format!("{origin}/register"),
                "response_types_supported": ["code"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none"],
            });
            if options.cimd {
                metadata["client_id_metadata_document_supported"] = json!(true);
            }
            if options.iss_parameter {
                metadata["authorization_response_iss_parameter_supported"] = json!(true);
            }
            json_reply(200, &metadata)
        }
        "/register" => {
            let mut metadata: Value =
                serde_json::from_str(&request.body).expect("registration body");
            let mut state = lock(&state);
            state.registrations.push(metadata.clone());
            metadata["client_id"] = json!(format!("client-{}", state.registrations.len()));
            json_reply(201, &metadata)
        }
        "/authorize" => {
            let params = query(&request.url);
            let mut state = lock(&state);
            state.authorizations.push(params.clone());
            let code = format!("code-{}", state.authorizations.len());
            state.challenges.insert(
                code.clone(),
                params.get("code_challenge").unwrap_or_default().to_owned(),
            );
            let mut redirect =
                Url::parse(params.get("redirect_uri").unwrap_or_default()).expect("redirect uri");
            redirect
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", params.get("state").unwrap_or_default());
            if options.iss_parameter {
                redirect
                    .query_pairs_mut()
                    .append_pair("iss", options.iss.unwrap_or(&origin));
            }
            if let Some(path) = options.redirect_path {
                redirect.set_path(path);
            }
            reply(302, &[("location", redirect.as_str())], "")
        }
        "/token" => {
            let params = FormParams::parse(&request.body);
            lock(&state).token_requests.push(params.clone());
            token(&state, &params).await
        }
        _ => empty_reply(404),
    }
}

fn issue_tokens(state: &mut ServerState) -> Reply {
    state.issued += 1;
    state
        .refresh_tokens
        .insert(format!("refresh-{}", state.issued));
    json_reply(
        200,
        &json!({
            "access_token": format!("access-{}", state.issued),
            "refresh_token": format!("refresh-{}", state.issued),
            "token_type": "Bearer",
        }),
    )
}

async fn token(state: &Arc<Mutex<ServerState>>, params: &FormParams) -> Reply {
    if params.get("grant_type") == Some("authorization_code") {
        let mut state = lock(state);
        let code = params.get("code").unwrap_or_default().to_owned();
        let verifier = URL_SAFE_NO_PAD.encode(Sha256::digest(
            params.get("code_verifier").unwrap_or_default().as_bytes(),
        ));
        if state.challenges.get(&code) != Some(&verifier) {
            return json_reply(400, &json!({"error": "invalid_grant"}));
        }
        state.challenges.remove(&code);
        return issue_tokens(&mut state);
    }
    let failure = lock(state).refresh_failure.take();
    if let Some((error, on_request)) = failure {
        if let Some(on_request) = on_request {
            on_request().await;
        }
        return json_reply(400, &json!({"error": error}));
    }
    let mut state = lock(state);
    if !state
        .refresh_tokens
        .remove(params.get("refresh_token").unwrap_or_default())
    {
        return json_reply(400, &json!({"error": "invalid_grant"}));
    }
    issue_tokens(&mut state)
}
