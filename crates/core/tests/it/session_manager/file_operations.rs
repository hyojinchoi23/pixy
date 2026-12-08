use super::*;
use pixy_core::{
    config::{AppConfig, get_sessions_dir},
    core::{
        session_environment::SessionIdKind,
        session_export::{export_session_to_jsonl, serialize_session_branch},
        session_manager::{
            SessionError, SessionInfo, SessionSource, find_most_recent_session,
            load_entries_from_file,
        },
    },
};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::PathBuf,
    time::{Duration, SystemTime},
};
use tokio_util::sync::CancellationToken;

const SESSION_TIME: &str = "2025-04-03T02:01:00.987Z";
const SESSION_ID: &str = "0195fa2c-6500-7123-8456-0123456789ab";
const ENTRY_ID: &str = "12345678-0000-4000-8000-000000000001";
const COLLIDING_ID: &str = "12345678-0000-4000-8000-000000000002";
const RETRIED_ID: &str = "abcdef01-0000-4000-8000-000000000003";

fn scripted_environment<'a>(
    fixture: &Fixture,
    header: Option<&str>,
    entries: impl IntoIterator<Item = &'a str>,
) -> SessionEnvironment {
    let time = "2025-04-03T02:01:00.987654Z".parse().unwrap();
    let ids = header
        .into_iter()
        .map(|id| (SessionIdKind::Header, id))
        .chain(entries.into_iter().map(|id| (SessionIdKind::Entry, id)))
        .map(|(kind, id)| (kind, uuid::Uuid::parse_str(id).unwrap()))
        .collect::<Vec<_>>();
    let ids = parking_lot::Mutex::new(ids.into_iter());
    fixture
        .env
        .clone()
        .with_session_clock(move || time)
        .with_session_id_provider(move |kind| {
            let (expected, id) = ids.lock().next().expect("unexpected ID request");
            assert_eq!(kind, expected);
            id
        })
}

#[test]
fn writes_the_injected_header_and_retries_a_colliding_entry_id() {
    let fixture = Fixture::new();
    let env = scripted_environment(
        &fixture,
        Some(SESSION_ID),
        [ENTRY_ID, COLLIDING_ID, RETRIED_ID],
    );
    let mut session = env
        .session_storage()
        .open_session(
            &env,
            SessionSource::Create {
                directory: Some(fixture.path()),
                options: NewSessionOptions::default(),
            },
        )
        .unwrap();
    session.append_message(user("first", 1)).unwrap();
    session.append_message(user("second", 2)).unwrap();

    let path = session.get_session_file().unwrap();
    assert_eq!(
        path.file_name().unwrap(),
        "2025-04-03T02-01-00-987Z_0195fa2c-6500-7123-8456-0123456789ab.jsonl"
    );
    let header = json!({
        "type": "session", "version": 3, "id": SESSION_ID, "timestamp": SESSION_TIME, "cwd": session.get_cwd(),
    });
    let first = json!({
        "type": "message", "id": "12345678", "parentId": null, "timestamp": SESSION_TIME,
        "message": {"role": "user", "content": "first", "timestamp": 1},
    });
    let second = json!({
        "type": "message", "id": "abcdef01", "parentId": "12345678", "timestamp": SESSION_TIME,
        "message": {"role": "user", "content": "second", "timestamp": 2},
    });
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        format!("{header}\n{first}\n{second}\n")
    );
}

#[test]
fn writes_the_full_uuid_v4_after_one_hundred_collisions() {
    let fixture = Fixture::new();
    let env = scripted_environment(
        &fixture,
        None,
        [ENTRY_ID]
            .into_iter()
            .chain(std::iter::repeat_n(COLLIDING_ID, 100))
            .chain([RETRIED_ID]),
    );
    let mut session =
        SessionManager::create(&env, Some(fixture.path()), options("user-supplied")).unwrap();
    push(&mut session, "first", 1);
    push(&mut session, "second", 2);

    let path = session.get_session_file().unwrap();
    assert_eq!(
        path.file_name().unwrap(),
        "2025-04-03T02-01-00-987Z_user-supplied.jsonl"
    );
    let entries = fixture.load(path);
    assert_eq!(entries[0]["id"], "user-supplied");
    assert_eq!(entries[1]["id"], "12345678");
    assert_eq!(entries[2]["id"], RETRIED_ID);
    assert_eq!(entries[2]["parentId"], "12345678");
    assert!(
        entries
            .iter()
            .all(|entry| entry["timestamp"] == SESSION_TIME)
    );
}

#[test]
fn names_and_serializes_the_export_with_the_session_clock() {
    let fixture = Fixture::new();
    let env = scripted_environment(&fixture, None, [ENTRY_ID]);
    let stored_header = Arc::new(json!({
        "type": "session", "version": 3, "id": "export-id", "timestamp": "2024-01-01T00:00:00.000Z",
        "cwd": env.cwd(),
    }));
    let mut session =
        SessionManager::in_memory(&env, NewSessionOptions::default(), vec![stored_header]).unwrap();
    session.append_message(user("original", 7)).unwrap();
    let trailing = |parent: Option<&str>, timestamp: &str| {
        vec![json!({"type": "custom", "parentId": parent, "timestamp": timestamp})]
    };

    let path = export_session_to_jsonl(&session, None, &fixture.env, Some(&trailing)).unwrap();
    assert_eq!(
        path.file_name().unwrap(),
        "session-2025-04-03T02-01-00-987Z.jsonl"
    );
    let header = json!({
        "type": "session", "version": 3, "id": "export-id", "timestamp": SESSION_TIME, "cwd": session.get_cwd(),
    });
    let message = json!({
        "type": "message", "id": "12345678", "parentId": null, "timestamp": SESSION_TIME,
        "message": {"role": "user", "content": "original", "timestamp": 7},
    });
    let tail = json!({"type": "custom", "parentId": "12345678", "timestamp": SESSION_TIME});
    let expected = format!("{header}\n{message}\n{tail}\n");
    assert_eq!(fs::read_to_string(path).unwrap(), expected);
    assert_eq!(
        serialize_session_branch(&session, Some(&trailing)),
        expected
    );
}

const HEADER_SCAN_LIMIT_BYTES: usize = 1024 * 1024;
const HEADER: &str =
    r#"{"type":"session","id":"abc","timestamp":"2025-01-01T00:00:00Z","cwd":"/tmp"}"#;
const MESSAGE: &str = r#"{"type":"message","id":"1","parentId":null,"timestamp":"2025-01-01T00:00:01Z","message":{"role":"user","content":"hi","timestamp":1}}"#;

pub(super) fn file_roles(file: &Path) -> Vec<String> {
    fs::read_to_string(file)
        .unwrap()
        .trim()
        .split('\n')
        .map(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            record["message"]["role"]
                .as_str()
                .or_else(|| record["type"].as_str())
                .unwrap()
                .to_owned()
        })
        .collect()
}

struct Fixture {
    dir: tempfile::TempDir,
    env: SessionEnvironment,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let env = environment(dir.path(), dir.path());
        Self { dir, env }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, file: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path().join(file);
        fs::write(&path, contents).unwrap();
        path
    }

    fn load(&self, file: &Path) -> Vec<SessionEntry> {
        load_entries_from_file(&self.env, file).unwrap()
    }

    fn recent(&self, cwd: Option<&Path>) -> Option<PathBuf> {
        find_most_recent_session(&self.env, self.path(), cwd).unwrap()
    }

    fn open(&self, path: &Path) -> SessionManager {
        SessionManager::open(&self.env, path, Some(self.path()), None).unwrap()
    }

    fn persist(&self) -> SessionManager {
        persisted(&self.env, Some(self.path()))
    }

    fn assert_invalid_file(&self, path: &Path, original: &str) {
        let environment = self
            .env
            .clone()
            .with_app_config(AppConfig::from_package_json("{}").unwrap());
        let Err(error) = SessionManager::open(&environment, path, Some(self.path()), None) else {
            panic!("opened invalid session");
        };
        assert_eq!(
            error.to_string(),
            format!(
                "Session file is not a valid {} session: {}",
                pixy_identity::APP_FALLBACK_EXECUTABLE,
                path.display()
            )
        );
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }
}

#[test]
fn returns_empty_array_for_non_existent_file() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .load(&fixture.path().join("nonexistent.jsonl"))
            .is_empty()
    );
}

#[test]
fn returns_empty_array_for_empty_file() {
    let fixture = Fixture::new();
    assert!(fixture.load(&fixture.write("empty.jsonl", "")).is_empty());
}

#[test]
fn returns_empty_array_for_file_without_valid_session_header() {
    let fixture = Fixture::new();
    let file = fixture.write("no-header.jsonl", "{\"type\":\"message\",\"id\":\"1\"}\n");
    assert!(fixture.load(&file).is_empty());
}

#[test]
fn returns_empty_array_for_malformed_json() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .load(&fixture.write("malformed.jsonl", "not json\n"))
            .is_empty()
    );
}

#[test]
fn loads_valid_session_file() {
    let fixture = Fixture::new();
    let entries = fixture.load(&fixture.write("valid.jsonl", format!("{HEADER}\n{MESSAGE}\n")));
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["type"], "session");
    assert_eq!(entries[1]["type"], "message");
}

#[test]
fn skips_malformed_lines_but_keeps_valid_ones() {
    let fixture = Fixture::new();
    let file = fixture.write(
        "mixed.jsonl",
        format!("{HEADER}\nnot valid json\n{MESSAGE}\n"),
    );
    assert_eq!(fixture.load(&file).len(), 2);
}

#[test]
fn adds_a_newline_after_an_unterminated_valid_record() {
    let fixture = Fixture::new();
    let contents = format!("{HEADER}\n{MESSAGE}");
    let file = fixture.write("unterminated.jsonl", &contents);
    assert_eq!(fixture.load(&file).len(), 2);
    assert_eq!(fs::read_to_string(file).unwrap(), format!("{contents}\n"));
}

#[test]
fn adds_a_newline_after_an_unterminated_malformed_final_fragment() {
    let fixture = Fixture::new();
    let contents = format!("{HEADER}\n{{\"type\":\"message\"");
    let file = fixture.write("malformed-tail.jsonl", &contents);
    assert_eq!(fixture.load(&file).len(), 1);
    assert_eq!(fs::read_to_string(file).unwrap(), format!("{contents}\n"));
}

#[test]
fn does_not_modify_an_unterminated_non_session_file() {
    let fixture = Fixture::new();
    let contents = r#"{"type":"message","id":"1"}"#;
    let file = fixture.write("invalid.jsonl", contents);
    assert!(fixture.load(&file).is_empty());
    assert_eq!(fs::read_to_string(file).unwrap(), contents);
}

fn write_header(fixture: &Fixture, file: &str, cwd: &Path, id: &str, prefix: &str) -> PathBuf {
    let header =
        json!({"type":"session","version":3,"id":id,"timestamp":"2025-01-01T00:00:00Z","cwd":cwd});
    fixture.write(file, format!("{prefix}{header}\n"))
}

fn assert_reads_cwd(prefix: &str, id: &str) {
    let fixture = Fixture::new();
    let stored = fixture.path().join("stored-project");
    let file = write_header(&fixture, "header.jsonl", &stored, id, prefix);
    let session = fixture.open(&file);
    assert_eq!(session.get_session_id(), id);
    assert_eq!(session.get_cwd(), stored);
}

#[test]
fn reads_cwd_from_a_session_with_leading_blank_lines() {
    assert_reads_cwd("\n  \n", "leading-blank");
}

#[test]
fn reads_cwd_from_a_session_with_leading_malformed_lines() {
    assert_reads_cwd("not json\n{broken json\n", "leading-malformed");
}

#[test]
fn reads_cwd_from_a_session_with_a_multi_buffer_header() {
    assert_reads_cwd("", &"a".repeat(8192));
}

#[test]
fn opens_compatible_sessions_beyond_the_discovery_scan_limit() {
    let fixture = Fixture::new();
    let stored = fixture.path().join("stored-project");
    let override_cwd = fixture.path().join("override-project");
    for (name, id, prefix) in [
        (
            "large-header",
            "a".repeat(HEADER_SCAN_LIMIT_BYTES + 1),
            String::new(),
        ),
        (
            "large-prefix",
            "large-prefix".into(),
            format!("{}\n", "x".repeat(HEADER_SCAN_LIMIT_BYTES + 1)),
        ),
    ] {
        let file = write_header(&fixture, &format!("{name}.jsonl"), &stored, &id, &prefix);
        for cwd in [None, Some(override_cwd.as_path())] {
            let session =
                SessionManager::open(&fixture.env, &file, Some(fixture.path()), cwd).unwrap();
            assert_eq!(session.get_session_id(), id);
            assert_eq!(session.get_cwd(), cwd.unwrap_or(&stored));
        }
    }
}

#[test]
fn opens_session_files_larger_than_nodes_max_string_length() {
    let fixture = Fixture::new();
    let file = write_header(&fixture, "large.jsonl", Path::new("/tmp"), "abc", "");
    let max_string_length = 536_870_888_u64;
    let stride = 16 * 1024 * 1024;
    let mut output = OpenOptions::new().write(true).open(&file).unwrap();
    for index in 1..=(max_string_length + stride) / stride {
        output.seek(SeekFrom::Start(index * stride)).unwrap();
        output.write_all(b"\n").unwrap();
    }
    writeln!(output, "{MESSAGE}").unwrap();
    drop(output);

    let session = fixture.open(&file);
    assert_eq!(session.get_session_id(), "abc");
    assert_eq!(session.get_entries().len(), 1);
    assert_eq!(session.build_session_context().messages, [user("hi", 1)]);
}

#[test]
fn returns_null_for_empty_directory() {
    assert_eq!(Fixture::new().recent(None), None);
}

#[test]
fn returns_null_for_non_existent_directory() {
    let fixture = Fixture::new();
    assert_eq!(
        find_most_recent_session(&fixture.env, &fixture.path().join("nonexistent"), None).unwrap(),
        None
    );
}

#[test]
fn ignores_non_jsonl_files() {
    let fixture = Fixture::new();
    fixture.write("file.txt", "hello");
    fixture.write("file.json", "{}");
    assert_eq!(fixture.recent(None), None);
}

#[test]
fn ignores_jsonl_files_without_valid_session_header() {
    let fixture = Fixture::new();
    fixture.write("invalid.jsonl", "{\"type\":\"message\"}\n");
    assert_eq!(fixture.recent(None), None);
}

#[test]
fn returns_single_valid_session_file() {
    let fixture = Fixture::new();
    let file = fixture.write("session.jsonl", format!("{HEADER}\n"));
    assert_eq!(fixture.recent(None), Some(file));
}

#[test]
fn returns_most_recently_modified_session() {
    let fixture = Fixture::new();
    let first = write_header(&fixture, "older.jsonl", Path::new("/tmp"), "old", "");
    File::options()
        .write(true)
        .open(first)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    let second = write_header(&fixture, "newer.jsonl", Path::new("/tmp"), "new", "");
    assert_eq!(fixture.recent(None), Some(second));
}

#[test]
fn skips_invalid_files_and_returns_valid_one() {
    let fixture = Fixture::new();
    let invalid = fixture.write("invalid.jsonl", "{\"type\":\"not-session\"}\n");
    File::options()
        .write(true)
        .open(invalid)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    let valid = fixture.write("valid.jsonl", format!("{HEADER}\n"));
    assert_eq!(fixture.recent(None), Some(valid));
}

#[test]
fn skips_oversized_corrupt_files_and_returns_a_valid_session() {
    let fixture = Fixture::new();
    fixture.write("oversized.jsonl", "x".repeat(HEADER_SCAN_LIMIT_BYTES + 1));
    let valid = fixture.write("valid.jsonl", format!("{HEADER}\n"));
    assert_eq!(fixture.recent(None), Some(valid));
}

#[test]
fn filters_most_recent_session_by_cwd() {
    let fixture = Fixture::new();
    let project_a = fixture.path().join("project-a");
    let project_b = fixture.path().join("project-b");
    let a = write_header(&fixture, "a.jsonl", &project_a, "a", "");
    File::options()
        .write(true)
        .open(&a)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    let b = write_header(&fixture, "b.jsonl", &project_b, "b", "");
    assert_eq!(fixture.recent(Some(&project_a)), Some(a));
    assert_eq!(fixture.recent(Some(&project_b)), Some(b));
}

fn project_env(fixture: &Fixture, name: &str) -> SessionEnvironment {
    let cwd = fixture.path().join(name);
    fs::create_dir_all(&cwd).unwrap();
    let agent = fixture.path().join("agent").to_string_lossy().into_owned();
    let env_name = fixture.env.app_config().env_agent_dir().to_owned();
    SessionEnvironment::new(cwd, fixture.path(), move |key| {
        (key == env_name).then(|| agent.clone())
    })
}

fn create_session(env: &SessionEnvironment, directory: Option<&Path>, text: &str) -> PathBuf {
    let mut session = persisted(env, directory);
    push(&mut session, text, 1);
    session.get_session_file().unwrap().to_owned()
}

fn create_flat(fixture: &Fixture, env: &SessionEnvironment, text: &str) -> PathBuf {
    let mut session = persisted(env, Some(fixture.path()));
    push(&mut session, text, 1);
    session
        .append_message(assistant(&format!("reply to {text}"), "test", 2))
        .unwrap();
    session.get_session_file().unwrap().to_owned()
}

#[tokio::test]
async fn scopes_current_folder_apis_by_cwd_while_listing_all_flat_sessions() {
    let fixture = Fixture::new();
    let project_a = project_env(&fixture, "project-a");
    let project_b = project_env(&fixture, "project-b");
    let a = create_flat(&fixture, &project_a, "from A");
    let b = create_flat(&fixture, &project_b, "from B");
    let current = SessionManager::list(&project_a, Some(fixture.path()), None, None)
        .await
        .unwrap();
    assert_eq!(
        current
            .into_iter()
            .map(|info| info.path)
            .collect::<Vec<_>>(),
        std::slice::from_ref(&a)
    );
    let all = SessionManager::list_all(&fixture.env, Some(fixture.path()), None, None)
        .await
        .unwrap();
    assert_eq!(
        all.into_iter()
            .map(|info| info.path)
            .collect::<HashSet<_>>(),
        HashSet::from([a.clone(), b])
    );
    let continued = SessionManager::continue_recent(&project_a, Some(fixture.path())).unwrap();
    assert_eq!(continued.get_session_file(), Some(a.as_path()));
}

#[tokio::test]
async fn rejects_a_cancelled_session_listing() {
    let fixture = Fixture::new();
    create_flat(&fixture, &project_env(&fixture, "project-a"), "from A");
    create_flat(&fixture, &project_env(&fixture, "project-b"), "from B");
    let token = CancellationToken::new();
    let mut progress = |_loaded, _total, partial: Option<&[SessionInfo]>| {
        if partial.is_some() {
            token.cancel();
        }
    };
    let current = SessionManager::list_all(
        &fixture.env,
        Some(fixture.path()),
        Some(&mut progress),
        Some(&token),
    )
    .await;
    assert!(matches!(current, Err(SessionError::Aborted)));
    let all = SessionManager::list_all(&fixture.env, None, None, Some(&token)).await;
    assert!(matches!(all, Err(SessionError::Aborted)));
}

#[test]
fn creates_new_sessions_in_the_default_directory_of_the_cwd_a_session_is_opened_with() {
    let fixture = Fixture::new();
    let a = project_env(&fixture, "a");
    let b = project_env(&fixture, "b");
    let first = create_session(&a, None, "hello");
    let mut reopened = SessionManager::open(&a, &first, None, Some(b.cwd())).unwrap();
    let default_b = persisted(&b, None);
    assert_eq!(reopened.get_session_dir(), default_b.get_session_dir());
    assert!(reopened.uses_default_session_dir());
    assert_eq!(reopened.get_custom_session_dir(), None);
    reopened.new_session(NewSessionOptions::default()).unwrap();
    push(&mut reopened, "new", 2);
    assert_eq!(
        reopened.get_session_file().unwrap().parent(),
        Some(default_b.get_session_dir())
    );
}

#[test]
fn keeps_a_custom_session_directory() {
    let fixture = Fixture::new();
    let a = project_env(&fixture, "a");
    let b = project_env(&fixture, "b");
    let custom = fixture.path().join("custom");
    let first = create_session(&a, Some(&custom), "hello");
    let reopened = SessionManager::open(&a, &first, Some(&custom), Some(b.cwd())).unwrap();
    assert_eq!(reopened.get_session_dir(), custom);
    assert_eq!(reopened.get_custom_session_dir(), Some(custom.as_path()));
    assert!(!reopened.uses_default_session_dir());
}

#[test]
fn treats_the_cwds_default_directory_passed_as_session_directory_as_default_storage() {
    let fixture = Fixture::new();
    let env = project_env(&fixture, "a");
    let default = persisted(&env, None);
    let session = persisted(&env, Some(default.get_session_dir()));
    assert_eq!(session.get_session_dir(), default.get_session_dir());
    assert!(session.uses_default_session_dir());
}

#[test]
fn creates_the_session_directory_only_when_the_first_session_file_is_written() {
    let fixture = Fixture::new();
    let env = project_env(&fixture, "a");
    let first = create_session(&env, None, "hello");
    let contents = fs::read_to_string(&first).unwrap();
    let mut header: Value = serde_json::from_str(contents.lines().next().unwrap()).unwrap();
    header["cwd"] = json!(fixture.path().join("missing"));
    fs::write(&first, format!("{header}\n")).unwrap();
    let folder_names = || {
        fs::read_dir(get_sessions_dir(&env).unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>()
    };
    let before = folder_names();
    let mut opened = SessionManager::open(&env, &first, None, None).unwrap();
    assert_eq!(folder_names(), before);
    opened.new_session(NewSessionOptions::default()).unwrap();
    push(&mut opened, "new", 2);
    assert!(opened.get_session_file().unwrap().exists());
}

#[test]
fn truncates_and_rewrites_empty_file_with_valid_header() {
    let fixture = Fixture::new();
    let path = fixture.write("empty.jsonl", "");
    let session = fixture.open(&path);
    assert!(!session.get_session_id().is_empty());
    assert_eq!(session.get_header().unwrap()["type"], "session");
    let contents = fs::read_to_string(path).unwrap();
    let lines: Vec<_> = contents
        .trim()
        .split('\n')
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(lines.len(), 1);
    let header: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(header["type"], "session");
    assert_eq!(header["id"], session.get_session_id());
}

#[test]
fn throws_and_preserves_non_empty_file_without_valid_header() {
    let fixture = Fixture::new();
    let original = concat!(
        r#"{"type":"message","id":"abc","parentId":"orphaned","timestamp":"2025-01-01T00:00:00Z","message":{"role":"assistant","content":"test"}}"#,
        "\n"
    );
    fixture.assert_invalid_file(&fixture.write("no-header.jsonl", original), original);
}

#[test]
fn throws_and_preserves_non_session_jsonl_files() {
    let fixture = Fixture::new();
    let original = "{\"type\":\"event\",\"data\":\"not a session\"}\n";
    fixture.assert_invalid_file(&fixture.write("not-a-session.log", original), original);
}

#[test]
fn preserves_explicit_session_file_path_when_recovering_from_corrupted_file() {
    let fixture = Fixture::new();
    let path = fixture.write("my-session.jsonl", "");
    assert_eq!(fixture.open(&path).get_session_file(), Some(path.as_path()));
}

#[test]
fn subsequent_loads_of_initialized_empty_file_work_correctly() {
    let fixture = Fixture::new();
    let path = fixture.write("empty.jsonl", "");
    let first = fixture.open(&path);
    let second = fixture.open(&path);
    assert_eq!(second.get_session_id(), first.get_session_id());
    assert_eq!(second.get_header().unwrap()["type"], "session");
}

#[test]
fn does_not_create_a_file_for_a_session_with_only_setup_entries() {
    let fixture = Fixture::new();
    let mut session = fixture.persist();
    session
        .append_model_change("anthropic", "claude-sonnet-4-5")
        .unwrap();
    session.append_thinking_level_change("off").unwrap();
    assert!(!session.get_session_file().unwrap().exists());
}

#[test]
fn creates_the_file_when_the_first_user_message_is_appended() {
    let fixture = Fixture::new();
    let mut session = fixture.persist();
    session
        .append_model_change("anthropic", "claude-sonnet-4-5")
        .unwrap();
    push(&mut session, "first question", 1);
    let file = session.get_session_file().unwrap();
    assert_eq!(file_roles(file), ["session", "model_change", "user"]);
    assert_eq!(fixture.open(file).build_session_context().messages.len(), 1);
}

#[test]
fn appends_later_entries_to_the_file_without_rewriting_earlier_ones() {
    let fixture = Fixture::new();
    let mut session = fixture.persist();
    push(&mut session, "first question", 1);
    session
        .append_custom_entry("preset-state", Some(json!({"name":"plan"})))
        .unwrap();
    session
        .append_message(assistant("first answer", "test", 2))
        .unwrap();
    assert_eq!(
        file_roles(session.get_session_file().unwrap()),
        ["session", "user", "custom", "assistant"]
    );
}

#[test]
fn does_not_keep_an_entry_in_memory_when_writing_it_fails() {
    let fixture = Fixture::new();
    let mut session = fixture.persist();
    let first = push(&mut session, "first question", 1);
    let file = session.get_session_file().unwrap().to_owned();
    let original = fs::metadata(&file).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&file, readonly).unwrap();
    let failed = session.append_message(assistant("lost answer", "test", 2));
    fs::set_permissions(&file, original).unwrap();

    assert!(failed.is_err());
    assert_eq!(session.get_leaf_id(), Some(first.as_str()));
    assert_eq!(ids(&session.get_entries()), [first.as_str()]);
    let second = session
        .append_message(assistant("second answer", "test", 3))
        .unwrap();
    assert_eq!(session.get_entry(&second).unwrap()["parentId"], first);
    assert_eq!(ids(&fixture.open(&file).get_branch(None)), [first, second]);
}

#[test]
fn does_not_keep_an_entry_in_memory_when_creating_the_file_fails() {
    let fixture = Fixture::new();
    let session_dir = fixture.path().join("sessions");
    fs::create_dir(&session_dir).unwrap();
    let mut session = persisted(&fixture.env, Some(&session_dir));
    let model = session
        .append_model_change("anthropic", "claude-sonnet-4-5")
        .unwrap();

    #[cfg(unix)]
    let failed = {
        use std::os::unix::fs::PermissionsExt;
        let permissions = fs::metadata(&session_dir).unwrap().permissions();
        fs::set_permissions(&session_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let failed = session.append_message(user("first question", 1));
        fs::set_permissions(&session_dir, permissions).unwrap();
        failed
    };
    #[cfg(windows)]
    let failed = {
        fs::remove_dir(&session_dir).unwrap();
        fs::write(&session_dir, "").unwrap();
        let failed = session.append_message(user("first question", 1));
        fs::remove_file(&session_dir).unwrap();
        fs::create_dir(&session_dir).unwrap();
        failed
    };

    assert!(failed.is_err());
    assert_eq!(session.get_leaf_id(), Some(model.as_str()));
    assert_eq!(ids(&session.get_entries()), [model]);
    push(&mut session, "second question", 2);
    assert_eq!(
        file_roles(session.get_session_file().unwrap()),
        ["session", "model_change", "user"]
    );
}

#[tokio::test]
async fn does_not_crash_when_aborted_after_a_file_that_is_not_a_session_was_skipped() {
    let fixture = Fixture::new();
    fixture.write(
        "other.jsonl",
        format!("{{\"type\":\"other\"}}\n{}\n", "x".repeat(1024 * 1024)),
    );
    let token = CancellationToken::new();
    assert!(
        SessionManager::list_all(&fixture.env, Some(fixture.path()), None, Some(&token))
            .await
            .unwrap()
            .is_empty()
    );
    token.cancel();
    tokio::time::sleep(Duration::from_millis(20)).await;
}
