use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;
use pixy_ai::types::ImageContent;
use pixy_core::core::{extensions::*, session_environment::SessionEnvironment};

fn environment() -> SessionEnvironment {
    SessionEnvironment::new("/work", "/home", |_| None)
}

fn runner_with(sources: &[&str]) -> (tempfile::TempDir, Arc<ExtensionRunner>) {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let path = dir.path().join(format!("e{index}.js"));
            fs::write(&path, source).unwrap();
            path
        })
        .collect();
    let loaded = load_extensions(&paths, Path::new("/work"), &environment());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    (dir, loaded.runner)
}

fn input(text: &str, source: InputSource, behavior: Option<StreamingBehavior>) -> InputEvent {
    InputEvent {
        text: text.to_owned(),
        images: None,
        source,
        streaming_behavior: behavior,
    }
}

fn image(data: &str, mime_type: &str) -> ImageContent {
    ImageContent {
        data: data.to_owned(),
        mime_type: mime_type.to_owned(),
    }
}

fn transformed(result: InputEventResult) -> (String, Option<Vec<(String, String)>>) {
    match result {
        InputEventResult::Transform { text, images } => (
            text,
            images.map(|images| {
                images
                    .iter()
                    .map(|image| (image.data.clone(), image.mime_type.clone()))
                    .collect()
            }),
        ),
        other => panic!("expected a transform, got {other:?}"),
    }
}

#[tokio::test]
async fn returns_continue_when_no_handlers_undefined_return_or_explicit_continue() {
    let (_dir, runner) = runner_with(&[]);
    assert!(matches!(
        runner
            .emit_input(input("x", InputSource::Interactive, None))
            .await,
        InputEventResult::Continue
    ));
    for source in [
        r#"export default p => p.on("input", async () => {});"#,
        r#"export default p => p.on("input", async () => ({ action: "continue" }));"#,
    ] {
        let (_dir, runner) = runner_with(&[source]);
        assert!(matches!(
            runner
                .emit_input(input("x", InputSource::Interactive, None))
                .await,
            InputEventResult::Continue
        ));
    }
}

#[tokio::test]
async fn transforms_text_and_preserves_images_when_omitted() {
    let (_dir, runner) = runner_with(&[
        r#"export default p => p.on("input", async e => ({ action: "transform", text: "T:" + e.text }));"#,
    ]);
    let mut event = input("hi", InputSource::Interactive, None);
    event.images = Some(Arc::new(vec![image("orig", "image/png")]));
    let (text, images) = transformed(runner.emit_input(event).await);
    assert_eq!(text, "T:hi");
    assert_eq!(
        images,
        Some(vec![("orig".to_owned(), "image/png".to_owned())])
    );
}

#[tokio::test]
async fn transforms_and_replaces_images_when_provided() {
    let (_dir, runner) = runner_with(&[
        r#"export default p => p.on("input", async () => ({ action: "transform", text: "X", images: [{ type: "image", data: "new", mimeType: "image/jpeg" }] }));"#,
    ]);
    let mut event = input("hi", InputSource::Interactive, None);
    event.images = Some(Arc::new(vec![image("orig", "image/png")]));
    let (text, images) = transformed(runner.emit_input(event).await);
    assert_eq!(text, "X");
    assert_eq!(
        images,
        Some(vec![("new".to_owned(), "image/jpeg".to_owned())])
    );
}

#[tokio::test]
async fn chains_transforms_across_multiple_handlers() {
    let (_dir, runner) = runner_with(&[
        r#"export default p => p.on("input", async e => ({ action: "transform", text: e.text + "[1]" }));"#,
        r#"export default p => p.on("input", async e => ({ action: "transform", text: e.text + "[2]" }));"#,
    ]);
    let (text, images) = transformed(
        runner
            .emit_input(input("X", InputSource::Interactive, None))
            .await,
    );
    assert_eq!(text, "X[1][2]");
    assert_eq!(images, None);
}

#[tokio::test]
async fn short_circuits_on_handled_and_skips_subsequent_handlers() {
    let (_dir, runner) = runner_with(&[
        r#"export default p => p.on("input", async () => ({ action: "handled" }));"#,
    ]);
    let reached = Arc::new(AtomicBool::new(false));
    let flag = reached.clone();
    runner
        .register_extension("second", move |api| {
            let flag = flag.clone();
            api.on::<InputEvent>(move |_, _| {
                flag.store(true, Ordering::SeqCst);
                Box::pin(async { Ok(None) })
            })?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        runner
            .emit_input(input("X", InputSource::Interactive, None))
            .await,
        InputEventResult::Handled
    ));
    assert!(!reached.load(Ordering::SeqCst));
}

#[tokio::test]
async fn passes_source_correctly_for_all_source_types() {
    let (_dir, runner) = runner_with(&[
        r#"export default p => p.on("input", async e => ({ action: "transform", text: e.source }));"#,
    ]);
    for (source, expected) in [
        (InputSource::Interactive, "interactive"),
        (InputSource::Rpc, "rpc"),
        (InputSource::Extension, "extension"),
    ] {
        let (text, _) = transformed(runner.emit_input(input("x", source, None)).await);
        assert_eq!(text, expected);
    }
}

#[tokio::test]
async fn passes_streaming_behavior_correctly() {
    let (_dir, runner) = runner_with(&[
        r#"export default p => p.on("input", async e => ({ action: "transform", text: String(e.streamingBehavior) }));"#,
    ]);
    for (behavior, expected) in [
        (Some(StreamingBehavior::Steer), "steer"),
        (Some(StreamingBehavior::FollowUp), "followUp"),
        (None, "undefined"),
    ] {
        let (text, _) = transformed(
            runner
                .emit_input(input("x", InputSource::Interactive, behavior))
                .await,
        );
        assert_eq!(text, expected);
    }
}

#[tokio::test]
async fn catches_handler_errors_and_continues() {
    let (_dir, runner) = runner_with(&[
        r#"export default p => p.on("input", async () => { throw new Error("boom"); });"#,
    ]);
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = errors.clone();
    runner.on_error(move |error| captured.lock().push(error.error.clone()));
    assert!(matches!(
        runner
            .emit_input(input("x", InputSource::Interactive, None))
            .await,
        InputEventResult::Continue
    ));
    assert!(
        errors.lock().iter().any(|error| error.contains("boom")),
        "{:?}",
        errors.lock()
    );
}

#[tokio::test]
async fn has_handlers_returns_the_correct_value() {
    let (_dir, empty) = runner_with(&[]);
    assert!(!empty.has_handlers::<InputEvent>());
    let (_dir, handled) = runner_with(&[r#"export default p => p.on("input", async () => {});"#]);
    assert!(handled.has_handlers::<InputEvent>());
}
