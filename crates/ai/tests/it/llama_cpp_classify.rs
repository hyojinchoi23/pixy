use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use pixy_ai::{
    api::llama_cpp_classify::{
        answer_from_probabilities, classify, label_probabilities, llama_server_root,
        peak_confidence, render_question,
    },
    session_resources::SessionResources,
    types::{
        ClassifierAnswer, ClassifierModel, ClassifierOptions, ClassifierQuestion,
        OneShotStopReason, StreamError, StreamHooks,
    },
    utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    fetch::response,
    support::one_shot::{Observed, classifier_context, classifier_model},
};

fn model() -> Arc<ClassifierModel> {
    classifier_model(json!({
        "id": "qwen", "name": "qwen", "api": "llama-cpp-classify", "provider": "llama.cpp",
        "baseUrl": "http://llama.test:9931/v1", "input": ["text"], "contextWindow": 32768,
    }))
}

struct Recorded {
    url: String,
    body: Value,
    headers: HttpHeaders,
}

type NextFn = Box<dyn Fn(&str, usize) -> Vec<(String, f64)> + Send + Sync>;
type TemplateFn = Box<dyn Fn(&[(String, String)]) -> String + Send + Sync>;
type TokenizeFn = Box<dyn Fn(&str) -> Vec<i64> + Send + Sync>;

struct FakeServer {
    requests: Mutex<Vec<Recorded>>,
    next: NextFn,
    template: Option<TemplateFn>,
    tokenize: TokenizeFn,
}

fn char_tokens(content: &str) -> Vec<i64> {
    content
        .chars()
        .map(|character| i64::from(u32::from(character)))
        .collect()
}

fn word_tokens(content: &str) -> Vec<i64> {
    fn flush(current: &mut String, tokens: &mut Vec<i64>) {
        match current.as_str() {
            "" => {}
            "Yes" => tokens.push(89),
            "No" => tokens.push(78),
            text => tokens.extend(char_tokens(text)),
        }
        current.clear();
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    for character in content.chars() {
        if character == '\n' {
            flush(&mut current, &mut tokens);
            tokens.push(10);
        } else {
            current.push(character);
        }
    }
    flush(&mut current, &mut tokens);
    tokens
}

impl FakeServer {
    fn new() -> Self {
        Self {
            requests: Mutex::default(),
            next: Box::new(|_, _| vec![("A".into(), -0.1), ("B".into(), -2.5)]),
            template: None,
            tokenize: Box::new(char_tokens),
        }
    }

    fn next(
        mut self,
        next: impl Fn(&str, usize) -> Vec<(String, f64)> + Send + Sync + 'static,
    ) -> Self {
        self.next = Box::new(next);
        self
    }

    fn tokenize(mut self, tokenize: impl Fn(&str) -> Vec<i64> + Send + Sync + 'static) -> Self {
        self.tokenize = Box::new(tokenize);
        self
    }

    fn template(
        mut self,
        template: impl Fn(&[(String, String)]) -> String + Send + Sync + 'static,
    ) -> Self {
        self.template = Some(Box::new(template));
        self
    }

    fn urls(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .map(|request| request.url.clone())
            .collect()
    }

    fn count(&self, suffix: &str) -> usize {
        self.urls()
            .iter()
            .filter(|url| url.ends_with(suffix))
            .count()
    }

    fn completion(&self) -> Option<Value> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .find(|request| request.url.ends_with("/completion"))
            .map(|request| request.body.clone())
    }

    fn depths(&self) -> Vec<u64> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .filter(|request| request.url.ends_with("/completion"))
            .map(|request| request.body["n_probs"].as_u64().expect("depth"))
            .collect()
    }

    fn handle(&self, request: &HttpRequest) -> HttpResponse {
        self.requests.lock().expect("requests").push(Recorded {
            url: request.url.clone(),
            body: request.body.clone(),
            headers: request.headers.clone(),
        });
        let path = request.url.rsplit_once(':').map_or("", |(_, rest)| {
            rest.find('/').map_or("", |index| &rest[index..])
        });
        match path {
            "/tokenize" => {
                let content = request.body["content"].as_str().unwrap_or_default();
                response(200, json!({"tokens": (self.tokenize)(content)}).to_string())
            }
            "/apply-template" => {
                let messages: Vec<(String, String)> = request.body["messages"]
                    .as_array()
                    .expect("messages")
                    .iter()
                    .map(|message| {
                        (
                            message["role"].as_str().unwrap_or_default().to_owned(),
                            message["content"].as_str().unwrap_or_default().to_owned(),
                        )
                    })
                    .collect();
                let prompt = match &self.template {
                    Some(template) => template(&messages),
                    None => {
                        let body: String = messages
                            .iter()
                            .map(|(role, content)| format!("<|{role}|>\n{content}\n"))
                            .collect();
                        format!("{body}<|assistant|>\n")
                    }
                };
                response(200, json!({"prompt": prompt}).to_string())
            }
            "/completion" => {
                let prompt = request.body["prompt"].as_str().unwrap_or_default();
                let depth = request.body["n_probs"].as_u64().unwrap_or_default() as usize;
                let top: Vec<Value> = (self.next)(prompt, depth)
                    .into_iter()
                    .map(|(token, logprob)| {
                        json!({
                            "id": token.chars().next().map(u32::from),
                            "token": token, "bytes": [], "logprob": logprob,
                        })
                    })
                    .collect();
                response(
                    200,
                    json!({"content": "A", "completion_probabilities": [{"id": 65, "token": "A", "top_logprobs": top}]})
                        .to_string(),
                )
            }
            _ => response(404, "not found"),
        }
    }
}

impl Fetch for FakeServer {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move { Ok(self.handle(request)) })
    }
}

fn answer_by_prompt(prompt: &str) -> Vec<(String, f64)> {
    let pairs: &[(&str, f64)] = if prompt.contains("Answer Yes or No.") {
        &[("Y", -0.05), ("N", -3.0)]
    } else if prompt.contains("Answer with one level number.") {
        &[("2", -0.2), ("1", -1.8), ("0", -4.0)]
    } else {
        &[("B", -0.3), ("A", -1.5), ("C", -3.0)]
    };
    pairs
        .iter()
        .map(|(token, logprob)| ((*token).to_owned(), *logprob))
        .collect()
}

fn context_value() -> Value {
    json!({
        "state": {"message": "Help! My payouts have been failing for 3 days."},
        "questions": {
            "team": {"type": "choice", "instructions": "Which team should handle this?",
                "criteria": {"billing": "Payments and refunds", "technical": "Bugs and outages", "sales": ""}},
            "urgent": {"type": "bool", "instructions": "Does this convey urgency?",
                "criteria": {"true": "The user needs help soon", "false": "No time pressure"}},
            "severity": {"type": "score", "instructions": "How severe is this?",
                "criteria": ["low", "medium", "high"]},
        },
    })
}

fn pick_context() -> Value {
    json!({"state": {}, "questions": {
        "pick": {"type": "choice", "instructions": "Pick one", "criteria": {"a": "", "b": ""}},
    }})
}

fn options(server: &Arc<FakeServer>) -> ClassifierOptions {
    let mut options = ClassifierOptions::default();
    options.stream.fetch = Some(server.clone() as Arc<dyn Fetch>);
    options
}

#[tokio::test]
async fn answers_choice_bool_and_score_questions_from_label_log_probabilities() {
    let server = Arc::new(
        FakeServer::new()
            .next(|prompt, _| answer_by_prompt(prompt))
            .tokenize(word_tokens),
    );
    let mut options = options(&server);
    options.stream.api_key = Some("local".into());

    let result = classify(model(), classifier_context(context_value()), options).await;

    assert_eq!(result.error_message, None);
    assert_eq!(result.stop_reason, OneShotStopReason::Stop);
    let choice = label_probabilities(&[-1.5, -0.3, -3.0], 1.0);
    assert_eq!(
        result.answers["team"],
        ClassifierAnswer::Choice {
            choice: "technical".into(),
            probabilities: [
                ("billing".to_owned(), choice[0]),
                ("technical".to_owned(), choice[1]),
                ("sales".to_owned(), choice[2]),
            ]
            .into(),
            confidence: peak_confidence(&choice),
        }
    );
    assert_eq!(
        result.answers["urgent"],
        ClassifierAnswer::Bool {
            probability: label_probabilities(&[-0.05, -3.0], 1.0)[0]
        }
    );
    let levels = label_probabilities(&[-4.0, -1.8, -0.2], 1.0);
    assert_eq!(
        result.answers["severity"],
        ClassifierAnswer::Score {
            score: levels[1] + 2.0 * levels[2],
            confidence: peak_confidence(&levels),
        }
    );
    for request in server.requests.lock().expect("requests").iter() {
        assert!(request.url.starts_with("http://llama.test:9931/"));
        assert_eq!(request.body["model"], "qwen");
        assert_eq!(request.headers["authorization"], "Bearer local");
    }
    let completion = server.completion().expect("completion");
    assert_eq!(completion["n_predict"], 1);
    assert_eq!(completion["n_probs"], 256);
    assert_eq!(completion["post_sampling_probs"], false);
    assert_eq!(completion["cache_prompt"], true);
    let template = server
        .requests
        .lock()
        .expect("requests")
        .iter()
        .find(|request| request.url.ends_with("/apply-template"))
        .map(|request| request.body.clone())
        .expect("template");
    assert_eq!(
        template["chat_template_kwargs"],
        json!({"enable_thinking": false})
    );
}

#[test]
fn repeats_the_state_around_all_questions_and_ends_with_this_questions_labels() {
    let context = classifier_context(context_value());
    let rendered = render_question(&context, "team").expect("rendered");
    let state = "State:\n{\n \"message\": \"Help! My payouts have been failing for 3 days.\"\n}";
    assert_eq!(rendered.labels, ["A", "B", "C"]);
    assert_eq!(rendered.keys, ["billing", "technical", "sales"]);
    assert_eq!(
        rendered.content,
        [
            state,
            "",
            "Task: answer each of the following questions about the state.",
            "",
            "Question: Which team should handle this?",
            "",
            "Options:",
            "- billing: Payments and refunds",
            "- technical: Bugs and outages",
            "- sales",
            "",
            "Question: Does this convey urgency?",
            "",
            "Yes means: The user needs help soon",
            "No means: No time pressure",
            "",
            "Question: How severe is this?",
            "",
            "Levels:",
            "0. low",
            "1. medium",
            "2. high",
            "",
            state,
            "",
            "Question: Which team should handle this?",
            "",
            "Options:",
            "A. billing: Payments and refunds",
            "B. technical: Bugs and outages",
            "C. sales",
            "",
            "Answer with one letter.",
        ]
        .join("\n")
    );
}

#[test]
fn shares_everything_before_the_final_question_across_the_questions_of_a_request() {
    let context = classifier_context(context_value());
    let prefix = |id: &str| {
        let content = render_question(&context, id).expect("rendered").content;
        content[..content.rfind("Question:").expect("question")].to_owned()
    };
    assert_eq!(prefix("urgent"), prefix("team"));
    assert_eq!(prefix("severity"), prefix("team"));
    assert!(
        render_question(&context, "urgent")
            .expect("rendered")
            .content
            .ends_with("No means: No time pressure\n\nAnswer Yes or No.")
    );
    assert!(
        render_question(&context, "severity")
            .expect("rendered")
            .content
            .ends_with("2. high\n\nAnswer with one level number.")
    );
}

#[tokio::test]
async fn divides_label_log_probabilities_by_the_temperature() {
    let server = Arc::new(FakeServer::new());
    let mut options = options(&server);
    options.stream.temperature = Some(2.0);

    let result = classify(model(), classifier_context(pick_context()), options).await;

    let expected = label_probabilities(&[-0.1 / 2.0, -2.5 / 2.0], 1.0);
    let ClassifierAnswer::Choice { probabilities, .. } = &result.answers["pick"] else {
        panic!("choice answer");
    };
    assert_eq!(probabilities["a"], expected[0]);
    assert_eq!(probabilities["b"], expected[1]);
    assert_eq!(label_probabilities(&[-0.1, -2.5], 2.0), expected);
}

#[tokio::test]
async fn rejects_non_positive_temperatures_before_sending_requests() {
    let server = Arc::new(FakeServer::new());
    let mut options = options(&server);
    options.stream.temperature = Some(0.0);

    let result = classify(model(), classifier_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(
        result
            .error_message
            .expect("message")
            .contains("Temperature must be a positive number, got 0")
    );
    assert!(server.urls().is_empty());
}

#[tokio::test]
async fn retries_deeper_readouts_when_a_label_is_missing_and_fails_without_inventing_zeros() {
    let deep = Arc::new(FakeServer::new().next(|_, depth| {
        if depth < 4096 {
            vec![("A".into(), -0.1)]
        } else {
            vec![("A".into(), -0.1), ("B".into(), -9.0)]
        }
    }));
    let recovered = classify(model(), classifier_context(pick_context()), options(&deep)).await;
    assert_eq!(recovered.stop_reason, OneShotStopReason::Stop);
    assert_eq!(deep.depths(), [256, 4096]);

    let never = Arc::new(FakeServer::new().next(|_, _| vec![("A".into(), -0.1)]));
    let failed = classify(model(), classifier_context(pick_context()), options(&never)).await;
    assert_eq!(failed.stop_reason, OneShotStopReason::Error);
    assert!(failed.answers.is_empty());
    assert!(
        failed
            .error_message
            .expect("message")
            .contains("did not rank labels B for pick within the top 32768 tokens")
    );
    assert_eq!(never.depths(), [256, 4096, 32768]);
}

#[tokio::test]
async fn closes_a_reasoning_block_the_template_leaves_open() {
    let server = Arc::new(FakeServer::new().template(|_| "<|assistant|>\n<think>".into()));

    classify(
        model(),
        classifier_context(pick_context()),
        options(&server),
    )
    .await;

    assert_eq!(
        server.completion().expect("completion")["prompt"],
        "<|assistant|>\n<think></think>"
    );
}

#[tokio::test]
async fn reads_labels_in_reply_position_and_rejects_labels_that_are_not_one_token() {
    let merging = Arc::new(FakeServer::new().tokenize(|content| {
        if content.starts_with('\n') && content.chars().count() > 1 {
            vec![1000]
        } else {
            char_tokens(content)
        }
    }));
    let merged = classify(
        model(),
        classifier_context(pick_context()),
        options(&merging),
    )
    .await;
    assert_eq!(merged.stop_reason, OneShotStopReason::Stop);

    let split = Arc::new(FakeServer::new());
    let bool_context = json!({"state": {}, "questions": {
        "ok": {"type": "bool", "instructions": "OK?", "criteria": {"true": "", "false": ""}},
    }});
    let result = classify(model(), classifier_context(bool_context), options(&split)).await;
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    assert!(
        result
            .error_message
            .expect("message")
            .contains("Label \"Yes\" is not a single token for qwen")
    );
}

#[tokio::test]
async fn caches_label_tokens_per_server_and_model() {
    let server = Arc::new(FakeServer::new());
    let resources = Arc::new(SessionResources::default());
    let call = || {
        let mut options = options(&server);
        options.stream.session_resources = Some(resources.clone());
        classify(model(), classifier_context(pick_context()), options)
    };
    call().await;
    let first = server.count("/tokenize");
    call().await;

    assert!(first > 0);
    assert_eq!(server.count("/tokenize"), first);
}

#[tokio::test]
async fn validates_option_counts_before_sending_requests() {
    let server = Arc::new(FakeServer::new());
    let criteria: serde_json::Map<String, Value> = (0..63)
        .map(|index| (format!("option{index}"), json!("")))
        .collect();
    let too_many = classify(
        model(),
        classifier_context(json!({"state": {}, "questions": {
            "pick": {"type": "choice", "instructions": "Pick", "criteria": criteria},
        }})),
        options(&server),
    )
    .await;
    let too_few = classify(
        model(),
        classifier_context(json!({"state": {}, "questions": {
            "rate": {"type": "score", "instructions": "Rate", "criteria": ["only"]},
        }})),
        options(&server),
    )
    .await;

    assert!(
        too_many
            .error_message
            .expect("message")
            .contains("A choice question needs 2 to 62 options, got 63")
    );
    assert!(
        too_few
            .error_message
            .expect("message")
            .contains("A score question needs 2 to 10 levels, got 1")
    );
    assert!(server.urls().is_empty());
}

#[tokio::test]
async fn passes_completion_payloads_and_responses_through_the_request_hooks() {
    let server = Arc::new(FakeServer::new());
    let observed = Arc::new(Observed {
        replacement: Some(json!({"id_slot": 1})),
        ..Default::default()
    });
    let mut options = options(&server);
    options.stream.hooks = Some(observed.clone() as Arc<dyn StreamHooks>);

    classify(model(), classifier_context(pick_context()), options).await;

    let payloads = observed.payloads.lock().expect("payloads");
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0]["n_predict"], 1);
    let statuses: Vec<u16> = observed
        .statuses
        .lock()
        .expect("statuses")
        .iter()
        .map(|(status, _)| *status)
        .collect();
    assert_eq!(statuses, [200]);
    assert_eq!(server.completion().expect("completion")["id_slot"], 1);
}

struct BusyCompletions(Arc<FakeServer>);

impl Fetch for BusyCompletions {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            if request.url.ends_with("/completion") {
                let mut busy = response(503, "busy");
                busy.info
                    .headers
                    .insert("retry-after-ms".into(), "0".into());
                return Ok(busy);
            }
            Ok(self.0.handle(request))
        })
    }
}

#[tokio::test]
async fn reports_each_failed_completion_attempt_to_the_response_hook() {
    let fetch = Arc::new(BusyCompletions(Arc::new(FakeServer::new())));
    let observed = Arc::new(Observed::default());
    let mut options = ClassifierOptions {
        max_retries: Some(1),
        ..Default::default()
    };
    options.stream.fetch = Some(fetch as Arc<dyn Fetch>);
    options.stream.hooks = Some(observed.clone() as Arc<dyn StreamHooks>);

    let result = classify(model(), classifier_context(context_value()), options).await;

    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    let statuses: Vec<u16> = observed
        .statuses
        .lock()
        .expect("statuses")
        .iter()
        .map(|(status, _)| *status)
        .collect();
    assert_eq!(statuses, [503, 503]);
}

struct Failing;

impl Fetch for Failing {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async { Ok(response(400, r#"{"error":{"message":"context overflow"}}"#)) })
    }
}

#[tokio::test]
async fn reports_server_errors_and_cancellation() {
    let mut failing = ClassifierOptions {
        max_retries: Some(0),
        ..Default::default()
    };
    failing.stream.fetch = Some(Arc::new(Failing) as Arc<dyn Fetch>);
    let result = classify(model(), classifier_context(context_value()), failing).await;
    assert_eq!(result.stop_reason, OneShotStopReason::Error);
    let message = result.error_message.expect("message");
    assert!(message.contains("llama.cpp error (400)"), "{message}");
    assert!(message.contains("context overflow"), "{message}");

    let server = Arc::new(FakeServer::new());
    let mut cancelled = options(&server);
    let signal = CancellationToken::new();
    signal.cancel();
    cancelled.stream.signal = Some(signal);
    let aborted = classify(model(), classifier_context(context_value()), cancelled).await;
    assert_eq!(aborted.stop_reason, OneShotStopReason::Aborted);
}

#[tokio::test]
async fn rejects_models_for_other_classifier_apis() {
    let server = Arc::new(FakeServer::new());
    let other = classifier_model(json!({
        "id": "qwen", "api": "typesafe-system-one", "provider": "llama.cpp",
        "baseUrl": "http://llama.test:9931/v1",
    }));

    let result = classify(other, classifier_context(context_value()), options(&server)).await;

    assert!(
        result
            .error_message
            .expect("message")
            .contains("Unsupported classifier API: typesafe-system-one")
    );
    assert!(server.urls().is_empty());
}

#[test]
fn derives_the_server_root_from_openai_compatible_base_urls() {
    assert_eq!(
        llama_server_root("http://127.0.0.1:9931/v1/"),
        "http://127.0.0.1:9931"
    );
    assert_eq!(
        llama_server_root("https://example.com/prefix/v1"),
        "https://example.com/prefix"
    );
    assert_eq!(
        llama_server_root("http://127.0.0.1:9931"),
        "http://127.0.0.1:9931"
    );
}

#[test]
fn computes_typesafes_confidence_and_expected_scores() {
    assert!((peak_confidence(&[0.89, 0.06, 0.05]) - 0.835).abs() < 1e-9);
    assert_eq!(peak_confidence(&[0.5, 0.5]), 0.0);
    assert_eq!(peak_confidence(&[1.0, 0.0, 0.0]), 1.0);
    let question = ClassifierQuestion::Score {
        instructions: String::new(),
        criteria: vec!["a".into(), "b".into(), "c".into()],
    };
    let keys = ["0".to_owned(), "1".to_owned(), "2".to_owned()];
    assert_eq!(
        answer_from_probabilities(&question, &keys, &[0.2, 0.3, 0.5]),
        ClassifierAnswer::Score {
            score: 0.3 + 2.0 * 0.5,
            confidence: peak_confidence(&[0.2, 0.3, 0.5]),
        }
    );
}
