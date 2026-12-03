use std::time::Duration;

use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, faux_assistant_message},
    types::{AssistantMessageEvent, StopReason},
    utils::event_stream::{AssistantMessageEventStream, SharedAssistantMessage, now_ms},
};

fn message(timestamp: i64, duration_ms: Option<u64>) -> SharedAssistantMessage {
    let mut message = faux_assistant_message("", FauxAssistantMessageOptions::default());
    message.timestamp = timestamp;
    message.duration_ms = duration_ms;
    SharedAssistantMessage::new(message)
}

fn duration(message: &SharedAssistantMessage) -> Option<u64> {
    message.read(|message| message.duration_ms)
}

fn done(message: &SharedAssistantMessage) -> AssistantMessageEvent {
    AssistantMessageEvent::Done {
        reason: StopReason::Stop,
        message: message.clone(),
    }
}

#[tokio::test]
async fn sets_duration_ms_on_the_final_done_or_error_message_of_a_response_it_saw_start() {
    let (sender, stream) = AssistantMessageEventStream::channel();
    let answer = message(now_ms(), None);
    tokio::time::sleep(Duration::from_millis(20)).await;
    sender.finish(done(&answer), answer.clone());
    assert!(duration(&answer).expect("duration") >= 15);
    let result = stream.result().await.expect("result");
    assert_eq!(duration(&result), duration(&answer));

    let (failed, _stream) = AssistantMessageEventStream::channel();
    let error = message(now_ms(), None);
    error.update(|message| message.stop_reason = StopReason::Error);
    failed.push(AssistantMessageEvent::Error {
        reason: StopReason::Error,
        error: error.clone(),
    });
    assert!(duration(&error).is_some());

    let (ended, _stream) = AssistantMessageEventStream::channel();
    let result = message(now_ms(), None);
    ended.end(result.clone());
    assert!(duration(&result).is_some());
}

#[tokio::test]
async fn keeps_an_existing_duration_so_a_forwarding_stream_keeps_the_inner_measurement() {
    let (outer, _outer_stream) = AssistantMessageEventStream::channel();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let (inner, _inner_stream) = AssistantMessageEventStream::channel();
    let answer = message(now_ms(), None);
    inner.push(done(&answer));
    let measured = duration(&answer);
    outer.push(done(&answer));
    assert_eq!(duration(&answer), measured);
    assert!(measured.expect("measured") < 20);

    let (preset_sender, _stream) = AssistantMessageEventStream::channel();
    let preset = message(now_ms(), Some(1234));
    preset_sender.push(done(&preset));
    assert_eq!(duration(&preset), Some(1234));
}

#[tokio::test]
async fn leaves_a_message_untimed_when_it_started_before_the_stream_such_as_a_fetched_deferred_result()
 {
    let (sender, _stream) = AssistantMessageEventStream::channel();
    let fetched = message(now_ms() - 60_000, None);
    sender.push(done(&fetched));
    assert_eq!(duration(&fetched), None);
}
