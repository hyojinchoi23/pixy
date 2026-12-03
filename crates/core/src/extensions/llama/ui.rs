use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use regex::Regex;
use tokio_util::sync::CancellationToken;

use crate::core::extensions::{
    DialogOptions, ExtensionUIContext, NotificationLevel, UiRequest, UiResponse,
};

use super::{
    client::{CANCELLED_MESSAGE, LlamaModelInfo, LlamaProgress, LlamaResult, ProgressCallback},
    huggingface::HuggingFaceModel,
};

pub const STOP_LABEL: &str = "Stop";
const DOWNLOAD_LABEL: &str = "Download model…";

#[derive(Clone, Debug, PartialEq)]
pub enum LlamaManagerAction {
    Model(Box<LlamaModelInfo>),
    Download,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionChoice {
    Retry,
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProgressState {
    pub title: String,
    pub model: String,
    pub message: String,
    pub ratio: Option<f64>,
    pub detail: Option<String>,
}

impl ProgressState {
    pub fn apply(&mut self, progress: LlamaProgress) {
        self.message = progress.message;
        if progress.ratio.is_some() {
            self.ratio = progress.ratio;
        }
        if progress.detail.is_some() {
            self.detail = progress.detail;
        }
    }
}

pub type ModelSearch = Arc<
    dyn Fn(String, CancellationToken) -> BoxFuture<'static, LlamaResult<Vec<HuggingFaceModel>>>
        + Send
        + Sync,
>;

pub trait LlamaUi: Send + Sync {
    fn show_models<'a>(
        &'a self,
        server_url: &'a str,
        models: &'a [LlamaModelInfo],
    ) -> BoxFuture<'a, LlamaManagerAction>;
    fn select<'a>(&'a self, title: &'a str, options: Vec<String>) -> BoxFuture<'a, Option<String>>;
    fn confirm<'a>(&'a self, title: &'a str, message: &'a str) -> BoxFuture<'a, bool>;
    fn connection_error<'a>(
        &'a self,
        server_url: &'a str,
        message: &'a str,
    ) -> BoxFuture<'a, ConnectionChoice>;
    fn search_models(&self, search: ModelSearch) -> BoxFuture<'_, Option<String>>;
    fn show_status(&self, title: &str, message: &str);
    fn progress(&self, state: ProgressState) -> BoxFuture<'_, ()>;
    fn update_progress(&self, state: &ProgressState);
}

pub fn compact_count(value: f64) -> String {
    if value >= 1_000_000.0 {
        let digits = if value >= 10_000_000.0 { 0 } else { 1 };
        return format!("{}M", super::client::to_fixed(value / 1_000_000.0, digits));
    }
    if value >= 1_000.0 {
        let digits = if value >= 100_000.0 { 0 } else { 1 };
        return format!("{}k", super::client::to_fixed(value / 1_000.0, digits));
    }
    format!("{}", value as i64)
}

fn count_label(value: f64) -> String {
    if value >= 1000.0 {
        format!("{}k", (value / 1000.0).round() as i64)
    } else {
        format!("{}", value as i64)
    }
}

pub fn context_label(model: &LlamaModelInfo) -> Option<String> {
    let context = model
        .meta
        .as_ref()
        .and_then(|meta| meta.n_ctx.or(meta.n_ctx_train));
    if let Some(context) = context.filter(|context| *context != 0.0) {
        return Some(count_label(context));
    }
    let args = model.status.args.as_deref().unwrap_or(&[]);
    for index in 0..args.len().saturating_sub(1) {
        let flag = args[index].as_str();
        if flag != "--ctx-size" && flag != "-c" && flag != "-ctx" {
            continue;
        }
        let text = args[index + 1].trim();
        let value = if text.is_empty() {
            0.0
        } else {
            text.parse::<f64>().unwrap_or(f64::NAN)
        };
        if value.is_finite() && value > 0.0 {
            return Some(count_label(value));
        }
    }
    None
}

pub fn model_description(model: &LlamaModelInfo) -> String {
    let mut details: Vec<String> = Vec::new();
    let value = model.status.value.as_str();
    let loaded = value == "loaded" || value == "sleeping";
    if loaded {
        details.push("loaded".to_owned());
    } else if value != "unloaded" {
        details.push(value.to_owned());
    }
    if loaded && let Some(context) = context_label(model) {
        details.push(format!("{context} context"));
    }
    details.join(" · ")
}

pub fn sorted_models(models: &[LlamaModelInfo]) -> Vec<LlamaModelInfo> {
    let mut sorted = models.to_vec();
    sorted.sort_by(|left, right| {
        let left_loaded = left.status.value == "loaded";
        let right_loaded = right.status.value == "loaded";
        right_loaded
            .cmp(&left_loaded)
            .then_with(|| left.id.cmp(&right.id))
    });
    sorted
}

pub fn exact_repository(query: &str) -> bool {
    Regex::new(r"^[^/\s]+/[^:\s]+(?::[^\s:]+)?$").is_ok_and(|pattern| pattern.is_match(query))
}

pub struct ProgressOptions<T> {
    pub title: String,
    pub model: String,
    pub initial_message: String,
    pub cancel_title: String,
    pub cancel_message: String,
    pub run: Box<
        dyn FnOnce(CancellationToken, ProgressCallback) -> BoxFuture<'static, LlamaResult<T>>
            + Send,
    >,
    pub cancel: Box<dyn FnOnce() -> BoxFuture<'static, LlamaResult<()>> + Send>,
}

pub enum ProgressOutcome<T> {
    Cancelled,
    Done(T),
}

pub async fn run_with_progress<T: Send + 'static>(
    ui: &dyn LlamaUi,
    options: ProgressOptions<T>,
) -> LlamaResult<ProgressOutcome<T>> {
    let controller = CancellationToken::new();
    let state = Arc::new(Mutex::new(ProgressState {
        title: options.title.clone(),
        model: options.model.clone(),
        message: options.initial_message.clone(),
        ..Default::default()
    }));
    let ui_state = state.clone();
    let callback: ProgressCallback = Arc::new(move |progress| {
        ui_state.lock().apply(progress);
    });
    let mut handle = tokio::spawn((options.run)(controller.clone(), callback));
    let mut cancel = Some(options.cancel);
    loop {
        let snapshot = state.lock().clone();
        ui.update_progress(&snapshot);
        let stopped = tokio::select! {
            biased;
            result = &mut handle => {
                return finish(result);
            }
            () = poll_updates(ui, &state) => false,
            () = ui.progress(snapshot) => true,
        };
        if !stopped {
            continue;
        }
        let stop = ui
            .confirm(&options.cancel_title, &options.cancel_message)
            .await;
        if !stop || handle.is_finished() {
            continue;
        }
        let outcome = match cancel.take() {
            Some(cancel) => cancel().await,
            None => Ok(()),
        };
        controller.cancel();
        outcome?;
        let _ = (&mut handle).await;
        return Ok(ProgressOutcome::Cancelled);
    }
}

async fn poll_updates(ui: &dyn LlamaUi, state: &Arc<Mutex<ProgressState>>) {
    let mut last = state.lock().clone();
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let current = state.lock().clone();
        if current != last {
            ui.update_progress(&current);
            last = current;
        }
    }
}

fn finish<T>(
    result: Result<LlamaResult<T>, tokio::task::JoinError>,
) -> LlamaResult<ProgressOutcome<T>> {
    match result {
        Ok(Ok(value)) => Ok(ProgressOutcome::Done(value)),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(error.to_string()),
    }
}

pub struct PromptLlamaUi {
    ui: Arc<dyn ExtensionUIContext>,
    last_progress: Mutex<Option<String>>,
}

impl PromptLlamaUi {
    pub fn new(ui: Arc<dyn ExtensionUIContext>) -> Self {
        Self {
            ui,
            last_progress: Mutex::new(None),
        }
    }

    async fn pick(&self, title: &str, options: Vec<String>) -> Option<usize> {
        let response = self
            .ui
            .prompt(UiRequest::Select {
                title: title.to_owned(),
                options: options.clone(),
                dialog: DialogOptions::default(),
            })
            .await
            .ok()?;
        match response {
            UiResponse::Text(text) => options.iter().position(|option| *option == text),
            _ => None,
        }
    }
}

impl LlamaUi for PromptLlamaUi {
    fn show_models<'a>(
        &'a self,
        server_url: &'a str,
        models: &'a [LlamaModelInfo],
    ) -> BoxFuture<'a, LlamaManagerAction> {
        Box::pin(async move {
            let sorted = sorted_models(models);
            let mut options: Vec<String> = sorted
                .iter()
                .map(|model| {
                    let description = model_description(model);
                    if description.is_empty() {
                        model.id.clone()
                    } else {
                        format!("{} · {description}", model.id)
                    }
                })
                .collect();
            options.push(DOWNLOAD_LABEL.to_owned());
            match self
                .pick(&format!("llama.cpp models\n{server_url}"), options)
                .await
            {
                Some(index) if index < sorted.len() => {
                    LlamaManagerAction::Model(Box::new(sorted[index].clone()))
                }
                Some(_) => LlamaManagerAction::Download,
                None => LlamaManagerAction::Close,
            }
        })
    }

    fn select<'a>(&'a self, title: &'a str, options: Vec<String>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let index = self.pick(title, options.clone()).await?;
            options.get(index).cloned()
        })
    }

    fn confirm<'a>(&'a self, title: &'a str, message: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.select(
                &format!("{title}\n{message}"),
                vec!["Yes".into(), "No".into()],
            )
            .await
            .as_deref()
                == Some("Yes")
        })
    }

    fn connection_error<'a>(
        &'a self,
        server_url: &'a str,
        message: &'a str,
    ) -> BoxFuture<'a, ConnectionChoice> {
        Box::pin(async move {
            let choice = self
                .select(
                    &format!("llama.cpp unavailable\n{server_url}\n\n{message}"),
                    vec!["Retry".into(), "Close".into()],
                )
                .await;
            if choice.as_deref() == Some("Retry") {
                ConnectionChoice::Retry
            } else {
                ConnectionChoice::Close
            }
        })
    }

    fn search_models(&self, search: ModelSearch) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            loop {
                let response = self
                    .ui
                    .prompt(UiRequest::Input {
                        title: "Download model".to_owned(),
                        placeholder: Some("Model name or owner/repository[:quant]".to_owned()),
                        dialog: DialogOptions::default(),
                    })
                    .await
                    .ok()?;
                let UiResponse::Text(text) = response else {
                    return None;
                };
                let query = text.trim().to_owned();
                if query.is_empty() {
                    return None;
                }
                if exact_repository(&query) {
                    return Some(query);
                }
                if query.chars().count() < 2 {
                    self.ui.notify(
                        "Type at least 2 characters",
                        Some(NotificationLevel::Warning),
                    );
                    continue;
                }
                match search(query, CancellationToken::new()).await {
                    Ok(results) if results.is_empty() => {
                        self.ui
                            .notify("No GGUF models found", Some(NotificationLevel::Warning));
                    }
                    Ok(results) => {
                        let options: Vec<String> = results
                            .iter()
                            .map(|model| {
                                format!(
                                    "{}  {} downloads",
                                    model.id,
                                    compact_count(model.downloads)
                                )
                            })
                            .collect();
                        if let Some(index) = self.pick("Download model", options).await {
                            return Some(results[index].id.clone());
                        }
                        return None;
                    }
                    Err(error) => self.ui.notify(&error, Some(NotificationLevel::Warning)),
                }
            }
        })
    }

    fn show_status(&self, title: &str, message: &str) {
        self.ui.notify(
            &format!("{title}: {message}"),
            Some(NotificationLevel::Info),
        );
    }

    fn progress(&self, state: ProgressState) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let dismissed = CancellationToken::new();
            let _close_dialog = dismissed.clone().drop_guard();
            loop {
                let response = self
                    .ui
                    .prompt(UiRequest::Select {
                        title: format!("{}\n{}\n{}", state.title, state.model, state.message),
                        options: vec![STOP_LABEL.to_owned()],
                        dialog: DialogOptions {
                            timeout: None,
                            signal: Some(dismissed.clone()),
                        },
                    })
                    .await;
                match response {
                    Ok(UiResponse::Text(text)) if text == STOP_LABEL => return,
                    Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
                    Err(_) => futures::future::pending::<()>().await,
                }
            }
        })
    }

    fn update_progress(&self, state: &ProgressState) {
        let percent = state
            .ratio
            .map(|ratio| format!(" {}%", (ratio.clamp(0.0, 1.0) * 100.0).round() as i64));
        let line = format!(
            "{}: {} {}{}{}",
            state.title,
            state.model,
            state.message,
            percent.unwrap_or_default(),
            state
                .detail
                .as_ref()
                .map_or_else(String::new, |detail| format!(" ({detail})"))
        );
        let mut last = self.last_progress.lock();
        if last.as_deref() != Some(line.as_str()) {
            self.ui.notify(&line, Some(NotificationLevel::Info));
            *last = Some(line);
        }
    }
}

pub fn is_cancelled(message: &str) -> bool {
    message == CANCELLED_MESSAGE
}
