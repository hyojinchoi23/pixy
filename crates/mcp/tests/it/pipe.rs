use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use pixy_mcp::client::{McpClient, McpClientOptions, McpRequestOptions};
use pixy_mcp::protocol::jsonrpc::{JsonRpcMessage, McpFailure};
use pixy_mcp::transports::pipe::{
    McpPipe, McpPipeHandlers, PipeOpen, PipeTransport, PipeTransportOptions,
};
use pixy_mcp::transports::transport::{McpTransport, McpTransportSendOptions};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use crate::support::{fixture, lock, object, settle, values};

type ExitState = Option<Result<(), McpFailure>>;

struct FakePipe {
    calls: Arc<Mutex<Vec<String>>>,
    written: Arc<Mutex<Vec<String>>>,
    exit: watch::Sender<ExitState>,
}

impl McpPipe for FakePipe {
    fn write(&self, data: &[u8]) {
        lock(&self.written).push(String::from_utf8_lossy(data).into_owned());
    }

    fn close_stdin(&self) {
        lock(&self.calls).push("closeStdin".into());
    }

    fn close(&self) {
        lock(&self.calls).push("close".into());
        self.exit
            .send_replace(Some(Err(McpFailure::other("aborted"))));
    }

    fn exited(&self) -> BoxFuture<'static, Result<(), McpFailure>> {
        let mut receiver = self.exit.subscribe();
        Box::pin(async move {
            match receiver.wait_for(Option::is_some).await {
                Ok(state) => (*state).clone().unwrap_or(Ok(())),
                Err(_) => Err(McpFailure::closed()),
            }
        })
    }
}

struct FakeProgram {
    transport: PipeTransport,
    calls: Arc<Mutex<Vec<String>>>,
    written: Arc<Mutex<Vec<String>>>,
    messages: Arc<Mutex<Vec<JsonRpcMessage>>>,
    errors: Arc<Mutex<Vec<McpFailure>>>,
    closed: Arc<AtomicBool>,
    handlers: Arc<Mutex<Option<McpPipeHandlers>>>,
    exit: watch::Sender<ExitState>,
}

impl FakeProgram {
    fn stdout(&self, text: &str) {
        let handlers = lock(&self.handlers).clone().expect("handlers");
        (handlers.on_stdout)(text.as_bytes());
    }

    fn stderr(&self, text: &str) {
        let handlers = lock(&self.handlers).clone().expect("handlers");
        (handlers.on_stderr)(text.as_bytes());
    }

    fn exit(&self) {
        self.exit.send_replace(Some(Ok(())));
    }

    fn fail(&self, error: McpFailure) {
        self.exit.send_replace(Some(Err(error)));
    }

    fn error_messages(&self) -> Vec<String> {
        lock(&self.errors).iter().map(McpFailure::message).collect()
    }
}

fn configure(
    options: &mut PipeTransportOptions,
    max_message_bytes: Option<usize>,
    max_stderr_bytes: Option<usize>,
    close_timeout_ms: Option<u64>,
    on_stderr: Option<Arc<dyn Fn(String) + Send + Sync>>,
) {
    options.max_message_bytes = max_message_bytes;
    options.max_stderr_bytes = max_stderr_bytes;
    options.close_timeout_ms = close_timeout_ms;
    options.on_stderr = on_stderr;
}

async fn start_fake_with(
    max_message_bytes: Option<usize>,
    max_stderr_bytes: Option<usize>,
    close_timeout_ms: Option<u64>,
    on_stderr: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> FakeProgram {
    let (exit, _) = watch::channel::<ExitState>(None);
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let written: Arc<Mutex<Vec<String>>> = Arc::default();
    let handlers: Arc<Mutex<Option<McpPipeHandlers>>> = Arc::default();
    let pipe: Arc<dyn McpPipe> = Arc::new(FakePipe {
        calls: calls.clone(),
        written: written.clone(),
        exit: exit.clone(),
    });
    let open: PipeOpen = {
        let handlers = handlers.clone();
        Arc::new(move |open_handlers| {
            *lock(&handlers) = Some(open_handlers);
            let pipe = pipe.clone();
            Box::pin(async move { Ok(pipe) })
        })
    };
    let mut options = PipeTransportOptions::new(open);
    configure(
        &mut options,
        max_message_bytes,
        max_stderr_bytes,
        close_timeout_ms,
        on_stderr,
    );
    let transport = PipeTransport::new(options);
    let messages: Arc<Mutex<Vec<JsonRpcMessage>>> = Arc::default();
    let errors: Arc<Mutex<Vec<McpFailure>>> = Arc::default();
    let closed = Arc::new(AtomicBool::new(false));
    {
        let messages = messages.clone();
        let _ = transport.on_message(Arc::new(move |message| lock(&messages).push(message)));
        let errors = errors.clone();
        let _ = transport.on_error(Arc::new(move |error| lock(&errors).push(error)));
        let closed = closed.clone();
        let _ = transport.on_close(Arc::new(move || closed.store(true, Ordering::SeqCst)));
    }
    transport.start().await.expect("start");
    FakeProgram {
        transport,
        calls,
        written,
        messages,
        errors,
        closed,
        handlers,
        exit,
    }
}

async fn start_fake() -> FakeProgram {
    start_fake_with(None, None, None, None).await
}

fn ping(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "ping"})
}

fn ping_message(id: u64) -> JsonRpcMessage {
    JsonRpcMessage::request(id, "ping", None)
}

#[tokio::test]
async fn joins_messages_split_across_chunks_and_splits_several_messages_in_one_chunk() {
    let program = start_fake().await;
    let [first, second, third] = [1, 2, 3].map(|id| ping(id).to_string());
    program.stdout(&first[..10]);
    program.stdout(&format!("{}\n{second}", &first[10..]));
    program.stdout(&format!("\n{third}\n"));
    assert_eq!(values(&program.messages), vec![ping(1), ping(2), ping(3)]);
    assert!(program.error_messages().is_empty());
}

#[tokio::test]
async fn strips_a_trailing_carriage_return_and_skips_blank_lines() {
    let program = start_fake().await;
    program.stdout(&format!("\n\r\n   \n{}\r\n\n", ping(1)));
    assert_eq!(values(&program.messages), vec![ping(1)]);
    assert!(program.error_messages().is_empty());
}

#[tokio::test]
async fn reports_invalid_messages_and_keeps_reading() {
    let program = start_fake().await;
    program.stdout(&format!("not json\n{{\"jsonrpc\":\"1.0\"}}\n{}\n", ping(1)));
    assert_eq!(values(&program.messages), vec![ping(1)]);
    assert_eq!(program.error_messages().len(), 2);
}

#[tokio::test]
async fn drops_messages_over_max_message_bytes_complete_or_not() {
    let program = start_fake_with(Some(48), None, None, None).await;
    program.stdout(&format!(
        "{}\n{}\n",
        json!({"jsonrpc": "2.0", "method": "x".repeat(48)}),
        ping(1)
    ));
    program.stdout(&"y".repeat(49));
    program.stdout(&format!("\n{}\n", ping(2)));
    assert_eq!(values(&program.messages), vec![ping(1), ping(2)]);
    assert_eq!(
        program.error_messages(),
        vec![
            "MCP stdio message exceeds 48 bytes".to_owned(),
            "MCP stdio message exceeds 48 bytes".to_owned()
        ]
    );
}

#[tokio::test]
async fn keeps_a_bounded_stderr_tail_and_passes_every_chunk_to_on_stderr() {
    let chunks: Arc<Mutex<Vec<String>>> = Arc::default();
    let on_stderr: Arc<dyn Fn(String) + Send + Sync> = {
        let chunks = chunks.clone();
        Arc::new(move |chunk| lock(&chunks).push(chunk))
    };
    let program = start_fake_with(None, Some(8), None, Some(on_stderr)).await;
    program.stderr("starting\n");
    program.stderr("ready\n");
    assert_eq!(
        *lock(&chunks),
        vec!["starting\n".to_owned(), "ready\n".to_owned()]
    );
    assert_eq!(program.transport.stderr(), "g\nready\n");
}

#[tokio::test]
async fn writes_each_message_as_one_line() {
    let program = start_fake().await;
    program
        .transport
        .send(ping_message(1), McpTransportSendOptions::default())
        .await
        .expect("send");
    assert_eq!(*lock(&program.written), vec![format!("{}\n", ping(1))]);
}

#[tokio::test]
async fn reports_an_incomplete_message_when_the_program_exits_then_closes() {
    let program = start_fake().await;
    program.stdout("{\"jsonrpc\":\"2.0\"");
    program.exit();
    settle().await;
    assert_eq!(
        program.error_messages(),
        vec!["MCP stdio server closed with an incomplete JSON-RPC message".to_owned()]
    );
    assert!(program.closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn reports_a_failed_exit_it_did_not_cause_then_closes() {
    let program = start_fake().await;
    program.fail(McpFailure::other("connection lost"));
    settle().await;
    assert_eq!(program.error_messages(), vec!["connection lost".to_owned()]);
    assert!(program.closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn rejects_send_after_close_and_after_the_program_ended() {
    let closed_by_us = start_fake().await;
    closed_by_us.exit();
    closed_by_us.transport.close().await;
    let error = closed_by_us
        .transport
        .send(ping_message(1), McpTransportSendOptions::default())
        .await
        .expect_err("closed");
    assert!(error.is_connection_closed());

    let ended = start_fake().await;
    ended.exit();
    settle().await;
    let error = ended
        .transport
        .send(ping_message(1), McpTransportSendOptions::default())
        .await
        .expect_err("ended");
    assert!(error.is_connection_closed());
    assert!(lock(&ended.written).is_empty());
}

#[tokio::test]
async fn closes_stdin_and_does_not_kill_a_program_that_exits_in_time() {
    let program = start_fake().await;
    let closing = tokio::spawn({
        let transport = program.transport.clone();
        async move { transport.close().await }
    });
    settle().await;
    assert_eq!(*lock(&program.calls), vec!["closeStdin".to_owned()]);
    let error = program
        .transport
        .send(ping_message(1), McpTransportSendOptions::default())
        .await
        .expect_err("closing");
    assert!(error.is_connection_closed());
    assert!(lock(&program.written).is_empty());
    program.exit();
    closing.await.expect("close");
    assert_eq!(*lock(&program.calls), vec!["closeStdin".to_owned()]);
    settle().await;
    assert!(program.closed.load(Ordering::SeqCst));
    assert!(program.error_messages().is_empty());
}

#[tokio::test]
async fn shuts_down_once_when_closed_twice() {
    let program = start_fake().await;
    let first = tokio::spawn({
        let transport = program.transport.clone();
        async move { transport.close().await }
    });
    let second = tokio::spawn({
        let transport = program.transport.clone();
        async move { transport.close().await }
    });
    settle().await;
    program.exit();
    first.await.expect("first");
    second.await.expect("second");
    program.transport.close().await;
    settle().await;
    assert_eq!(*lock(&program.calls), vec!["closeStdin".to_owned()]);
    assert!(program.closed.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn kills_a_program_only_after_close_timeout_ms() {
    let program = start_fake_with(None, None, Some(1_000), None).await;
    let closing = tokio::spawn({
        let transport = program.transport.clone();
        async move { transport.close().await }
    });
    settle().await;
    tokio::time::advance(Duration::from_millis(999)).await;
    settle().await;
    assert_eq!(*lock(&program.calls), vec!["closeStdin".to_owned()]);
    tokio::time::advance(Duration::from_millis(1)).await;
    closing.await.expect("close");
    assert_eq!(
        *lock(&program.calls),
        vec!["closeStdin".to_owned(), "close".to_owned()]
    );
    settle().await;
    assert!(program.closed.load(Ordering::SeqCst));
    assert!(program.error_messages().is_empty());
}

#[tokio::test]
async fn rejects_start_when_open_rejects() {
    let open: PipeOpen = Arc::new(|_| Box::pin(async { Err(McpFailure::other("not_supported")) }));
    let transport = PipeTransport::new(PipeTransportOptions::new(open));
    let error = transport.start().await.expect_err("open rejects");
    assert!(error.message().contains("not_supported"));
}

#[tokio::test]
async fn kills_a_program_that_finished_starting_after_close() {
    let (opened_tx, opened_rx) = tokio::sync::oneshot::channel::<Arc<dyn McpPipe>>();
    let opened_rx = Arc::new(Mutex::new(Some(opened_rx)));
    let open: PipeOpen = Arc::new(move |_| {
        let receiver = lock(&opened_rx).take().expect("open once");
        Box::pin(async move {
            receiver
                .await
                .map_err(|_| McpFailure::other("never opened"))
        })
    });
    let transport = PipeTransport::new(PipeTransportOptions::new(open));
    let starting = tokio::spawn({
        let transport = transport.clone();
        async move { transport.start().await }
    });
    settle().await;
    transport.close().await;
    let (exit, _) = watch::channel::<ExitState>(None);
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let pipe: Arc<dyn McpPipe> = Arc::new(FakePipe {
        calls: calls.clone(),
        written: Arc::default(),
        exit,
    });
    assert!(opened_tx.send(pipe).is_ok());
    let error = starting
        .await
        .expect("start task")
        .expect_err("closed during start");
    assert!(error.is_connection_closed());
    assert_eq!(*lock(&calls), vec!["close".to_owned()]);
    settle().await;
}

struct SpawnedPipe {
    input: mpsc::UnboundedSender<Option<Vec<u8>>>,
    kill: tokio_util::sync::CancellationToken,
    exit: watch::Sender<ExitState>,
}

impl McpPipe for SpawnedPipe {
    fn write(&self, data: &[u8]) {
        let _ = self.input.send(Some(data.to_vec()));
    }

    fn close_stdin(&self) {
        let _ = self.input.send(None);
    }

    fn close(&self) {
        self.kill.cancel();
    }

    fn exited(&self) -> BoxFuture<'static, Result<(), McpFailure>> {
        let mut receiver = self.exit.subscribe();
        Box::pin(async move {
            match receiver.wait_for(Option::is_some).await {
                Ok(state) => (*state).clone().unwrap_or(Ok(())),
                Err(_) => Err(McpFailure::closed()),
            }
        })
    }
}

fn spawn_pipe(
    argv: Vec<String>,
    handlers: McpPipeHandlers,
) -> BoxFuture<'static, Result<Arc<dyn McpPipe>, McpFailure>> {
    Box::pin(async move {
        let mut child = tokio::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|error| McpFailure::other(error.to_string()))?;
        let mut stdin = child.stdin.take().expect("stdin");
        let mut stdout = child.stdout.take().expect("stdout");
        let mut stderr = child.stderr.take().expect("stderr");
        let (input, mut queue) = mpsc::unbounded_channel::<Option<Vec<u8>>>();
        tokio::spawn(async move {
            while let Some(Some(data)) = queue.recv().await {
                if stdin.write_all(&data).await.is_err() {
                    break;
                }
            }
        });
        let on_stdout = handlers.on_stdout.clone();
        let out = tokio::spawn(async move {
            let mut buffer = vec![0u8; 8192];
            while let Ok(count) = stdout.read(&mut buffer).await {
                if count == 0 {
                    break;
                }
                on_stdout(&buffer[..count]);
            }
        });
        let on_stderr = handlers.on_stderr.clone();
        let err = tokio::spawn(async move {
            let mut buffer = vec![0u8; 8192];
            while let Ok(count) = stderr.read(&mut buffer).await {
                if count == 0 {
                    break;
                }
                on_stderr(&buffer[..count]);
            }
        });
        let kill = tokio_util::sync::CancellationToken::new();
        let (exit, _) = watch::channel::<ExitState>(None);
        tokio::spawn({
            let kill = kill.clone();
            let exit = exit.clone();
            async move {
                tokio::select! {
                    _ = child.wait() => {}
                    () = kill.cancelled() => {
                        let _ = child.kill().await;
                    }
                }
                let _ = out.await;
                let _ = err.await;
                exit.send_replace(Some(Ok(())));
            }
        });
        let pipe: Arc<dyn McpPipe> = Arc::new(SpawnedPipe { input, kill, exit });
        Ok(pipe)
    })
}

#[tokio::test]
async fn runs_initialize_tools_list_and_tools_call_with_a_real_program() {
    let script = fixture("stdio-server.mjs");
    let open: PipeOpen =
        Arc::new(move |handlers| spawn_pipe(vec!["node".into(), script.clone()], handlers));
    let transport = PipeTransport::new(PipeTransportOptions::new(open));
    let client = McpClient::new(McpClientOptions::new("pipe-test", "1.0.0"));
    let result = client
        .connect(Arc::new(transport.clone()))
        .await
        .expect("connect");
    assert_eq!(
        serde_json::to_value(&result.server_info).expect("info"),
        json!({"name": "stdio-fixture", "version": "1.0.0"})
    );
    let options = McpRequestOptions::default();
    let tools = client.list_tools(&options).await.expect("tools");
    assert_eq!(
        serde_json::to_value(&tools).expect("tools"),
        json!([{"name": "echo", "inputSchema": {"type": "object"}}])
    );
    let called = client
        .call_tool("echo", Some(object(json!({"text": "hello"}))), &options)
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(&called).expect("result"),
        json!({"content": [{"type": "text", "text": "hello"}]})
    );
    assert!(transport.stderr().contains("stdio fixture ready"));
    client.close().await;
    assert_eq!(client.connection_state().as_str(), "closed");
}
