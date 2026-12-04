//! Bash command execution with streaming support and cancellation.
//!
//! One implementation shared by `AgentSession::execute_bash` for interactive and RPC modes and by modes that
//! need bash execution directly.

use std::{path::Path, sync::Arc};

use pixy_identity::TEMP_BASH_PREFIX;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    session_environment::SessionEnvironment,
    tools::{
        bash::{BashExecError, BashOperations, DataGate, ExecOptions, PENDING_OUTPUT_LIMIT_BYTES},
        output_accumulator::Utf8StreamDecoder,
        truncate::{DEFAULT_MAX_BYTES, TruncationOptions, truncate_tail},
    },
};
use crate::utils::{
    ansi::{split_incomplete_ansi_suffix, strip_ansi},
    output_files::{
        OutputFileResult, OutputFileStream, OutputFileSystem, StdOutputFileSystem,
        create_output_file_stream,
    },
    platform::{HostPlatform, temp_dir},
    shell::sanitize_binary_output,
};

pub type ChunkCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Default)]
pub struct BashExecutorOptions {
    /// Callback for streaming output chunks (already sanitized).
    pub on_chunk: Option<ChunkCallback>,
    pub signal: Option<CancellationToken>,
    /// Where full output files are created. Default: the real file system.
    pub output_file_system: Option<Arc<dyn OutputFileSystem>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BashResult {
    /// Combined stdout + stderr output (sanitized, possibly truncated).
    pub output: String,
    /// Process exit code (`None` if killed or cancelled).
    pub exit_code: Option<i32>,
    /// Whether the command was cancelled via signal.
    pub cancelled: bool,
    /// Whether the output was truncated.
    pub truncated: bool,
    /// Path to the temp file with the full output, when the output exceeded the truncation threshold and the file
    /// could be saved.
    pub full_output_path: Option<String>,
    /// Why the full output could not be saved to a temp file, when the output exceeded the truncation threshold.
    pub full_output_error: Option<String>,
}

struct Collector<'a> {
    file_system: &'a dyn OutputFileSystem,
    temp_dir: std::path::PathBuf,
    on_chunk: Option<ChunkCallback>,
    output_chunks: Vec<String>,
    output_bytes: usize,
    discarded_output: bool,
    max_output_bytes: usize,
    temp_file: Option<OutputFileStream<'a>>,
    total_bytes: usize,
    decoder: Utf8StreamDecoder,
    pending_ansi: String,
}

impl<'a> Collector<'a> {
    fn ensure_temp_file(&mut self) {
        if self.temp_file.is_some() {
            return;
        }
        let mut file =
            create_output_file_stream(self.file_system, &self.temp_dir, TEMP_BASH_PREFIX, ".log");
        for chunk in &self.output_chunks {
            file.write(chunk.as_bytes());
        }
        self.temp_file = Some(file);
    }

    fn append_text(&mut self, raw_text: &str) {
        let text = sanitize_binary_output(&strip_ansi(raw_text)).replace('\r', "");
        if text.is_empty() {
            return;
        }

        if self.total_bytes > DEFAULT_MAX_BYTES {
            self.ensure_temp_file();
        }
        if let Some(file) = self.temp_file.as_mut() {
            file.write(text.as_bytes());
        }

        self.output_bytes += text.encode_utf16().count();
        self.output_chunks.push(text.clone());
        while self.output_bytes > self.max_output_bytes && self.output_chunks.len() > 1 {
            let removed = self.output_chunks.remove(0);
            self.output_bytes -= removed.encode_utf16().count();
            self.discarded_output = true;
        }

        if let Some(on_chunk) = &self.on_chunk {
            on_chunk(&text);
        }
    }

    fn on_data(&mut self, data: &[u8]) {
        self.total_bytes += data.len();
        let decoded = self.decoder.decode(data, true);
        let split = split_incomplete_ansi_suffix(&format!(
            "{}{decoded}",
            std::mem::take(&mut self.pending_ansi)
        ));
        self.pending_ansi = split.pending;
        self.append_text(&split.complete);
    }

    fn flush_output(&mut self) {
        let rest = format!(
            "{}{}",
            std::mem::take(&mut self.pending_ansi),
            self.decoder.decode(&[], false)
        );
        self.append_text(&rest);
    }
}

/// Execute a bash command using custom `BashOperations`. Used for remote execution (SSH, containers, etc.).
pub async fn execute_bash_with_operations(
    environment: &SessionEnvironment,
    command: &str,
    cwd: &Path,
    operations: &dyn BashOperations,
    options: BashExecutorOptions,
) -> Result<BashResult, BashExecError> {
    let default_file_system = StdOutputFileSystem;
    let file_system: &dyn OutputFileSystem = match &options.output_file_system {
        Some(file_system) => &**file_system,
        None => &default_file_system,
    };
    let mut collector = Collector {
        file_system,
        temp_dir: temp_dir(HostPlatform::current(), environment),
        on_chunk: options.on_chunk.clone(),
        output_chunks: Vec::new(),
        output_bytes: 0,
        discarded_output: false,
        max_output_bytes: DEFAULT_MAX_BYTES * 2,
        temp_file: None,
        total_bytes: 0,
        decoder: Utf8StreamDecoder::default(),
        pending_ansi: String::new(),
    };

    let (sender, mut receiver) = mpsc::unbounded_channel::<Vec<u8>>();
    let gate = Arc::new(DataGate::new(PENDING_OUTPUT_LIMIT_BYTES));
    let producer_gate = gate.clone();
    let exec_future = operations.exec(
        command.to_owned(),
        cwd.to_path_buf(),
        ExecOptions {
            on_data: Arc::new(move |data: &[u8]| {
                producer_gate.add(data.len());
                if sender.send(data.to_vec()).is_err() {
                    producer_gate.release(data.len());
                }
            }),
            data_gate: Some(gate.clone()),
            signal: options.signal.clone(),
            timeout: None,
            env: None,
        },
    );
    tokio::pin!(exec_future);

    let mut receiver_open = true;
    let exec_result = loop {
        tokio::select! {
            biased;
            chunk = receiver.recv(), if receiver_open => match chunk {
                Some(chunk) => {
                    gate.release(chunk.len());
                    collector.on_data(&chunk);
                }
                None => receiver_open = false,
            },
            result = &mut exec_future => break result,
        }
    };
    while let Ok(chunk) = receiver.try_recv() {
        collector.on_data(&chunk);
    }
    drop(receiver);

    let aborted = options
        .signal
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled);
    let mut exit_code = None;
    match exec_result {
        Ok(outcome) => exit_code = outcome.exit_code,
        Err(error) if !aborted => {
            if let Some(file) = collector.temp_file.as_mut() {
                file.close();
            }
            return Err(error);
        }
        Err(_) => {}
    }
    let cancelled = aborted;

    collector.flush_output();
    let full_output = collector.output_chunks.join("");
    let truncation = truncate_tail(&full_output, TruncationOptions::default());
    if truncation.truncated {
        collector.ensure_temp_file();
    }
    let saved = collector.temp_file.as_mut().map(OutputFileStream::close);
    let truncated = collector.discarded_output || truncation.truncated;

    let full_output_error = match &saved {
        Some(OutputFileResult::Failed { error }) if truncated => Some(error.clone()),
        _ => None,
    };
    Ok(BashResult {
        output: if truncation.truncated {
            truncation.content
        } else {
            full_output
        },
        exit_code: if cancelled { None } else { exit_code },
        cancelled,
        truncated,
        full_output_path: match saved {
            Some(OutputFileResult::Saved { path }) => Some(path.to_string_lossy().into_owned()),
            _ => None,
        },
        full_output_error,
    })
}
