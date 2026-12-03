use std::sync::{Mutex, MutexGuard};

use indexmap::{IndexMap, IndexSet};

const MAX_SESSIONS: usize = 10_000;

#[derive(Default)]
pub struct SessionResources {
    threads: Mutex<IndexMap<String, ThreadState>>,
    strict_limits: Mutex<IndexSet<String>>,
    label_tokens: Mutex<IndexMap<String, Option<i64>>>,
    pub(crate) anthropic_federation:
        tokio::sync::Mutex<Option<crate::api::anthropic_messages::FederationToken>>,
}

pub(crate) enum ThreadState {
    Off,
    Reply {
        prefix_count: usize,
        prefix_hash: String,
        reply_id: String,
    },
}

impl SessionResources {
    pub fn cleanup_session(&self, session_id: &str) {
        self.threads().shift_remove(session_id);
        self.strict_limits().shift_remove(session_id);
    }

    pub(crate) fn threads(&self) -> MutexGuard<'_, IndexMap<String, ThreadState>> {
        self.threads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn set_thread(&self, session_id: &str, state: ThreadState) {
        let mut threads = self.threads();
        threads.shift_remove(session_id);
        threads.insert(session_id.into(), state);
        if threads.len() > MAX_SESSIONS {
            threads.shift_remove_index(0);
        }
    }

    fn strict_limits(&self) -> MutexGuard<'_, IndexSet<String>> {
        self.strict_limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn cached_label_token(&self, key: &str) -> Option<Option<i64>> {
        self.label_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .copied()
    }

    pub(crate) fn remember_label_token(&self, key: String, token: Option<i64>) {
        let mut tokens = self
            .label_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tokens.insert(key, token);
        if tokens.len() > MAX_SESSIONS {
            tokens.shift_remove_index(0);
        }
    }

    pub(crate) fn strict_exceeded(&self, session_id: &str) -> bool {
        self.strict_limits().contains(session_id)
    }

    pub(crate) fn mark_strict_exceeded(&self, session_id: &str) {
        let mut limits = self.strict_limits();
        limits.insert(session_id.into());
        if limits.len() > MAX_SESSIONS {
            limits.shift_remove_index(0);
        }
    }
}
