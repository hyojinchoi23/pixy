use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use pixy_serve_client::{ConnectionState, ConversationKey, SessionEvent};
use serde::Serialize;
use serde_json::Value;
use tokio::{
    sync::Notify,
    time::{Instant, sleep_until},
};

use super::{ConnectInfo, error::BridgeError, lock};

pub const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
pub const FLUSH_SIZE: usize = 128;
const QUEUE_SIZE: usize = 512;
const QUEUE_BYTES: usize = 3 * 1024 * 1024;
const MAX_ITEM_BYTES: usize = 5 * 1024 * 1024 + 4 * 1024;
const POLL_INTERVAL: Duration = Duration::from_secs(10);
const RECOVERY_ITEM_BYTES: usize = 4 * 1024;

#[derive(Default)]
struct JsonSize(usize);

impl std::io::Write for JsonSize {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn item_bytes(item: &BridgeItem) -> usize {
    let mut size = JsonSize::default();
    serde_json::to_writer(&mut size, item).expect("bridge items serialize to JSON");
    size.0 + 1
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum BridgeItem {
    Event {
        session: String,
        seq: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        key: Option<ConversationKey>,
        body: Value,
    },
    Gap {
        session: String,
        first_seq: u64,
    },
    Advance {
        session: String,
        first_seq: u64,
        seq: u64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        view_safe: bool,
    },
    Resync {
        session: String,
        seq: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        settled: Option<Settlement>,
    },
    ReplayPending {
        session: String,
    },
    Lost {
        session: String,
    },
    Connection {
        state: ConnectionKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        revision: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        disconnect_revision: Option<u64>,
    },
    Failure {
        error: BridgeError,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConnectionKind {
    Connected,
    Reconnecting,
    Closed,
}

impl BridgeItem {
    fn replacement_bytes(&self, bytes: usize) -> usize {
        if let Self::Event { body, .. } = self
            && matches!(
                body["type"].as_str(),
                Some("agent_settled" | "compaction_end" | "session_state_changed")
            )
            && body["messages"].is_array()
        {
            bytes
        } else {
            0
        }
    }

    fn completes_tool_result(&self, previous: &Self) -> bool {
        let (
            Self::Event {
                session,
                seq,
                key,
                body,
            },
            Self::Event {
                session: before,
                seq: previous_seq,
                key: previous_key,
                body: execution,
            },
        ) = (self, previous)
        else {
            return false;
        };
        body["type"] == "message_end"
            && body["message"]["role"] == "toolResult"
            && execution["type"] == "tool_execution_end"
            && execution["toolCallId"].is_string()
            && execution["toolCallId"] == body["message"]["toolCallId"]
            && session == before
            && key == previous_key
            && previous_seq.checked_add(2) == Some(*seq)
    }

    pub fn of_session_event(session: &str, event: SessionEvent) -> Option<Self> {
        let session = session.to_owned();
        match event {
            SessionEvent::Event(event) => {
                let key = event.key();
                let mut body = event.body;
                if let Value::Object(fields) = &mut body {
                    fields.remove("session");
                    fields.remove("seq");
                    fields.remove("key");
                }
                Some(Self::Event {
                    session,
                    seq: event.seq,
                    key,
                    body,
                })
            }
            SessionEvent::Gap { first_seq } => Some(Self::Gap { session, first_seq }),
            SessionEvent::Lost => Some(Self::Lost { session }),
            SessionEvent::Reconnected => Some(Self::ReplayPending { session }),
            SessionEvent::Disconnected => None,
        }
    }

    pub(super) fn of_connection(
        state: ConnectionState,
        revision: u64,
        disconnect_revision: Option<u64>,
    ) -> Self {
        let (state, attempt) = match state {
            ConnectionState::Connected => (ConnectionKind::Connected, None),
            ConnectionState::Reconnecting { attempt } => {
                (ConnectionKind::Reconnecting, Some(attempt))
            }
            ConnectionState::Closed => (ConnectionKind::Closed, None),
        };
        Self::Connection {
            state,
            attempt,
            revision,
            disconnect_revision,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeBatch {
    pub batch_id: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reset_cursor: bool,
    pub byte_size: usize,
    pub item_bytes: Vec<usize>,
    pub items: Vec<BridgeItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settlement {
    key: ConversationKey,
    seq: u64,
}

#[derive(Default)]
struct Dropped {
    seq: u64,
    reset: bool,
    settled: Option<Settlement>,
    settlement_seq: u64,
    closed: Option<BridgeItem>,
    lost: bool,
    replay: bool,
}

impl Dropped {
    fn remember_settlement(&mut self, session: &str, key: &ConversationKey, seq: u64) {
        if seq <= self.settlement_seq {
            return;
        }
        self.settlement_seq = seq;
        self.settled = None;
        if key.conversation_id.len() < RECOVERY_ITEM_BYTES {
            let mut marker = BridgeItem::Resync {
                session: session.to_owned(),
                seq: u64::MAX,
                settled: Some(Settlement {
                    key: key.clone(),
                    seq,
                }),
            };
            if item_bytes(&marker) <= RECOVERY_ITEM_BYTES
                && let BridgeItem::Resync { settled, .. } = &mut marker
            {
                self.settled = settled.take();
            }
        }
    }
}

#[derive(Default)]
struct Overflow {
    sessions: BTreeMap<String, Dropped>,
    ready: VecDeque<BridgeItem>,
    connection: Option<BridgeItem>,
    failure: Option<BridgeItem>,
}

impl Overflow {
    fn is_empty(&self) -> bool {
        self.ready.is_empty()
            && self.sessions.is_empty()
            && self.connection.is_none()
            && self.failure.is_none()
    }

    fn remember(&mut self, item: &BridgeItem) {
        match item {
            BridgeItem::Event {
                session,
                seq,
                key,
                body,
            } => {
                let dropped = self.sessions.entry(session.clone()).or_default();
                dropped.seq = dropped.seq.max(*seq);
                if body["type"] == "host.session_closed" {
                    dropped.closed = Some(BridgeItem::Event {
                        session: session.clone(),
                        seq: *seq,
                        key: None,
                        body: serde_json::json!({"type": "host.session_closed", "exitCode": body["exitCode"].as_i64()}),
                    });
                } else if body["type"] == "agent_settled"
                    && let Some(key) = key
                {
                    dropped.remember_settlement(session, key, *seq);
                }
            }
            BridgeItem::Advance { session, seq, .. } => {
                let dropped = self.sessions.entry(session.clone()).or_default();
                dropped.seq = dropped.seq.max(*seq);
            }
            BridgeItem::Resync {
                session,
                seq,
                settled,
            } => {
                let dropped = self.sessions.entry(session.clone()).or_default();
                dropped.seq = dropped.seq.max(*seq);
                if let Some(settled) = settled {
                    dropped.remember_settlement(session, &settled.key, settled.seq);
                }
            }
            BridgeItem::Gap { session, first_seq } => {
                let dropped = self.sessions.entry(session.clone()).or_default();
                dropped.seq = dropped.seq.max(first_seq.saturating_sub(1));
            }
            BridgeItem::ReplayPending { session } => {
                self.sessions.entry(session.clone()).or_default().replay = true
            }
            BridgeItem::Lost { session } => {
                self.sessions.entry(session.clone()).or_default().lost = true
            }
            BridgeItem::Connection { revision, .. } => {
                if !matches!(&self.connection, Some(BridgeItem::Connection { revision: current, .. }) if current > revision)
                {
                    self.connection = Some(item.clone());
                }
            }
            BridgeItem::Failure { error } => {
                self.failure = Some(if item_bytes(item) <= QUEUE_BYTES {
                    item.clone()
                } else {
                    BridgeItem::Failure {
                        error: BridgeError::new(
                            error.kind,
                            "The background error exceeded the event queue budget.",
                        ),
                    }
                });
            }
        }
    }

    fn next(&mut self) -> Option<BridgeItem> {
        if self.ready.is_empty()
            && let Some((session, dropped)) = self.sessions.pop_first()
        {
            self.ready.extend(
                [
                    dropped.closed,
                    Some(BridgeItem::Resync {
                        session: session.clone(),
                        seq: if dropped.reset { 0 } else { dropped.seq },
                        settled: dropped.settled,
                    }),
                    dropped.replay.then(|| BridgeItem::ReplayPending {
                        session: session.clone(),
                    }),
                    dropped.lost.then_some(BridgeItem::Lost { session }),
                ]
                .into_iter()
                .flatten(),
            );
        }
        self.ready
            .pop_front()
            .or_else(|| self.connection.take())
            .or_else(|| self.failure.take())
    }
}

#[derive(Default)]
struct Pending {
    open: HashSet<String>,
    followed: HashSet<String>,
    skipped: HashMap<String, (u64, u64, bool)>,
    overflow: Overflow,
    connection: Option<BridgeItem>,
    connection_info: Option<Arc<ConnectInfo>>,
    items: VecDeque<Queued>,
    bytes: usize,
    oversized: usize,
    replacement_bytes: usize,
    retained_replacement_bytes: usize,
    urgent: usize,
    deadline: Option<Instant>,
    poll_id: u64,
    batch_id: u64,
    retained_after: u64,
    reset_after: Option<u64>,
    retained: Option<Arc<BridgeBatch>>,
}

struct Queued {
    item: BridgeItem,
    bytes: usize,
}

fn urgent(item: &BridgeItem) -> bool {
    matches!(
        item,
        BridgeItem::Connection { .. } | BridgeItem::Failure { .. }
    )
}

impl Pending {
    fn ready(&self) -> bool {
        self.urgent > 0
            || self.oversized > 0
            || self.items.len() >= FLUSH_SIZE
            || !self.overflow.is_empty()
            || self
                .deadline
                .is_some_and(|deadline| deadline <= Instant::now())
    }

    fn reset(&mut self, after: u64) -> Arc<BridgeBatch> {
        if let Some(batch) = &self.retained {
            for item in &batch.items {
                self.overflow.remember(item);
            }
        }
        for queued in self.items.drain(..) {
            self.overflow.remember(&queued.item);
        }
        while let Some(item) = self.overflow.ready.pop_front() {
            self.overflow.remember(&item);
        }
        self.skipped.clear();
        self.bytes = 0;
        self.oversized = 0;
        self.replacement_bytes = self.retained_replacement_bytes;
        self.urgent = 0;
        self.overflow.connection = None;
        for session in &self.followed {
            self.overflow
                .sessions
                .entry(session.clone())
                .or_default()
                .reset = true;
        }
        self.take_batch(self.connection.clone(), Some(after))
    }

    fn take_batch(
        &mut self,
        connection: Option<BridgeItem>,
        reset_after: Option<u64>,
    ) -> Arc<BridgeBatch> {
        let mut items = Vec::new();
        let mut sizes = Vec::new();
        let mut bytes = 0;
        let mut replacement_bytes = 0;
        if let Some(connection) = connection {
            bytes = item_bytes(&connection);
            sizes.push(bytes);
            items.push(connection);
        }
        while items.len() < FLUSH_SIZE {
            let next = if let Some(queued) = self.items.front() {
                if !items.is_empty() && bytes + queued.bytes > QUEUE_BYTES {
                    break;
                }
                let queued = self.items.pop_front().unwrap();
                if queued.bytes > QUEUE_BYTES {
                    self.oversized -= 1;
                } else {
                    self.bytes -= queued.bytes;
                }
                self.urgent -= usize::from(urgent(&queued.item));
                queued
            } else {
                let Some(item) = self.overflow.next() else {
                    break;
                };
                let size = item_bytes(&item);
                if !items.is_empty() && bytes + size > QUEUE_BYTES {
                    self.overflow.ready.push_front(item);
                    break;
                }
                Queued { item, bytes: size }
            };
            let flush = urgent(&next.item) || next.bytes > QUEUE_BYTES;
            bytes += next.bytes;
            replacement_bytes += next.item.replacement_bytes(next.bytes);
            sizes.push(next.bytes);
            items.push(next.item);
            if flush {
                break;
            }
        }
        if self.items.is_empty() {
            self.deadline = None;
        }
        self.retain(bytes, sizes, items, replacement_bytes, reset_after)
    }

    fn retain(
        &mut self,
        bytes: usize,
        sizes: Vec<usize>,
        items: Vec<BridgeItem>,
        replacement_bytes: usize,
        reset_after: Option<u64>,
    ) -> Arc<BridgeBatch> {
        self.retained_after = self.batch_id;
        self.reset_after = reset_after;
        self.batch_id += 1;
        if reset_after == Some(self.batch_id) {
            self.batch_id += 1;
        }
        let batch = Arc::new(BridgeBatch {
            batch_id: self.batch_id,
            reset_cursor: reset_after.is_some(),
            byte_size: bytes,
            item_bytes: sizes,
            items,
        });
        self.replacement_bytes -= self.retained_replacement_bytes;
        self.retained_replacement_bytes = replacement_bytes;
        self.retained = Some(batch.clone());
        batch
    }
}

#[derive(Clone, Default)]
pub struct Batcher {
    pending: Arc<Mutex<Pending>>,
    ready: Arc<Notify>,
}

impl Batcher {
    pub(super) async fn next_batch(&self, after: u64) -> Option<Arc<BridgeBatch>> {
        let expires = Instant::now() + POLL_INTERVAL;
        let poll_id = {
            let mut pending = lock(&self.pending);
            pending.poll_id += 1;
            self.ready.notify_waiters();
            if after != pending.batch_id {
                if after == pending.retained_after || pending.reset_after == Some(after) {
                    return pending.retained.clone();
                }
                return Some(pending.reset(after));
            }
            pending.poll_id
        };
        loop {
            let changed = self.ready.notified();
            let deadline = {
                let mut pending = lock(&self.pending);
                if pending.poll_id != poll_id {
                    return None;
                }
                if pending.ready() {
                    return Some(pending.take_batch(None, None));
                }
                if expires <= Instant::now() {
                    return Some(pending.retain(0, Vec::new(), Vec::new(), 0, None));
                }
                pending
                    .deadline
                    .map_or(expires, |deadline| deadline.min(expires))
            };
            tokio::select! {
                () = changed => {},
                () = sleep_until(deadline) => {},
            }
        }
    }

    pub fn set_open_sessions(&self, ids: Vec<String>) {
        let mut pending = lock(&self.pending);
        let mut open = HashSet::with_capacity(ids.len());
        for id in ids {
            if !pending.open.contains(&id) {
                self.flush_advance(&id, &mut pending);
            }
            open.insert(id);
        }
        pending.open = open;
    }

    pub fn follow(&self, session: &str) {
        lock(&self.pending).followed.insert(session.to_owned());
    }

    pub fn clear_session(&self, session: &str) {
        let mut pending = lock(&self.pending);
        pending.followed.remove(session);
        pending.skipped.remove(session);
    }

    pub fn session_event(&self, session: &str, mut event: SessionEvent) {
        let mut pending = lock(&self.pending);
        if let SessionEvent::Event(event) = &mut event {
            let open = pending.open.contains(session);
            let kind = event.kind();
            let readable = screen_event(kind, &event.body);
            if !readable || (!open && !background_status(kind)) {
                match pending.skipped.get_mut(session) {
                    Some((_, last, view_safe)) if last.checked_add(1) == Some(event.seq) => {
                        *last = event.seq;
                        *view_safe &= !readable;
                    }
                    _ => {
                        self.flush_advance(session, &mut pending);
                        pending
                            .skipped
                            .insert(session.to_owned(), (event.seq, event.seq, !readable));
                    }
                }
                return;
            }
            if !open && let Value::Object(body) = &mut event.body {
                let fields: &[_] = match body.get("type").and_then(Value::as_str) {
                    Some("extension_ui_request") => {
                        &["type", "session", "seq", "key", "id", "method"]
                    }
                    Some("extension_ui_resolved") => {
                        &["type", "session", "seq", "key", "requestId"]
                    }
                    Some("agent_settled") => &["type", "session", "seq", "key", "aborted"],
                    _ => &[],
                };
                if !fields.is_empty() {
                    body.retain(|field, _| fields.contains(&field.as_str()));
                }
            }
        }
        if let Some(item) = BridgeItem::of_session_event(session, event) {
            self.flush_advance(session, &mut pending);
            if matches!(item, BridgeItem::Lost { .. }) {
                pending.followed.remove(session);
            }
            self.enqueue(item, &mut pending);
        }
    }

    pub(super) fn start_connection(&self, state: ConnectionState, info: Arc<ConnectInfo>) {
        let mut pending = lock(&self.pending);
        pending.connection_info = Some(info);
        self.publish_connection(state, &mut pending);
    }

    pub(super) fn connection(&self, state: ConnectionState, owner: Option<&Arc<ConnectInfo>>) {
        let mut pending = lock(&self.pending);
        if let Some(owner) = owner
            && !pending
                .connection_info
                .as_ref()
                .is_some_and(|info| Arc::ptr_eq(info, owner))
        {
            return;
        }
        self.publish_connection(state, &mut pending);
    }

    fn publish_connection(&self, state: ConnectionState, pending: &mut Pending) {
        let (revision, disconnected) = match &pending.connection {
            Some(BridgeItem::Connection {
                revision,
                disconnect_revision,
                ..
            }) => (revision + 1, *disconnect_revision),
            _ => (1, None),
        };
        let disconnected = if state == ConnectionState::Connected {
            disconnected
        } else {
            Some(revision)
        };
        let item = BridgeItem::of_connection(state, revision, disconnected);
        pending.connection = Some(item.clone());
        self.enqueue(item, pending);
    }

    pub(super) fn connection_snapshot(&self) -> Option<BridgeItem> {
        lock(&self.pending).connection.clone()
    }

    pub fn lost(&self, session: &str) {
        self.clear_session(session);
        self.push(BridgeItem::Lost {
            session: session.to_owned(),
        });
    }

    pub fn failure(&self, error: BridgeError) {
        self.push(BridgeItem::Failure { error });
    }

    fn flush_advance(&self, session: &str, pending: &mut Pending) {
        if let Some((first_seq, seq, view_safe)) = pending.skipped.remove(session) {
            self.enqueue(
                BridgeItem::Advance {
                    session: session.to_owned(),
                    first_seq,
                    seq,
                    view_safe,
                },
                pending,
            );
        }
    }

    fn push(&self, item: BridgeItem) {
        self.enqueue(item, &mut lock(&self.pending));
    }

    fn enqueue(&self, item: BridgeItem, pending: &mut Pending) {
        if !pending.overflow.is_empty() || pending.items.len() == QUEUE_SIZE {
            let first = pending.overflow.is_empty();
            pending.overflow.remember(&item);
            if first {
                self.ready.notify_waiters();
            }
            return;
        }
        let bytes = item_bytes(&item);
        let oversized = bytes > QUEUE_BYTES;
        let replacement_bytes = item.replacement_bytes(bytes);
        if bytes > MAX_ITEM_BYTES
            || pending.replacement_bytes + replacement_bytes > MAX_ITEM_BYTES
            || (oversized && !accepts_oversized(&item, pending))
            || (!oversized && pending.bytes + bytes > QUEUE_BYTES)
        {
            pending.overflow.remember(&item);
            self.ready.notify_waiters();
            return;
        }
        let first = pending.items.is_empty();
        let urgent = urgent(&item);
        if first {
            pending.deadline = Some(Instant::now() + FLUSH_INTERVAL);
        }
        pending.urgent += usize::from(urgent);
        pending.replacement_bytes += replacement_bytes;
        if oversized {
            pending.oversized += 1;
        } else {
            pending.bytes += bytes;
        }
        pending.items.push_back(Queued { item, bytes });
        if first || urgent || oversized || pending.items.len() == FLUSH_SIZE {
            self.ready.notify_waiters();
        }
    }
}

fn accepts_oversized(item: &BridgeItem, pending: &Pending) -> bool {
    if matches!(item, BridgeItem::Failure { .. }) {
        return false;
    }
    match pending.oversized {
        0 => true,
        1 => {
            !pending
                .retained
                .as_ref()
                .is_some_and(|batch| batch.byte_size > QUEUE_BYTES)
                && pending
                    .items
                    .iter()
                    .rev()
                    .find(|queued| queued.bytes > QUEUE_BYTES)
                    .is_some_and(|queued| item.completes_tool_result(&queued.item))
        }
        _ => false,
    }
}

const ASSISTANT_UPDATES: &[&str] = &[
    "text_delta",
    "text_end",
    "text_start",
    "thinking_delta",
    "thinking_end",
    "thinking_start",
    "toolcall_delta",
    "toolcall_end",
    "toolcall_start",
];
const UI_METHODS: &[&str] = &["ask", "confirm", "editor", "input", "select"];

macro_rules! screen_events {
    (
        $body:ident;
        open { $($open:literal => $visible:expr),* $(,)? }
        background { $($background:literal => $status:expr),* $(,)? }
    ) => {
        fn screen_event(kind: &str, $body: &Value) -> bool {
            match kind {
                $($open => $visible,)*
                $($background => $status,)*
                _ => false,
            }
        }

        fn background_status(kind: &str) -> bool {
            matches!(kind, $($background)|*)
        }

        #[cfg(test)]
        const SCREEN_EVENT_TYPES: &[&str] = &[$($open,)* $($background,)*];
    };
}

screen_events! {
    body;
    open {
        "compaction_end" => true,
        "message_end" => true,
        "message_start" => body["message"]["role"] != "toolResult",
        "message_update" => body["assistantMessageEvent"]["type"].as_str()
            .is_some_and(|kind| ASSISTANT_UPDATES.contains(&kind)),
        "queue_update" => true,
        "session_state_changed" => true,
        "thinking_level_changed" => true,
        "tool_execution_end" => true,
        "tool_execution_start" => true,
        "tool_execution_update" => true,
    }
    background {
        "agent_settled" => true,
        "agent_start" => true,
        "extension_ui_request" => body["method"].as_str().is_some_and(|method| UI_METHODS.contains(&method)),
        "extension_ui_resolved" => true,
        "host.conversation_changed" => true,
        "host.session_closed" => true,
    }
}

#[cfg(test)]
mod tests {
    use pixy_serve_client::Event;
    use serde_json::json;
    use std::{
        future::{Future, poll_fn},
        task::Poll,
    };

    use super::*;

    struct Poller<'a> {
        batcher: &'a Batcher,
        after: u64,
    }

    impl Poller<'_> {
        async fn next(&mut self) -> Arc<BridgeBatch> {
            let batch = self.batcher.next_batch(self.after).await.unwrap();
            self.after = batch.batch_id;
            batch
        }

        async fn assert_waiting(&self) {
            let mut wait = std::pin::pin!(self.batcher.next_batch(self.after));
            poll_fn(|cx| {
                assert!(wait.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
    }

    fn event(seq: u64) -> SessionEvent {
        SessionEvent::Event(Event {
            seq,
            body: json!({"type": "message_start", "session": "s1", "seq": seq, "key": {"conversationId": "c1", "generation": 1}}),
        })
    }

    #[test]
    fn reducer_fixture_matches_the_bridge_forwarding_rules() {
        let mut events = SCREEN_EVENT_TYPES.to_vec();
        events.sort_unstable();
        let fixture: Value =
            serde_json::from_str(include_str!("../../../fixtures/forwarded-events.json")).unwrap();
        assert_eq!(
            fixture,
            json!({"events": events, "assistantUpdates": ASSISTANT_UPDATES, "uiMethods": UI_METHODS})
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retains_the_same_batch_until_the_screen_advances() {
        let batcher = Batcher::default();
        for (seq, kind) in [(1, "agent_start"), (2, "agent_settled")] {
            batcher.session_event(
                "s1",
                SessionEvent::Event(Event {
                    seq,
                    body: json!({"type": kind, "key": {"conversationId": "c1", "generation": 1}}),
                }),
            );
        }
        batcher.connection(ConnectionState::Reconnecting { attempt: 2 }, None);
        let lost_reply = batcher.next_batch(0).await.unwrap();
        batcher.connection(ConnectionState::Connected, None);
        let retried = batcher.next_batch(0).await.unwrap();
        assert!(Arc::ptr_eq(&lost_reply, &retried));
        assert_eq!(
            serde_json::to_value(retried.as_ref()).unwrap(),
            json!({
                "batchId": 1,
                "byteSize": 325,
                "itemBytes": [115, 117, 93],
                "items": [
                    {"kind": "event", "session": "s1", "seq": 1, "key": {"conversationId": "c1", "generation": 1}, "body": {"type": "agent_start"}},
                    {"kind": "event", "session": "s1", "seq": 2, "key": {"conversationId": "c1", "generation": 1}, "body": {"type": "agent_settled"}},
                    {"kind": "connection", "state": "reconnecting", "attempt": 2, "revision": 1, "disconnectRevision": 1},
                ],
            })
        );
        let connected = batcher.next_batch(1).await.unwrap();
        assert_eq!(connected.batch_id, 2);
        assert!(matches!(
            connected.items.as_slice(),
            [BridgeItem::Connection {
                state: ConnectionKind::Connected,
                ..
            }]
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_poll_supersedes_an_older_waiter() {
        let batcher = Batcher::default();
        let mut first = std::pin::pin!(batcher.next_batch(0));
        let mut second = std::pin::pin!(batcher.next_batch(0));
        for request in [&mut first, &mut second] {
            poll_fn(|cx| {
                assert!(request.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        poll_fn(|cx| {
            assert!(matches!(first.as_mut().poll(cx), Poll::Ready(None)));
            Poll::Ready(())
        })
        .await;
        batcher.lost("s1");
        assert_eq!(
            second.await.unwrap().items,
            vec![BridgeItem::Lost {
                session: "s1".into()
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn open_turn_delivers_three_capped_tool_results_without_recovery() {
        let batcher = Batcher::default();
        batcher.set_open_sessions(vec!["s1".into()]);
        let results: Vec<_> = (0..3)
            .map(|id| {
                json!({
                    "role": "toolResult", "toolCallId": id.to_string(), "toolName": "read",
                    "content": [{"type": "text", "text": "\u{0001}".repeat(50 * 1024)}],
                    "isError": false
                })
            })
            .collect();
        let assistant = json!({"role": "assistant", "content": [], "stopReason": "toolUse"});
        let mut bodies = vec![
            json!({"type": "agent_start"}),
            json!({"type": "turn_start"}),
            json!({"type": "message_start", "message": assistant}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "start"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "toolcall_start"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "done", "message": assistant}}),
            json!({"type": "message_end", "message": assistant}),
        ];
        for result in &results {
            bodies.extend([
                json!({"type": "tool_execution_start", "toolName": "read", "args": {}}),
                json!({"type": "tool_execution_update", "partialResult": {"content": []}}),
                json!({"type": "tool_execution_end", "result": {"content": result["content"]}}),
                json!({"type": "message_start", "message": result}),
                json!({"type": "message_end", "message": result}),
            ]);
        }
        bodies.extend([
            json!({"type": "turn_end", "message": assistant, "toolResults": results}),
            json!({"type": "agent_end", "messages": results}),
            json!({"type": "agent_settled"}),
        ]);
        for (index, body) in bodies.into_iter().enumerate() {
            batcher.session_event(
                "s1",
                SessionEvent::Event(Event {
                    seq: index as u64 + 1,
                    body,
                }),
            );
        }
        let batch = batcher.next_batch(0).await.unwrap();
        let kinds: Vec<_> = batch
            .items
            .iter()
            .map(|item| match item {
                BridgeItem::Advance { .. } => "advance",
                BridgeItem::Event { body, .. } => body["type"].as_str().unwrap(),
                _ => panic!("unexpected item {item:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "agent_start",
                "advance",
                "message_start",
                "advance",
                "message_update",
                "advance",
                "message_end",
                "tool_execution_start",
                "tool_execution_update",
                "tool_execution_end",
                "advance",
                "message_end",
                "tool_execution_start",
                "tool_execution_update",
                "tool_execution_end",
                "advance",
                "message_end",
                "tool_execution_start",
                "tool_execution_update",
                "tool_execution_end",
                "advance",
                "message_end",
                "advance",
                "agent_settled",
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_poll_returns_an_empty_batch_within_ten_seconds() {
        let batcher = Batcher::default();
        let start = Instant::now();
        let batch = tokio::time::timeout(Duration::from_secs(11), batcher.next_batch(0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        assert!(batch.items.is_empty());
        assert_eq!(batch.batch_id, 1);
        assert!(Arc::ptr_eq(&batch, &batcher.next_batch(0).await.unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_resent_invoke_can_retry_the_previous_cursor_after_an_acknowledgment() {
        let batcher = Batcher::default();
        batcher.connection(ConnectionState::Connected, None);
        let first = batcher.next_batch(0).await.unwrap();
        let mut acknowledgment = std::pin::pin!(batcher.next_batch(first.batch_id));
        poll_fn(|cx| {
            assert!(acknowledgment.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;

        assert!(Arc::ptr_eq(&first, &batcher.next_batch(0).await.unwrap()));
        assert!(acknowledgment.await.is_none());
        batcher.lost("s1");
        let next = batcher.next_batch(first.batch_id).await.unwrap();
        assert!(matches!(next.items.as_slice(), [BridgeItem::Lost { .. }]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_reset_is_replayed_for_a_screen_cursor_one_ahead() {
        let batcher = Batcher::default();
        batcher.follow("open");
        batcher.connection(ConnectionState::Connected, None);
        let first = batcher.next_batch(0).await.unwrap();
        let exchange: Value =
            serde_json::from_str(include_str!("../../../fixtures/ahead-cursor.json")).unwrap();
        let after = exchange["after"].as_u64().unwrap();
        assert_eq!(after, first.batch_id + 1);
        let reset = batcher.next_batch(after).await.unwrap();
        assert_eq!(serde_json::to_value(&reset).unwrap(), exchange["reply"]);
        assert!(Arc::ptr_eq(
            &reset,
            &batcher.next_batch(after).await.unwrap()
        ));
        assert!(Arc::ptr_eq(
            &reset,
            &batcher.next_batch(first.batch_id).await.unwrap()
        ));
        let next = batcher.next_batch(reset.batch_id).await.unwrap();
        assert!(next.items.is_empty());
        assert_eq!(next.batch_id, reset.batch_id + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_cursor_gets_current_connection_and_resyncs_instead_of_replayed_content() {
        let batcher = Batcher::default();
        batcher.follow("s1");
        batcher.follow("s2");
        batcher.set_open_sessions(vec!["s1".into()]);
        batcher.connection(ConnectionState::Connected, None);
        let first = batcher.next_batch(0).await.unwrap();
        batcher.session_event(
            "s1",
            SessionEvent::Event(Event {
                seq: 1,
                body: json!({"type": "message_start"}),
            }),
        );
        let second = batcher.next_batch(first.batch_id).await.unwrap();
        batcher.connection(ConnectionState::Reconnecting { attempt: 2 }, None);
        for invalid in [0, second.batch_id + 10] {
            let reset = batcher.next_batch(invalid).await.unwrap();
            assert!(reset.batch_id > second.batch_id);
            assert!(Arc::ptr_eq(
                &reset,
                &batcher.next_batch(invalid).await.unwrap()
            ));
            assert_eq!(
                serde_json::to_value(&reset.items).unwrap(),
                json!([
                    {"kind": "connection", "state": "reconnecting", "attempt": 2, "revision": 2, "disconnectRevision": 2},
                    {"kind": "resync", "session": "s1", "seq": 0},
                    {"kind": "resync", "session": "s2", "seq": 0},
                ])
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn flushes_after_the_interval() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        let start = Instant::now();
        for seq in 1..=3 {
            batcher.session_event("s1", event(seq));
        }
        let batch = batches.next().await;
        assert_eq!(start.elapsed(), Duration::from_millis(16));
        assert_eq!(batch.items.len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn flushes_at_once_when_full() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        let start = Instant::now();
        for seq in 1..=127 {
            batcher.session_event("s1", event(seq));
        }
        batches.assert_waiting().await;
        for seq in 128..=130 {
            batcher.session_event("s1", event(seq));
        }
        assert_eq!(batches.next().await.items.len(), 128);
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(batches.next().await.items.len(), 2);
        assert_eq!(start.elapsed(), Duration::from_millis(16));
    }

    #[tokio::test(start_paused = true)]
    async fn flushes_connection_items_at_once_in_order() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        let start = Instant::now();
        batcher.session_event("s1", event(1));
        batcher.connection(ConnectionState::Reconnecting { attempt: 2 }, None);
        let batch = batches.next().await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(
            serde_json::to_value(&batch.items).unwrap(),
            json!([
                {"kind": "event", "session": "s1", "seq": 1, "key": {"conversationId": "c1", "generation": 1}, "body": {"type": "message_start"}},
                {"kind": "connection", "state": "reconnecting", "attempt": 2, "revision": 1, "disconnectRevision": 1},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn exact_size_flush_leaves_no_pending_work() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        for seq in 1..=128 {
            batcher.session_event("s1", event(seq));
        }
        assert_eq!(batches.next().await.items.len(), 128);
        batcher.connection(ConnectionState::Connected, None);
        assert_eq!(batches.next().await.items.len(), 1);
        let pending = lock(&batcher.pending);
        assert!(pending.items.is_empty());
        assert!(pending.overflow.is_empty());
        assert!(pending.deadline.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn flushes_a_failure_at_once_behind_the_items_before_it() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        let start = Instant::now();
        batcher.lost("s2");
        batcher.failure(BridgeError::new(
            crate::bridge::ErrorKind::Timeout,
            "Pixy serve did not answer in time.",
        ));
        let batch = batches.next().await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(
            serde_json::to_value(&batch.items).unwrap(),
            json!([
                {"kind": "lost", "session": "s2"},
                {"kind": "failure", "error": {"kind": "timeout", "message": "Pixy serve did not answer in time."}},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn maps_replay_boundaries_gaps_and_lost_sessions() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        batcher.session_event("s1", SessionEvent::Disconnected);
        batcher.session_event("s1", SessionEvent::Reconnected);
        batcher.session_event("s1", SessionEvent::Gap { first_seq: 7 });
        batcher.session_event("s1", event(7));
        batcher.session_event("s1", SessionEvent::Lost);
        let batch = batches.next().await;
        assert_eq!(
            serde_json::to_value(&batch.items).unwrap(),
            json!([
                {"kind": "replayPending", "session": "s1"},
                {"kind": "gap", "session": "s1", "firstSeq": 7},
                {"kind": "event", "session": "s1", "seq": 7, "key": {"conversationId": "c1", "generation": 1}, "body": {"type": "message_start"}},
                {"kind": "lost", "session": "s1"},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn filters_background_payloads_and_preserves_sequences() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.session_event("s1", SessionEvent::Event(Event {
            seq: 1,
            body: json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "hidden"}}),
        }));
        batcher.session_event("s1", SessionEvent::Event(Event {
            seq: 2,
            body: json!({"type": "tool_execution_update", "partialResult": {"content": ["hidden"]}}),
        }));
        batcher.session_event("s1", event(3));
        batcher.session_event(
            "s1",
            SessionEvent::Event(Event {
                seq: 4,
                body: json!({"type": "agent_settled", "aborted": false, "messages": ["hidden"]}),
            }),
        );
        assert_eq!(
            serde_json::to_value(&batches.next().await.items).unwrap(),
            json!([
                {"kind": "advance", "session": "s1", "firstSeq": 1, "seq": 3},
                {"kind": "event", "session": "s1", "seq": 4, "body": {"type": "agent_settled", "aborted": false}},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn opening_keeps_full_events_for_only_the_open_session() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        for session in ["s1", "s2"] {
            batcher.session_event(session, SessionEvent::Event(Event {
                seq: 1,
                body: json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "visible"}}),
            }));
        }
        batcher.session_event("s2", SessionEvent::Event(Event {
            seq: 2,
            body: json!({"type": "agent_start", "key": {"conversationId": "c1", "generation": 1}}),
        }));
        assert_eq!(
            serde_json::to_value(&batches.next().await.items).unwrap(),
            json!([
                {"kind": "event", "session": "s1", "seq": 1, "body": {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "visible"}}},
                {"kind": "advance", "session": "s2", "firstSeq": 1, "seq": 1},
                {"kind": "event", "session": "s2", "seq": 2, "key": {"conversationId": "c1", "generation": 1}, "body": {"type": "agent_start"}},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_the_batch_queue_and_reports_the_latest_discarded_sequence() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        for seq in 1..=1024 {
            batcher.session_event("s1", event(seq));
        }
        batcher.connection(ConnectionState::Reconnecting { attempt: 1 }, None);
        let mut delivered = Vec::new();
        loop {
            delivered.extend(batches.next().await.items.iter().cloned());
            if matches!(delivered.last(), Some(BridgeItem::Connection { .. })) {
                break;
            }
        }
        let recovery = json!({"kind": "resync", "session": "s1", "seq": 1024});
        assert!(
            delivered
                .iter()
                .any(|item| serde_json::to_value(item).unwrap() == recovery)
        );
        assert!(
            delivered
                .iter()
                .filter(|item| matches!(item, BridgeItem::Event { .. }))
                .count()
                <= 512
        );
    }

    #[tokio::test(start_paused = true)]
    async fn drops_background_question_bodies_but_keeps_the_fields_that_count() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        for (i, method) in [
            "editor",
            "setWidget",
            "set_editor_text",
            "notify",
            "setStatus",
            "setTitle",
            "confirm",
            "input",
            "select",
            "ask",
        ]
        .into_iter()
        .enumerate()
        {
            let seq = i as u64 + 1;
            batcher.session_event(
                "s1",
                SessionEvent::Event(Event {
                    seq,
                    body: json!({"type": "extension_ui_request", "id": "q", "method": method,
                    "prefill": "private", "widgetLines": ["private"], "text": "private",
                    "title": "private", "message": "private", "options": ["private"], "questions": ["private"]}),
                }),
            );
        }
        let batch = batches.next().await;
        assert_eq!(
            serde_json::to_value(&batch.items).unwrap(),
            json!([
                {"kind": "event", "session": "s1", "seq": 1, "body": {"type": "extension_ui_request", "id": "q", "method": "editor"}},
                {"kind": "advance", "session": "s1", "firstSeq": 2, "seq": 6, "viewSafe": true},
                {"kind": "event", "session": "s1", "seq": 7, "body": {"type": "extension_ui_request", "id": "q", "method": "confirm"}},
                {"kind": "event", "session": "s1", "seq": 8, "body": {"type": "extension_ui_request", "id": "q", "method": "input"}},
                {"kind": "event", "session": "s1", "seq": 9, "body": {"type": "extension_ui_request", "id": "q", "method": "select"}},
                {"kind": "event", "session": "s1", "seq": 10, "body": {"type": "extension_ui_request", "id": "q", "method": "ask"}},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn passes_an_open_session_ask_with_its_questions() {
        let batcher = Batcher::default();
        batcher.set_open_sessions(vec!["s1".into()]);
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        let body = json!({"type": "extension_ui_request", "id": "q", "method": "ask",
            "questions": [{"question": "Push now?", "options": [{"label": "Push"}]}]});
        batcher.session_event(
            "s1",
            SessionEvent::Event(Event {
                seq: 1,
                body: body.clone(),
            }),
        );
        let batch = batches.next().await;
        assert_eq!(
            serde_json::to_value(&batch.items).unwrap(),
            json!([{"kind": "event", "session": "s1", "seq": 1, "body": body}])
        );
    }

    fn large_event(seq: u64) -> SessionEvent {
        SessionEvent::Event(Event {
            seq,
            body: json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "한".repeat(QUEUE_BYTES / 6 + 1)}}),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn one_image_result_crosses_twice_without_resync_or_a_third_oversized_copy() {
        let batcher = Batcher::default();
        batcher.set_open_sessions(vec!["s1".into()]);
        let content = json!([{
            "type": "image", "mimeType": "image/png", "data": "A".repeat(4_718_592)
        }]);
        let result = json!({"role": "toolResult", "toolCallId": "read-1", "content": content});
        for (seq, body) in [
            (1, json!({"type": "agent_start"})),
            (
                2,
                json!({"type": "tool_execution_start", "toolCallId": "read-1"}),
            ),
            (
                3,
                json!({"type": "tool_execution_end", "toolCallId": "read-1", "result": {"content": content}}),
            ),
            (4, json!({"type": "message_start", "message": result})),
            (5, json!({"type": "message_end", "message": result})),
            (6, json!({"type": "agent_settled"})),
        ] {
            batcher.session_event("s1", SessionEvent::Event(Event { seq, body }));
        }
        {
            let pending = lock(&batcher.pending);
            assert_eq!(
                pending
                    .items
                    .iter()
                    .filter(|item| item.bytes > QUEUE_BYTES)
                    .count(),
                2
            );
            assert!(pending.retained.is_none());
        }
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        let before = batches.next().await;
        assert!(matches!(
            before.items.as_slice(),
            [
                BridgeItem::Event { seq: 1, .. },
                BridgeItem::Event { seq: 2, .. },
            ]
        ));
        let output = batches.next().await;
        assert!(
            matches!(output.items.as_slice(), [BridgeItem::Event { seq: 3, body, .. }]
            if body["result"]["content"] == content)
        );
        assert!(output.byte_size > QUEUE_BYTES);
        {
            let pending = lock(&batcher.pending);
            assert_eq!(
                pending
                    .items
                    .iter()
                    .filter(|item| item.bytes > QUEUE_BYTES)
                    .count(),
                1
            );
            assert!(pending.overflow.is_empty());
        }
        assert!(matches!(
            batches.next().await.items.as_slice(),
            [BridgeItem::Advance {
                first_seq: 4,
                seq: 4,
                view_safe: true,
                ..
            },]
        ));
        let message = batches.next().await;
        assert!(
            matches!(message.items.as_slice(), [BridgeItem::Event { seq: 5, body, .. }]
            if body["message"] == result)
        );
        assert!(message.byte_size > QUEUE_BYTES);
        let end = batches.next().await;
        assert!(matches!(
            end.items.as_slice(),
            [BridgeItem::Event { seq: 6, .. }]
        ));
        assert!(lock(&batcher.pending).items.is_empty());
        assert!(lock(&batcher.pending).overflow.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn opening_a_busy_session_flushes_its_advance_at_the_snapshot_boundary() {
        let batcher = Batcher::default();
        batcher.session_event("s1", event(1));
        batcher.set_open_sessions(vec!["s1".into()]);
        batcher.session_event(
            "s1",
            SessionEvent::Event(Event {
                seq: 2,
                body: json!({"type": "turn_start"}),
            }),
        );
        batcher.session_event("s1", event(3));
        let batch = batcher.next_batch(0).await.unwrap();
        assert!(matches!(
            batch.items.as_slice(),
            [
                BridgeItem::Advance {
                    first_seq: 1,
                    seq: 1,
                    view_safe: false,
                    ..
                },
                BridgeItem::Advance {
                    first_seq: 2,
                    seq: 2,
                    view_safe: true,
                    ..
                },
                BridgeItem::Event { seq: 3, .. },
            ]
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn replacement_histories_resync_above_the_item_and_shared_retention_caps() {
        for kind in ["agent_settled", "compaction_end", "session_state_changed"] {
            let batcher = Batcher::default();
            batcher.set_open_sessions(vec!["s1".into()]);
            let history = |seq, len| {
                SessionEvent::Event(Event {
                    seq,
                    body: json!({"type": kind, "messages": [{"role": "user", "content": "a".repeat(len)}]}),
                })
            };
            let mut batches = Poller {
                batcher: &batcher,
                after: 0,
            };
            batcher.session_event("s1", history(1, 7 * 1024 * 1024));
            assert!(matches!(
                batches.next().await.items.as_slice(),
                [BridgeItem::Resync { seq: 1, .. }]
            ));
            batcher.session_event("s1", history(2, 11 * 256 * 1024));
            let retained = batches.next().await;
            assert!(matches!(
                retained.items.as_slice(),
                [BridgeItem::Event { seq: 2, .. }]
            ));
            batcher.session_event("s1", history(3, 11 * 256 * 1024));
            assert!(lock(&batcher.pending).items.is_empty());
            assert!(matches!(
                batches.next().await.items.as_slice(),
                [BridgeItem::Resync { seq: 3, .. }]
            ));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_queue_bytes_and_resyncs_even_with_only_two_events() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        for seq in 1..=2 {
            batcher.session_event("s1", large_event(seq));
        }

        let mut delivered = Vec::new();
        while !delivered
            .iter()
            .any(|item| matches!(item, BridgeItem::Resync { seq: 2, .. }))
        {
            delivered.extend(batches.next().await.items.iter().cloned());
            assert!(
                !delivered
                    .iter()
                    .any(|item| matches!(item, BridgeItem::Event { seq: 2, .. }))
            );
        }
        assert!(matches!(
            delivered.first(),
            Some(BridgeItem::Event { seq: 1, .. })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn sends_a_five_mib_image_alone_and_bounds_regular_items_behind_it() {
        let batcher = Batcher::default();
        batcher.set_open_sessions(vec!["s1".into()]);
        let mut poll = std::pin::pin!(batcher.next_batch(0));
        poll_fn(|cx| {
            assert!(poll.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        batcher.session_event("s1", SessionEvent::Event(Event {
            seq: 1,
            body: json!({"type": "tool_execution_end", "result": {
                "content": [{"type": "image", "mimeType": "image/png", "data": "A".repeat(5 * 1024 * 1024)}]
            }}),
        }));
        batcher.session_event("s1", large_event(2));
        batcher.session_event("s1", event(3));
        batcher.session_event("s1", large_event(4));
        let start = Instant::now();
        let image = poll.await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(matches!(
            image.items.as_slice(),
            [BridgeItem::Event { seq: 1, .. }]
        ));
        assert!(image.byte_size > 5 * 1024 * 1024);
        assert_eq!(
            image.item_bytes,
            [serde_json::to_vec(&image.items[0]).unwrap().len() + 1]
        );

        let next = batcher.next_batch(image.batch_id).await.unwrap();
        assert!(matches!(
            next.items.as_slice(),
            [
                BridgeItem::Event { seq: 2, .. },
                BridgeItem::Event { seq: 3, .. },
                BridgeItem::Resync { seq: 4, .. },
            ]
        ));
        assert!(next.byte_size <= QUEUE_BYTES);
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_the_pending_queue_while_the_returned_batch_waits_for_acknowledgment() {
        let batcher = Batcher::default();
        batcher.set_open_sessions(vec!["s1".into()]);
        batcher.session_event("s1", large_event(1));
        let first = batcher.next_batch(0).await.unwrap();
        assert_eq!(first.batch_id, 1);
        for seq in 2..=3 {
            batcher.session_event("s1", large_event(seq));
        }
        assert!(Arc::ptr_eq(&first, &batcher.next_batch(0).await.unwrap()));
        let second = batcher.next_batch(1).await.unwrap();
        assert_eq!(second.batch_id, 2);
        assert!(matches!(
            second.items.as_slice(),
            [
                BridgeItem::Event { seq: 2, .. },
                BridgeItem::Resync { session, seq: 3, settled: None },
            ] if session == "s1"
        ));
        assert!(second.byte_size <= QUEUE_BYTES);
    }

    #[tokio::test(start_paused = true)]
    async fn preserves_one_recovery_marker_per_session_and_keeps_close_and_lost_items() {
        let batcher = Batcher::default();
        batcher.set_open_sessions(vec!["a".into()]);
        for seq in 1..=QUEUE_SIZE as u64 {
            batcher.session_event("a", event(seq));
        }
        batcher.session_event("a", event(513));
        batcher.session_event("b", SessionEvent::Gap { first_seq: 7 });
        let ended = BridgeItem::Event {
            session: "b".into(),
            seq: 8,
            key: None,
            body: json!({"type": "host.session_closed", "exitCode": 0}),
        };
        batcher.push(ended.clone());
        batcher.lost("c");
        batcher.connection(ConnectionState::Closed, None);

        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        for _ in 0..4 {
            assert_eq!(batches.next().await.items.len(), FLUSH_SIZE);
        }
        let recovery = batches.next().await;
        assert_eq!(
            recovery.items,
            vec![
                BridgeItem::Resync {
                    session: "a".into(),
                    seq: 513,
                    settled: None
                },
                ended,
                BridgeItem::Resync {
                    session: "b".into(),
                    seq: 8,
                    settled: None
                },
                BridgeItem::Resync {
                    session: "c".into(),
                    seq: 0,
                    settled: None
                },
                BridgeItem::Lost {
                    session: "c".into()
                },
                BridgeItem::of_connection(ConnectionState::Closed, 1, Some(1)),
            ]
        );
        batcher.session_event("a", event(514));
        assert!(matches!(
            batches.next().await.items.as_slice(),
            [BridgeItem::Event { seq: 514, .. }]
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn advances_across_all_unused_background_lifecycle_events() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        for (i, kind) in [
            "turn_start",
            "turn_end",
            "agent_end",
            "session_state_changed",
            "agent_start",
        ]
        .into_iter()
        .enumerate()
        {
            batcher.session_event(
                "s1",
                SessionEvent::Event(Event {
                    seq: i as u64 + 1,
                    body: json!({"type": kind}),
                }),
            );
        }
        assert_eq!(
            serde_json::to_value(&batches.next().await.items).unwrap(),
            json!([
                {"kind": "advance", "session": "s1", "firstSeq": 1, "seq": 4},
                {"kind": "event", "session": "s1", "seq": 5, "body": {"type": "agent_start"}},
            ])
        );
    }

    #[test]
    fn remembers_only_the_latest_settlement_identity_when_the_queue_overflows() {
        let mut overflow = Overflow::default();
        for (seq, generation) in [(513, 1), (514, 2), (512, 1)] {
            let item = BridgeItem::of_session_event(
                "s1",
                SessionEvent::Event(Event {
                    seq,
                    body: json!({
                        "type": "agent_settled", "messages": ["discarded"],
                        "key": {"conversationId": "c1", "generation": generation}
                    }),
                }),
            )
            .unwrap();
            overflow.remember(&item);
        }
        overflow.remember(&BridgeItem::Advance {
            session: "s1".into(),
            first_seq: 515,
            seq: 516,
            view_safe: false,
        });
        assert_eq!(
            serde_json::to_value(std::iter::from_fn(|| overflow.next()).collect::<Vec<_>>())
                .unwrap(),
            json!([{
                "kind": "resync", "session": "s1", "seq": 516,
                "settled": {"key": {"conversationId": "c1", "generation": 2}, "seq": 514}
            }])
        );
    }

    #[test]
    fn drops_an_oversized_key_without_allowing_an_older_settlement_to_replace_it() {
        for key_bytes in [3_000, 512 * 1024] {
            let mut overflow = Overflow::default();
            for (seq, conversation_id) in [(3, "\\".repeat(key_bytes)), (2, "older".into())] {
                overflow.remember(&BridgeItem::Event {
                    session: "s1".into(),
                    seq,
                    key: Some(ConversationKey {
                        conversation_id,
                        generation: 1,
                    }),
                    body: json!({"type": "agent_settled"}),
                });
            }
            let items = std::iter::from_fn(|| overflow.next()).collect::<Vec<_>>();
            assert_eq!(items.len(), 1);
            assert!(item_bytes(&items[0]) < 4096);
            assert_eq!(
                serde_json::to_value(&items[0]).unwrap(),
                json!({"kind": "resync", "session": "s1", "seq": 3})
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn connection_overflow_preserves_the_disconnect_before_the_latest_connected_state() {
        let batcher = Batcher::default();
        let mut batches = Poller {
            batcher: &batcher,
            after: 0,
        };
        batcher.set_open_sessions(vec!["s1".into()]);
        for seq in 1..=QUEUE_SIZE as u64 {
            batcher.session_event("s1", event(seq));
        }
        batcher.connection(ConnectionState::Reconnecting { attempt: 1 }, None);
        batcher.connection(ConnectionState::Connected, None);
        loop {
            let batch = batches.next().await;
            if let Some(item) = batch
                .items
                .iter()
                .find(|item| matches!(item, BridgeItem::Connection { .. }))
            {
                assert_eq!(
                    serde_json::to_value(item).unwrap(),
                    json!({
                        "kind": "connection", "state": "connected", "revision": 2, "disconnectRevision": 1,
                    })
                );
                return;
            }
        }
    }

    #[test]
    fn forwards_conversation_changes_with_both_keys_in_the_body() {
        let previous = json!({"conversationId": "c1", "generation": 1});
        let current = json!({"conversationId": "c2", "generation": 2});
        let body = json!({
            "type": "host.conversation_changed", "previous": previous, "current": current,
            "sessionFile": "/work/new.jsonl", "reason": "switch_session",
        });
        let mut wire = body.clone();
        wire["session"] = json!("s1");
        wire["seq"] = json!(8);
        let event = SessionEvent::Event(Event { seq: 8, body: wire });
        let item = BridgeItem::of_session_event("s1", event).unwrap();
        assert_eq!(
            serde_json::to_value(item).unwrap(),
            json!({"kind": "event", "session": "s1", "seq": 8, "body": body})
        );
    }
}
