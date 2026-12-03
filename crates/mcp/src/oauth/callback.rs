use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Sleep;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::protocol::jsonrpc::McpFailure;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthCallback {
    pub code: String,
    pub state: String,
    pub iss: Option<String>,
}

/// Outcome shown on the browser page after the redirect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OAuthCallbackPage {
    Ok,
    Failed {
        message: String,
        details: Option<String>,
    },
}

pub type RenderPage = Arc<dyn Fn(&OAuthCallbackPage) -> String + Send + Sync>;

#[derive(Clone, Default)]
pub struct OAuthCallbackServerOptions {
    /// Address to listen on. Default: `127.0.0.1`.
    pub host: Option<String>,
    /// Host name in `redirect_url`, for example `localhost` for a client registered with it while
    /// listening on `127.0.0.1`. Default: `host`.
    pub redirect_host: Option<String>,
    pub port: Option<u16>,
    /// Default: `/callback`.
    pub path: Option<String>,
    /// More paths that receive the callback, for example a server-specific path of a redirect URI.
    pub extra_paths: Vec<String>,
    /// How long `wait_for_callback` waits. Default: five minutes.
    pub timeout: Option<Duration>,
    /// Render the browser page as HTML. Default: a plain-text message.
    pub render_page: Option<RenderPage>,
}

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

fn plain_text(page: &OAuthCallbackPage) -> String {
    match page {
        OAuthCallbackPage::Ok => "Authorization complete. You may close this window.".into(),
        OAuthCallbackPage::Failed { message, details } => match details {
            Some(details) if !details.is_empty() => format!("{message}\n\n{details}"),
            _ => message.clone(),
        },
    }
}

struct Pending {
    id: u64,
    sender: oneshot::Sender<Result<OAuthCallback, McpFailure>>,
    path: Option<String>,
}

#[derive(Default)]
struct PendingTable {
    next_id: u64,
    entries: HashMap<String, Pending>,
}

struct Shared {
    redirect_url: String,
    paths: Vec<String>,
    render_page: Option<RenderPage>,
    pending: Mutex<PendingTable>,
}

fn table(shared: &Shared) -> std::sync::MutexGuard<'_, PendingTable> {
    shared
        .pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A loopback HTTP server that receives the authorization response of a sign-in.
pub struct OAuthCallbackServer {
    pub redirect_url: String,
    shared: Arc<Shared>,
    timeout: Duration,
    stop: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

/// The authorization response of one `state`, once it arrives.
pub struct CallbackWait {
    receiver: oneshot::Receiver<Result<OAuthCallback, McpFailure>>,
    deadline: Pin<Box<Sleep>>,
    shared: Arc<Shared>,
    state: String,
    id: u64,
}

impl CallbackWait {
    fn forget(&self) {
        let mut table = table(&self.shared);
        if table
            .entries
            .get(&self.state)
            .is_some_and(|entry| entry.id == self.id)
        {
            table.entries.remove(&self.state);
        }
    }
}

impl Future for CallbackWait {
    type Output = Result<OAuthCallback, McpFailure>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        if let Poll::Ready(received) = Pin::new(&mut self.receiver).poll(context) {
            return Poll::Ready(
                received.unwrap_or_else(|_| Err(McpFailure::other("OAuth callback server closed"))),
            );
        }
        if self.deadline.as_mut().poll(context).is_ready() {
            self.forget();
            return Poll::Ready(Err(McpFailure::other("OAuth callback timed out")));
        }
        Poll::Pending
    }
}

impl Drop for CallbackWait {
    fn drop(&mut self) {
        self.forget();
    }
}

impl OAuthCallbackServer {
    pub async fn listen(options: OAuthCallbackServerOptions) -> Result<Self, McpFailure> {
        let host = options.host.unwrap_or_else(|| "127.0.0.1".into());
        let redirect_host = options.redirect_host.unwrap_or_else(|| host.clone());
        let path = options.path.unwrap_or_else(|| "/callback".into());
        let listener = TcpListener::bind((host.as_str(), options.port.unwrap_or(0)))
            .await
            .map_err(|error| McpFailure::other(error.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|error| McpFailure::other(error.to_string()))?
            .port();
        let bracketed = if redirect_host.contains(':') {
            format!("[{redirect_host}]")
        } else {
            redirect_host
        };
        let redirect_url = format!("http://{bracketed}:{port}{path}");
        let mut paths = vec![path];
        paths.extend(options.extra_paths);
        let shared = Arc::new(Shared {
            redirect_url: redirect_url.clone(),
            paths,
            render_page: options.render_page,
            pending: Mutex::new(PendingTable::default()),
        });
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve(listener, shared.clone(), stop.clone()));
        Ok(Self {
            redirect_url,
            shared,
            timeout: options.timeout.unwrap_or(DEFAULT_TIMEOUT),
            stop,
            task: Mutex::new(Some(task)),
        })
    }

    /// Wait for the authorization response with `state`. With `path`, a response on another path fails, so
    /// a server-specific redirect URI can tell authorization servers apart (RFC 9700 section 4.4.2.2).
    pub fn wait_for_callback(
        &self,
        state: &str,
        path: Option<&str>,
    ) -> Result<CallbackWait, McpFailure> {
        let mut table = table(&self.shared);
        if table.entries.contains_key(state) {
            return Err(McpFailure::other("OAuth state is already pending"));
        }
        let (sender, receiver) = oneshot::channel();
        let id = table.next_id;
        table.next_id += 1;
        table.entries.insert(
            state.to_owned(),
            Pending {
                id,
                sender,
                path: path.map(str::to_owned),
            },
        );
        Ok(CallbackWait {
            receiver,
            deadline: Box::pin(tokio::time::sleep(self.timeout)),
            shared: self.shared.clone(),
            state: state.to_owned(),
            id,
        })
    }

    pub async fn close(&self) {
        let pending = std::mem::take(&mut table(&self.shared).entries);
        for (_, entry) in pending {
            let _ = entry
                .sender
                .send(Err(McpFailure::other("OAuth callback server closed")));
        }
        self.stop.cancel();
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

impl Drop for OAuthCallbackServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(listener: TcpListener, shared: Arc<Shared>, stop: CancellationToken) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            _ = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept() => match accepted {
                Ok((socket, _)) => {
                    let shared = shared.clone();
                    connections.spawn(async move {
                        let service = service_fn(move |request| {
                            let shared = shared.clone();
                            async move { Ok::<_, Infallible>(handle(&request, &shared)) }
                        });
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(socket), service)
                            .await;
                    });
                }
                Err(_) => break,
            },
        }
    }
    drop(listener);
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

fn reply(shared: &Shared, status: StatusCode, page: &OAuthCallbackPage) -> Response<Full<Bytes>> {
    let mut response = if let Some(render) = &shared.render_page {
        let mut response = Response::new(Full::new(Bytes::from(render(page))));
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    } else {
        let mut response = Response::new(Full::new(Bytes::from(plain_text(page))));
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        response
    };
    *response.status_mut() = status;
    response
}

fn failed(message: &str) -> OAuthCallbackPage {
    OAuthCallbackPage::Failed {
        message: message.into(),
        details: None,
    }
}

fn handle(request: &Request<Incoming>, shared: &Shared) -> Response<Full<Bytes>> {
    let url =
        Url::parse(&shared.redirect_url).and_then(|base| base.join(&request.uri().to_string()));
    let Ok(url) = url else {
        return reply(shared, StatusCode::NOT_FOUND, &failed("Not found"));
    };
    if !shared.paths.iter().any(|path| path == url.path()) {
        return reply(shared, StatusCode::NOT_FOUND, &failed("Not found"));
    }
    let query = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let state = query("state").filter(|state| !state.is_empty());
    let pending = state
        .as_ref()
        .and_then(|state| table(shared).entries.remove(state));
    let (Some(state), Some(pending)) = (state, pending) else {
        return reply(
            shared,
            StatusCode::BAD_REQUEST,
            &failed("Invalid or expired OAuth state"),
        );
    };
    if let Some(expected) = &pending.path
        && url.path() != expected
    {
        let _ = pending.sender.send(Err(McpFailure::other(
            "The authorization response arrived on another redirect URI",
        )));
        return reply(
            shared,
            StatusCode::BAD_REQUEST,
            &failed("Unexpected redirect URI"),
        );
    }
    if let Some(error) = query("error").filter(|error| !error.is_empty()) {
        let description = query("error_description").unwrap_or(error);
        let _ = pending
            .sender
            .send(Err(McpFailure::other(description.clone())));
        return reply(
            shared,
            StatusCode::OK,
            &OAuthCallbackPage::Failed {
                message: "Authorization failed. You may close this window.".into(),
                details: Some(description),
            },
        );
    }
    let Some(code) = query("code").filter(|code| !code.is_empty()) else {
        let _ = pending.sender.send(Err(McpFailure::other(
            "OAuth callback did not include an authorization code",
        )));
        return reply(
            shared,
            StatusCode::BAD_REQUEST,
            &failed("Missing authorization code"),
        );
    };
    let iss = query("iss").filter(|iss| !iss.is_empty());
    let _ = pending.sender.send(Ok(OAuthCallback { code, state, iss }));
    reply(shared, StatusCode::OK, &OAuthCallbackPage::Ok)
}
