use std::process::ExitCode;

#[path = "../../examples/first_auth_call/run.rs"]
mod run;

#[test]
fn missing_auth_uses_original_error_and_nonzero_status() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run::run(
        ["--agent-dir".into(), dir.path().as_os_str().into()],
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(code, ExitCode::from(1));
    assert_eq!(stderr, b"No API key found for \"openai-codex\"\n");
    assert!(stdout.is_empty());
    Ok(())
}
