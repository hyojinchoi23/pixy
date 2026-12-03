use std::sync::{Arc, Mutex};

use pixy_mcp::protocol::jsonrpc::JsonRpcMessage;
use pixy_mcp::transports::lines::{JsonRpcLineReader, JsonRpcLineReaderOptions};
use serde_json::{Value, json};

struct Started {
    reader: JsonRpcLineReader,
    messages: Arc<Mutex<Vec<JsonRpcMessage>>>,
    errors: Arc<Mutex<Vec<String>>>,
}

fn start_reader(max_message_bytes: Option<usize>) -> Started {
    let messages: Arc<Mutex<Vec<JsonRpcMessage>>> = Arc::default();
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let reader = JsonRpcLineReader::new(JsonRpcLineReaderOptions {
        max_message_bytes,
        max_stderr_bytes: None,
        on_stderr: None,
        on_message: {
            let messages = messages.clone();
            Box::new(move |message| messages.lock().expect("messages").push(message))
        },
        on_error: {
            let errors = errors.clone();
            Box::new(move |error| errors.lock().expect("errors").push(error.message()))
        },
    });
    Started {
        reader,
        messages,
        errors,
    }
}

fn feed(reader: &mut JsonRpcLineReader, bytes: &[u8], chunk_size: usize) {
    for chunk in bytes.chunks(chunk_size) {
        reader.read_stdout(chunk);
    }
}

fn values(messages: &Arc<Mutex<Vec<JsonRpcMessage>>>) -> Vec<Value> {
    messages
        .lock()
        .expect("messages")
        .iter()
        .map(JsonRpcMessage::to_value)
        .collect()
}

#[test]
fn joins_a_message_split_across_many_chunks_when_its_newline_arrives() {
    let Started {
        mut reader,
        messages,
        errors,
    } = start_reader(None);
    let text = "x".repeat(1024 * 1024);
    let message = json!({"jsonrpc": "2.0", "id": 1, "result": {"text": text}});
    let bytes = format!("{message}\n").into_bytes();
    feed(&mut reader, &bytes, 4096);
    assert!(errors.lock().expect("errors").is_empty());
    assert_eq!(values(&messages), vec![message]);
}

#[test]
fn handles_multi_byte_characters_crlf_blank_lines_and_several_messages_per_chunk_at_any_split() {
    let input = [
        json!({"jsonrpc": "2.0", "id": 1, "result": {"text": "héllo 🌍"}}).to_string(),
        String::new(),
        format!(
            "{}\r",
            json!({"jsonrpc": "2.0", "method": "notifications/x"})
        ),
        "not json".to_owned(),
        json!({"jsonrpc": "2.0", "id": 2, "result": {}}).to_string(),
        String::new(),
    ]
    .join("\n")
    .into_bytes();
    for chunk_size in 1..=input.len() {
        let Started {
            mut reader,
            messages,
            errors,
        } = start_reader(None);
        feed(&mut reader, &input, chunk_size);
        reader.end();
        assert_eq!(
            values(&messages),
            vec![
                json!({"jsonrpc": "2.0", "id": 1, "result": {"text": "héllo 🌍"}}),
                json!({"jsonrpc": "2.0", "method": "notifications/x"}),
                json!({"jsonrpc": "2.0", "id": 2, "result": {}}),
            ]
        );
        assert_eq!(errors.lock().expect("errors").len(), 1);
    }
}

#[test]
fn drops_an_oversized_message_and_keeps_reading_the_next_one() {
    let Started {
        mut reader,
        messages,
        errors,
    } = start_reader(Some(64));
    let next = json!({"jsonrpc": "2.0", "id": 2, "result": {}}).to_string();
    feed(&mut reader, "a".repeat(50).as_bytes(), 10);
    feed(
        &mut reader,
        format!("{}\n{next}\n", "a".repeat(50)).as_bytes(),
        10,
    );
    assert_eq!(
        errors.lock().expect("errors")[0],
        "MCP stdio message exceeds 64 bytes"
    );
    assert_eq!(
        values(&messages),
        vec![json!({"jsonrpc": "2.0", "id": 2, "result": {}})]
    );
}

#[test]
fn reports_a_message_without_its_newline_at_the_end() {
    let Started {
        mut reader, errors, ..
    } = start_reader(None);
    feed(&mut reader, br#"{"jsonrpc":"2.0","#, 4);
    reader.end();
    assert_eq!(
        *errors.lock().expect("errors"),
        vec!["MCP stdio server closed with an incomplete JSON-RPC message".to_owned()]
    );
}
