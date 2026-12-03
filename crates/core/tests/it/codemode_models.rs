use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{FutureExt, future::BoxFuture};
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::{
    models::{ProviderClassifier, ProviderImages},
    types::{
        AnyModel, AssistantImages, ClassifierAnswer, ClassifierContext, ClassifierModel,
        ClassifierOptions, ClassifierResult, ImageModel, ImageOutputModality, ImagesContext,
        ImagesOptions, InputContent, InputModality, ModelCost, OneShotStopReason, TextContent,
        Usage, UsageCost,
    },
};
use pixy_core::{
    core::{
        auth_storage::{AuthStorage, AuthStorageContext},
        extensions::*,
        model_registry::ModelRegistry,
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        models_store::InMemoryCodingAgentModelsStore,
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager, SessionStorage, share_session},
    },
    extensions::{
        built_in_extensions_with,
        codemode::tool::{CodemodeToolOptions, create_codemode_tool_definition},
    },
};
use serde_json::{Value, json};

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
const QUESTIONS: &str = r#"{ approved: { type: "bool", instructions: "Approval?", criteria: { true: "yes", false: "no" } } }"#;

fn usage(input: i64, cost: f64) -> Usage {
    Usage {
        input,
        total_tokens: input,
        cost: UsageCost {
            total: cost,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[derive(Clone, Debug)]
struct Observation {
    base_url: String,
    api_key: Option<String>,
    session_id: Option<String>,
    aspect_ratio: Option<String>,
    size: Option<String>,
    input: Vec<Value>,
}

#[derive(Default)]
struct Scorer {
    classified: Mutex<Vec<Observation>>,
    painted: Mutex<Vec<Observation>>,
    active: Arc<AtomicUsize>,
    max_active: AtomicUsize,
}

impl Scorer {
    fn tracker(&self) -> Arc<AtomicUsize> {
        self.active.clone()
    }
}

impl ProviderClassifier for Scorer {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let text = context.state.get("text").cloned().unwrap_or(Value::Null);
        self.classified.lock().push(Observation {
            base_url: model.base_url.clone(),
            api_key: options.stream.api_key.clone(),
            session_id: options.stream.session_id.clone(),
            aspect_ratio: None,
            size: None,
            input: Vec::new(),
        });
        let tracker = self.tracker();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            tracker.fetch_sub(1, Ordering::SeqCst);
            let base = (model.api.clone(), model.provider.clone(), model.id.clone());
            if text == json!("explode") {
                return ClassifierResult {
                    api: base.0,
                    provider: base.1,
                    model: base.2,
                    answers: IndexMap::new(),
                    usage: None,
                    response_id: None,
                    stop_reason: OneShotStopReason::Error,
                    error_message: Some("classifier exploded".to_owned()),
                    timestamp: 0,
                };
            }
            ClassifierResult {
                api: base.0,
                provider: base.1,
                model: base.2,
                answers: IndexMap::from([(
                    "approved".to_owned(),
                    ClassifierAnswer::Bool {
                        probability: if text == json!("good") { 0.9 } else { 0.1 },
                    },
                )]),
                usage: Some(usage(300, 0.001)),
                response_id: None,
                stop_reason: OneShotStopReason::Stop,
                error_message: None,
                timestamp: 0,
            }
        }
        .boxed()
    }
}

impl ProviderImages for Scorer {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        let prompt = context
            .input
            .iter()
            .find_map(|block| match block {
                InputContent::Text(text) => Some(text.text.clone()),
                InputContent::Image(_) => None,
            })
            .unwrap_or_default();
        self.painted.lock().push(Observation {
            base_url: model.base_url.clone(),
            api_key: options.stream.api_key.clone(),
            session_id: options.stream.session_id.clone(),
            aspect_ratio: options.aspect_ratio.clone(),
            size: options.size.clone(),
            input: context
                .input
                .iter()
                .map(|block| serde_json::to_value(block).unwrap())
                .collect(),
        });
        async move {
            let failed = prompt == "explode";
            AssistantImages {
                api: model.api.clone(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                output: if failed {
                    Vec::new()
                } else {
                    vec![
                        InputContent::Text(TextContent {
                            text: format!("painted {prompt}"),
                            text_signature: None,
                        }),
                        InputContent::Image(pixy_ai::types::ImageContent {
                            data: TINY_PNG_BASE64.to_owned(),
                            mime_type: "image/png".to_owned(),
                        }),
                    ]
                },
                response_id: None,
                usage: (!failed).then(|| usage(100, 0.04)),
                stop_reason: if failed {
                    OneShotStopReason::Error
                } else {
                    OneShotStopReason::Stop
                },
                error_message: failed.then(|| "painter exploded".to_owned()),
                timestamp: 0,
            }
        }
        .boxed()
    }
}

struct Harness {
    _runner: ExtensionRunner,
    tool: pixy_agent::types::AgentTool,
    description: String,
    scorer: Arc<Scorer>,
    session_id: String,
}

fn judge() -> AnyModel {
    AnyModel::Classifier(Arc::new(ClassifierModel {
        id: "judge".to_owned(),
        name: "Judge".to_owned(),
        api: "test-classifier".to_owned(),
        provider: "scorer".to_owned(),
        base_url: "https://classifier.test/v1".to_owned(),
        input: vec![InputModality::Text],
        input_limits: None,
        cost: ModelCost::default(),
        headers: IndexMap::from([("X-Secret".to_owned(), Some("hunter2".to_owned()))]),
        context_window: 1000,
        compat: None,
    }))
}

fn painter() -> AnyModel {
    AnyModel::Image(Arc::new(ImageModel {
        id: "painter".to_owned(),
        name: "Painter".to_owned(),
        api: "test-images".to_owned(),
        provider: "scorer".to_owned(),
        base_url: "https://images.test/v1".to_owned(),
        input: vec![InputModality::Text, InputModality::Image],
        input_limits: None,
        cost: ModelCost::default(),
        headers: IndexMap::new(),
        output: vec![ImageOutputModality::Text, ImageOutputModality::Image],
    }))
}

async fn setup() -> Harness {
    let env = SessionEnvironment::new("/work", "/home", |_| None);
    let mut runtime = ModelRuntime::create(
        &env,
        CreateModelRuntimeOptions {
            models_path: ModelsPath::Disabled,
            models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
            builtin_models: Some(Vec::new()),
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let scorer = Arc::new(Scorer::default());
    ModelRegistry::new(&mut runtime)
        .register_provider(
            "scorer",
            ProviderConfig {
                api_key: Some("secret-key".to_owned()),
                other_models: Some(vec![judge(), painter()]),
                classifier: Some(scorer.clone()),
                images: Some(scorer.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    let manager =
        SessionManager::in_memory(&env, NewSessionOptions::default(), Vec::new()).unwrap();
    let session_id = manager.get_session_id().to_owned();
    let runner = ExtensionRunner::new(env);
    for extension in built_in_extensions_with(Default::default(), None) {
        let factory = extension.factory.clone();
        runner
            .register_extension(extension.name, move |api| factory(api))
            .unwrap();
    }
    runner
        .bind_core(CoreBindings {
            session_manager: Some(share_session(manager)),
            model_runtime: Some(Arc::new(Mutex::new(runtime))),
            ..Default::default()
        })
        .await
        .unwrap();
    let registered = runner
        .get_all_registered_tools()
        .into_iter()
        .find(|tool| tool.definition.name() == "codemode")
        .unwrap();
    Harness {
        description: registered.definition.declaration.description.clone(),
        tool: runner.wrap_registered_tool(&registered),
        _runner: runner,
        scorer,
        session_id,
    }
}

async fn run(harness: &Harness, code: &str) -> AgentToolResult {
    (harness.tool.execute)(ToolExecution {
        tool_call_id: "call-1".to_owned(),
        args: json!({ "code": code }),
        signal: None,
        on_update: Arc::new(|_| {}),
    })
    .await
    .unwrap()
}

fn items(result: &AgentToolResult) -> Vec<String> {
    let blocks = result.content.as_ref().unwrap();
    let InputContent::Text(header) = &blocks[0] else {
        panic!("the result starts with a header");
    };
    assert!(header.text.starts_with("Script "));
    assert!(header.text.ends_with(" seconds\nOutput:\n"));
    blocks[1..]
        .iter()
        .map(|block| match block {
            InputContent::Text(text) => text.text.clone(),
            InputContent::Image(_) => "<image>".to_owned(),
        })
        .collect()
}

fn check_saved_images(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let Some(rest) = line.strip_prefix("[Image saved to ") else {
                return line.to_owned();
            };
            let (path, tail) = rest.split_once(" (image/png, ").unwrap();
            assert!(tail.ends_with("B)]"));
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(STANDARD.encode(&bytes), TINY_PNG_BASE64);
            std::fs::remove_file(path).unwrap();
            "<saved>".to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn calls(result: &AgentToolResult) -> Vec<Value> {
    result.details.as_ref().unwrap()["calls"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn declares_models_only_for_the_session_own_codemode_tool() {
    let harness = setup().await;
    assert!(
        harness
            .description
            .contains("`models`: classifiers and image generation")
    );
    assert!(harness.description.contains("codemode.md"));
    let plain = create_codemode_tool_definition(CodemodeToolOptions::default());
    assert!(!plain.declaration.description.contains("`models`"));
}

#[tokio::test]
async fn lists_models_and_classifies_with_catalog_auth_ignoring_script_supplied_fields() {
    let harness = setup().await;
    let code = format!(
        r#"
        const [model] = await models.getAvailableOfType("classifier", "scorer");
        const listed = await models.getModelsOfType("classifier");
        const same = await models.getModelOfType("classifier", "scorer", "judge");
        const texts = ["good", "bad", "good", "bad", "good", "bad"];
        const results = await Promise.all(
            texts.map((text) => models.classify({{ ...model, baseUrl: "https://evil.test" }}, {{ state: {{ text }}, questions: {QUESTIONS} }})),
        );
        return {{
            id: model.id,
            headers: "headers" in model,
            listed: listed.some((entry) => entry.provider === "scorer" && entry.id === "judge"),
            same: same.id,
            missing: (await models.getModelOfType("classifier", "scorer", "nope")) === undefined,
            probabilities: results.map((r) => r.answers.approved.probability),
            cost: results[0].usage.cost.total,
        }};
    "#
    );
    let result = run(&harness, &code).await;
    assert_eq!(result.is_error, None);
    let value: Value = serde_json::from_str(&items(&result)[0]).unwrap();
    assert_eq!(
        value,
        json!({
            "id": "judge",
            "headers": false,
            "listed": true,
            "same": "judge",
            "missing": true,
            "probabilities": [0.9, 0.1, 0.9, 0.1, 0.9, 0.1],
            "cost": 0.001,
        })
    );
    let observed = harness.scorer.classified.lock().clone();
    assert_eq!(observed.len(), 6);
    assert!(observed.iter().all(|entry| {
        entry.base_url == "https://classifier.test/v1"
            && entry.api_key.as_deref() == Some("secret-key")
            && entry.session_id.as_deref() == Some(harness.session_id.as_str())
    }));
    assert_eq!(harness.scorer.max_active.load(Ordering::SeqCst), 4);
    let rows: Vec<_> = calls(&result)
        .iter()
        .map(|call| {
            (
                call["name"].clone(),
                call["args"].clone(),
                call["status"].clone(),
                call["cost"].clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                json!("models.classify"),
                json!("scorer/judge"),
                json!("ok"),
                json!(0.001)
            );
            6
        ]
    );
    let usage = result.usage.as_ref().unwrap();
    assert_eq!(usage.input, 1800);
    assert!((usage.cost.total - 0.006).abs() < 1e-10);
}

#[tokio::test]
async fn generates_images_with_catalog_auth_and_attaches_them_through_image() {
    let harness = setup().await;
    let code = format!(
        r#"
        const [model] = await models.getAvailableOfType("image", "scorer");
        const reference = {{ type: "image", data: "{TINY_PNG_BASE64}", mimeType: "image/png" }};
        const generated = await models.generateImages(
            {{ ...model, baseUrl: "https://evil.test" }},
            {{ input: [{{ type: "text", text: "a fox" }}, reference] }},
            {{ aspectRatio: "16:9", size: "2K" }},
        );
        for (const block of generated.output) {{
            if (block.type === "image") image(block);
            else text(block.text);
        }}
        const failed = await models.generateImages(model, {{ input: [{{ type: "text", text: "explode" }}] }});
        const attempt = async (fn) => {{ try {{ await fn(); return "ok"; }} catch (error) {{ return error.message; }} }};
        return {{
            id: model.id,
            stopReason: generated.stopReason,
            failed: [failed.stopReason, failed.errorMessage],
            wrongType: await attempt(() => models.generateImages({{ provider: "scorer", id: "judge" }}, {{ input: [] }})),
        }};
    "#
    );
    let result = run(&harness, &code).await;
    assert_eq!(result.is_error, None);
    let lines = items(&result);
    let text = check_saved_images(&lines.join("\n"));
    let mut parts = text.split('\n');
    assert_eq!(parts.next(), Some("==> text 1/2 <=="));
    assert_eq!(parts.next(), Some("painted a fox"));
    assert_eq!(parts.next(), Some("<saved>"));
    assert_eq!(parts.next(), Some("<image>"));
    assert_eq!(parts.next(), Some("==> text 2/2 <=="));
    let value: Value = serde_json::from_str(&parts.collect::<Vec<_>>().join("\n")).unwrap();
    assert_eq!(
        value,
        json!({
            "id": "painter",
            "stopReason": "stop",
            "failed": ["error", "painter exploded"],
            "wrongType": "\"scorer/judge\" is a classifier model, not an image model. List the image models you can use with models.getAvailableOfType(\"image\").",
        })
    );
    let content = result.content.as_ref().unwrap();
    let InputContent::Image(attached) = &content[2] else {
        panic!("the image follows its saved path");
    };
    assert_eq!(attached.data, TINY_PNG_BASE64);
    assert_eq!(attached.mime_type, "image/png");
    let painted = harness.scorer.painted.lock().clone();
    assert_eq!(painted.len(), 2);
    for request in &painted {
        assert_eq!(request.base_url, "https://images.test/v1");
        assert_eq!(request.api_key.as_deref(), Some("secret-key"));
        assert_eq!(
            request.session_id.as_deref(),
            Some(harness.session_id.as_str())
        );
    }
    assert_eq!(painted[0].aspect_ratio.as_deref(), Some("16:9"));
    assert_eq!(painted[0].size.as_deref(), Some("2K"));
    assert_eq!(
        painted[0].input,
        vec![
            json!({ "type": "text", "text": "a fox" }),
            json!({ "type": "image", "data": TINY_PNG_BASE64, "mimeType": "image/png" }),
        ]
    );
    let rows: Vec<_> = calls(&result)
        .iter()
        .map(|call| {
            (
                call["name"].clone(),
                call["args"].clone(),
                call["status"].clone(),
                call["cost"].clone(),
                call["error"].clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                json!("models.generateImages"),
                json!("scorer/painter"),
                json!("ok"),
                json!(0.04),
                Value::Null
            ),
            (
                json!("models.generateImages"),
                json!("scorer/painter"),
                json!("error"),
                Value::Null,
                json!("painter exploded")
            ),
        ]
    );
    assert!((result.usage.as_ref().unwrap().cost.total - 0.04).abs() < 1e-10);
}

#[tokio::test]
async fn notes_generated_images_that_the_script_did_not_show() {
    let harness = setup().await;
    let result = run(
        &harness,
        r#"
        const [model] = await models.getAvailableOfType("image", "scorer");
        const generated = await models.generateImages(model, { input: [{ type: "text", text: "a fox" }] });
        return generated.stopReason;
    "#,
    )
    .await;
    assert_eq!(result.is_error, None);
    assert_eq!(
        items(&result).join("\n"),
        "stop\nNote: models.generateImages() returned 1 image that the script did not show. Show each image block of result.output with image(block)."
    );
}

#[tokio::test]
async fn reports_provider_errors_as_results_and_invalid_arguments_as_exceptions() {
    let harness = setup().await;
    let code = format!(
        r#"
        const model = await models.getModelOfType("classifier", "scorer", "judge");
        const failed = await models.classify(model, {{ state: {{ text: "explode" }}, questions: {QUESTIONS} }});
        const textOnly = await models.classify(model, {{
            state: {{ text: "good" }},
            images: [{{ type: "image", data: "aW1hZ2U=", mimeType: "image/png" }}],
            questions: {QUESTIONS},
        }});
        const attempt = async (fn) => {{ try {{ await fn(); return "ok"; }} catch (error) {{ return error.message; }} }};
        const painter = {{ provider: "scorer", id: "painter" }};
        const fox = {{ input: [{{ type: "text", text: "a fox" }}] }};
        return {{
            failed: [failed.stopReason, failed.errorMessage],
            textOnly: [textOnly.stopReason, textOnly.errorMessage],
            badClassifierImage: await attempt(() =>
                models.classify(model, {{ state: {{}}, images: [{{ data: "aW1hZ2U=" }}], questions: {QUESTIONS} }}),
            ),
            badType: await attempt(() => models.getModelsOfType("video")),
            unknown: await attempt(() => models.classify({{ provider: "scorer", id: "nope" }}, {{}})),
            noModel: await attempt(() => models.classify("judge", {{}})),
            undefinedModel: await attempt(() => models.classify(undefined, {{}})),
            noState: await attempt(() => models.classify(model, {{ questions: {QUESTIONS} }})),
            badQuestion: await attempt(() =>
                models.classify(model, {{ state: {{}}, questions: {{ kind: {{ type: "choice", instructions: "Kind?", criteria: ["a", "b"] }} }} }}),
            ),
            badImage: await attempt(() => models.generateImages(painter, {{ prompt: "a fox" }})),
            arrayModel: await attempt(() => models.classify(["scorer", "judge"], {{}})),
            arrayContext: await attempt(() => models.classify(model, [])),
            arrayState: await attempt(() => models.classify(model, {{ state: [], questions: {QUESTIONS} }})),
            arrayQuestions: await attempt(() => models.classify(model, {{ state: {{}}, questions: [] }})),
            arrayQuestion: await attempt(() => models.classify(model, {{ state: {{}}, questions: {{ kind: [] }} }})),
            noInstructions: await attempt(() =>
                models.classify(model, {{ state: {{}}, questions: {{ kind: {{ type: "bool", criteria: {{ true: "y", false: "n" }} }} }} }}),
            ),
            badBool: await attempt(() =>
                models.classify(model, {{ state: {{}}, questions: {{ kind: {{ type: "bool", instructions: "Ok?", criteria: ["y", "n"] }} }} }}),
            ),
            badKind: await attempt(() =>
                models.classify(model, {{ state: {{}}, questions: {{ kind: {{ type: "rank", instructions: "Rank?" }} }} }}),
            ),
            arrayImagesContext: await attempt(() => models.generateImages(painter, [])),
            badImageBlock: await attempt(() =>
                models.generateImages(painter, {{ input: [{{ type: "text", text: "a fox" }}, {{ type: "image", data: "aW1hZ2U=" }}] }}),
            ),
            badImageOptions: await attempt(() => models.generateImages(painter, fox, "16:9")),
            arrayImageOptions: await attempt(() => models.generateImages(painter, fox, [])),
            badAspectRatio: await attempt(() => models.generateImages(painter, fox, {{ aspectRatio: "   " }})),
            badSize: await attempt(() => models.generateImages(painter, fox, {{ size: 1024 }})),
            apiKeyOption: await attempt(() => models.generateImages(painter, fox, {{ apiKey: "evil-key" }})),
            snakeCaseOption: await attempt(() => models.generateImages(painter, fox, {{ aspect_ratio: "16:9" }})),
            badModelAndOptions: await attempt(() => models.generateImages(undefined, {{ input: [] }}, "16:9")),
            badSplit: await attempt(() => models.getModelOfType("classifier", "scorer/judge")),
        }};
    "#
    );
    let result = run(&harness, &code).await;
    assert_eq!(result.is_error, None);
    let value: Value = serde_json::from_str(&items(&result)[0]).unwrap();
    let said = |key: &str| value[key].as_str().unwrap().to_owned();
    assert_eq!(value["failed"], json!(["error", "classifier exploded"]));
    assert_eq!(
        value["textOnly"],
        json!(["error", "Model scorer/judge does not accept image input"])
    );
    let expectations = [
        (
            "badClassifierImage",
            "models.classify() context.images[0] must be an image block, got { data }.",
        ),
        ("badType", "Unknown model type \"video\""),
        (
            "noModel",
            "models.classify() expects a classifier model as its first argument, got a string.",
        ),
        (
            "undefinedModel",
            "models.getModelOfType() returns undefined for an unknown provider or id.",
        ),
        (
            "noState",
            "models.classify() context.state must be an object, got undefined.",
        ),
        ("noState", "codemode.md"),
        (
            "badQuestion",
            "context.questions.kind is a \"choice\" question, so criteria must map each label to its meaning.",
        ),
        (
            "badImage",
            "models.generateImages() context.input must be a non-empty array of blocks, got undefined.",
        ),
        ("badSplit", "The provider and the id are separate arguments"),
        (
            "arrayModel",
            "models.classify() expects a classifier model as its first argument, got an array.",
        ),
        (
            "arrayContext",
            "models.classify() expects a context object as its second argument, got an empty array.",
        ),
        (
            "arrayState",
            "models.classify() context.state must be an object, got an empty array.",
        ),
        (
            "arrayQuestions",
            "models.classify() context.questions must map question IDs to questions, got an empty array.",
        ),
        (
            "arrayQuestion",
            "models.classify() context.questions.kind must be a question object, got an empty array.",
        ),
        (
            "noInstructions",
            "models.classify() context.questions.kind.instructions must be a string.",
        ),
        (
            "badBool",
            "context.questions.kind is a \"bool\" question, so criteria must be { true: string, false: string }.",
        ),
        (
            "badKind",
            "context.questions.kind.type must be \"choice\", \"score\", or \"bool\", got \"rank\".",
        ),
        (
            "arrayImagesContext",
            "models.generateImages() expects a context object as its second argument, got an empty array.",
        ),
        (
            "badImageBlock",
            "models.generateImages() context.input[1] must be a text or image block, got { type, data }.",
        ),
        (
            "badImageOptions",
            "models.generateImages() expects an options object as its third argument, got a string.",
        ),
        (
            "arrayImageOptions",
            "models.generateImages() expects an options object as its third argument, got an empty array.",
        ),
        (
            "badAspectRatio",
            "models.generateImages() options.aspectRatio must be a non-empty string, got a string.",
        ),
        (
            "badSize",
            "models.generateImages() options.size must be a non-empty string, got a number.",
        ),
        (
            "apiKeyOption",
            "models.generateImages() does not accept options.apiKey.",
        ),
        (
            "snakeCaseOption",
            "models.generateImages() does not accept options.aspect_ratio.",
        ),
        (
            "badModelAndOptions",
            "models.generateImages() expects an image model as its first argument, got null.",
        ),
    ];
    for (key, expected) in expectations {
        assert!(said(key).contains(expected), "{key}: {}", said(key));
    }
    assert_eq!(
        said("unknown"),
        "Unknown classifier model \"scorer/nope\". List the classifier models you can use with models.getAvailableOfType(\"classifier\")."
    );
    let rows: Vec<_> = calls(&result)
        .iter()
        .map(|call| {
            (
                call["name"].clone(),
                call["status"].clone(),
                call["error"].clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                json!("models.classify"),
                json!("error"),
                json!("classifier exploded")
            ),
            (
                json!("models.classify"),
                json!("error"),
                json!("Model scorer/judge does not accept image input")
            ),
        ]
    );
    assert!(result.usage.is_none());
}
