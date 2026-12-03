use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use futures::{StreamExt, stream};
use parking_lot::Mutex;
use pixy_agent::types::ToolExecution;
use pixy_core::{
    core::{
        agent_session::{PromptResources, SessionTools, SessionToolsConfig},
        sdk::{ToolSelectionOptions, resolve_tool_selection},
        session_environment::SessionEnvironment,
        settings_manager::SettingsManager,
        system_prompt::PromptDocsPaths,
        tools::{
            ToolsOptions,
            bash::{BashOperations, DataGate, ExecOptions, create_local_bash_operations},
            find::{LocalFindOperations, execute_find, relativize_find_result_path},
            grep::{LocalGrepOperations, execute_grep},
            ls::{LocalLsOperations, execute_ls_in_locale},
            tool_definition_wrapper::ToolContextFactory,
        },
    },
    utils::{
        flush_stdout::flush_with,
        frontmatter::parse_frontmatter,
        image_convert::decode_base64_lenient,
        management_http::{
            FetchError, FetchRequest, FetchResponse, FetchRetryOptions, Fetcher, fetch_with_retry,
        },
        paths::{PathInputOptions, normalize_path_with},
        platform::{HostPlatform, temp_dir},
        win32_path,
        zip::ZipTimestamp,
    },
};
use serde_json::json;
use tempfile::TempDir;

use super::bash_support::Sandbox;

fn silent() -> ExecOptions {
    ExecOptions {
        on_data: Arc::new(|_| {}),
        data_gate: None,
        signal: None,
        timeout: None,
        env: None,
    }
}

async fn run_env(environment: SessionEnvironment, cwd: &Path) -> String {
    let operations = create_local_bash_operations(environment, None);
    let sink = Arc::new(Mutex::new(Vec::new()));
    let writer = sink.clone();
    operations
        .exec(
            "env".into(),
            cwd.to_path_buf(),
            ExecOptions {
                on_data: Arc::new(move |data| writer.lock().extend_from_slice(data)),
                ..silent()
            },
        )
        .await
        .unwrap();
    String::from_utf8(sink.lock().clone()).unwrap()
}

#[tokio::test]
async fn bash_child_gets_only_the_session_environment() {
    let sandbox = Sandbox::new();
    let output = run_env(sandbox.environment(), &sandbox.cwd).await;
    assert!(output.contains("PATH="), "{output}");
    assert!(!output.contains("CARGO_MANIFEST_DIR"), "{output}");

    let listed = sandbox.environment().with_env_snapshot([
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("PIXY_TEST_MARK".to_owned(), "1".to_owned()),
    ]);
    let output = run_env(listed, &sandbox.cwd).await;
    assert!(output.contains("PIXY_TEST_MARK=1"), "{output}");
    assert!(!output.contains("CARGO_MANIFEST_DIR"), "{output}");
}

#[cfg(unix)]
#[test]
fn process_signals_refuse_pids_that_address_every_process() {
    use pixy_core::utils::shell::{KillSignal, ProcessControl, SystemProcessControl};
    let control = SystemProcessControl;
    for pid in [0, 1] {
        let group = control.signal_group(pid, KillSignal::Stop).unwrap_err();
        let process = control.signal_process(pid, KillSignal::Stop).unwrap_err();
        assert_eq!(group.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(process.kind(), std::io::ErrorKind::InvalidInput);
    }
}

#[cfg(unix)]
#[test]
fn shell_probe_runs_with_the_session_environment_and_folder() {
    use pixy_core::utils::shell::{ShellProbe, SystemShellProbe};
    let sandbox = Sandbox::new();
    let probe = SystemShellProbe::for_session(&sandbox.environment());
    let output = probe.run(
        "sh",
        &["-c", "pwd; echo \"[$CARGO_MANIFEST_DIR]\""],
        Duration::from_secs(5),
    );
    let stdout = output.stdout.unwrap();
    assert!(stdout.contains(sandbox.cwd.to_str().unwrap()), "{stdout}");
    assert!(stdout.contains("[]"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn shell_probe_does_not_count_a_dangling_symlink_as_installed() {
    use pixy_core::utils::shell::{ShellProbe, SystemShellProbe};
    let sandbox = Sandbox::new();
    let link = sandbox.cwd.join("dangling");
    std::os::unix::fs::symlink(sandbox.cwd.join("missing"), &link).unwrap();
    let probe = SystemShellProbe::for_session(&sandbox.environment());
    assert!(!probe.path_exists(link.to_str().unwrap()));
    assert!(probe.path_exists(sandbox.cwd.to_str().unwrap()));
}

#[test]
fn windows_paths_resolve_drive_relative_and_root_relative_inputs_against_the_base() {
    assert_eq!(
        win32_path::resolve("C:note.txt", "C:\\work"),
        "C:\\work\\note.txt"
    );
    assert_eq!(
        win32_path::resolve("c:note.txt", "C:\\work"),
        "C:\\work\\note.txt"
    );
    assert_eq!(win32_path::resolve("\\notes", "C:\\work"), "C:\\notes");
    assert_eq!(win32_path::resolve("D:note", "C:\\work"), "D:\\note");
    assert_eq!(
        win32_path::resolve("\\x", "\\\\srv\\share\\dir"),
        "\\\\srv\\share\\x"
    );
    assert_eq!(
        win32_path::resolve("sub\\..\\file", "C:\\work"),
        "C:\\work\\file"
    );
}

#[test]
fn tilde_with_repeated_separators_stays_under_the_home_directory() {
    let resolved = normalize_path_with(
        HostPlatform::Linux,
        "~//notes",
        &PathInputOptions::default(),
        Path::new("/home/user"),
    )
    .unwrap();
    assert_eq!(Path::new(&resolved), Path::new("/home/user/notes"));
}

#[test]
fn relative_temp_folders_are_resolved_against_the_session_folder() {
    let environment = SessionEnvironment::new("/work/project", "/home/user", |name| {
        (name == "TMPDIR").then(|| "scratch".to_owned())
    });
    assert_eq!(
        temp_dir(HostPlatform::Linux, &environment),
        Path::new("/work/project/scratch")
    );
}

#[tokio::test]
async fn sessions_sharing_an_environment_queue_see_each_others_file_mutations() {
    let environment = SessionEnvironment::new("/", "/", |_| None);
    let first_queue = environment.file_mutation_queue();
    let second_queue = environment.clone().file_mutation_queue();
    let order = Arc::new(Mutex::new(Vec::new()));
    let path = Path::new("/tmp/review-fx-tools-shared-queue");
    let first = first_queue.run(path, {
        let order = order.clone();
        async move {
            order.lock().push("first:start");
            tokio::time::sleep(Duration::from_millis(40)).await;
            order.lock().push("first:end");
        }
    });
    let second = second_queue.run(path, {
        let order = order.clone();
        async move {
            order.lock().push("second");
        }
    });
    let (first, second) = tokio::join!(first, second);
    first.unwrap();
    second.unwrap();
    assert_eq!(*order.lock(), ["first:start", "first:end", "second"]);
}

#[tokio::test]
async fn pending_bash_output_stays_bounded_while_the_consumer_is_slow() {
    let sandbox = Sandbox::new();
    let operations = create_local_bash_operations(sandbox.environment(), None);
    let limit = 1024 * 1024;
    let gate = Arc::new(DataGate::new(limit));
    let delivered = Arc::new(AtomicUsize::new(0));
    let producer_gate = gate.clone();
    let counter = delivered.clone();
    let exec = tokio::spawn(operations.exec(
        "head -c 67108864 /dev/zero".into(),
        sandbox.cwd.clone(),
        ExecOptions {
            on_data: Arc::new(move |data| {
                producer_gate.add(data.len());
                counter.fetch_add(data.len(), Ordering::SeqCst);
            }),
            data_gate: Some(gate.clone()),
            ..silent()
        },
    ));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let before_drain = delivered.load(Ordering::SeqCst);
    assert!(before_drain <= limit + 256 * 1024, "{before_drain}");
    let mut released = 0;
    while !exec.is_finished() {
        let total = delivered.load(Ordering::SeqCst);
        gate.release(total - released);
        released = total;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(exec.await.unwrap().unwrap().exit_code, Some(0));
    assert_eq!(delivered.load(Ordering::SeqCst), 67_108_864);
}

#[test]
fn yaml_alias_expansion_is_limited_before_the_tree_is_built() {
    let mut bomb = String::from("l0: &l0 [x, x, x, x, x, x, x, x, x]\n");
    for level in 1..9 {
        let previous = level - 1;
        bomb.push_str(&format!(
            "l{level}: &l{level} [{}]\n",
            vec![format!("*l{previous}"); 9].join(", ")
        ));
    }
    let error = parse_frontmatter(&format!("---\n{bomb}---\nbody")).unwrap_err();
    assert!(error.to_string().contains("alias"), "{error}");

    let many = (0..120).map(|_| "*a").collect::<Vec<_>>().join(", ");
    let error = parse_frontmatter(&format!("---\na: &a 1\nb: [{many}]\n---\n")).unwrap_err();
    assert!(error.to_string().contains("alias"), "{error}");

    let parsed = parse_frontmatter("---\na: &a hello\nb: *a\n---\nbody").unwrap();
    assert_eq!(parsed.frontmatter, json!({"a": "hello", "b": "hello"}));
}

#[cfg(unix)]
#[test]
fn waiting_for_a_child_does_not_spin_once_the_output_readers_are_gone() {
    use pixy_core::utils::child_process::{StdioActivity, wait_for_child_exit};
    fn thread_cpu() -> Duration {
        let mut spec = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `spec` is a live local and clock_gettime only writes through the pointer.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut spec) };
        Duration::new(spec.tv_sec as u64, spec.tv_nsec as u32)
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let cpu = runtime.block_on(async {
        let mut child = tokio::process::Command::new("sleep")
            .arg("0.5")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<StdioActivity>();
        drop(sender);
        let before = thread_cpu();
        wait_for_child_exit(&mut child, &mut receiver, false, false, || {})
            .await
            .unwrap();
        thread_cpu() - before
    });
    assert!(cpu < Duration::from_millis(150), "{cpu:?}");
}

struct StalledBody;

impl Fetcher for StalledBody {
    fn fetch(
        &self,
        _request: FetchRequest,
    ) -> futures::future::BoxFuture<'_, Result<FetchResponse, FetchError>> {
        Box::pin(async {
            Ok(FetchResponse {
                status: 200,
                headers: Default::default(),
                body: stream::pending().boxed(),
            })
        })
    }
}

#[tokio::test]
async fn management_request_timeout_also_covers_the_response_body() {
    let response = fetch_with_retry(
        &StalledBody,
        FetchRequest::new("https://example.invalid/latest"),
        None,
        &FetchRetryOptions {
            timeout: Some(Duration::from_millis(200)),
            ..FetchRetryOptions::default()
        },
    )
    .await
    .unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(3), response.bytes())
        .await
        .expect("the body read must end when the request deadline passes");
    assert_eq!(outcome.unwrap_err(), FetchError::timed_out());
}

#[test]
fn a_stalled_stdout_flush_does_not_hold_up_runtime_shutdown() {
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let started = Instant::now();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(flush_with(move || {
        wait.recv().map_err(std::io::Error::other)
    }));
    drop(runtime);
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    drop(release);
}

#[test]
fn decodes_base64_the_way_node_does() {
    assert_eq!(decode_base64_lenient("_w=="), vec![0xff]);
    assert_eq!(decode_base64_lenient("-_8="), vec![0xfb, 0xff]);
    assert_eq!(decode_base64_lenient("QQ==Qg=="), b"A".to_vec());
    assert_eq!(decode_base64_lenient("QUJD\nREVG"), b"ABCDEF".to_vec());
}

#[test]
fn zip_timestamps_follow_the_zone_offset() {
    let instant = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let utc = ZipTimestamp::from_system_time_with_offset(instant, 0);
    assert_eq!((utc.year, utc.month, utc.day, utc.hour), (2023, 11, 14, 22));
    let seoul = ZipTimestamp::from_system_time_with_offset(instant, 9 * 3600);
    assert_eq!(
        (seoul.year, seoul.month, seoul.day, seoul.hour, seoul.minute),
        (2023, 11, 15, 7, 13)
    );
}

#[test]
fn zip_calendar_seconds_read_a_calendar_time_as_utc() {
    use pixy_core::utils::zip::calendar_to_seconds;

    assert_eq!(calendar_to_seconds(1970, 1, 1, 0, 0, 0), 0);
    assert_eq!(calendar_to_seconds(2023, 11, 14, 22, 13, 20), 1_700_000_000);
    assert_eq!(calendar_to_seconds(2024, 2, 29, 12, 0, 0), 1_709_208_000);
    let instant = SystemTime::UNIX_EPOCH + Duration::from_secs(1_709_208_000);
    let local = ZipTimestamp::from_system_time_with_offset(instant, -5 * 3600);
    assert_eq!(
        calendar_to_seconds(
            i64::from(local.year),
            i64::from(local.month),
            i64::from(local.day),
            i64::from(local.hour),
            i64::from(local.minute),
            i64::from(local.second)
        ) - 1_709_208_000,
        -5 * 3600
    );
}

fn session_tools(context_factory: ToolContextFactory) -> SessionTools {
    let settings = SettingsManager::in_memory(
        &SessionEnvironment::new("/", "/", |_| None),
        Default::default(),
        Default::default(),
    );
    let selection = resolve_tool_selection(&settings, &ToolSelectionOptions::default()).unwrap();
    SessionTools::new(SessionToolsConfig {
        cwd: "/work/project".to_owned(),
        docs: PromptDocsPaths::default(),
        resources: PromptResources::default(),
        selection,
        tools_options: ToolsOptions::default(),
        custom_tools: Vec::new(),
        context_factory,
    })
}

fn execution() -> ToolExecution {
    ToolExecution {
        tool_call_id: "call".to_owned(),
        args: json!({}),
        signal: None,
        on_update: Arc::new(|_| {}),
    }
}

#[test]
fn session_tools_take_their_context_factory_at_construction() {
    let factory: ToolContextFactory = Arc::new(|_, _| panic!("context requested"));
    let tools = session_tools(factory);
    let tool = tools.active_tools()[0].clone();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop((tool.execute)(execution()));
    }));
    assert!(panicked.is_err());
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (name, content) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

#[tokio::test]
async fn grep_uses_the_session_global_ignore_file() {
    let root = TempDir::new().unwrap();
    let work = root.path().join("work");
    write_files(
        &work,
        &[("ignored.txt", "needle\n"), ("kept.txt", "needle\n")],
    );
    write_files(root.path(), &[("config/git/ignore", "ignored.txt\n")]);
    let result = execute_grep(
        &LocalGrepOperations,
        &json!({"pattern": "needle"}),
        &work,
        root.path(),
        Some(root.path().join("config")),
        None,
    )
    .await
    .unwrap();
    let text = format!("{:?}", result.content);
    assert!(
        text.contains("kept.txt") && !text.contains("ignored.txt"),
        "{text}"
    );
}

#[tokio::test]
async fn grep_rejects_an_invalid_glob_for_a_single_file_too() {
    let root = TempDir::new().unwrap();
    write_files(root.path(), &[("one.txt", "needle\n")]);
    let result = execute_grep(
        &LocalGrepOperations,
        &json!({"pattern": "needle", "path": "one.txt", "glob": "["}),
        root.path(),
        root.path(),
        None,
        None,
    )
    .await;
    assert!(result.is_err());
}

#[cfg(unix)]
#[test]
fn grep_stops_reading_a_large_file_when_cancelled() {
    use tokio_util::sync::CancellationToken;
    let root = TempDir::new().unwrap();
    let big = std::fs::File::create(root.path().join("big.bin")).unwrap();
    big.set_len(2 * 1024 * 1024 * 1024).unwrap();
    let token = CancellationToken::new();
    let started = Instant::now();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let cancel = token.clone();
    let result = runtime.block_on(async {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        });
        execute_grep(
            &LocalGrepOperations,
            &json!({"pattern": "needle", "path": "big.bin"}),
            root.path(),
            root.path(),
            None,
            Some(&token),
        )
        .await
    });
    assert!(result.is_err());
    drop(runtime);
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[tokio::test]
async fn find_accepts_a_limit_larger_than_any_result_count() {
    let root = TempDir::new().unwrap();
    write_files(root.path(), &[("a.txt", "")]);
    let result = execute_find(
        &LocalFindOperations,
        &json!({"pattern": "*.txt", "limit": 1e300}),
        root.path(),
        root.path(),
        None,
        None,
    )
    .await
    .unwrap();
    assert!(format!("{:?}", result.content).contains("a.txt"));
}

#[test]
fn find_keeps_the_absolute_unc_path_when_the_server_differs() {
    assert_eq!(
        relativize_find_result_path(
            "\\\\b\\share\\file",
            "\\\\a\\share\\cwd",
            HostPlatform::Win32
        ),
        "//b/share/file"
    );
    assert_eq!(
        relativize_find_result_path(
            "\\\\a\\share\\cwd\\sub\\file",
            "\\\\a\\share\\cwd",
            HostPlatform::Win32
        ),
        "sub/file"
    );
}

#[tokio::test]
async fn ls_sorts_with_the_session_locale() {
    let root = TempDir::new().unwrap();
    write_files(root.path(), &[("z", ""), ("\u{e4}", "")]);
    let first_entry = |locale: &'static str| {
        let path = root.path().to_path_buf();
        async move {
            let result = execute_ls_in_locale(
                &LocalLsOperations,
                &json!({"limit": 1}),
                &path,
                &path,
                Some(locale),
                None,
            )
            .await
            .unwrap();
            format!("{:?}", result.content)
        }
    };
    assert!(first_entry("sv_SE.UTF-8").await.contains("z"));
    assert!(first_entry("en_US.UTF-8").await.contains('\u{e4}'));
}
