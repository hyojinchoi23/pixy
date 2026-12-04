pub mod client;
pub mod huggingface;
pub mod provider;
pub mod ui;

use std::{sync::Arc, time::Duration};

use futures::FutureExt;
use pixy_ai::utils::http::Fetch;
use tokio_util::sync::CancellationToken;

use crate::core::extensions::{
    CommandOptions, ExtensionAPI, ExtensionCommandContext, ExtensionMode, ExtensionResult,
    NotificationLevel,
};

use client::{
    FetchSource, LlamaClient, LlamaModelInfo, LlamaResult, ProgressCallback, format_bytes,
    normalize_llama_server_url,
};
use huggingface::{HuggingFaceClient, HuggingFaceGate, find_hugging_face_token};
use provider::{EnvLookup, LLAMA_PROVIDER_ID, LlamaProviderController, create_llama_provider};
use ui::{
    ConnectionChoice, LlamaManagerAction, LlamaUi, ModelSearch, ProgressOptions, ProgressOutcome,
    PromptLlamaUi, run_with_progress,
};

const CATALOG_TIMEOUT: Duration = Duration::from_secs(15);

pub type LlamaUiFactory =
    Arc<dyn Fn(&ExtensionCommandContext) -> ExtensionResult<Arc<dyn LlamaUi>> + Send + Sync>;

#[derive(Clone, Default)]
pub struct LlamaExtensionOptions {
    pub fetch: Option<Arc<dyn Fetch>>,
    pub http: Option<client::LlamaHttp>,
    pub hugging_face_url: Option<String>,
    pub ui: Option<LlamaUiFactory>,
}

fn model_is_loaded(model: &LlamaModelInfo) -> bool {
    model.status.value == "loaded" || model.status.value == "sleeping"
}

fn is_connection_error(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("fetch failed") || message.contains("timeout") || message.contains("network")
}

fn connection_error_message(message: &str) -> String {
    if is_connection_error(message) {
        "Could not connect to the server.".to_owned()
    } else {
        message.to_owned()
    }
}

pub fn parse_hugging_face_model(value: &str) -> (String, Option<String>) {
    let start = value.find('/').map_or(0, |slash| slash + 1);
    match value[start..].find(':') {
        Some(offset) => (
            value[..start + offset].to_owned(),
            Some(value[start + offset + 1..].to_owned()),
        ),
        None => (value.to_owned(), None),
    }
}

fn notify(ctx: &ExtensionCommandContext, message: &str, level: NotificationLevel) {
    if let Ok(ui) = ctx.session.ui() {
        ui.notify(message, Some(level));
    }
}

async fn configured_client(
    ctx: &ExtensionCommandContext,
    fetch: &FetchSource,
) -> ExtensionResult<Option<LlamaClient>> {
    let access = ctx
        .session
        .with_model_registry(|registry| registry.one_shot_access(LLAMA_PROVIDER_ID))?;
    let result = access
        .resolve_provider_auth()
        .await
        .map_err(|error| error.message)?;
    let Some(result) = result else {
        notify(
            ctx,
            &format!("Configure llama.cpp with /login {LLAMA_PROVIDER_ID}"),
            NotificationLevel::Warning,
        );
        return Ok(None);
    };
    let configured = result
        .env
        .as_ref()
        .and_then(|env| env.get("LLAMA_BASE_URL"))
        .filter(|url| !url.is_empty())
        .cloned();
    let server_url = normalize_llama_server_url(
        &configured.unwrap_or_else(|| result.auth.base_url.clone().unwrap_or_default()),
    )?;
    LlamaClient::new(&server_url, result.auth.api_key.clone(), fetch.clone()).map(Some)
}

struct Manager {
    extension_api: ExtensionAPI,
    ctx: ExtensionCommandContext,
    controller: LlamaProviderController,
    fetch: FetchSource,
    hugging_face_url: Option<String>,
    ui: Arc<dyn LlamaUi>,
    client: LlamaClient,
}

impl Manager {
    async fn sync_catalog(
        &self,
        catalog: Option<Vec<LlamaModelInfo>>,
    ) -> LlamaResult<Vec<LlamaModelInfo>> {
        let signal = CancellationToken::new();
        let current = match catalog {
            Some(catalog) => catalog,
            None => tokio::time::timeout(CATALOG_TIMEOUT, self.client.list(Some(&signal)))
                .await
                .unwrap_or_else(|_| Err(client::TIMEOUT_MESSAGE.to_owned()))?,
        };
        tokio::time::timeout(
            CATALOG_TIMEOUT,
            self.controller
                .update_catalog(&self.client, &current, &signal),
        )
        .await
        .unwrap_or_else(|_| Err(client::TIMEOUT_MESSAGE.to_owned()))?;
        self.extension_api
            .register_native_provider(self.controller.provider())?;
        Ok(current)
    }

    async fn restore_loaded(&self, loaded: &[LlamaModelInfo]) -> LlamaResult<()> {
        notify(
            &self.ctx,
            "Restoring previously loaded models",
            NotificationLevel::Info,
        );
        for model in loaded {
            self.client
                .load_and_wait(&model.id, Arc::new(|_| {}), None)
                .await?;
        }
        self.sync_catalog(None).await.map(|_| ())
    }

    async fn load_model(
        &self,
        catalog: &[LlamaModelInfo],
        target: &LlamaModelInfo,
    ) -> LlamaResult<()> {
        let loaded: Vec<LlamaModelInfo> = catalog
            .iter()
            .filter(|model| model.id != target.id && model_is_loaded(model))
            .cloned()
            .collect();
        let mut replace = false;
        if !loaded.is_empty() {
            let title = format!(
                "{} model{} loaded",
                loaded.len(),
                if loaded.len() == 1 { " is" } else { "s are" }
            );
            let choice = self
                .ui
                .select(
                    &title,
                    vec![
                        "Unload all and load".into(),
                        "Keep loaded and load".into(),
                        "Cancel".into(),
                    ],
                )
                .await;
            match choice.as_deref() {
                None | Some("Cancel") => return Ok(()),
                Some(choice) => replace = choice == "Unload all and load",
            }
        }
        if replace {
            for model in &loaded {
                self.client.unload_and_wait(&model.id, None).await?;
            }
        }
        let outcome = self.run_load(target).await;
        match outcome {
            Ok(ProgressOutcome::Cancelled) => {
                if replace {
                    self.restore_loaded(&loaded).await?;
                }
                Ok(())
            }
            Ok(ProgressOutcome::Done(_)) => {
                let refreshed = self.sync_catalog(None).await;
                let refreshed = match refreshed {
                    Ok(refreshed) => refreshed,
                    Err(error) => return self.fail_load(replace, &loaded, error).await,
                };
                let is_loaded = refreshed
                    .iter()
                    .find(|model| model.id == target.id)
                    .is_some_and(|model| model.status.value == "loaded");
                notify(
                    &self.ctx,
                    &if is_loaded {
                        format!("Loaded {}", target.id)
                    } else {
                        format!("Load started for {}", target.id)
                    },
                    NotificationLevel::Info,
                );
                Ok(())
            }
            Err(error) => self.fail_load(replace, &loaded, error).await,
        }
    }

    async fn fail_load(
        &self,
        replace: bool,
        loaded: &[LlamaModelInfo],
        error: String,
    ) -> LlamaResult<()> {
        if replace {
            let _ = self.restore_loaded(loaded).await;
        }
        Err(error)
    }

    async fn run_load(
        &self,
        target: &LlamaModelInfo,
    ) -> LlamaResult<ProgressOutcome<LlamaModelInfo>> {
        let run_client = self.client.clone();
        let cancel_client = self.client.clone();
        let run_id = target.id.clone();
        let cancel_id = target.id.clone();
        run_with_progress(
            &*self.ui,
            ProgressOptions {
                title: "Loading model".into(),
                model: target.id.clone(),
                initial_message: "Starting…".into(),
                cancel_title: "Stop loading?".into(),
                cancel_message: target.id.clone(),
                run: Box::new(move |signal, update: ProgressCallback| {
                    async move {
                        run_client
                            .load_and_wait(&run_id, update, Some(&signal))
                            .await
                    }
                    .boxed()
                }),
                cancel: Box::new(move || {
                    async move { cancel_client.unload(&cancel_id, None).await }.boxed()
                }),
            },
        )
        .await
    }

    async fn unload_model(&self, model: &LlamaModelInfo) -> LlamaResult<()> {
        if !self.ui.confirm("Unload model?", &model.id).await {
            return Ok(());
        }
        self.client.unload_and_wait(&model.id, None).await?;
        self.sync_catalog(None).await?;
        notify(
            &self.ctx,
            &format!("Unloaded {}", model.id),
            NotificationLevel::Info,
        );
        Ok(())
    }

    async fn download_model(&self) -> LlamaResult<()> {
        let environment = self.ctx.session.environment()?;
        let env_lookup = environment.clone();
        let token = find_hugging_face_token(
            &move |name| env_lookup.env(name),
            environment.home_dir(),
            environment.cwd(),
        )
        .await;
        let hugging_face =
            HuggingFaceClient::new(token, self.hugging_face_url.as_deref(), self.fetch.clone());
        let search_client = hugging_face.clone();
        let search: ModelSearch = Arc::new(move |query, signal| {
            let client = search_client.clone();
            async move { client.search(&query, Some(&signal)).await }.boxed()
        });
        let Some(selected) = self.ui.search_models(search).await else {
            return Ok(());
        };
        let (repository, parsed_quantization) = parse_hugging_face_model(&selected);
        self.ui.show_status("Loading model details", &repository);
        let details = hugging_face.details(&repository, None).await?;
        if let Some(gate) = details.gated {
            let approval = match gate {
                HuggingFaceGate::Manual => "Manual approval is required",
                HuggingFaceGate::Auto => "Accept the access terms",
            };
            let choice = self
                .ui
                .select(
                    &format!(
                        "Hugging Face access required\n{id}\n\n{approval} at:\nhttps://huggingface.co/{id}\n\nThe llama.cpp server needs HF_TOKEN with access.",
                        id = details.id
                    ),
                    vec!["Continue".into(), "Back".into()],
                )
                .await;
            if choice.as_deref() != Some("Continue") {
                return Ok(());
            }
        }
        let mut quantization = parsed_quantization;
        if quantization.is_none() && !details.quantizations.is_empty() {
            let options: Vec<String> = details
                .quantizations
                .iter()
                .map(|entry| {
                    let detail: Vec<String> = [
                        entry.size.map(format_bytes),
                        (entry.name == "Q4_K_M").then(|| "recommended".to_owned()),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    if detail.is_empty() {
                        entry.name.clone()
                    } else {
                        format!("{} · {}", entry.name, detail.join(" · "))
                    }
                })
                .collect();
            let Some(choice) = self
                .ui
                .select(
                    &format!("Select quantization\n{}", details.id),
                    options.clone(),
                )
                .await
            else {
                return Ok(());
            };
            let Some(entry) = options
                .iter()
                .position(|option| *option == choice)
                .and_then(|index| details.quantizations.get(index))
            else {
                return Ok(());
            };
            quantization = Some(entry.name.clone());
        }
        let model = match &quantization {
            Some(quantization) => format!("{}:{quantization}", details.id),
            None => details.id.clone(),
        };
        let run_client = self.client.clone();
        let cancel_client = self.client.clone();
        let run_model = model.clone();
        let cancel_model = model.clone();
        let outcome = run_with_progress(
            &*self.ui,
            ProgressOptions {
                title: "Downloading model".into(),
                model: model.clone(),
                initial_message: "Starting…".into(),
                cancel_title: "Stop download?".into(),
                cancel_message: model.clone(),
                run: Box::new(move |signal, update: ProgressCallback| {
                    async move {
                        run_client
                            .download_and_wait(&run_model, update, Some(&signal))
                            .await
                    }
                    .boxed()
                }),
                cancel: Box::new(move || {
                    async move { cancel_client.unload(&cancel_model, None).await }.boxed()
                }),
            },
        )
        .await?;
        let ProgressOutcome::Done(models) = outcome else {
            return Ok(());
        };
        self.sync_catalog(Some(models)).await?;
        notify(
            &self.ctx,
            &format!("Downloaded {model}"),
            NotificationLevel::Info,
        );
        Ok(())
    }

    async fn read_catalog(&self) -> Option<Vec<LlamaModelInfo>> {
        loop {
            match self.sync_catalog(None).await {
                Ok(catalog) => return Some(catalog),
                Err(error) => {
                    let choice = self
                        .ui
                        .connection_error(
                            self.client.server_url(),
                            &connection_error_message(&error),
                        )
                        .await;
                    if choice == ConnectionChoice::Close {
                        return None;
                    }
                }
            }
        }
    }

    async fn run(&self) -> LlamaResult<()> {
        let Some(mut catalog) = self.read_catalog().await else {
            return Ok(());
        };
        loop {
            let action = self
                .ui
                .show_models(self.client.server_url(), &catalog)
                .await;
            let outcome = match action {
                LlamaManagerAction::Close => return Ok(()),
                LlamaManagerAction::Download => self.download_model().await,
                LlamaManagerAction::Model(model) => {
                    if model_is_loaded(&model) {
                        self.unload_model(&model).await
                    } else if model.status.value == "unloaded" {
                        self.load_model(&catalog, &model).await
                    } else {
                        notify(
                            &self.ctx,
                            &format!("{} is {}", model.id, model.status.value),
                            NotificationLevel::Warning,
                        );
                        Ok(())
                    }
                }
            };
            let Some(refreshed) = self.read_catalog().await else {
                return Ok(());
            };
            catalog = refreshed;
            if let Err(error) = outcome
                && !is_connection_error(&error)
            {
                notify(&self.ctx, &error, NotificationLevel::Error);
            }
        }
    }
}

pub fn create_llama_extension(
    options: LlamaExtensionOptions,
) -> impl Fn(ExtensionAPI) -> ExtensionResult<()> {
    move |extension_api: ExtensionAPI| {
        let mut fetch = FetchSource::new(options.fetch.clone());
        if let Some(http) = options.http.clone() {
            fetch = fetch.with_http(http);
        }
        let env_api = extension_api.clone();
        let env: EnvLookup = Arc::new(move |name| env_api.env(name).ok().flatten());
        let controller = create_llama_provider(fetch.clone(), env);
        extension_api.register_native_provider(controller.provider())?;

        let command_extension_api = extension_api.clone();
        let hugging_face_url = options.hugging_face_url.clone();
        let ui_factory = options.ui.clone();
        extension_api.register_command(
            "llama",
            CommandOptions {
                description: Some("Manage llama.cpp router models".to_owned()),
                get_argument_completions: None,
                handler: Arc::new(move |(_args, ctx): (String, ExtensionCommandContext)| {
                    let extension_api = command_extension_api.clone();
                    let controller = controller.clone();
                    let fetch = fetch.clone();
                    let hugging_face_url = hugging_face_url.clone();
                    let ui_factory = ui_factory.clone();
                    async move {
                        if ctx.session.mode()? != ExtensionMode::Tui {
                            notify(
                                &ctx,
                                "/llama is available in interactive mode",
                                NotificationLevel::Warning,
                            );
                            return Ok(());
                        }
                        let Some(client) = configured_client(&ctx, &fetch).await? else {
                            return Ok(());
                        };
                        let ui: Arc<dyn LlamaUi> = match &ui_factory {
                            Some(factory) => factory(&ctx)?,
                            None => Arc::new(PromptLlamaUi::new(ctx.session.ui()?)),
                        };
                        let manager = Manager {
                            extension_api,
                            ctx: ctx.clone(),
                            controller,
                            fetch,
                            hugging_face_url,
                            ui,
                            client,
                        };
                        if let Err(error) = manager.run().await {
                            notify(&ctx, &error, NotificationLevel::Error);
                        }
                        Ok(())
                    }
                    .boxed()
                }),
            },
        )
    }
}
