use std::fs;

use pixy_core::main::entry::EntryOutcome;
use serde_json::json;
use tempfile::TempDir;

use crate::entry::{none_stdin, request, run, serve, write_models};

const PROBE_PLUGIN: &str = r#"
export default function (pixy) {
  pixy.on("session_start", async (_event, ctx) => {
    await pixy.fs.writeFile(PROBE_PATH, JSON.stringify({ trusted: ctx.isProjectTrusted() }));
  });
}
"#;

async fn probe(saved: Option<bool>) -> bool {
    let dir = TempDir::new().unwrap();
    let (port, _requests) = serve("hello");
    write_models(dir.path(), Some(port));
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("AGENTS.md"), "# untrusted\n").unwrap();
    if let Some(decision) = saved {
        let key = pixy_core::utils::paths::canonicalize_path(&project);
        fs::write(
            dir.path().join("agent").join("trust.json"),
            json!({ key.to_string_lossy(): decision }).to_string(),
        )
        .unwrap();
    }
    let probe_file = dir.path().join("probe.json");
    let extension = dir.path().join("probe-extension.ts");
    fs::write(
        &extension,
        PROBE_PLUGIN.replace(
            "PROBE_PATH",
            &json!(probe_file.to_string_lossy()).to_string(),
        ),
    )
    .unwrap();
    let path = extension.to_string_lossy().into_owned();
    let result = run(
        request(
            dir.path(),
            &[
                "--no-session",
                "-e",
                &path,
                "--model",
                "mock/mock-1",
                "-p",
                "hi",
            ],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert_eq!(result.outcome, EntryOutcome::Exit(0), "{}", result.stderr);
    let probed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(probe_file).unwrap()).unwrap();
    probed["trusted"].as_bool().unwrap()
}

#[tokio::test]
async fn reports_a_saved_do_not_trust_decision_to_extensions() {
    assert!(!probe(Some(false)).await);
}

#[tokio::test]
async fn auto_trusts_when_no_decision_is_saved() {
    assert!(probe(None).await);
}
