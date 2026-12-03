use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_codemode::{
    CodemodeError, CodemodeOutputItem, CodemodeRemote, CodemodeRemoteExchange,
    CodemodeRemoteMessage, CodemodeRemoteReply, CodemodeRemoteRequest, CodemodeResult,
    CodemodeSandbox, CodemodeSandboxBase, CodemodeSandboxBaseOptions, CodemodeSandboxOptions,
    CodemodeServeOptions, CodemodeTool, CodemodeUsageError, InlineCodemodeSandbox,
    InlineCodemodeSandboxOptions, RemoteCodemodeSandbox, RemoteCodemodeSandboxOptions,
    serve_codemode_remote,
};
use serde_json::Value;

pub const INTERRUPT_BUDGET: u64 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Worker,
    Inline,
    Remote,
}

impl Backend {
    pub const ALL: [Backend; 3] = [Backend::Worker, Backend::Inline, Backend::Remote];
}

pub struct InProcessRemote {
    pub serve_options: CodemodeServeOptions,
    pub exchanges: Arc<Mutex<Vec<usize>>>,
    pub delay_first: bool,
    pub completed: Arc<std::sync::atomic::AtomicUsize>,
}

pub fn json_clone<T: serde::Serialize + serde::de::DeserializeOwned>(value: &T) -> T {
    serde_json::from_value(serde_json::to_value(value).expect("serialize")).expect("deserialize")
}

impl CodemodeRemote for InProcessRemote {
    fn execute(
        &self,
        request: CodemodeRemoteRequest,
        exchange: CodemodeRemoteExchange,
    ) -> BoxFuture<'static, Result<(), String>> {
        let exchanges = self.exchanges.clone();
        let delay_first = self.delay_first;
        let wrapped: CodemodeRemoteExchange =
            Arc::new(move |messages: Vec<CodemodeRemoteMessage>| {
                exchanges.lock().push(messages.len());
                let pending = exchange(json_clone(&messages));
                async move {
                    let reply = pending.await?;
                    if delay_first
                        && let CodemodeRemoteReply::Result(message) = &reply
                        && matches!(
                            message,
                            pixy_codemode::runtime::protocol::HostToWorkerMessage::Result {
                                seq: Some(1),
                                ..
                            }
                        )
                    {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                    Ok(reply)
                }
                .boxed()
            });
        let served = serve_codemode_remote(json_clone(&request), wrapped, self.serve_options);
        let completed = self.completed.clone();
        async move {
            served.await;
            completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        .boxed()
    }
}

pub fn remote_sandbox(
    options: CodemodeSandboxBaseOptions,
    serve_options: CodemodeServeOptions,
    delay_first: bool,
    exchanges: Arc<Mutex<Vec<usize>>>,
    interrupt_budget: Option<u64>,
) -> RemoteCodemodeSandbox {
    remote_sandbox_counting(
        options,
        serve_options,
        delay_first,
        exchanges,
        interrupt_budget,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    )
}

pub fn remote_sandbox_counting(
    options: CodemodeSandboxBaseOptions,
    serve_options: CodemodeServeOptions,
    delay_first: bool,
    exchanges: Arc<Mutex<Vec<usize>>>,
    interrupt_budget: Option<u64>,
    completed: Arc<std::sync::atomic::AtomicUsize>,
) -> RemoteCodemodeSandbox {
    RemoteCodemodeSandbox::new(RemoteCodemodeSandboxOptions {
        base: options,
        remote: Arc::new(move || {
            Ok(Arc::new(InProcessRemote {
                serve_options,
                exchanges: exchanges.clone(),
                delay_first,
                completed: completed.clone(),
            }) as Arc<dyn CodemodeRemote>)
        }),
        interrupt_budget,
    })
    .expect("remote sandbox")
}

pub fn try_create(
    backend: Backend,
    options: CodemodeSandboxBaseOptions,
) -> Result<CodemodeSandboxBase, CodemodeUsageError> {
    Ok(match backend {
        Backend::Worker => {
            let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
                base: options,
                ..CodemodeSandboxOptions::default()
            })?;
            (*sandbox).clone()
        }
        Backend::Inline => {
            let sandbox = InlineCodemodeSandbox::new(InlineCodemodeSandboxOptions {
                base: options,
                interrupt_budget: Some(INTERRUPT_BUDGET),
            })?;
            (*sandbox).clone()
        }
        Backend::Remote => {
            let sandbox = RemoteCodemodeSandbox::new(RemoteCodemodeSandboxOptions {
                base: options,
                remote: Arc::new(|| {
                    Ok(Arc::new(InProcessRemote {
                        serve_options: CodemodeServeOptions {
                            max_interrupt_budget: Some(INTERRUPT_BUDGET),
                            max_memory_limit_bytes: None,
                        },
                        exchanges: Arc::new(Mutex::new(Vec::new())),
                        delay_first: false,
                        completed: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                    }) as Arc<dyn CodemodeRemote>)
                }),
                interrupt_budget: None,
            })?;
            (*sandbox).clone()
        }
    })
}

pub const DETERMINISTIC_BUDGET: u64 = 50_000;

pub fn deterministic_sandbox(
    backend: Backend,
    options: CodemodeSandboxBaseOptions,
    delay_first: bool,
) -> CodemodeSandboxBase {
    match backend {
        Backend::Remote => {
            let sandbox = remote_sandbox(
                options,
                CodemodeServeOptions {
                    max_interrupt_budget: Some(DETERMINISTIC_BUDGET),
                    max_memory_limit_bytes: None,
                },
                delay_first,
                Arc::new(Mutex::new(Vec::new())),
                None,
            );
            (*sandbox).clone()
        }
        _ => {
            let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
                base: options,
                ..CodemodeSandboxOptions::default()
            })
            .expect("sandbox");
            (*sandbox).clone()
        }
    }
}

pub fn create(backend: Backend, options: CodemodeSandboxBaseOptions) -> CodemodeSandboxBase {
    try_create(backend, options).expect("sandbox")
}

pub fn create_with_tools(backend: Backend, tools: Vec<CodemodeTool>) -> CodemodeSandboxBase {
    create(
        backend,
        CodemodeSandboxBaseOptions {
            tools,
            timeout_ms: Some(10_000.0),
            ..CodemodeSandboxBaseOptions::default()
        },
    )
}

pub fn echo() -> CodemodeTool {
    CodemodeTool::sync("echo", Ok)
}

pub async fn run(sandbox: &CodemodeSandboxBase, code: &str) -> CodemodeResult {
    sandbox
        .execute(code, pixy_codemode::CodemodeExecuteOptions::default())
        .await
        .expect("execute")
}

pub fn value_of(result: &CodemodeResult) -> Value {
    match result {
        CodemodeResult::Ok { value, .. } => value.clone().unwrap_or(Value::Null),
        CodemodeResult::Failed { error, .. } => panic!("expected success, got {error:?}"),
    }
}

pub fn error_of(result: &CodemodeResult) -> &CodemodeError {
    match result {
        CodemodeResult::Failed { error, .. } => error,
        CodemodeResult::Ok { value, .. } => panic!("expected failure, got value {value:?}"),
    }
}

pub fn texts(result: &CodemodeResult) -> Vec<String> {
    result
        .output()
        .iter()
        .map(|item| match item {
            CodemodeOutputItem::Text { text, .. } => text.clone(),
            CodemodeOutputItem::Image { data, .. } => data.clone(),
        })
        .collect()
}

pub async fn wait_until(mut check: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(
            std::time::Instant::now() < deadline,
            "The condition was not reached"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
