use std::{io::Cursor, sync::Arc, time::Duration};

use base64::Engine;
use image::{ImageBuffer, ImageFormat, Rgb};
use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message},
    types::ImageContent,
};
use pixy_core::core::{
    agent_session::PromptOptions, extensions::StreamingBehavior, session_manager::SessionStorage,
};
use serde_json::Value;

use crate::agent_session_compaction::reply;
use crate::session_support::{HarnessOptions, create_harness};

fn solid_png(width: u32, height: u32) -> String {
    let image = ImageBuffer::from_pixel(width, height, Rgb([0x80u8, 0x80, 0x80]));
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).unwrap();
    base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
}

fn delayed(text: &'static str, delay: Duration) -> FauxResponseStep {
    FauxResponseStep::Factory(Arc::new(move |_request| {
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(faux_assistant_message(
                text,
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))
}

fn persisted_user_content(
    entries: &[pixy_core::core::session_manager::SessionEntry],
    text: &str,
) -> Vec<Value> {
    for entry in entries {
        if entry["type"] != "message" || entry["message"]["role"] != "user" {
            continue;
        }
        let Some(content) = entry["message"]["content"].as_array() else {
            continue;
        };
        let first = content[0]["text"].as_str().unwrap_or_default();
        if content[0]["type"] == "text" && first.split('\n').next() == Some(text) {
            return content.clone();
        }
    }
    panic!("No user message \"{text}\"");
}

#[tokio::test]
async fn resizes_images_in_steering_follow_up_and_streaming_prompt_messages() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        delayed("first", Duration::from_millis(300)),
        reply("second"),
        reply("third"),
        reply("fourth"),
    ]);
    let original = solid_png(1200, 9000);
    let image = ImageContent {
        data: original.clone(),
        mime_type: "image/png".to_owned(),
    };

    let session = harness.session.clone();
    let run = tokio::spawn(async move { session.prompt("idle", PromptOptions::default()).await });
    while !harness.session.is_streaming() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    harness
        .session
        .steer("steer", Some(vec![image.clone()]), None)
        .await
        .unwrap();
    harness
        .session
        .follow_up("follow up", Some(vec![image.clone()]), None)
        .await
        .unwrap();
    harness
        .session
        .prompt(
            "streaming prompt",
            PromptOptions {
                images: Some(vec![image.clone()]),
                streaming_behavior: Some(StreamingBehavior::FollowUp),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    run.await.unwrap().unwrap();
    for _ in 0..200 {
        if !harness.session.is_streaming() && harness.faux.state().call_count >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let entries = harness.session_manager.lock().get_entries();
    for text in ["steer", "follow up", "streaming prompt"] {
        let content = persisted_user_content(&entries, text);
        let images: Vec<&Value> = content
            .iter()
            .filter(|block| block["type"] == "image")
            .collect();
        assert_eq!(images.len(), 1);
        assert_ne!(images[0]["data"], original.as_str());
        assert!(
            content[0]["text"]
                .as_str()
                .unwrap()
                .contains("original 1200x9000, displayed at 267x2000")
        );
    }
    assert_eq!(harness.session.pending_message_count(), 0);
}
