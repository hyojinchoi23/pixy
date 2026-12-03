use futures::StreamExt;
use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, faux_assistant_message},
    types::{AssistantMessageEvent, StopReason},
    utils::event_stream::{AssistantMessageEventStream, SharedAssistantMessage},
};

fn start_event() -> AssistantMessageEvent {
    AssistantMessageEvent::Start {
        partial: SharedAssistantMessage::new(faux_assistant_message(
            "",
            FauxAssistantMessageOptions::default(),
        )),
    }
}

#[tokio::test]
async fn settle_never_reaches_the_yield_cap_with_a_draining_current_thread_consumer() {
    let (sender, mut stream) = AssistantMessageEventStream::channel();
    let consumer = tokio::spawn(async move {
        let mut seen = 0;
        while stream.next().await.is_some() {
            seen += 1;
        }
        (seen, stream.settle_cap_hits())
    });
    for _ in 0..8 {
        sender.push(start_event());
        sender.settle().await;
    }
    assert_eq!(sender.settle_cap_hits(), 0);
    drop(sender);
    let (seen, hits) = consumer.await.unwrap();
    assert_eq!(seen, 8);
    assert_eq!(hits, 0);
}

#[tokio::test]
async fn settle_counts_hitting_the_yield_cap_when_nobody_consumes() {
    let (sender, stream) = AssistantMessageEventStream::channel();
    sender.push(start_event());
    sender.settle().await;
    assert_eq!(sender.settle_cap_hits(), 1);
    assert_eq!(stream.settle_cap_hits(), 1);
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "current_thread")]
async fn settle_asserts_when_called_on_a_multi_thread_runtime() {
    let (sender, _stream) = AssistantMessageEventStream::channel();
    sender.settle().await;
}

fn untimed() -> SharedAssistantMessage {
    SharedAssistantMessage::new(faux_assistant_message(
        "",
        FauxAssistantMessageOptions::default(),
    ))
}

#[tokio::test]
async fn finish_times_an_untimed_message() {
    let (sender, stream) = AssistantMessageEventStream::channel();
    let message = untimed();
    assert!(message.update(|message| message.duration_ms).is_none());
    sender.finish(
        AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: message.clone(),
        },
        message.clone(),
    );
    assert!(message.update(|message| message.duration_ms).is_some());
    drop(stream);
}

#[tokio::test]
async fn end_times_an_untimed_message() {
    let (sender, stream) = AssistantMessageEventStream::channel();
    let message = untimed();
    sender.end(message.clone());
    assert!(message.update(|message| message.duration_ms).is_some());
    drop(stream);
}
