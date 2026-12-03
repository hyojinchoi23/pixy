use std::{
    convert::Infallible,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use http_body_util::Full;
use hyper::{
    Request, Response, StatusCode, body::Incoming, server::conn::http1, service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use reqwest::Url;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::watch,
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use super::super::{
    helpers::cancelable,
    types::{AuthError, AuthInteraction, AuthPrompt, AuthResultValue, check_cancelled},
};

pub struct OAuthCallbackServerOptions {
    pub provider_name: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub redirect_host: Option<String>,
    pub state: Option<String>,
    pub signal: CancellationToken,
    pub timeout: Option<Duration>,
}

pub struct OAuthCallbackServer<T: Clone> {
    pub redirect_uri: String,
    shared: Arc<CallbackState<T>>,
    stop: CancellationToken,
    released: watch::Receiver<bool>,
}

enum CallbackStatus<T> {
    Pending,
    Claimed,
    Finished(AuthResultValue<Option<T>>),
}

struct CallbackState<T> {
    status: Mutex<CallbackStatus<T>>,
    completed: watch::Sender<bool>,
}

impl<T> CallbackState<T> {
    fn finish(&self, result: AuthResultValue<Option<T>>, if_pending: bool) {
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        match &*status {
            CallbackStatus::Finished(_) => return,
            CallbackStatus::Claimed if if_pending => return,
            _ => {}
        }
        *status = CallbackStatus::Finished(result);
        self.completed.send_replace(true);
    }
}

impl<T: Clone> OAuthCallbackServer<T> {
    pub async fn wait(&self) -> AuthResultValue<Option<T>> {
        let mut completed = self.shared.completed.subscribe();
        let _ = completed.wait_for(|done| *done).await;
        match &*self
            .shared
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            CallbackStatus::Finished(result) => result.clone(),
            _ => Err(AuthError::oauth("OAuth callback server closed")),
        }
    }

    pub fn cancel(&self) {
        self.shared.finish(Ok(None), true);
    }

    pub fn close(&self) {
        self.shared
            .finish(Err(AuthError::oauth("OAuth callback server closed")), false);
        self.stop.cancel();
    }

    pub async fn shutdown(&self) {
        self.close();
        let mut released = self.released.clone();
        let _ = released.wait_for(|released| *released).await;
    }
}

impl<T: Clone> Drop for OAuthCallbackServer<T> {
    fn drop(&mut self) {
        self.close();
    }
}

pub async fn start_oauth_callback_server<T, F, Fut>(
    options: OAuthCallbackServerOptions,
    complete: F,
) -> AuthResultValue<OAuthCallbackServer<T>>
where
    T: Clone + Send + 'static,
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = AuthResultValue<T>> + Send + 'static,
{
    let listener = cancelable(&options.signal, async {
        Ok(TcpListener::bind((options.host.as_str(), options.port)).await?)
    })
    .await?;
    let port = listener.local_addr()?.port();
    let host = options.redirect_host.as_deref().unwrap_or(&options.host);
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let redirect_uri = format!("http://{host}:{port}{}", options.path);
    let shared = Arc::new(CallbackState {
        status: Mutex::new(CallbackStatus::Pending),
        completed: watch::Sender::new(false),
    });
    let stop = CancellationToken::new();
    let (released_tx, released) = watch::channel(false);
    tokio::spawn(serve(
        listener,
        Arc::new(options),
        Arc::new(complete),
        shared.clone(),
        stop.clone(),
        released_tx,
    ));
    Ok(OAuthCallbackServer {
        redirect_uri,
        shared,
        stop,
        released,
    })
}

async fn serve<T, F, Fut>(
    listener: TcpListener,
    options: Arc<OAuthCallbackServerOptions>,
    complete: Arc<F>,
    shared: Arc<CallbackState<T>>,
    stop: CancellationToken,
    released: watch::Sender<bool>,
) where
    T: Send + 'static,
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = AuthResultValue<T>> + Send + 'static,
{
    let deadline = async {
        if let Some(timeout) = options.timeout {
            tokio::time::sleep(timeout).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(deadline);
    let mut completed = shared.completed.subscribe();
    let mut connections = JoinSet::new();
    loop {
        let pending = !*completed.borrow_and_update();
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            () = options.signal.cancelled(), if pending => shared.finish(Err(AuthError::cancelled()), false),
            () = &mut deadline, if pending => shared.finish(
                Err(AuthError::oauth(format!("{} sign-in timed out", options.provider_name))), false
            ),
            _ = completed.changed(), if pending => {},
            _ = connections.join_next(), if !connections.is_empty() => {},
            connection = listener.accept() => match connection {
                Ok((socket, _)) => {
                    connections.spawn(serve_connection(socket, options.clone(), complete.clone(), shared.clone(), stop.clone()));
                }
                Err(error) => {
                    shared.finish(Err(error.into()), false);
                    break;
                }
            },
        }
    }
    drop(listener);
    released.send_replace(true);
    while connections.join_next().await.is_some() {}
}

async fn serve_connection<T, F, Fut>(
    socket: impl AsyncRead + AsyncWrite + Unpin,
    options: Arc<OAuthCallbackServerOptions>,
    complete: Arc<F>,
    shared: Arc<CallbackState<T>>,
    stop: CancellationToken,
) where
    T: Send + 'static,
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = AuthResultValue<T>> + Send + 'static,
{
    let connection =
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(60))
            .serve_connection(
                TokioIo::new(socket),
                service_fn(move |request| {
                    let options = options.clone();
                    let shared = shared.clone();
                    let complete = complete.clone();
                    async move {
                        Ok::<_, Infallible>(handle(request, &options, &*complete, &shared).await)
                    }
                }),
            );
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => {},
        () = stop.cancelled() => {
            connection.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut connection).await;
        }
    }
}

async fn handle<T, F, Fut>(
    request: Request<Incoming>,
    options: &OAuthCallbackServerOptions,
    complete: &F,
    shared: &CallbackState<T>,
) -> Response<Full<Bytes>>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = AuthResultValue<T>>,
{
    let url = Url::parse("http://localhost").and_then(|base| base.join(&request.uri().to_string()));
    let Ok(url) = url else {
        return page(StatusCode::NOT_FOUND, "Callback route not found.", "");
    };
    if request.method() != hyper::Method::GET || url.path() != options.path {
        return page(StatusCode::NOT_FOUND, "Callback route not found.", "");
    }
    let params: Vec<_> = url.query_pairs().collect();
    let get = |name| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_ref())
    };
    if options
        .state
        .as_deref()
        .is_some_and(|state| Some(state) != get("state"))
    {
        return page(StatusCode::BAD_REQUEST, "State mismatch.", "");
    }
    let provider = &options.provider_name;
    let code = {
        let mut status = shared.status.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*status, CallbackStatus::Pending) {
            return page(
                StatusCode::CONFLICT,
                "This sign-in has already been handled.",
                "",
            );
        }
        if let Some(error) = get("error").filter(|value| !value.is_empty()) {
            let description = get("error_description").unwrap_or(error);
            let error = AuthError::oauth(format!("{provider} authorization failed: {description}"));
            *status = CallbackStatus::Finished(Err(error));
            shared.completed.send_replace(true);
            return page(
                StatusCode::BAD_REQUEST,
                &format!("{provider} authorization failed."),
                description,
            );
        }
        let Some(code) = get("code").filter(|value| !value.is_empty()) else {
            return page(StatusCode::BAD_REQUEST, "Missing authorization code.", "");
        };
        *status = CallbackStatus::Claimed;
        code.to_owned()
    };
    match complete(code).await {
        Ok(value) => {
            let response = page(
                StatusCode::OK,
                &format!("Signed in to {provider}. You may now close this page."),
                "",
            );
            shared.finish(Ok(Some(value)), false);
            response
        }
        Err(error) => {
            let response = page(
                StatusCode::BAD_GATEWAY,
                &format!("{provider} sign-in failed."),
                &error.message,
            );
            shared.finish(Err(error), false);
            response
        }
    }
}

pub(super) fn page(status: StatusCode, message: &str, details: &str) -> Response<Full<Bytes>> {
    let heading = if status == StatusCode::OK {
        "Authentication successful"
    } else {
        "Authentication failed"
    };
    let details = if details.is_empty() {
        String::new()
    } else {
        format!("<div class=\"details\">{}</div>", escape_html(details))
    };
    let template = include_str!("callback_page.html").trim_end();
    let mut body = String::with_capacity(template.len() + message.len() + details.len());
    let (head, tail) = template
        .split_once("<p>{message}</p>")
        .unwrap_or((template, ""));
    body.push_str(&head.replace("{heading}", heading));
    body.push_str("<p>");
    body.push_str(&escape_html(message));
    body.push_str("</p>");
    body.push_str(&tail.replace("{details}", &details));
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    response
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[derive(Debug, PartialEq, Eq)]
pub enum CallbackOrManual<T> {
    Callback(T),
    Manual(String),
}

pub async fn wait_for_callback_or_manual_input<T: Clone>(
    interaction: &dyn AuthInteraction,
    callback: Option<&OAuthCallbackServer<T>>,
    message: &str,
    placeholder: &str,
    signal: &CancellationToken,
) -> AuthResultValue<CallbackOrManual<T>> {
    let result = wait_for_callback_or_manual_input_inner(
        interaction,
        callback,
        message,
        placeholder,
        signal,
    )
    .await;
    if let Some(callback) = callback {
        callback.shutdown().await;
    }
    result
}

async fn wait_for_callback_or_manual_input_inner<T: Clone>(
    interaction: &dyn AuthInteraction,
    callback: Option<&OAuthCallbackServer<T>>,
    message: &str,
    placeholder: &str,
    signal: &CancellationToken,
) -> AuthResultValue<CallbackOrManual<T>> {
    check_cancelled(signal)?;
    let manual_signal = signal.child_token();
    let _cancel_prompt = manual_signal.clone().drop_guard();
    let manual = interaction.prompt(
        AuthPrompt::ManualCode {
            message: message.into(),
            placeholder: placeholder.into(),
        },
        manual_signal,
    );
    let Some(callback) = callback else {
        return cancelable(signal, manual)
            .await
            .map(CallbackOrManual::Manual);
    };
    tokio::pin!(manual);
    let wait = callback.wait();
    tokio::pin!(wait);
    let input = tokio::select! {
        biased;
        input = &mut manual => {
            callback.cancel();
            input
        }
        result = &mut wait => {
            return match result? {
                Some(value) => Ok(CallbackOrManual::Callback(value)),
                None => cancelable(signal, manual).await.map(CallbackOrManual::Manual),
            };
        }
    };
    let value = wait.await?;
    let input = input?;
    Ok(match value {
        Some(value) => CallbackOrManual::Callback(value),
        None => CallbackOrManual::Manual(input),
    })
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    use super::*;

    #[tokio::test]
    async fn flushes_callback_response_during_shutdown_and_closes_idle_connection()
    -> AuthResultValue<()> {
        let options = Arc::new(OAuthCallbackServerOptions {
            provider_name: "Example".into(),
            host: "127.0.0.1".into(),
            port: 0,
            path: "/callback".into(),
            redirect_host: None,
            state: Some("expected".into()),
            signal: CancellationToken::new(),
            timeout: None,
        });
        let stop = CancellationToken::new();
        let shared = Arc::new(CallbackState {
            status: Mutex::new(CallbackStatus::Pending),
            completed: watch::Sender::new(false),
        });
        let server = OAuthCallbackServer {
            redirect_uri: String::new(),
            shared: shared.clone(),
            stop: stop.clone(),
            released: watch::channel(false).1,
        };
        let complete = Arc::new(|code| async move { Ok(code) });
        let (mut client, socket) = duplex(8192);
        let (mut idle_client, idle_socket) = duplex(8192);
        let connections = async {
            tokio::join!(
                serve_connection(
                    socket,
                    options.clone(),
                    complete.clone(),
                    shared.clone(),
                    stop.clone()
                ),
                serve_connection(idle_socket, options, complete, shared, stop),
            );
        };
        let request = async {
            client
                .write_all(
                    b"GET /callback?state=expected&code=test HTTP/1.1\r\nHost: localhost\r\n\r\n",
                )
                .await?;
            let mut response = String::new();
            client.read_to_string(&mut response).await?;
            assert!(response.starts_with("HTTP/1.1 200 OK"));
            assert!(response.contains("Signed in to Example."));
            assert!(response.ends_with("</html>"));
            assert_eq!(idle_client.read(&mut [0]).await?, 0);
            Ok(())
        };
        let wait = async {
            assert_eq!(server.wait().await?.as_deref(), Some("test"));
            server.close();
            Ok(())
        };
        let (_, request, wait): (_, AuthResultValue<()>, AuthResultValue<()>) =
            tokio::time::timeout(Duration::from_secs(4), async {
                tokio::join!(connections, request, wait)
            })
            .await
            .map_err(|error| AuthError::oauth(error.to_string()))?;
        request?;
        wait
    }
}
