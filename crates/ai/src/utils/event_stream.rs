use std::{
    pin::Pin,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use futures::Stream;
use serde::{Serialize, Serializer};
use tokio::sync::{mpsc, watch};

use crate::types::{AssistantMessage, AssistantMessageEvent, StreamError};

#[derive(Clone, Debug)]
pub struct SharedAssistantMessage(Arc<RwLock<AssistantMessage>>);

impl SharedAssistantMessage {
    pub fn new(message: AssistantMessage) -> Self {
        Self(Arc::new(RwLock::new(message)))
    }

    pub fn read<R>(&self, read: impl FnOnce(&AssistantMessage) -> R) -> R {
        read(
            &self
                .0
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub fn update<R>(&self, update: impl FnOnce(&mut AssistantMessage) -> R) -> R {
        update(
            &mut self
                .0
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

impl Serialize for SharedAssistantMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "role", rename_all = "lowercase")]
        enum Message<'a> {
            Assistant(&'a AssistantMessage),
        }

        self.read(|message| Message::Assistant(message).serialize(serializer))
    }
}

pub struct AssistantMessageEventStream {
    events: mpsc::UnboundedReceiver<AssistantMessageEvent>,
    result: watch::Receiver<Option<SharedAssistantMessage>>,
    idle: Arc<AtomicBool>,
    settle_cap_hits: Arc<AtomicUsize>,
}

pub struct EventSender {
    events: mpsc::UnboundedSender<AssistantMessageEvent>,
    result: watch::Sender<Option<SharedAssistantMessage>>,
    idle: Arc<AtomicBool>,
    settle_cap_hits: Arc<AtomicUsize>,
    started: Instant,
    started_at_ms: i64,
}

const MAX_SETTLE_YIELDS: usize = 16;

impl AssistantMessageEventStream {
    pub fn channel() -> (EventSender, Self) {
        let (events_tx, events) = mpsc::unbounded_channel();
        let (result_tx, result) = watch::channel(None);
        let idle = Arc::new(AtomicBool::new(true));
        let settle_cap_hits = Arc::new(AtomicUsize::new(0));
        (
            EventSender {
                events: events_tx,
                result: result_tx,
                idle: idle.clone(),
                settle_cap_hits: settle_cap_hits.clone(),
                started: Instant::now(),
                started_at_ms: now_ms(),
            },
            Self {
                events,
                result,
                idle,
                settle_cap_hits,
            },
        )
    }

    pub fn settle_cap_hits(&self) -> usize {
        self.settle_cap_hits.load(Ordering::Acquire)
    }

    pub async fn result(&self) -> Result<SharedAssistantMessage, StreamError> {
        let mut result = self.result.clone();
        let message = result
            .wait_for(Option::is_some)
            .await
            .map_err(|_| StreamError::new("Assistant event stream ended without a result"))?;
        message
            .clone()
            .ok_or_else(|| StreamError::new("Assistant event stream ended without a result"))
    }
}

impl Stream for AssistantMessageEventStream {
    type Item = AssistantMessageEvent;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = self.events.poll_recv(context);
        self.idle.store(polled.is_pending(), Ordering::Release);
        polled
    }
}

impl EventSender {
    fn time(&self, message: &SharedAssistantMessage) {
        message.update(|message| {
            if message.duration_ms.is_none() && message.timestamp >= self.started_at_ms {
                message.duration_ms =
                    Some((self.started.elapsed().as_secs_f64() * 1000.0).round() as u64);
            }
        });
    }

    pub fn push(&self, event: AssistantMessageEvent) {
        if let AssistantMessageEvent::Done { message, .. }
        | AssistantMessageEvent::Error { error: message, .. } = &event
        {
            self.time(message);
        }
        self.idle.store(false, Ordering::Release);
        let _ = self.events.send(event);
    }

    pub fn settle_cap_hits(&self) -> usize {
        self.settle_cap_hits.load(Ordering::Acquire)
    }

    pub async fn settle(&self) {
        debug_assert!(
            !tokio::runtime::Handle::try_current().is_ok_and(|handle| {
                handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::CurrentThread
            }),
            "EventSender::settle assumes the consumer runs on a current_thread runtime (ADR-044)"
        );
        for _ in 0..MAX_SETTLE_YIELDS {
            if self.idle.load(Ordering::Acquire) {
                return;
            }
            tokio::task::yield_now().await;
        }
        self.settle_cap_hits.fetch_add(1, Ordering::AcqRel);
    }

    pub fn finish(self, event: AssistantMessageEvent, message: SharedAssistantMessage) {
        self.result.send_replace(Some(message));
        self.push(event);
    }

    pub fn end(self, message: SharedAssistantMessage) {
        self.time(&message);
        self.result.send_replace(Some(message));
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}
