use std::sync::Arc;

use pixy_core::core::{
    session_environment::SessionEnvironment,
    session_manager::{NewSessionOptions, SessionManager, SessionStorage},
};
use serde_json::json;

#[test]
fn sessions_own_their_messages_and_working_directories() {
    let directory = tempfile::tempdir().unwrap();
    let first_cwd = directory.path().join("first");
    let second_cwd = directory.path().join("second");
    let first_env = SessionEnvironment::new(&first_cwd, directory.path(), |_| None);
    let second_env = SessionEnvironment::new(&second_cwd, directory.path(), |_| None);
    let mut first =
        SessionManager::in_memory(&first_env, NewSessionOptions::default(), vec![]).unwrap();
    let mut second =
        SessionManager::in_memory(&second_env, NewSessionOptions::default(), vec![]).unwrap();

    let first_message = Arc::new(json!({"role":"user","content":"first","timestamp":1}));
    let second_message = Arc::new(json!({"role":"user","content":"second","timestamp":2}));
    let first_id = first.append_message(first_message.clone().into()).unwrap();
    let second_id = second
        .append_message(second_message.clone().into())
        .unwrap();

    assert_eq!(first.get_cwd(), first_cwd);
    assert_eq!(second.get_cwd(), second_cwd);
    assert_eq!(first.get_header().unwrap()["cwd"], json!(first_cwd));
    assert_eq!(second.get_header().unwrap()["cwd"], json!(second_cwd));
    assert_eq!(first.get_leaf_id(), Some(first_id.as_str()));
    assert_eq!(second.get_leaf_id(), Some(second_id.as_str()));
    assert_eq!(
        first.build_session_context().messages,
        [first_message.into()]
    );
    assert_eq!(
        second.build_session_context().messages,
        [second_message.into()]
    );
    assert_eq!(
        first.get_entry(&first_id).unwrap()["message"]["content"],
        "first"
    );
    assert_eq!(
        second.get_entry(&second_id).unwrap()["message"]["content"],
        "second"
    );
}

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use futures::future::BoxFuture;
use pixy_core::core::{
    messages::AgentMessage,
    session_cwd::{
        MissingSessionCwdChoice, assert_session_cwd_exists, get_missing_session_cwd_options,
    },
    session_manager::{
        AppendParent, SessionEntry, SessionInfo, SessionListProgress, SessionListScope,
        SessionResult, SessionSource, SessionStorageFactory, SessionTreeNode, SummaryMetadata,
    },
};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

struct AlternateStorage {
    cwd: PathBuf,
    entry: Option<SessionEntry>,
}

fn unsupported<T>() -> SessionResult<T> {
    Err(io::Error::from(io::ErrorKind::Unsupported).into())
}

impl SessionStorage for AlternateStorage {
    fn set_session_file(&mut self, _: &Path) -> SessionResult<()> {
        unsupported()
    }
    fn new_session(&mut self, _: NewSessionOptions) -> SessionResult<Option<PathBuf>> {
        unsupported()
    }
    fn is_persisted(&self) -> bool {
        false
    }
    fn get_cwd(&self) -> &Path {
        &self.cwd
    }
    fn get_session_dir(&self) -> &Path {
        Path::new("")
    }
    fn get_custom_session_dir(&self) -> Option<&Path> {
        None
    }
    fn get_session_id(&self) -> &str {
        "alternate-session"
    }
    fn get_session_file(&self) -> Option<&Path> {
        None
    }
    fn get_leaf_id(&self) -> Option<&str> {
        self.entry.as_ref().map(|_| "alternate-entry")
    }
    fn get_entry(&self, id: &str) -> Option<&SessionEntry> {
        self.entry.as_ref().filter(|entry| entry["id"] == id)
    }
    fn get_label(&self, _: &str) -> Option<&str> {
        None
    }
    fn get_header(&self) -> Option<&SessionEntry> {
        None
    }
    fn get_entries(&self) -> Vec<SessionEntry> {
        self.entry.iter().cloned().collect()
    }
    fn get_tree(&self) -> Vec<SessionTreeNode> {
        self.get_entries()
            .into_iter()
            .map(|entry| SessionTreeNode {
                entry,
                children: vec![],
                label: None,
                label_timestamp: None,
            })
            .collect()
    }
    fn get_entry_count(&self) -> usize {
        usize::from(self.entry.is_some())
    }
    fn branch(&mut self, _: &str) -> SessionResult<()> {
        unsupported()
    }
    fn reset_leaf(&mut self) {
        self.entry = None;
    }
    fn create_branched_session(&mut self, _: &str) -> SessionResult<Option<PathBuf>> {
        unsupported()
    }

    fn append_record(
        &mut self,
        kind: &str,
        fields: Map<String, Value>,
        _: AppendParent<'_>,
    ) -> SessionResult<SessionEntry> {
        let mut entry = json!({"type":kind,"id":"alternate-entry","parentId":null,"timestamp":"2025-01-01T00:00:00Z"});
        entry.as_object_mut().unwrap().extend(fields);
        let entry = Arc::new(entry);
        self.entry = Some(entry.clone());
        Ok(entry)
    }
}

struct AlternateFactory;

impl SessionStorageFactory for AlternateFactory {
    fn open_session(
        &self,
        environment: &SessionEnvironment,
        source: SessionSource<'_>,
    ) -> SessionResult<Box<dyn SessionStorage>> {
        if !matches!(source, SessionSource::Memory { .. }) {
            return unsupported();
        }
        Ok(Box::new(AlternateStorage {
            cwd: environment.cwd().to_owned(),
            entry: None,
        }))
    }

    fn find_by_id(
        &self,
        _: &SessionEnvironment,
        _: &str,
        _: Option<&Path>,
    ) -> SessionResult<Option<PathBuf>> {
        unsupported()
    }

    fn list<'a>(
        &'a self,
        _: &'a SessionEnvironment,
        _: Option<&'a Path>,
        _: SessionListScope,
        _: Option<&'a mut SessionListProgress<'a>>,
        _: Option<&'a CancellationToken>,
    ) -> BoxFuture<'a, SessionResult<Vec<SessionInfo>>> {
        Box::pin(async { unsupported() })
    }
}

#[test]
fn a_factory_can_replace_the_default_storage() {
    fn record(environment: &SessionEnvironment) -> (String, String) {
        let source = SessionSource::Memory {
            options: NewSessionOptions::default(),
            entries: vec![],
        };
        let mut session = environment
            .session_storage()
            .open_session(environment, source)
            .unwrap();
        let message =
            AgentMessage::new(json!({"role":"user","content":"shared contract","timestamp":1}));
        let id = session.append_message(message.clone()).unwrap();
        assert_eq!(session.get_cwd(), environment.cwd());
        assert_eq!(session.get_leaf_id(), Some(id.as_str()));
        assert_eq!(session.build_session_context().messages, [message]);
        (session.get_session_id().to_owned(), id)
    }

    let directory = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(directory.path(), directory.path(), |_| None);
    assert_eq!(
        record(&environment.clone().with_session_storage(AlternateFactory)),
        ("alternate-session".into(), "alternate-entry".into())
    );
    let (session, entry) = record(&environment);
    assert_eq!(
        uuid::Uuid::parse_str(&session).unwrap().get_version_num(),
        7
    );
    assert_eq!(entry.len(), 8);
}

#[test]
fn jsonl_uses_pi_property_order_number_formatting_and_line_feeds() {
    let directory = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(directory.path(), directory.path(), |_| None);
    let mut session = SessionManager::create(
        &environment,
        Some(directory.path()),
        NewSessionOptions {
            id: Some("byte-fixture".into()),
            parent_session: Some("parent.jsonl".into()),
        },
    )
    .unwrap();
    let change = session.append_model_change("test", "model").unwrap();
    let message = AgentMessage::new(json!({"role":"user","content":"한글\n😀","timestamp":1}));
    let msg = session.append_message(message).unwrap();
    let custom = session
        .append_custom_entry(
            "data",
            Some(json!({
                "second": 1e-7, "10": 1e21, "2": 1e20, "first": -0.0, "4294967295": [0.000001, 1.0],
            })),
        )
        .unwrap();
    let label = session.append_label_change(&msg, None).unwrap();
    let header_time = session.get_header().unwrap()["timestamp"].as_str().unwrap();
    let cwd = serde_json::to_string(directory.path()).unwrap();
    let change_time = session.get_entry(&change).unwrap()["timestamp"]
        .as_str()
        .unwrap();
    let message_time = session.get_entry(&msg).unwrap()["timestamp"]
        .as_str()
        .unwrap();
    let custom_time = session.get_entry(&custom).unwrap()["timestamp"]
        .as_str()
        .unwrap();
    let label_time = session.get_entry(&label).unwrap()["timestamp"]
        .as_str()
        .unwrap();
    let expected = format!(
        concat!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"byte-fixture\",\"timestamp\":\"{0}\",\"cwd\":{1},\"parentSession\":\"parent.jsonl\"}}\n",
            "{{\"type\":\"model_change\",\"id\":\"{2}\",\"parentId\":null,\"timestamp\":\"{3}\",\"provider\":\"test\",\"modelId\":\"model\"}}\n",
            "{{\"type\":\"message\",\"id\":\"{4}\",\"parentId\":\"{2}\",\"timestamp\":\"{5}\",\"message\":{{\"role\":\"user\",\"content\":\"한글\\n😀\",\"timestamp\":1}}}}\n",
            "{{\"type\":\"custom\",\"customType\":\"data\",\"data\":{{\"2\":100000000000000000000,\"10\":1e+21,\"second\":1e-7,\"first\":0,\"4294967295\":[0.000001,1]}},\"id\":\"{6}\",\"parentId\":\"{4}\",\"timestamp\":\"{7}\"}}\n",
            "{{\"type\":\"label\",\"id\":\"{8}\",\"parentId\":\"{6}\",\"timestamp\":\"{9}\",\"targetId\":\"{4}\"}}\n",
        ),
        header_time,
        cwd,
        change,
        change_time,
        msg,
        message_time,
        custom,
        custom_time,
        label,
        label_time
    );
    assert_eq!(
        fs::read(session.get_session_file().unwrap()).unwrap(),
        expected.as_bytes()
    );
}

#[test]
fn compaction_replays_system_state_and_applies_branch_local_edits() {
    let directory = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(directory.path(), directory.path(), |_| None);
    let mut session =
        SessionManager::in_memory(&environment, NewSessionOptions::default(), vec![]).unwrap();
    let system = session
        .append_message(AgentMessage::new(json!({
            "role":"system","content":"base","sections":{"removed":"one","updated":"old"},
            "toolsAdded":[{"name":"old","description":"old","parameters":{}}],"timestamp":1,
        })))
        .unwrap();
    let question = session
        .append_message(AgentMessage::new(
            json!({"role":"user","content":"old question","timestamp":2}),
        ))
        .unwrap();
    session.append_message(AgentMessage::new(json!({
        "role":"system","content":"extra","sections":{"removed":null,"updated":"new"},
        "toolsRemoved":[{"name":"old"}],"toolsAdded":[{"name":"new","description":"new","parameters":{}}],"timestamp":3,
    }))).unwrap();
    let compacted = session
        .append_compaction("summary", Some(&system), 100, SummaryMetadata::default())
        .unwrap();
    session
        .append_context_edit(&question, json!({"content":"new question"}))
        .unwrap();
    let projected = session.build_session_projection();
    let checkpoint = &projected.entries[0];
    assert_eq!(checkpoint.source_entry["id"], compacted);
    let system = &checkpoint.messages[0];
    assert_eq!(system["content"], "base\n\nextra");
    assert_eq!(system["sections"], json!({"updated":"new"}));
    assert_eq!(
        system["toolsAdded"],
        json!([{"name":"new","description":"new","parameters":{}}])
    );
    assert_eq!(checkpoint.messages[1]["role"], "compactionSummary");
    assert_eq!(projected.messages.len(), 3);
    assert_eq!(projected.messages[2]["content"], "new question");
    session.branch(&compacted).unwrap();
    assert_eq!(
        session.build_session_context().messages[2]["content"],
        "old question"
    );
}

#[test]
fn reports_a_missing_stored_cwd_with_pis_recovery_options() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing");
    let stored_environment = SessionEnvironment::new(&missing, directory.path(), |_| None);
    let current_environment = SessionEnvironment::new(directory.path(), directory.path(), |_| None);
    let mut session = SessionManager::create(
        &stored_environment,
        Some(directory.path()),
        NewSessionOptions::default(),
    )
    .unwrap();
    assert_eq!(
        get_missing_session_cwd_options(
            &assert_session_cwd_exists(&session, &current_environment)
                .unwrap_err()
                .issue
        )
        .map(|option| option.value),
        [
            Some(MissingSessionCwdChoice::Continue),
            Some(MissingSessionCwdChoice::Fork),
            None
        ],
    );
    let path = session.get_session_file().unwrap().display().to_string();
    let error = assert_session_cwd_exists(&session, &current_environment).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "Stored session working directory does not exist: {}\nSession file: {path}\nCurrent working directory: {}",
            missing.display(),
            directory.path().display(),
        )
    );
    session
        .append_message(AgentMessage::new(
            json!({"role":"user","content":"test","timestamp":1}),
        ))
        .unwrap();
    fs::create_dir(&missing).unwrap();
    assert!(assert_session_cwd_exists(&session, &current_environment).is_ok());
}
