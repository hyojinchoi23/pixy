use bytes::Bytes;
use futures::stream;

use crate::utils::http::HttpBody;
use crate::utils::sse::{ServerSentEvent, SseStream};

fn body(chunks: Vec<Vec<u8>>) -> HttpBody {
    Box::pin(stream::iter(
        chunks.into_iter().map(|chunk| Ok(Bytes::from(chunk))),
    ))
}

fn decode(chunks: Vec<Vec<u8>>) -> Vec<ServerSentEvent> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let mut sse = SseStream::with_raw_lines(body(chunks));
        let mut events = Vec::new();
        while let Some(event) = sse.next_raw().await.expect("sse event") {
            events.push(event);
        }
        events
    })
}

fn summary(events: &[ServerSentEvent]) -> Vec<(String, String, Vec<String>)> {
    events
        .iter()
        .map(|event| (event.event.clone(), event.data.clone(), event.raw.clone()))
        .collect()
}

fn triple(event: &str, data: &str, raw: &[&str]) -> (String, String, Vec<String>) {
    (
        event.to_owned(),
        data.to_owned(),
        raw.iter().map(|line| (*line).to_owned()).collect(),
    )
}

#[test]
fn gives_the_same_events_for_every_chunking_and_line_ending() {
    for separator in ["\n", "\r\n", "\r"] {
        let text = [
            ": keepalive",
            "event: delta",
            "data: {\"a\":",
            "data:  \"é\"}",
            "",
            "data: tail",
        ]
        .join(separator);
        let bytes = text.as_bytes();
        for chunk_size in 1..=bytes.len() {
            let chunks = bytes.chunks(chunk_size).map(<[u8]>::to_vec).collect();
            assert_eq!(
                summary(&decode(chunks)),
                vec![
                    triple(
                        "delta",
                        "{\"a\":\n \"é\"}",
                        &[
                            ": keepalive",
                            "event: delta",
                            "data: {\"a\":",
                            "data:  \"é\"}"
                        ]
                    ),
                    triple("", "tail", &["data: tail"]),
                ],
                "separator {separator:?} chunk size {chunk_size}"
            );
        }
    }
}

#[test]
fn does_not_end_an_event_at_a_crlf_split_across_chunks() {
    let events = decode(vec![b"data: a\r".to_vec(), b"\ndata: b\r\n\r\n".to_vec()]);
    assert_eq!(
        summary(&events),
        vec![triple("", "a\nb", &["data: a", "data: b"])]
    );
}

#[test]
fn does_not_carry_an_empty_event_name_into_the_next_event() {
    let events = decode(vec![b"event:\n\ndata: x\n\n".to_vec()]);
    assert_eq!(summary(&events), vec![triple("", "x", &["data: x"])]);
}

#[test]
fn drops_comment_lines_of_events_without_data() {
    let events = decode(vec![b": ping\n\ndata: x\n\n".to_vec()]);
    assert_eq!(summary(&events), vec![triple("", "x", &["data: x"])]);
}
