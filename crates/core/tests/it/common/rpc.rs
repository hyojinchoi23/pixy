use std::{sync::Arc, time::Duration};

use pixy_ai::providers::faux::{
    FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message,
};
use pixy_core::{
    core::{agent_session_runtime::AgentSessionRuntime, output_guard::OutputGuard},
    modes::{
        print_mode::{PrintModeProcess, ShutdownSignal},
        rpc::rpc_mode::{RpcModeIo, run_rpc_mode},
    },
};
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, task::JoinHandle};

use crate::runtime_support::{FakeProcess, MemorySink, RuntimeFixture};

pub struct RpcRun {
    pub sink: Arc<MemorySink>,
    pub process: Arc<FakeProcess>,
    pub fixture: RuntimeFixture,
    input: Option<tokio::io::DuplexStream>,
    pub task: JoinHandle<i32>,
    next_id: usize,
}

pub struct ExitMarking {
    pub fake: Arc<FakeProcess>,
    pub sink: Arc<MemorySink>,
}

impl PrintModeProcess for ExitMarking {
    fn on_signal(
        &self,
        signal: ShutdownSignal,
        handler: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn FnOnce() + Send> {
        self.fake.on_signal(signal, handler)
    }

    fn exit(&self, code: i32) {
        use pixy_core::core::output_guard::OutputSink;
        let _ = self.sink.write_stdout("{\"type\":\"exit\"}\n");
        self.fake.exit(code);
    }

    fn kill_tracked_detached_children(&self) {
        self.fake.kill_tracked_detached_children();
    }
}

pub fn slow_reply(text: &'static str, delay_ms: u64) -> FauxResponseStep {
    FauxResponseStep::Factory(Arc::new(move |_request| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            Ok(faux_assistant_message(
                text,
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))
}

pub async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..600 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

pub fn parse_lines(text: &str) -> Vec<Value> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

impl RpcRun {
    pub fn start(fixture: RuntimeFixture) -> Self {
        let sink = Arc::new(MemorySink::default());
        let process = Arc::new(FakeProcess::default());
        Self::start_with(fixture, sink, process.clone(), process)
    }

    pub fn start_with(
        fixture: RuntimeFixture,
        sink: Arc<MemorySink>,
        fake: Arc<FakeProcess>,
        process: Arc<dyn PrintModeProcess>,
    ) -> Self {
        let (input, reader) = tokio::io::duplex(1 << 20);
        let runtime: AgentSessionRuntime = fixture.runtime.clone();
        let output = OutputGuard::new(sink.clone());
        let task = tokio::spawn(async move {
            run_rpc_mode(
                &runtime,
                RpcModeIo {
                    output,
                    process,
                    input: Box::new(reader),
                },
            )
            .await
        });
        Self {
            sink,
            process: fake,
            fixture,
            input: Some(input),
            task,
            next_id: 0,
        }
    }

    pub fn records(&self) -> Vec<Value> {
        parse_lines(&self.sink.stdout())
    }

    pub async fn send_line(&mut self, line: &str) {
        let input = self.input.as_mut().expect("input closed");
        input.write_all(line.as_bytes()).await.unwrap();
        input.write_all(b"\n").await.unwrap();
    }

    pub async fn send(&mut self, command: Value) {
        self.send_line(&command.to_string()).await;
    }

    pub fn close_input(&mut self) {
        self.input = None;
    }

    pub async fn started(&self) {
        eventually("the RPC loop to start", || {
            self.process.listener_count(ShutdownSignal::Sigterm) == 1
        })
        .await;
    }

    pub fn response(&self, id: &str) -> Option<Value> {
        self.records()
            .into_iter()
            .find(|record| record["type"] == "response" && record["id"] == id)
    }

    pub async fn request(&mut self, mut command: Value) -> Value {
        self.next_id += 1;
        let id = format!("req-{}", self.next_id);
        command["id"] = json!(id);
        self.send(command).await;
        eventually(&format!("response {id}"), || self.response(&id).is_some()).await;
        self.response(&id).unwrap()
    }

    pub async fn data(&mut self, command: Value) -> Value {
        let response = self.request(command).await;
        assert_eq!(response["success"], true, "{response}");
        response["data"].clone()
    }

    pub fn count_type(&self, kind: &str) -> usize {
        self.records()
            .iter()
            .filter(|record| record["type"] == kind)
            .count()
    }
}
