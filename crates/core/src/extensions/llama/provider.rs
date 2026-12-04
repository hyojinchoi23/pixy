use std::{collections::HashMap, sync::Arc};

use futures::future::{BoxFuture, try_join_all};
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::models::{ModelsPersistence, ModelsPublication, RefreshModelsContext};
use pixy_ai::{
    api::{llama_cpp_classify, typesafe_system_one},
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthCheck, AuthContext, AuthError, AuthErrorKind, AuthFuture,
        AuthInteraction, AuthPrompt, AuthResult, AuthType, Credential, ModelAuth, ProviderAuth,
    },
    models::ProviderClassifier,
    models_store::ModelsStoreEntry,
    types::{
        AnyModel, ClassifierContext, ClassifierModel, ClassifierOptions, ClassifierResult,
        InputModality, JsonObject, Model, ModelCost, OpenAICompletionsCompat, ProviderEnv,
        ThinkingLevel,
    },
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::core::{model_config::ConfiguredModel, provider_composer::ModelProvider};

use super::client::{
    FetchSource, LlamaClient, LlamaFailure, LlamaModelInfo, LlamaResult, LlamaServerProps,
    llama_inference_url, normalize_llama_server_url,
};

pub const LLAMA_PROVIDER_ID: &str = "llama.cpp";
pub const DEFAULT_LLAMA_SERVER_URL: &str = "http://127.0.0.1:9931";
const FALLBACK_CONTEXT_WINDOW: i64 = 128_000;
const API_COMPLETIONS: &str = "openai-completions";
const API_CLASSIFY: &str = "llama-cpp-classify";
const API_SYSTEM_ONE: &str = "typesafe-system-one";

pub type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

fn auth_failure(failure: LlamaFailure) -> AuthError {
    AuthError::new(AuthErrorKind::Auth, failure.to_string())
}

fn credential_server_url(credential: Option<&ApiKeyCredential>) -> LlamaResult<Option<String>> {
    let value = credential
        .and_then(|credential| credential.env.as_ref())
        .and_then(|env| env.get("LLAMA_BASE_URL"));
    match value {
        Some(value) if !value.trim().is_empty() => normalize_llama_server_url(value).map(Some),
        _ => Ok(None),
    }
}

fn resolve_server_url(
    ctx: &dyn AuthContext,
    credential: Option<&ApiKeyCredential>,
) -> LlamaResult<Option<String>> {
    if let Some(url) = credential_server_url(credential)? {
        return Ok(Some(url));
    }
    match ctx
        .env("LLAMA_BASE_URL")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        Some(value) => normalize_llama_server_url(&value).map(Some),
        None => Ok(None),
    }
}

fn model_is_selectable(model: &LlamaModelInfo, router_autoload: bool) -> bool {
    match model.status.value.as_str() {
        "loaded" | "sleeping" => true,
        "unloaded" => router_autoload && model.status.failed != Some(true),
        _ => false,
    }
}

async fn router_autoload_enabled(
    client: &LlamaClient,
    catalog: &[LlamaModelInfo],
    signal: &CancellationToken,
) -> bool {
    if !catalog.iter().any(|model| model.status.value == "unloaded") {
        return false;
    }
    client
        .props(None, Some(signal))
        .await
        .is_ok_and(|props| props.models_autoload == Some(true))
}

fn is_safe_positive_integer(value: f64) -> bool {
    value.fract() == 0.0 && value > 0.0 && value <= 9_007_199_254_740_991.0
}

pub fn configured_context_window(model: &LlamaModelInfo) -> Option<i64> {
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
        if is_safe_positive_integer(value) {
            return Some(value as i64);
        }
    }
    None
}

fn context_window_of(model: &LlamaModelInfo, cached: Option<i64>) -> i64 {
    if let Some(runtime) = model
        .meta
        .as_ref()
        .and_then(|meta| meta.n_ctx)
        .filter(|value| *value > 0.0)
    {
        return runtime as i64;
    }
    if let Some(configured) = configured_context_window(model) {
        return configured;
    }
    if let Some(cached) = cached.filter(|value| *value > 0) {
        return cached;
    }
    let training = model
        .meta
        .as_ref()
        .and_then(|meta| meta.n_ctx_train)
        .or(model.context_length);
    training
        .filter(|value| *value > 0.0)
        .map_or(FALLBACK_CONTEXT_WINDOW, |value| value as i64)
}

fn output_modalities(model: &LlamaModelInfo) -> &[String] {
    model
        .architecture
        .as_ref()
        .and_then(|architecture| architecture.output_modalities.as_deref())
        .unwrap_or(&[])
}

fn accepts_image(model: &LlamaModelInfo) -> bool {
    model
        .architecture
        .as_ref()
        .and_then(|architecture| architecture.input_modalities.as_ref())
        .is_some_and(|modalities| modalities.iter().any(|entry| entry == "image"))
}

pub fn is_decision_model(model: &LlamaModelInfo) -> bool {
    output_modalities(model)
        .iter()
        .any(|entry| entry == "decisions")
}

pub fn is_chat_model(model: &LlamaModelInfo) -> bool {
    !is_decision_model(model) || output_modalities(model).iter().any(|entry| entry == "text")
}

fn free_cost() -> ModelCost {
    ModelCost::default()
}

fn to_classifier_model(
    model: &LlamaModelInfo,
    server_url: &str,
    cached: Option<i64>,
) -> LlamaResult<Arc<ClassifierModel>> {
    let decision = is_decision_model(model);
    let image = decision && accepts_image(model);
    let compat: Option<JsonObject> = image.then(|| {
        let mut compat = JsonObject::new();
        compat.insert("imageInput".into(), json!("images"));
        compat.insert("sendImageOptInHeader".into(), json!(false));
        compat
    });
    Ok(Arc::new(ClassifierModel {
        id: model.id.clone(),
        name: model.id.clone(),
        api: if decision {
            API_SYSTEM_ONE
        } else {
            API_CLASSIFY
        }
        .to_owned(),
        provider: LLAMA_PROVIDER_ID.to_owned(),
        base_url: if decision {
            llama_inference_url(server_url)?
        } else {
            server_url.to_owned()
        },
        input: if image {
            vec![InputModality::Text, InputModality::Image]
        } else {
            vec![InputModality::Text]
        },
        input_limits: None,
        cost: free_cost(),
        headers: IndexMap::new(),
        context_window: context_window_of(model, cached),
        compat,
    }))
}

fn is_llama_classifier(model: &AnyModel) -> Option<Arc<ClassifierModel>> {
    match model {
        AnyModel::Classifier(model) if model.api == API_CLASSIFY || model.api == API_SYSTEM_ONE => {
            Some(model.clone())
        }
        _ => None,
    }
}

fn to_chat_model(
    model: &LlamaModelInfo,
    server_url: &str,
    props: Option<&LlamaServerProps>,
    cached: Option<i64>,
) -> LlamaResult<Arc<ConfiguredModel>> {
    let context_window = context_window_of(model, cached);
    let reasoning = props
        .and_then(|props| props.chat_template.as_deref())
        .is_some_and(|template| template.contains("enable_thinking"));
    let mut thinking_level_map = IndexMap::new();
    if reasoning {
        thinking_level_map.insert(ThinkingLevel::Off, Some("off".to_owned()));
        thinking_level_map.insert(ThinkingLevel::Minimal, None);
        thinking_level_map.insert(ThinkingLevel::Low, None);
        thinking_level_map.insert(ThinkingLevel::Medium, Some("medium".to_owned()));
        thinking_level_map.insert(ThinkingLevel::High, None);
        thinking_level_map.insert(ThinkingLevel::Xhigh, None);
    }
    let compat = OpenAICompletionsCompat {
        supports_store: Some(false),
        supports_reasoning_effort: Some(false),
        supports_usage_in_streaming: Some(true),
        supports_strict_mode: Some(false),
        max_tokens_field: Some("max_tokens".to_owned()),
        thinking_format: reasoning.then(|| "qwen-chat-template".to_owned()),
        ..Default::default()
    };
    Ok(Arc::new(ConfiguredModel {
        model: Arc::new(Model {
            id: model.id.clone(),
            name: model.id.clone(),
            api: API_COMPLETIONS.to_owned(),
            provider: LLAMA_PROVIDER_ID.to_owned(),
            base_url: llama_inference_url(server_url)?,
            input: if accepts_image(model) {
                vec![InputModality::Text, InputModality::Image]
            } else {
                vec![InputModality::Text]
            },
            reasoning,
            cost: free_cost(),
            context_window,
            max_tokens: context_window,
            headers: IndexMap::new(),
            compat: Some(compat),
            thinking_level_map,
            sampling_params: JsonObject::new(),
            sampling_params_by_thinking_level: IndexMap::new(),
            model_type: None,
            input_limits: None,
            prompt_cache: None,
        }),
        input_limits: None,
        prompt_cache: None,
        wire_order: None,
    }))
}

#[derive(Default)]
struct CatalogState {
    models: Vec<Arc<ConfiguredModel>>,
    classifiers: Vec<Arc<ClassifierModel>>,
}

struct LlamaClassifier;

impl ProviderClassifier for LlamaClassifier {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        Box::pin(async move {
            if model.api == API_SYSTEM_ONE {
                typesafe_system_one::classify(model, context, options).await
            } else {
                llama_cpp_classify::classify(model, context, options).await
            }
        })
    }
}

struct LlamaApiKeyAuth {
    fetch: FetchSource,
    env: EnvLookup,
}

impl ApiKeyAuth for LlamaApiKeyAuth {
    fn name(&self) -> &str {
        "llama.cpp server"
    }

    fn has_login(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async move {
            let configured = (self.env)("LLAMA_BASE_URL");
            let entered = interaction
                .prompt(
                    AuthPrompt::Text {
                        message: "llama.cpp server URL".to_owned(),
                        placeholder: Some(
                            configured
                                .clone()
                                .unwrap_or_else(|| DEFAULT_LLAMA_SERVER_URL.to_owned()),
                        ),
                    },
                    signal.clone(),
                )
                .await?;
            let chosen = Some(entered.trim().to_owned())
                .filter(|entered| !entered.is_empty())
                .or(configured.filter(|value| !value.is_empty()))
                .unwrap_or_else(|| DEFAULT_LLAMA_SERVER_URL.to_owned());
            let server_url = normalize_llama_server_url(&chosen).map_err(auth_failure)?;
            let api_key = interaction
                .prompt(
                    AuthPrompt::Secret {
                        message: "API key (optional)".to_owned(),
                        placeholder: None,
                    },
                    signal.clone(),
                )
                .await?
                .trim()
                .to_owned();
            let key = (!api_key.is_empty()).then_some(api_key);
            LlamaClient::new(&server_url, key.clone(), self.fetch.clone())
                .map_err(auth_failure)?
                .list(Some(signal))
                .await
                .map_err(auth_failure)?;
            Ok(ApiKeyCredential {
                key,
                env: Some(ProviderEnv::from([(
                    "LLAMA_BASE_URL".to_owned(),
                    server_url,
                )])),
            })
        })
    }

    fn check<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthCheck>> {
        Box::pin(async move {
            let server_url = resolve_server_url(ctx, credential).map_err(auth_failure)?;
            Ok(server_url.map(|_| AuthCheck {
                source: Some(
                    if credential.is_some() {
                        "stored credential"
                    } else {
                        "LLAMA_BASE_URL"
                    }
                    .to_owned(),
                ),
                auth_type: AuthType::ApiKey,
            }))
        })
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            let Some(server_url) = resolve_server_url(ctx, credential).map_err(auth_failure)?
            else {
                return Ok(None);
            };
            let api_key = credential
                .and_then(|credential| credential.key.clone())
                .or_else(|| ctx.env("LLAMA_API_KEY"))
                .unwrap_or_else(|| "local".to_owned());
            let mut env = credential
                .and_then(|credential| credential.env.clone())
                .unwrap_or_default();
            env.insert("LLAMA_BASE_URL".to_owned(), server_url.clone());
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth {
                    api_key: Some(api_key),
                    headers: IndexMap::new(),
                    base_url: Some(llama_inference_url(&server_url).map_err(auth_failure)?),
                },
                env: Some(env),
                source: Some(
                    if credential.is_some() {
                        "stored credential"
                    } else {
                        "LLAMA_BASE_URL"
                    }
                    .to_owned(),
                ),
            }))
        })
    }
}

#[derive(Clone)]
pub struct LlamaProviderController {
    state: Arc<Mutex<CatalogState>>,
    fetch: FetchSource,
    env: EnvLookup,
}

pub fn create_llama_provider(fetch: FetchSource, env: EnvLookup) -> LlamaProviderController {
    LlamaProviderController {
        state: Arc::default(),
        fetch,
        env,
    }
}

async fn build_models(
    client: &LlamaClient,
    server_url: &str,
    catalog: &[LlamaModelInfo],
    router_autoload: bool,
    cached: &HashMap<String, i64>,
    signal: &CancellationToken,
) -> LlamaResult<(Vec<Arc<ConfiguredModel>>, Vec<Arc<ClassifierModel>>)> {
    let selectable: Vec<&LlamaModelInfo> = catalog
        .iter()
        .filter(|model| model_is_selectable(model, router_autoload))
        .collect();
    let models = try_join_all(selectable.iter().filter(|model| is_chat_model(model)).map(
        |model| async move {
            let cached_window = cached.get(&model.id).copied();
            if model.status.value != "loaded" {
                return to_chat_model(model, server_url, None, cached_window);
            }
            let props = client.props(Some(&model.id), Some(signal)).await?;
            to_chat_model(model, server_url, Some(&props), cached_window)
        },
    ))
    .await?;
    let classifiers = selectable
        .iter()
        .map(|model| to_classifier_model(model, server_url, cached.get(&model.id).copied()))
        .collect::<LlamaResult<Vec<_>>>()?;
    Ok((models, classifiers))
}

impl LlamaProviderController {
    pub async fn update_catalog(
        &self,
        client: &LlamaClient,
        catalog: &[LlamaModelInfo],
        signal: &CancellationToken,
    ) -> LlamaResult<()> {
        let cached: HashMap<String, i64> = {
            let state = self.state.lock();
            state
                .models
                .iter()
                .map(|model| (model.id.clone(), model.context_window))
                .chain(
                    state
                        .classifiers
                        .iter()
                        .map(|model| (model.id.clone(), model.context_window)),
                )
                .collect()
        };
        let router_autoload = router_autoload_enabled(client, catalog, signal).await;
        let (models, classifiers) = build_models(
            client,
            client.server_url(),
            catalog,
            router_autoload,
            &cached,
            signal,
        )
        .await?;
        let mut state = self.state.lock();
        state.models = models;
        state.classifiers = classifiers;
        Ok(())
    }

    pub fn set_catalog(
        &self,
        catalog: &[LlamaModelInfo],
        server_url: &str,
        router_autoload: bool,
    ) -> LlamaResult<()> {
        let selectable: Vec<&LlamaModelInfo> = catalog
            .iter()
            .filter(|model| model_is_selectable(model, router_autoload))
            .collect();
        let models = selectable
            .iter()
            .filter(|model| is_chat_model(model))
            .map(|model| to_chat_model(model, server_url, None, None))
            .collect::<LlamaResult<Vec<_>>>()?;
        let classifiers = selectable
            .iter()
            .map(|model| to_classifier_model(model, server_url, None))
            .collect::<LlamaResult<Vec<_>>>()?;
        let mut state = self.state.lock();
        state.models = models;
        state.classifiers = classifiers;
        Ok(())
    }

    pub fn get_models(&self) -> Vec<Arc<ConfiguredModel>> {
        self.state.lock().models.clone()
    }

    pub fn get_classifiers(&self) -> Vec<Arc<ClassifierModel>> {
        self.state.lock().classifiers.clone()
    }

    pub fn get_all_models(&self) -> Vec<AnyModel> {
        let state = self.state.lock();
        state
            .models
            .iter()
            .map(|model| AnyModel::Chat(model.model.clone()))
            .chain(state.classifiers.iter().cloned().map(AnyModel::Classifier))
            .collect()
    }

    pub fn provider(&self) -> ModelProvider {
        let (models, classifiers) = {
            let state = self.state.lock();
            (state.models.clone(), state.classifiers.clone())
        };
        let mut provider = ModelProvider::new(
            LLAMA_PROVIDER_ID,
            "llama.cpp",
            ProviderAuth {
                api_key: Some(Arc::new(LlamaApiKeyAuth {
                    fetch: self.fetch.clone(),
                    env: self.env.clone(),
                })),
                oauth: None,
            },
        );
        provider.base_url = llama_inference_url(DEFAULT_LLAMA_SERVER_URL).ok();
        provider.models = models;
        provider
            .with_other_models(classifiers.into_iter().map(AnyModel::Classifier).collect())
            .with_classifier(Arc::new(LlamaClassifier))
    }

    pub async fn refresh_models(
        &self,
        context: &RefreshModelsContext,
    ) -> pixy_ai::auth::types::AuthResultValue<()> {
        let mut cached: HashMap<String, i64> = HashMap::new();
        if let Some(stored) = &context.stored {
            let mut restored: Vec<Arc<ConfiguredModel>> = Vec::new();
            let mut restored_classifiers: Vec<Arc<ClassifierModel>> = Vec::new();
            for value in &stored.models {
                if value.get("provider").and_then(Value::as_str) != Some(LLAMA_PROVIDER_ID) {
                    continue;
                }
                let declared = value.get("type").and_then(Value::as_str);
                if declared.is_none() || declared == Some("chat") {
                    if value.get("api").and_then(Value::as_str) == Some(API_COMPLETIONS)
                        && let Ok(model) = serde_json::from_value::<ConfiguredModel>(value.clone())
                    {
                        cached.insert(model.id.clone(), model.context_window);
                        restored.push(Arc::new(model));
                    }
                } else if let Some(classifier) = AnyModel::from_value(value.clone())
                    .as_ref()
                    .and_then(is_llama_classifier)
                {
                    cached.insert(classifier.id.clone(), classifier.context_window);
                    restored_classifiers.push(classifier);
                }
            }
            let state = self.state.clone();
            let published = context
                .publish(ModelsPublication {
                    persist: ModelsPersistence::Keep,
                    update: Some(Box::new(move || {
                        let mut state = state.lock();
                        state.models = restored;
                        state.classifiers = restored_classifiers;
                    })),
                })
                .await?;
            if !published {
                return Ok(());
            }
        }

        let Some(Credential::ApiKey(credential)) = context.credential.as_ref() else {
            return Ok(());
        };
        if !context.allow_network || context.signal.is_cancelled() {
            return Ok(());
        }
        let Some(server_url) = credential_server_url(Some(credential)).map_err(auth_failure)?
        else {
            return Ok(());
        };
        let client = LlamaClient::new(&server_url, credential.key.clone(), self.fetch.clone())
            .map_err(auth_failure)?;
        let signal = &context.signal;
        let catalog = client.list(Some(signal)).await.map_err(auth_failure)?;
        if signal.is_cancelled() {
            return Ok(());
        }
        let router_autoload = router_autoload_enabled(&client, &catalog, signal).await;
        if signal.is_cancelled() {
            return Ok(());
        }
        let (refreshed, refreshed_classifiers) = build_models(
            &client,
            &server_url,
            &catalog,
            router_autoload,
            &cached,
            signal,
        )
        .await
        .map_err(auth_failure)?;
        if signal.is_cancelled() {
            return Ok(());
        }
        let mut persisted: Vec<Value> = refreshed
            .iter()
            .filter_map(|model| serde_json::to_value(&**model).ok())
            .collect();
        persisted.extend(
            refreshed_classifiers
                .iter()
                .map(|model| AnyModel::Classifier(model.clone()).to_value()),
        );
        let state = self.state.clone();
        context
            .publish(ModelsPublication {
                persist: ModelsPersistence::Write(ModelsStoreEntry {
                    models: persisted,
                    last_modified: None,
                    checked_at: Some(now_millis()),
                    etag: None,
                }),
                update: Some(Box::new(move || {
                    let mut state = state.lock();
                    state.models = refreshed;
                    state.classifiers = refreshed_classifiers;
                })),
            })
            .await?;
        Ok(())
    }
}

fn now_millis() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}
