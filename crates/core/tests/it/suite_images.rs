use std::{io::Cursor, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use pixy_agent::types::AgentToolResult;
use pixy_ai::{
    providers::faux::{FauxModelDefinition, FauxResponseStep},
    types::{
        ImageContent, InputContent, Model, ModelImageInputLimits, ModelImageResizeOptions,
        ModelInputLimits, TextContent,
    },
};
use pixy_core::core::{agent_session::PromptOptions, extensions::BeforeAgentStartEvent};
use serde_json::{Value, json};

use crate::agent_session_compaction::{reply, settings, tool_reply};
use crate::session_support::{BoxedToolFuture, HarnessOptions, create_harness, factory, text_tool};

fn png_base64(width: u32, height: u32) -> String {
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8])
    });
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    STANDARD.encode(bytes)
}

fn dimensions(data: &str) -> (u32, u32) {
    let bytes = STANDARD.decode(data).unwrap();
    image::load_from_memory(&bytes)
        .unwrap()
        .to_rgb8()
        .dimensions()
}

fn limited_model(id: &str, max: i64) -> FauxModelDefinition {
    FauxModelDefinition {
        id: id.to_owned(),
        input_limits: Some(ModelInputLimits {
            max_request_bytes: None,
            images: Some(ModelImageInputLimits {
                resize: Some(ModelImageResizeOptions {
                    max_width: Some(max),
                    max_height: Some(max),
                    max_bytes: Some(500_000),
                    jpeg_quality: Some(70),
                }),
                max_per_message: None,
                max_per_request: None,
            }),
        }),
        ..Default::default()
    }
}

fn screenshot_tool(data: String) -> pixy_core::core::extensions::ToolDefinition {
    text_tool("screenshot", move |_args| -> BoxedToolFuture {
        let data = data.clone();
        Box::pin(async move {
            Ok(AgentToolResult {
                content: Some(vec![
                    InputContent::Text(TextContent::from("captured")),
                    InputContent::Image(ImageContent {
                        data,
                        mime_type: "image/png".into(),
                    }),
                ]),
                details: Some(json!({})),
                ..Default::default()
            })
        })
    })
}

fn tool_result_image(harness: &crate::session_support::Harness) -> String {
    harness
        .session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["role"] == "toolResult")
        .and_then(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|block| block["type"] == "image")
                .and_then(|block| block["data"].as_str().map(str::to_owned))
        })
        .expect("tool result image")
}

#[tokio::test]
async fn passes_image_settings_and_the_current_model_profile_to_tool_result_normalization() {
    let original = png_base64(400, 400);
    let harness = create_harness(HarnessOptions {
        tools: vec![screenshot_tool(original.clone())],
        models: vec![limited_model("faux-1", 100)],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_reply("screenshot"), reply("done")]);

    harness
        .session
        .prompt("take a screenshot", PromptOptions::default())
        .await
        .unwrap();

    let (width, height) = dimensions(&tool_result_image(&harness));
    assert!(width <= 100 && height <= 100, "{width}x{height}");
}

#[tokio::test]
async fn leaves_tool_result_images_alone_when_auto_resize_is_disabled() {
    let original = png_base64(400, 400);
    let harness = create_harness(HarnessOptions {
        tools: vec![screenshot_tool(original.clone())],
        models: vec![limited_model("faux-1", 100)],
        settings: Some(settings(json!({"images": {"autoResize": false}}))),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_reply("screenshot"), reply("done")]);

    harness
        .session
        .prompt("take a screenshot", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(tool_result_image(&harness), original);
}

#[tokio::test]
async fn uses_the_model_selected_by_before_agent_start_for_image_normalization() {
    let strict: Arc<Mutex<Option<Arc<Model>>>> = Arc::default();
    let slot = strict.clone();
    let harness = create_harness(HarnessOptions {
        models: vec![
            FauxModelDefinition {
                id: "wide".into(),
                ..Default::default()
            },
            limited_model("strict", 100),
        ],
        extension_factories: vec![factory(move |api| {
            let (slot, handle) = (slot.clone(), api.clone());
            api.on::<BeforeAgentStartEvent>(move |_event, _ctx| {
                let (slot, handle) = (slot.clone(), handle.clone());
                Box::pin(async move {
                    let model = slot.lock().clone().expect("strict model");
                    handle.set_model(model).await?;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    *strict.lock() = harness.faux.get_model(Some("strict"));
    harness.set_responses(vec![reply("done") as FauxResponseStep]);

    harness
        .session
        .prompt(
            "inspect",
            PromptOptions {
                images: Some(vec![ImageContent {
                    data: png_base64(400, 400),
                    mime_type: "image/png".into(),
                }]),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(harness.session.model().unwrap().id, "strict");
    let user: Value = harness
        .session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["role"] == "user")
        .unwrap();
    let data = user["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|block| block["type"] == "image")
        .and_then(|block| block["data"].as_str())
        .unwrap()
        .to_owned();
    let (width, height) = dimensions(&data);
    assert!(width <= 100 && height <= 100, "{width}x{height}");
}

#[test]
fn models_json_image_resize_limits_reach_the_inner_model() {
    let configured: pixy_core::core::model_config::ConfiguredModel =
        serde_json::from_value(serde_json::json!({
            "id": "m", "name": "m", "provider": "p", "api": "openai-completions",
            "baseUrl": "https://example.invalid", "reasoning": false, "input": ["text", "image"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 1000, "maxTokens": 100,
            "inputLimits": {"images": {"resize": {"maxWidth": 64, "maxHeight": 64}}}
        }))
        .unwrap();
    let resize = configured
        .model
        .input_limits
        .as_ref()
        .and_then(|limits| limits.images.as_ref())
        .and_then(|images| images.resize.as_ref())
        .expect("the resize profile must be on the inner model");
    assert_eq!(resize.max_width, Some(64));
}
