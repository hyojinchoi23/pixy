use std::sync::{Mutex, MutexGuard};

use indexmap::{IndexMap, IndexSet};

const MAX_SESSIONS: usize = 10_000;

#[derive(Default)]
pub struct SessionResources {
    threads: Mutex<IndexMap<String, ThreadState>>,
    strict_limits: Mutex<IndexSet<String>>,
    label_tokens: Mutex<IndexMap<String, Option<i64>>>,
    sso_locks: Mutex<IndexMap<std::path::PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    fetches: Mutex<Vec<PooledFetch>>,
    idle_ttl_ms: std::sync::atomic::AtomicI64,
    uuid: Mutex<crate::utils::uuid::UuidV7Generator>,
    clock: Mutex<Option<std::sync::Arc<dyn Fn() -> i64 + Send + Sync>>>,
    pub(crate) codex_websockets:
        Mutex<crate::api::openai_codex_responses::websocket::WebSocketCache>,
    pub(crate) anthropic_federation:
        tokio::sync::Mutex<Option<crate::api::anthropic_messages::FederationToken>>,
}

const MAX_POOLED_FETCHES: usize = 16;

struct PooledFetch {
    config: crate::utils::http::HttpConfig,
    follow_redirects: bool,
    fetch: crate::utils::http::ReqwestFetch,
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
    pub fn fetch_for(
        &self,
        config: &crate::utils::http::HttpConfig,
        follow_redirects: bool,
    ) -> Result<crate::utils::http::ReqwestFetch, crate::types::StreamError> {
        let mut pool = self
            .fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = pool
            .iter()
            .find(|entry| entry.follow_redirects == follow_redirects && entry.config == *config)
        {
            return Ok(entry.fetch.clone());
        }
        let fetch = crate::utils::http::ReqwestFetch::build(follow_redirects, config)?;
        if pool.len() >= MAX_POOLED_FETCHES {
            pool.remove(0);
        }
        pool.push(PooledFetch {
            config: config.clone(),
            follow_redirects,
            fetch: fetch.clone(),
        });
        Ok(fetch)
    }

    pub(crate) fn sso_lock(
        &self,
        path: &std::path::Path,
    ) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.sso_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(path.to_owned())
            .or_default()
            .clone()
    }

    pub(crate) fn next_uuid_v7(&self) -> Result<String, crate::utils::uuid::UuidV7Error> {
        self.uuid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next(None)
    }

    pub fn set_clock(&self, clock: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(clock);
    }

    pub fn set_codex_websocket_idle_ttl_ms(&self, ttl: i64) {
        self.idle_ttl_ms
            .store(ttl, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn idle_ttl_ms(&self) -> i64 {
        match self.idle_ttl_ms.load(std::sync::atomic::Ordering::SeqCst) {
            0 => 5 * 60 * 1000,
            ttl => ttl,
        }
    }

    pub(crate) fn now_ms(&self) -> i64 {
        let clock = self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        clock.map_or_else(crate::utils::event_stream::now_ms, |clock| clock())
    }

    pub fn cleanup_session(&self, session_id: &str) {
        self.threads().shift_remove(session_id);
        self.strict_limits().shift_remove(session_id);
        self.websockets().close_session(session_id);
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
