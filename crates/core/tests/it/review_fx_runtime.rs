use pixy_core::core::package_manager::package_manager_name;
use serde_json::json;

use super::bash_support::Sandbox;

#[cfg(unix)]
#[test]
fn sync_config_command_runs_with_only_the_session_environment_and_folder() {
    use pixy_core::core::resolve_config_value_or_throw;
    let sandbox = Sandbox::new();
    let environment = sandbox.environment().with_env_snapshot([
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("PIXY_SESSION_MARK".to_owned(), "session".to_owned()),
    ]);
    let value = resolve_config_value_or_throw(
        "!printf '%s|%s|%s' \"$PIXY_SESSION_MARK\" \"$CARGO_MANIFEST_DIR\" \"$(pwd)\"",
        "test",
        &environment,
    )
    .unwrap();
    assert_eq!(value, format!("session||{}", sandbox.cwd.display()));
}

#[cfg(unix)]
#[tokio::test]
async fn async_config_command_runs_with_only_the_session_environment_and_folder() {
    use pixy_ai::auth::types::CredentialStore;
    use pixy_core::core::auth_storage::{AuthStorage, AuthStorageContext};
    let sandbox = Sandbox::new();
    let environment = sandbox.environment().with_env_snapshot([
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("PIXY_SESSION_MARK".to_owned(), "session".to_owned()),
    ]);
    let agent_dir = sandbox.temp.path().join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(
        agent_dir.join("auth.json"),
        json!({"anthropic": {"type": "api_key", "key": "!printf '%s|%s|%s' \"$PIXY_SESSION_MARK\" \"$CARGO_MANIFEST_DIR\" \"$(pwd)\""}}).to_string(),
    )
    .unwrap();
    let context = AuthStorageContext::empty()
        .with_environment(environment)
        .with_paths(None, Some(sandbox.cwd.clone()));
    let storage = AuthStorage::create(&agent_dir, context).unwrap();
    let credential = storage.read("anthropic", Default::default()).await.unwrap();
    let key = json!(credential)["key"].as_str().unwrap().to_owned();
    assert_eq!(key, format!("session||{}", sandbox.cwd.display()));
}

#[test]
fn package_manager_is_judged_from_the_whole_command_array() {
    let list = |parts: &[&str]| {
        parts
            .iter()
            .map(|part| (*part).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        package_manager_name("corepack", &list(&["pnpm"])).as_deref(),
        Some("pnpm")
    );
    assert_eq!(
        package_manager_name("/usr/bin/npm.cmd", &[]).as_deref(),
        Some("npm")
    );
    assert_eq!(
        package_manager_name("env", &list(&["--", "bun"])).as_deref(),
        Some("bun")
    );
    assert_eq!(
        package_manager_name("corepack", &list(&["pnpm", "bun"])),
        None
    );
    assert_eq!(
        package_manager_name("mytool", &[]).as_deref(),
        Some("mytool")
    );
}

#[test]
fn frontmatter_reports_an_exceeded_alias_budget_even_when_the_rest_fails_to_parse() {
    use pixy_core::utils::frontmatter::parse_frontmatter;
    let mut yaml = String::from("a: &a x\n");
    for index in 0..150 {
        yaml.push_str(&format!("k{index}: *a\n"));
    }
    yaml.push_str("bad: [\n");
    let error = parse_frontmatter(&format!("---\n{yaml}---\nbody")).unwrap_err();
    assert!(error.to_string().contains("alias"), "{error}");
}

#[test]
fn frontmatter_counts_the_size_of_aliased_scalars() {
    use pixy_core::utils::frontmatter::parse_frontmatter;
    let mut yaml = format!("a: &a {}\n", "x".repeat(200_000));
    for index in 0..10 {
        yaml.push_str(&format!("k{index}: *a\n"));
    }
    let error = parse_frontmatter(&format!("---\n{yaml}---\nbody")).unwrap_err();
    assert!(error.to_string().contains("alias"), "{error}");
}

#[tokio::test]
async fn grep_resolves_global_ignore_patterns_against_the_session_folder() {
    use pixy_core::core::tools::grep::{LocalGrepOperations, execute_grep};
    let sandbox = Sandbox::new();
    let write = |path: &str, text: &str| {
        let path = sandbox.cwd.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("generated/a.txt", "needle\n");
    write("kept.txt", "needle\n");
    write("cfg/git/ignore", "/generated\n");
    let result = execute_grep(
        &LocalGrepOperations,
        &json!({"pattern": "needle", "path": "kept.txt"}),
        &sandbox.cwd,
        &sandbox.cwd,
        Some("cfg".into()),
        None,
    )
    .await
    .unwrap();
    let _ = result;
    let result = execute_grep(
        &LocalGrepOperations,
        &json!({"pattern": "needle"}),
        &sandbox.cwd,
        &sandbox.cwd,
        Some("cfg".into()),
        None,
    )
    .await
    .unwrap();
    let text = format!("{:?}", result.content);
    assert!(text.contains("kept.txt"), "{text}");
    assert!(!text.contains("generated"), "{text}");
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_a_bash_run_stops_the_shell_and_its_output_readers() {
    use pixy_core::core::{
        bash_executor::{BashExecutorOptions, execute_bash_with_operations},
        tools::bash::create_local_bash_operations,
    };
    let sandbox = Sandbox::new();
    let environment = sandbox.environment();
    let operations = create_local_bash_operations(environment.clone(), None);
    let pid_file = sandbox.cwd.join("pid");
    let command = format!("echo $$ > '{}'; exec yes", pid_file.display());
    let run = execute_bash_with_operations(
        &environment,
        &command,
        &sandbox.cwd,
        &operations,
        BashExecutorOptions {
            on_chunk: None,
            signal: None,
            output_file_system: None,
        },
    );
    let _ = tokio::time::timeout(std::time::Duration::from_millis(500), run).await;
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_owned();
    let mut alive = true;
    for _ in 0..50 {
        alive = std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        if !alive {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!alive);
}
