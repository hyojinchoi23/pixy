use std::sync::Arc;

use parking_lot::Mutex;
use pixy_core::core::agent_session_services::{
    AgentSessionRuntimeDiagnostic, RuntimeDiagnosticKind,
};
use serde_json::json;

use crate::{
    rpc_support::RpcRun,
    runtime_support::{RuntimeSetup, create_runtime_fixture},
};

#[tokio::test]
async fn writes_a_diagnostic_that_first_appears_on_new_session_to_stderr_once() {
    let diagnostics = Arc::new(Mutex::new(Vec::new()));
    let fixture = create_runtime_fixture(RuntimeSetup {
        diagnostics: Some(diagnostics.clone()),
        ..Default::default()
    })
    .await;
    let mut run = RpcRun::start(fixture);
    run.started().await;

    run.data(json!({"type": "new_session"})).await;
    diagnostics.lock().push(AgentSessionRuntimeDiagnostic {
        kind: RuntimeDiagnosticKind::Warning,
        message: "No models match pattern \"github-copilot/missing-model\"".into(),
    });
    run.data(json!({"type": "new_session"})).await;
    run.data(json!({"type": "new_session"})).await;
    run.close_input();
    let exit_code = run.task.await.unwrap();

    assert_eq!(exit_code, 0);
    let stderr = run.sink.stderr();
    assert_eq!(
        stderr
            .matches("Warning: No models match pattern \"github-copilot/missing-model\"")
            .count(),
        1,
        "{stderr}"
    );
    assert!(!run.sink.stdout().contains("No models match pattern"));
}
