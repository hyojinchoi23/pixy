use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use pixy_mcp::protocol::types::LATEST_PROTOCOL_VERSION;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use url::Url;

#[derive(Clone, Default)]
pub struct ServerOptions {
    pub iss: Option<String>,
    pub iss_parameter: bool,
    pub cimd: bool,
    pub redirect_path: Option<String>,
}

pub struct StalledRequest {
    pub closed: Arc<AtomicBool>,
}

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn reply(status: u16, headers: &[(&str, &str)], body: &str) -> Reply {
    Reply {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body: body.to_owned(),
    }
}

fn json_reply(status: u16, body: &Value, headers: &[(&str, &str)]) -> Reply {
    let mut all = vec![("content-type", "application/json")];
    all.extend_from_slice(headers);
    reply(status, &all, &body.to_string())
}

#[derive(Default)]
struct State {
    options: ServerOptions,
    origin: String,
    log: Mutex<Vec<String>>,
    registrations: Mutex<Vec<Value>>,
    authorizations: Mutex<Vec<Vec<(String, String)>>>,
    token_requests: Mutex<Vec<Vec<(String, String)>>>,
    deletes: Mutex<Vec<Option<String>>>,
    stall: Mutex<HashSet<String>>,
    stalled: Mutex<Vec<StalledRequest>>,
    valid_tokens: Mutex<HashSet<String>>,
    refresh_tokens: Mutex<HashSet<String>>,
    challenges: Mutex<HashMap<String, String>>,
    issued: AtomicUsize,
}

impl State {
    fn issue_tokens(&self) -> Value {
        let number = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let access = format!("access-{number}");
        let refresh = format!("refresh-{number}");
        self.valid_tokens.lock().insert(access.clone());
        self.refresh_tokens.lock().insert(refresh.clone());
        json!({
            "access_token": access,
            "refresh_token": refresh,
            "token_type": "Bearer",
            "expires_in": 3600,
        })
    }

    fn handle_mcp(&self, request: &Request) -> Reply {
        let token = request
            .header("authorization")
            .map(|value| value.strip_prefix("Bearer ").unwrap_or(value).to_owned());
        if request.method == "DELETE" {
            self.deletes.lock().push(token.clone());
        }
        if request.method != "POST" {
            return reply(if request.method == "GET" { 405 } else { 200 }, &[], "");
        }
        let valid = token
            .as_ref()
            .is_some_and(|token| self.valid_tokens.lock().contains(token));
        if !valid {
            self.log
                .lock()
                .push(format!("401 {}", token.as_deref().unwrap_or("none")));
            let challenge = format!(
                "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
                self.origin
            );
            return reply(401, &[("www-authenticate", &challenge)], "");
        }
        let message: Value = serde_json::from_str(&request.body).unwrap_or(Value::Null);
        if message.get("id").is_none() {
            return reply(202, &[], "");
        }
        let token = token.unwrap_or_default();
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": LATEST_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "issues", "version": "1.0.0" },
            }),
            "tools/list" => json!({ "tools": [
                { "name": "whoami", "inputSchema": { "type": "object", "properties": {} } },
            ] }),
            "tools/call" => {
                self.log.lock().push(format!("call {token}"));
                json!({ "content": [{ "type": "text", "text": format!("token {token}") }] })
            }
            _ => json!({}),
        };
        json_reply(
            200,
            &json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }),
            &[("mcp-session-id", "session-1")],
        )
    }

    fn handle(&self, request: &Request) -> Reply {
        let url = Url::parse(&format!("{}{}", self.origin, request.target)).unwrap();
        let origin = &self.origin;
        match url.path() {
            "/mcp" => self.handle_mcp(request),
            "/.well-known/oauth-protected-resource/mcp" => json_reply(
                200,
                &json!({ "resource": format!("{origin}/mcp"), "authorization_servers": [origin] }),
                &[],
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
                if self.options.cimd {
                    metadata["client_id_metadata_document_supported"] = json!(true);
                }
                if self.options.iss_parameter {
                    metadata["authorization_response_iss_parameter_supported"] = json!(true);
                }
                json_reply(200, &metadata, &[])
            }
            "/register" => {
                let mut metadata: Value =
                    serde_json::from_str(&request.body).unwrap_or(Value::Null);
                self.log.lock().push("register".to_owned());
                self.registrations.lock().push(metadata.clone());
                metadata["client_id"] = json!("client-1");
                json_reply(201, &metadata, &[])
            }
            "/authorize" => {
                let params: Vec<(String, String)> = url
                    .query_pairs()
                    .map(|(key, value)| (key.into_owned(), value.into_owned()))
                    .collect();
                self.authorizations.lock().push(params.clone());
                let param = |name: &str| {
                    params
                        .iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.clone())
                        .unwrap_or_default()
                };
                let code = {
                    let mut challenges = self.challenges.lock();
                    let code = format!("code-{}", challenges.len() + 1);
                    challenges.insert(code.clone(), param("code_challenge"));
                    code
                };
                let mut redirect = Url::parse(&param("redirect_uri")).unwrap();
                if let Some(path) = &self.options.redirect_path {
                    redirect.set_path(path);
                }
                let kept: Vec<(String, String)> = redirect
                    .query_pairs()
                    .filter(|(key, _)| !["code", "state", "iss"].contains(&key.as_ref()))
                    .map(|(key, value)| (key.into_owned(), value.into_owned()))
                    .collect();
                {
                    let mut query = redirect.query_pairs_mut();
                    query.clear();
                    for (key, value) in kept {
                        query.append_pair(&key, &value);
                    }
                    query.append_pair("code", &code);
                    query.append_pair("state", &param("state"));
                    let iss = self
                        .options
                        .iss
                        .clone()
                        .or_else(|| self.options.iss_parameter.then(|| self.origin.clone()));
                    if let Some(iss) = iss {
                        query.append_pair("iss", &iss);
                    }
                }
                reply(302, &[("location", redirect.as_str())], "")
            }
            "/token" => {
                let params: Vec<(String, String)> =
                    url::form_urlencoded::parse(request.body.as_bytes())
                        .map(|(key, value)| (key.into_owned(), value.into_owned()))
                        .collect();
                self.token_requests.lock().push(params.clone());
                let param = |name: &str| {
                    params
                        .iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.clone())
                        .unwrap_or_default()
                };
                let invalid = || json_reply(400, &json!({ "error": "invalid_grant" }), &[]);
                if param("grant_type") == "authorization_code" {
                    let code = param("code");
                    let verifier =
                        URL_SAFE_NO_PAD.encode(Sha256::digest(param("code_verifier").as_bytes()));
                    let challenge = self.challenges.lock().get(&code).cloned();
                    if challenge.as_deref() != Some(verifier.as_str())
                        || challenge.as_deref() == Some("")
                    {
                        return invalid();
                    }
                    self.challenges.lock().remove(&code);
                    self.log.lock().push("token code".to_owned());
                    return json_reply(200, &self.issue_tokens(), &[]);
                }
                if !self.refresh_tokens.lock().remove(&param("refresh_token")) {
                    return invalid();
                }
                self.log.lock().push("token refresh".to_owned());
                json_reply(200, &self.issue_tokens(), &[])
            }
            _ => reply(404, &[], ""),
        }
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some(Request {
        method,
        target,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Status",
    }
}

async fn serve(mut stream: TcpStream, state: Arc<State>) {
    let Some(request) = read_request(&mut stream).await else {
        return;
    };
    let path = request
        .target
        .split('?')
        .next()
        .unwrap_or_default()
        .to_owned();
    if state.stall.lock().contains(&path) {
        let closed = Arc::new(AtomicBool::new(false));
        state.stalled.lock().push(StalledRequest {
            closed: closed.clone(),
        });
        let mut sink = [0_u8; 1024];
        while matches!(stream.read(&mut sink).await, Ok(read) if read > 0) {}
        closed.store(true, Ordering::SeqCst);
        return;
    }
    let reply = state.handle(&request);
    let mut head = format!(
        "HTTP/1.1 {} {}\r\ncontent-length: {}\r\nconnection: close\r\n",
        reply.status,
        reason(reply.status),
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(reply.body.as_bytes()).await;
    let _ = stream.shutdown().await;
}

pub struct OAuthMcpServer {
    pub url: String,
    state: Arc<State>,
    accept: JoinHandle<()>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl OAuthMcpServer {
    pub async fn start(options: ServerOptions) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = Arc::new(State {
            options,
            origin: origin.clone(),
            ..State::default()
        });
        let connections: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let accept = {
            let (state, connections) = (state.clone(), connections.clone());
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    connections
                        .lock()
                        .push(tokio::spawn(serve(stream, state.clone())));
                }
            })
        };
        Self {
            url: format!("{origin}/mcp"),
            state,
            accept,
            connections,
        }
    }

    pub fn log(&self) -> Vec<String> {
        self.state.log.lock().clone()
    }

    pub fn registrations(&self) -> Vec<Value> {
        self.state.registrations.lock().clone()
    }

    pub fn deletes(&self) -> Vec<Option<String>> {
        self.state.deletes.lock().clone()
    }

    pub fn stall(&self, path: &str) {
        self.state.stall.lock().insert(path.to_owned());
    }

    pub fn stalled_count(&self) -> usize {
        self.state.stalled.lock().len()
    }

    pub fn stalled_closed(&self, index: usize) -> bool {
        self.state
            .stalled
            .lock()
            .get(index)
            .is_some_and(|request| request.closed.load(Ordering::SeqCst))
    }

    pub fn expire_access_tokens(&self) {
        self.state.valid_tokens.lock().clear();
    }

    pub fn close(&self) {
        self.accept.abort();
        for connection in self.connections.lock().drain(..) {
            connection.abort();
        }
    }
}

impl Drop for OAuthMcpServer {
    fn drop(&mut self) {
        self.close();
    }
}
