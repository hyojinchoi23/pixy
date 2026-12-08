//! Messages between the host and the thread that runs the VM. Tool arguments, results, and values
//! cross as JSON strings: the VM side passes them into and out of QuickJS as strings and never
//! builds structured values itself.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::types::{CodemodeCallTarget, CodemodeDuring, CodemodeOutputItem};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmTool {
    pub name: String,
    pub js_name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub return_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmGlobal {
    pub name: String,
    pub spread: bool,
}

/// Run deterministically (`CodemodeSandboxBase::start`): UTC, a virtual clock starting at
/// `started_at` (ms since the epoch) that moves only with delivered results, randomness from
/// `seed`, no `WeakRef`, results applied in `seq` order, and `started`/`idle` messages.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmDeterministic {
    pub started_at: f64,
    pub seed: u32,
}

/// Everything a VM needs to run one script, independent of where it runs. Plain data, so it can
/// cross a thread or a remote call unchanged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmStartData {
    pub code: String,
    pub tools: Vec<VmTool>,
    pub globals: Vec<VmGlobal>,
    pub memory_limit_bytes: Option<usize>,
    /// Snapshot for `load()`: key to JSON text.
    pub store: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deterministic: Option<VmDeterministic>,
}

/// JSON-encoded `{ name?, message, stack? }` of an error thrown by the script.
pub type ScriptErrorJson = String;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum WorkerToHostMessage {
    Call {
        id: u32,
        target: CodemodeCallTarget,
        name: String,
        #[serde(default)]
        args: Option<String>,
    },
    Output {
        item: CodemodeOutputItem,
    },
    /// `writes` is a JSON array of `[key, json]` for `store()` and `[key]` for deletions. Deterministic mode: `during`
    /// is the result the VM was processing when the script finished (0: its first run) and the calls issued by then.
    Done {
        ok: bool,
        #[serde(default)]
        value: Option<String>,
        #[serde(default)]
        writes: Option<String>,
        #[serde(default)]
        error: Option<ScriptErrorJson>,
        #[serde(default)]
        during: Option<CodemodeDuring>,
    },
    /// The VM failed outside the script's control, for example an engine failure.
    Crash {
        message: String,
    },
    /// Deterministic mode, before the script runs: what the VM is, so a replay can refuse a different one.
    Started {
        fingerprint: String,
    },
    /// Deterministic mode, after the script waits again: having processed result `seq` (0: the script's first run), it
    /// has issued `issued` calls in total.
    Idle {
        seq: u64,
        issued: u64,
    },
}

/// `payload` is the JSON result when `ok`, otherwise the error message. Deterministic mode: `seq` numbers the
/// results from 1 in the order the VM applies them, and the VM's clock reads `now` while it processes this one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum HostToWorkerMessage {
    Result {
        id: u32,
        ok: bool,
        #[serde(default)]
        payload: Option<String>,
        #[serde(default)]
        seq: Option<u64>,
        #[serde(default)]
        now: Option<f64>,
        /// Deterministic mode, `ok: false`: a JSON object whose properties the script's `Error` gets.
        #[serde(default)]
        properties: Option<String>,
    },
}

impl HostToWorkerMessage {
    pub fn id(&self) -> u32 {
        match self {
            Self::Result { id, .. } => *id,
        }
    }
}
