use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use pixy_serve_client::{ConversationKey, EventStream, Session, SessionEvent};
use serde_json::{Map, Value};
use tokio::task::JoinHandle;

use super::{
    batch::Batcher,
    error::{BridgeError, ErrorKind},
    lock, wire,
};

const UI_RESPONSE_FIELDS: &[&str] = &["requestId", "answer"];
const MAX_SAFE_GENERATION: u64 = 9_007_199_254_740_991;

type CommandFields = Vec<(&'static str, Value)>;

struct Attached {
    session: Session,
    forward: JoinHandle<()>,
}

#[derive(Default)]
struct Operation {
    lock: Arc<tokio::sync::Mutex<()>>,
    users: usize,
}

#[derive(Clone, Default)]
pub struct AttachedSessions {
    map: Arc<Mutex<HashMap<String, Attached>>>,
    operations: Arc<Mutex<HashMap<String, Operation>>>,
}

pub struct SessionOperation<'a> {
    sessions: &'a AttachedSessions,
    id: &'a str,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl SessionOperation<'_> {
    pub async fn acquire(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lock.lock().await
    }
}

impl Drop for SessionOperation<'_> {
    fn drop(&mut self) {
        let mut operations = lock(&self.sessions.operations);
        if let Some(operation) = operations.get_mut(self.id) {
            operation.users -= 1;
            if operation.users == 0 {
                operations.remove(self.id);
            }
        }
    }
}

impl AttachedSessions {
    pub fn operation<'a>(&'a self, id: &'a str) -> SessionOperation<'a> {
        let mut operations = lock(&self.operations);
        let operation = operations.entry(id.to_owned()).or_default();
        operation.users += 1;
        SessionOperation {
            sessions: self,
            id,
            lock: operation.lock.clone(),
        }
    }

    pub fn follow(&self, session: Session, mut events: EventStream, batcher: &Batcher) -> Value {
        let info = wire::attach_info(&session);
        let id = session.id().to_owned();
        let mut map = lock(&self.map);
        batcher.follow(&id);
        let forward = tokio::spawn({
            let id = id.clone();
            let batcher = batcher.clone();
            let sessions = self.clone();
            async move {
                while let Some(event) = events.next().await {
                    let lost = matches!(event, SessionEvent::Lost);
                    batcher.session_event(&id, event);
                    if lost {
                        lock(&sessions.map).remove(&id);
                        break;
                    }
                }
            }
        });
        map.insert(id, Attached { session, forward });
        info
    }

    pub fn forget(&self, batcher: &Batcher) {
        let dropped: Vec<(String, Attached)> = lock(&self.map).drain().collect();
        for (session, attached) in dropped {
            attached.forward.abort();
            batcher.lost(&session);
        }
    }

    pub fn session(&self, session: &str) -> Result<Session, BridgeError> {
        lock(&self.map)
            .get(session)
            .map(|attached| attached.session.clone())
            .ok_or_else(|| BridgeError::not_attached(session))
    }

    pub async fn release(&self, session: &str, batcher: &Batcher) -> Result<(), BridgeError> {
        let Some(attached) = lock(&self.map).remove(session) else {
            return Ok(());
        };
        self.end(session, attached, batcher).await
    }

    pub async fn detach(&self, session: &str, batcher: &Batcher) -> Result<(), BridgeError> {
        let attached = lock(&self.map)
            .remove(session)
            .ok_or_else(|| BridgeError::not_attached(session))?;
        self.end(session, attached, batcher).await
    }

    async fn end(
        &self,
        session: &str,
        attached: Attached,
        batcher: &Batcher,
    ) -> Result<(), BridgeError> {
        match attached.session.detach().await {
            Ok(()) => {
                attached.forward.abort();
                attached.forward.await.ok();
                batcher.clear_session(session);
                Ok(())
            }
            Err(error) => {
                lock(&self.map).insert(session.to_owned(), attached);
                Err(error.into())
            }
        }
    }
}

pub fn request_fields(
    kind: &str,
    mut fields: Map<String, Value>,
) -> Result<Option<(ConversationKey, CommandFields)>, BridgeError> {
    let allowed: &[&str] = match kind {
        "get_messages" => {
            if let Some(expected) = fields.remove("expected") {
                conversation_key(expected)?;
            }
            checked_fields(fields, &[])?;
            return Ok(None);
        }
        "prompt" => &["message", "streamingBehavior"],
        "set_model" => &["provider", "modelId"],
        "set_thinking_level" => &["level"],
        "extension_ui_response" => UI_RESPONSE_FIELDS,
        "abort" | "clear_queue" | "get_state" | "get_session_stats" | "get_available_models" => &[],
        _ => return Err(refused(kind)),
    };
    conversation_fields(fields, allowed).map(Some)
}

fn conversation_fields(
    mut fields: Map<String, Value>,
    allowed: &'static [&'static str],
) -> Result<(ConversationKey, CommandFields), BridgeError> {
    let expected = conversation_key(
        fields
            .remove("expected")
            .ok_or_else(BridgeError::missing_expected)?,
    )?;
    Ok((expected, checked_fields(fields, allowed)?))
}

fn checked_fields(
    fields: Map<String, Value>,
    allowed: &'static [&'static str],
) -> Result<CommandFields, BridgeError> {
    fields
        .into_iter()
        .map(|(name, value)| {
            allowed
                .iter()
                .copied()
                .find(|field| *field == name)
                .map(|field| (field, value))
                .ok_or_else(|| {
                    BridgeError::new(
                        ErrorKind::Command,
                        format!("Command fields must not set {name}."),
                    )
                })
        })
        .collect()
}

fn conversation_key(value: Value) -> Result<ConversationKey, BridgeError> {
    let key: ConversationKey =
        serde_json::from_value(value).map_err(|_| BridgeError::missing_expected())?;
    if key.conversation_id.is_empty() || !(1..=MAX_SAFE_GENERATION).contains(&key.generation) {
        return Err(BridgeError::missing_expected());
    }
    Ok(key)
}

fn refused(kind: &str) -> BridgeError {
    BridgeError::new(
        ErrorKind::Command,
        format!("The app does not send the command {kind}, so the bridge refused it."),
    )
}
