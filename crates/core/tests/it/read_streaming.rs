use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::{StreamExt, stream};
use pixy_core::core::tools::{
    path_utils::{FileError, FileFuture},
    read::{
        LocalReadOperations, ReadOperations, ReadStream, ReadToolOptions,
        create_read_tool_definition,
    },
    truncate::{DEFAULT_MAX_BYTES, TruncatedBy, TruncationOptions, format_size, truncate_head},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::tool_support::{ToolHarness, run_tool, text_output};

type Outcome = Result<(String, Option<Value>), String>;

fn reference_read(text: &str, path: &str, offset: Option<usize>, limit: Option<usize>) -> Outcome {
    let all_lines: Vec<&str> = text.split('\n').collect();
    let total_file_lines = all_lines.len();
    let start_line = offset.map_or(0, |offset| offset.saturating_sub(1));
    let start_line_display = start_line + 1;
    if start_line >= all_lines.len() {
        return Err(format!(
            "Offset {} is beyond end of file ({} lines total)",
            offset.unwrap_or(0),
            all_lines.len()
        ));
    }
    let (selected, user_limited_lines) = match limit {
        Some(limit) => {
            let end_line = (start_line + limit).min(all_lines.len());
            (
                all_lines[start_line..end_line].join("\n"),
                Some(end_line - start_line),
            )
        }
        None => (all_lines[start_line..].join("\n"), None),
    };
    let truncation = truncate_head(&selected, TruncationOptions::default());
    let details = Some(json!({"truncation": truncation}));
    if truncation.first_line_exceeds_limit {
        let first_line_size = format_size(all_lines[start_line].len());
        return Ok((
            format!(
                "[Line {start_line_display} is {first_line_size}, exceeds {} limit. Use bash: sed -n '{start_line_display}p' {path} | head -c {DEFAULT_MAX_BYTES}]",
                format_size(DEFAULT_MAX_BYTES)
            ),
            details,
        ));
    }
    let selected_before_eof =
        user_limited_lines.is_some_and(|count| count > 0 && start_line + count < total_file_lines);
    let mut output_lines: Vec<_> = truncation.content.split('\n').collect();
    if !truncation.truncated && !selected_before_eof && output_lines.last() == Some(&"") {
        output_lines.pop();
    }
    let mut output = output_lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| format!("{}|{line}", start_line_display + index))
        .collect::<Vec<_>>()
        .join("\n");
    if !truncation.truncated && !selected_before_eof && truncation.content.ends_with('\n') {
        output.push('\n');
    }
    if truncation.truncated {
        let end_line_display = start_line_display + truncation.output_lines - 1;
        let next_offset = end_line_display + 1;
        if truncation.truncated_by == Some(TruncatedBy::Lines) {
            output.push_str(&format!(
                "\n\n[Showing lines {start_line_display}-{end_line_display} of {total_file_lines}. Use offset={next_offset} to continue.]"
            ));
        } else {
            output.push_str(&format!(
                "\n\n[Showing lines {start_line_display}-{end_line_display} of {total_file_lines} ({} limit). Use offset={next_offset} to continue.]",
                format_size(DEFAULT_MAX_BYTES)
            ));
        }
        return Ok((output, details));
    }
    if let Some(limited) =
        user_limited_lines.filter(|limited| start_line + limited < all_lines.len())
    {
        let remaining = all_lines.len() - (start_line + limited);
        let next_offset = start_line + limited + 1;
        return Ok((
            format!(
                "{output}\n\n[{remaining} more lines in file. Use offset={next_offset} to continue.]"
            ),
            None,
        ));
    }
    Ok((output, None))
}

fn lines(count: usize, make: impl Fn(usize) -> String) -> String {
    (0..count).map(make).collect::<Vec<_>>().join("\n")
}

struct StreamingOps {
    bytes: Vec<u8>,
    chunk_size: usize,
    stream_enabled: bool,
    text: Option<String>,
}

impl StreamingOps {
    fn streaming(bytes: &[u8], chunk_size: usize) -> Self {
        Self {
            bytes: bytes.to_vec(),
            chunk_size,
            stream_enabled: true,
            text: None,
        }
    }
}

impl ReadOperations for StreamingOps {
    fn read_file<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async move {
            match &self.text {
                Some(text) => Ok(text.clone().into_bytes()),
                None => Err(FileError::new(
                    "read_file must not be used when create_read_stream is present",
                )),
            }
        })
    }

    fn access<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn create_read_stream<'a>(
        &'a self,
        _path: &'a Path,
        _signal: Option<CancellationToken>,
    ) -> Option<ReadStream<'a>> {
        self.stream_enabled.then(|| {
            let chunks: Vec<Result<Vec<u8>, FileError>> = self
                .bytes
                .chunks(self.chunk_size)
                .map(|chunk| Ok(chunk.to_vec()))
                .collect();
            stream::iter(chunks).boxed()
        })
    }
}

struct Fixture {
    dir: TempDir,
    harness: ToolHarness,
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let harness = ToolHarness::new(dir.path());
    Fixture { dir, harness }
}

impl Fixture {
    fn missing_path(&self) -> String {
        self.dir
            .path()
            .join("missing")
            .join("file.txt")
            .to_string_lossy()
            .into_owned()
    }

    async fn read_with(
        &self,
        operations: Arc<dyn ReadOperations>,
        offset: Option<f64>,
        limit: Option<f64>,
    ) -> Outcome {
        let tool = self
            .harness
            .tool(create_read_tool_definition(Some(&ReadToolOptions {
                operations: Some(operations),
                ..ReadToolOptions::default()
            })));
        let mut args = json!({"path": self.missing_path()});
        if let Some(offset) = offset {
            args["offset"] = json!(offset);
        }
        if let Some(limit) = limit {
            args["limit"] = json!(limit);
        }
        match run_tool(&tool, args, None).await {
            Ok(result) => Ok((text_output(&result), result.details)),
            Err(error) => Err(error.to_string()),
        }
    }
}

fn fifty_kb_of_lines() -> String {
    format!("{}y", lines(512, |_| "y".repeat(99)))
}

fn text_cases() -> Vec<(&'static str, String)> {
    vec![
        ("empty", String::new()),
        ("no trailing newline", "alpha\nbeta\ngamma".to_owned()),
        ("trailing newline", "alpha\nbeta\n".to_owned()),
        ("CRLF", "alpha\r\nbeta\r\n\r\ngamma\r\n".to_owned()),
        (
            "multi-byte characters and UTF-8 byte order mark",
            "\u{feff}é€😀\nñ\u{10348}字\n😀😀😀".to_owned(),
        ),
        ("2001 lines", lines(2001, |i| format!("line {i}"))),
        (
            "2001 lines, an empty line and more",
            format!("{}\n\nmore", lines(2001, |i| format!("line {i}"))),
        ),
        (
            "first line over 50KB",
            format!("{}\nsecond", "é".repeat(DEFAULT_MAX_BYTES / 2 + 1)),
        ),
        (
            "line over 50KB after short lines",
            format!("a\nb\n{}\nc", "z".repeat(60 * 1024)),
        ),
        (
            "exactly 50KB and a trailing newline",
            format!("{}\n", fifty_kb_of_lines()),
        ),
        (
            "exactly 50KB, an empty line and more",
            format!("{}\n\nmore", fifty_kb_of_lines()),
        ),
        (
            "multi-byte characters over 50KB",
            lines(700, |i| format!("{i} {}", "€😀".repeat(13))),
        ),
    ]
}

#[tokio::test]
async fn gives_the_same_output_as_the_whole_file_algorithm() {
    let fixture = fixture();
    let path = fixture.missing_path();
    for (name, text) in text_cases() {
        let total = text.split('\n').count();
        for offset in [None, Some(2), Some(3), Some(total), Some(total + 1)] {
            for limit in [None, Some(0), Some(1), Some(total)] {
                let expected = reference_read(&text, &path, offset, limit);
                for chunk_size in [1, 4096] {
                    let operations = Arc::new(StreamingOps::streaming(text.as_bytes(), chunk_size));
                    let actual = fixture
                        .read_with(
                            operations,
                            offset.map(|offset| offset as f64),
                            limit.map(|limit| limit as f64),
                        )
                        .await;
                    assert_eq!(
                        actual, expected,
                        "{name}, offset {offset:?}, limit {limit:?}, chunks of {chunk_size}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn keeps_details_key_order_which_session_files_serialize() {
    let fixture = fixture();
    let text = lines(2001, |i| format!("line {i}"));
    let streamed = fixture
        .read_with(
            Arc::new(StreamingOps::streaming(text.as_bytes(), 4096)),
            Some(1.0),
            None,
        )
        .await
        .unwrap();
    let expected = reference_read(&text, &fixture.missing_path(), Some(1), None).unwrap();

    assert_eq!(
        serde_json::to_string(&streamed.1).unwrap(),
        serde_json::to_string(&expected.1).unwrap()
    );
    let truncation = streamed.1.unwrap()["truncation"].clone();
    let keys: Vec<&str> = truncation
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "content",
            "truncated",
            "truncatedBy",
            "totalLines",
            "totalBytes",
            "outputLines",
            "outputBytes",
            "lastLinePartial",
            "firstLineExceedsLimit",
            "maxLines",
            "maxBytes"
        ]
    );
}

#[tokio::test]
async fn decodes_multi_byte_characters_split_across_chunks_and_invalid_utf8_like_lossy_decoding() {
    let fixture = fixture();
    let mut bytes = "aé€😀\n😀b\u{10348}\n".as_bytes().to_vec();
    bytes.extend_from_slice(&[
        0x61, 0xc3, 0x0a, 0xe2, 0x82, 0x0a, 0xff, 0xfe, 0x80, 0xf0, 0x9f, 0x98, 0x0a, 0xed, 0xa0,
        0x80,
    ]);
    let expected = reference_read(
        &String::from_utf8_lossy(&bytes),
        &fixture.missing_path(),
        None,
        None,
    );
    for chunk_size in [1, 2, 3] {
        let actual = fixture
            .read_with(
                Arc::new(StreamingOps::streaming(&bytes, chunk_size)),
                None,
                None,
            )
            .await;
        assert_eq!(actual, expected, "chunks of {chunk_size}");
    }
}

#[tokio::test]
async fn uses_read_file_for_operations_without_a_stream_and_for_fractional_or_negative_ranges() {
    let fixture = fixture();
    let text = "one\ntwo\nthree\nfour";
    let without_stream = |text: &str| {
        Arc::new(StreamingOps {
            bytes: Vec::new(),
            chunk_size: 1,
            stream_enabled: false,
            text: Some(text.to_owned()),
        })
    };
    for (offset, limit) in [(None, None), (Some(2), Some(1)), (Some(9), None)] {
        let actual = fixture
            .read_with(
                without_stream(text),
                offset.map(|offset| offset as f64),
                limit.map(|limit| limit as f64),
            )
            .await;
        assert_eq!(
            actual,
            reference_read(text, &fixture.missing_path(), offset, limit)
        );
    }

    let with_stream = || {
        Arc::new(StreamingOps {
            bytes: text.as_bytes().to_vec(),
            chunk_size: 1,
            stream_enabled: true,
            text: Some(text.to_owned()),
        })
    };
    let expected = [
        (
            (Some(2.5), Some(1.0)),
            "2|two\n\n[1.5 more lines in file. Use offset=3.5 to continue.]",
        ),
        (
            (None, Some(-1.0)),
            "1|one\n2|two\n3|three\n\n[5 more lines in file. Use offset=0 to continue.]",
        ),
        (
            (Some(1.0), Some(1.5)),
            "1|one\n\n[2.5 more lines in file. Use offset=2.5 to continue.]",
        ),
    ];
    for ((offset, limit), output) in expected {
        let actual = fixture.read_with(with_stream(), offset, limit).await;
        assert_eq!(actual, Ok((output.to_owned(), None)));
    }
}

#[tokio::test]
async fn reads_local_files_through_the_default_stream() {
    let fixture = fixture();
    let path = fixture.dir.path().join("local.txt");
    let text = lines(3000, |i| format!("{i} {}", "w".repeat(i % 40)));
    std::fs::write(&path, &text).unwrap();
    let path_text = path.to_string_lossy().into_owned();
    let tool = fixture.harness.tool(create_read_tool_definition(None));

    for (offset, limit) in [(None, None), (Some(1500), Some(10))] {
        let mut args = json!({"path": path_text});
        if let Some(offset) = offset {
            args["offset"] = json!(offset);
        }
        if let Some(limit) = limit {
            args["limit"] = json!(limit);
        }
        let result = run_tool(&tool, args, None).await.unwrap();
        assert_eq!(
            Ok((text_output(&result), result.details)),
            reference_read(&text, &path_text, offset, limit)
        );
    }

    let error = run_tool(
        &tool,
        json!({"path": fixture.dir.path().to_string_lossy()}),
        None,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("EISDIR"));
}

#[tokio::test]
async fn reads_a_local_file_up_to_its_size_when_opened() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("growing.txt");
    let original = format!("head\n{}", "x".repeat(200_000));
    std::fs::write(&path, &original).unwrap();

    let mut stream = LocalReadOperations.create_read_stream(&path, None).unwrap();
    let mut collected = stream.next().await.unwrap().unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut file, b"\nadded").unwrap();
    while let Some(chunk) = stream.next().await {
        collected.extend(chunk.unwrap());
    }

    assert_eq!(collected, original.as_bytes());
}

struct AbortOnAccess {
    token: CancellationToken,
}

impl ReadOperations for AbortOnAccess {
    fn read_file<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async { Ok(b"line\n".to_vec()) })
    }

    fn access<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async move {
            self.token.cancel();
            Ok(())
        })
    }
}

#[tokio::test]
async fn rejects_when_aborted_while_opening_a_file() {
    let fixture = fixture();
    let token = CancellationToken::new();
    let tool = fixture
        .harness
        .tool(create_read_tool_definition(Some(&ReadToolOptions {
            operations: Some(Arc::new(AbortOnAccess {
                token: token.clone(),
            })),
            ..ReadToolOptions::default()
        })));

    let error = run_tool(&tool, json!({"path": fixture.missing_path()}), Some(token))
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(error, "Operation aborted");
}

struct CountingLocalOps {
    chunks: Arc<AtomicUsize>,
}

impl ReadOperations for CountingLocalOps {
    fn read_file<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        LocalReadOperations.read_file(path)
    }

    fn access<'a>(&'a self, path: &'a Path) -> FileFuture<'a, ()> {
        LocalReadOperations.access(path)
    }

    fn create_read_stream<'a>(
        &'a self,
        path: &'a Path,
        signal: Option<CancellationToken>,
    ) -> Option<ReadStream<'a>> {
        let chunks = self.chunks.clone();
        let inner = LocalReadOperations.create_read_stream(path, None)?;
        Some(
            inner
                .inspect(move |_| {
                    chunks.fetch_add(1, Ordering::SeqCst);
                    if let Some(signal) = &signal {
                        signal.cancel();
                    }
                })
                .boxed(),
        )
    }
}

#[tokio::test]
async fn stops_reading_a_local_file_when_aborted_mid_read() {
    let fixture = fixture();
    let path = fixture.dir.path().join("abort-mid-read.txt");
    std::fs::write(&path, "x".repeat(1024 * 1024)).unwrap();
    let chunks = Arc::new(AtomicUsize::new(0));
    let tool = fixture
        .harness
        .tool(create_read_tool_definition(Some(&ReadToolOptions {
            operations: Some(Arc::new(CountingLocalOps {
                chunks: chunks.clone(),
            })),
            ..ReadToolOptions::default()
        })));

    let error = run_tool(
        &tool,
        json!({"path": path.to_string_lossy()}),
        Some(CancellationToken::new()),
    )
    .await
    .unwrap_err()
    .to_string();
    tokio::time::sleep(Duration::from_millis(20)).await;

    assert_eq!(error, "Operation aborted");
    assert_eq!(chunks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reads_a_200_mb_line_without_storing_it() {
    let fixture = fixture();
    struct HugeLine;
    impl ReadOperations for HugeLine {
        fn read_file<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, Vec<u8>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn access<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn create_read_stream<'a>(
            &'a self,
            _path: &'a Path,
            _signal: Option<CancellationToken>,
        ) -> Option<ReadStream<'a>> {
            Some(
                stream::iter(0..3200)
                    .map(|_| Ok(vec![b'x'; 64 * 1024]))
                    .boxed(),
            )
        }
    }
    let tool = fixture
        .harness
        .tool(create_read_tool_definition(Some(&ReadToolOptions {
            operations: Some(Arc::new(HugeLine)),
            ..ReadToolOptions::default()
        })));

    let result = run_tool(&tool, json!({"path": "big.log"}), None)
        .await
        .unwrap();

    assert_eq!(
        text_output(&result),
        format!(
            "[Line 1 is 200.0MB, exceeds 50.0KB limit. Use bash: sed -n '1p' big.log | head -c {DEFAULT_MAX_BYTES}]"
        )
    );
}

struct ClosingStream {
    closed: Arc<AtomicBool>,
}

impl Drop for ClosingStream {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

struct SlowOps {
    chunks_read: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    received: Arc<Mutex<Option<CancellationToken>>>,
}

impl ReadOperations for SlowOps {
    fn read_file<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn access<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn create_read_stream<'a>(
        &'a self,
        _path: &'a Path,
        signal: Option<CancellationToken>,
    ) -> Option<ReadStream<'a>> {
        *self.received.lock().unwrap() = signal.clone();
        let guard = ClosingStream {
            closed: self.closed.clone(),
        };
        let chunks_read = self.chunks_read.clone();
        Some(
            stream::unfold(guard, move |guard| {
                let chunks_read = chunks_read.clone();
                let signal = signal.clone();
                async move {
                    let count = chunks_read.fetch_add(1, Ordering::SeqCst) + 1;
                    if count == 3
                        && let Some(signal) = &signal
                    {
                        signal.cancel();
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    Some((Ok(b"line\n".to_vec()), guard))
                }
            })
            .boxed(),
        )
    }
}

#[tokio::test]
async fn stops_consuming_the_stream_when_aborted() {
    let fixture = fixture();
    let chunks_read = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicBool::new(false));
    let received = Arc::new(Mutex::new(None));
    let tool = fixture
        .harness
        .tool(create_read_tool_definition(Some(&ReadToolOptions {
            operations: Some(Arc::new(SlowOps {
                chunks_read: chunks_read.clone(),
                closed: closed.clone(),
                received: received.clone(),
            })),
            ..ReadToolOptions::default()
        })));
    let controller = CancellationToken::new();

    let error = run_tool(
        &tool,
        json!({"path": fixture.missing_path()}),
        Some(controller.clone()),
    )
    .await
    .unwrap_err()
    .to_string();
    tokio::time::sleep(Duration::from_millis(20)).await;

    assert_eq!(error, "Operation aborted");
    assert!(controller.is_cancelled());
    assert!(received.lock().unwrap().as_ref().unwrap().is_cancelled());
    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(chunks_read.load(Ordering::SeqCst), 3);
}
