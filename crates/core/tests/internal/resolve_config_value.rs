use std::{collections::HashMap, fs, path::Path, sync::Arc};

use pixy_ai::{auth::context::EnvContext, types::ProviderEnv};
use tempfile::tempdir;

use super::*;

#[cfg(windows)]
fn host_vars() -> Vec<(String, String)> {
    [
        (
            "PATH",
            r"C:\Program Files\Git\usr\bin;C:\Program Files\Git\bin;C:\Windows\System32;C:\Windows",
        ),
        ("SystemRoot", r"C:\Windows"),
        ("ComSpec", r"C:\Windows\System32\cmd.exe"),
        ("ProgramFiles", r"C:\Program Files"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect()
}

#[cfg(windows)]
fn values(env: &[(&str, &str)]) -> ConfigValues {
    use crate::core::session_environment::SessionEnvironment;

    let host = host_vars();
    let lookup: HashMap<String, String> = host
        .iter()
        .map(|(key, value)| (key.to_ascii_uppercase(), value.clone()))
        .collect();
    let map: HashMap<String, String> = env
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let context_lookup = lookup.clone();
    let context = ConfigValues::new(Arc::new(EnvContext::new(
        move |name: &str| {
            map.get(name).cloned().or_else(|| {
                matches!(
                    name,
                    "ProgramFiles" | "ProgramFiles(x86)" | "SystemRoot" | "ComSpec"
                )
                .then(|| context_lookup.get(&name.to_ascii_uppercase()).cloned())
                .flatten()
            })
        },
        None,
    )));
    context.with_environment(
        SessionEnvironment::new(
            tempfile::env::temp_dir(),
            tempfile::env::temp_dir(),
            move |name| lookup.get(&name.to_ascii_uppercase()).cloned(),
        )
        .with_env_snapshot(host),
    )
}

#[cfg(not(windows))]
fn values(env: &[(&str, &str)]) -> ConfigValues {
    let map: HashMap<String, String> = env
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    ConfigValues::new(Arc::new(EnvContext::new(
        move |name: &str| map.get(name).cloned(),
        None,
    )))
}

fn counting_command(counter: &Path, tail: &str) -> String {
    let path = counter
        .to_string_lossy()
        .replace('\\', "/")
        .replace('"', "\\\"");
    format!("!sh -c 'count=$(cat \"{path}\"); echo $((count + 1)) > \"{path}\"; {tail}'")
}

fn count(counter: &Path) -> String {
    fs::read_to_string(counter)
        .expect("counter")
        .trim()
        .to_owned()
}

#[tokio::test]
async fn resolves_literals_environment_templates_and_escapes() {
    let config = values(&[("TEST_CONFIG_LEFT", "left"), ("TEST_CONFIG_RIGHT", "right")]);

    assert_eq!(
        config.resolve("literal-key", None, None).await.as_deref(),
        Some("literal-key")
    );
    assert_eq!(
        config
            .resolve("$TEST_CONFIG_LEFT", None, None)
            .await
            .as_deref(),
        Some("left")
    );
    assert_eq!(
        config
            .resolve("${TEST_CONFIG_LEFT}_$TEST_CONFIG_RIGHT", None, None)
            .await
            .as_deref(),
        Some("left_right")
    );
    assert_eq!(
        config
            .resolve("$$TEST_CONFIG_LEFT", None, None)
            .await
            .as_deref(),
        Some("$TEST_CONFIG_LEFT")
    );
    assert_eq!(
        config
            .resolve("$!literal-$TEST_CONFIG_RIGHT", None, None)
            .await
            .as_deref(),
        Some("!literal-right")
    );
}

#[tokio::test]
async fn uses_credential_scoped_environment_before_the_session_environment() {
    let config = values(&[("TEST_CONFIG_SCOPED", "process")]);
    let scoped: ProviderEnv = [("TEST_CONFIG_SCOPED".to_owned(), "credential".to_owned())]
        .into_iter()
        .collect();

    assert_eq!(
        config
            .resolve("$TEST_CONFIG_SCOPED", Some(&scoped), None)
            .await
            .as_deref(),
        Some("credential")
    );
}

#[tokio::test]
async fn executes_shell_commands_and_trims_their_output() {
    let config = values(&[]);

    assert_eq!(
        config
            .resolve("!echo '  spaced-key  '", None, None)
            .await
            .as_deref(),
        Some("spaced-key")
    );
    assert_eq!(
        config
            .resolve("!printf 'line1\\nline2'", None, None)
            .await
            .as_deref(),
        Some("line1\nline2")
    );
    assert_eq!(
        config
            .resolve("!echo 'hello world' | tr ' ' '-'", None, None)
            .await
            .as_deref(),
        Some("hello-world")
    );
}

#[tokio::test]
async fn returns_undefined_when_command_resolution_fails() {
    let config = values(&[("PATH", "/usr/bin:/bin")]);

    for command in ["!exit 1", "!nonexistent-command-12345", "!printf ''"] {
        assert_eq!(config.resolve(command, None, None).await, None, "{command}");
    }
}

#[tokio::test]
async fn caches_successful_and_failed_commands_until_explicitly_cleared() {
    let dir = tempdir().expect("dir");
    let counter = dir.path().join("counter");
    fs::write(&counter, "0").expect("counter");
    let config = values(&[("PATH", "/usr/bin:/bin")]);
    let success = counting_command(&counter, "echo value");

    assert_eq!(
        config.resolve(&success, None, None).await.as_deref(),
        Some("value")
    );
    assert_eq!(
        config.resolve(&success, None, None).await.as_deref(),
        Some("value")
    );
    assert_eq!(count(&counter), "1");

    config.clear(&success).await;
    assert_eq!(
        config.resolve(&success, None, None).await.as_deref(),
        Some("value")
    );
    assert_eq!(count(&counter), "2");

    let failure = counting_command(&counter, "exit 1");
    assert_eq!(config.resolve(&failure, None, None).await, None);
    assert_eq!(config.resolve(&failure, None, None).await, None);
    assert_eq!(count(&counter), "3");
}

#[tokio::test]
async fn does_not_cache_environment_values() {
    let first = values(&[("TEST_CONFIG_DYNAMIC", "first")]);
    let second = values(&[("TEST_CONFIG_DYNAMIC", "second")]);
    let first_env: ProviderEnv = [("TEST_CONFIG_DYNAMIC".to_owned(), "first".to_owned())]
        .into_iter()
        .collect();
    let second_env: ProviderEnv = [("TEST_CONFIG_DYNAMIC".to_owned(), "second".to_owned())]
        .into_iter()
        .collect();

    assert_eq!(
        first
            .resolve("$TEST_CONFIG_DYNAMIC", None, None)
            .await
            .as_deref(),
        Some("first")
    );
    assert_eq!(
        second
            .resolve("$TEST_CONFIG_DYNAMIC", None, None)
            .await
            .as_deref(),
        Some("second")
    );
    let config = values(&[]);
    assert_eq!(
        config
            .resolve("$TEST_CONFIG_DYNAMIC", Some(&first_env), None)
            .await
            .as_deref(),
        Some("first")
    );
    assert_eq!(
        config
            .resolve("$TEST_CONFIG_DYNAMIC", Some(&second_env), None)
            .await
            .as_deref(),
        Some("second")
    );
}

#[tokio::test]
async fn uncached_resolution_executes_a_command_on_every_call() {
    let dir = tempdir().expect("dir");
    let counter = dir.path().join("uncached-counter");
    fs::write(&counter, "0").expect("counter");
    let config = values(&[("PATH", "/usr/bin:/bin")]);
    let command = counting_command(&counter, "echo value");

    assert_eq!(
        config
            .resolve_uncached(&command, None, dir.path())
            .await
            .as_deref(),
        Some("value")
    );
    assert_eq!(
        config
            .resolve_uncached(&command, None, dir.path())
            .await
            .as_deref(),
        Some("value")
    );
    assert_eq!(count(&counter), "2");
}
