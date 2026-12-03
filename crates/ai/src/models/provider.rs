use std::{
    sync::{Arc, RwLock},
    time::SystemTime,
};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    auth::types::{AuthResultValue, Credential, ProviderAuth},
    models::{classifier_error_result, image_error_result},
    models_store::ModelsStoreEntry,
    types::{
        AnyModel, AssistantImages, AssistantMessageEventStream, ClassifierContext, ClassifierModel,
        ClassifierOptions, ClassifierResult, ImageModel, ImagesContext, ImagesOptions, JsonObject,
        Model, ModelType, ProviderHeaders, SimpleStreamOptions, StreamError, StreamOptions,
        TranscriptContext,
    },
};

#[derive(Clone, Default)]
pub struct ApiStreamOptions {
    pub stream: StreamOptions,
    pub api: JsonObject,
}

pub trait ProviderStreams: Send + Sync {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError>;

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError>;

    fn fetch_deferred(
        &self,
        _model: Arc<Model>,
        _handle: crate::types::DeferredHandle,
        _options: crate::types::DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        None
    }

    fn cancel_deferred(
        &self,
        _model: Arc<Model>,
        _handle: crate::types::DeferredHandle,
        _options: crate::types::DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        None
    }
}

pub trait ProviderImages: Send + Sync {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages>;
}

pub trait ProviderClassifier: Send + Sync {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult>;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RefreshModelsAuth {
    #[default]
    Credential,
    Configured,
}

#[derive(Default)]
pub enum ModelsPersistence {
    #[default]
    Keep,
    Delete,
    Write(ModelsStoreEntry),
}

#[derive(Default)]
pub struct ModelsPublication {
    pub persist: ModelsPersistence,
    pub update: Option<Box<dyn FnOnce() + Send>>,
}

pub type PublishFuture = BoxFuture<'static, AuthResultValue<bool>>;
pub type PublishFn = Arc<dyn Fn(ModelsPublication) -> PublishFuture + Send + Sync>;

#[derive(Clone)]
pub struct RefreshModelsContext {
    pub credential: Option<Credential>,
    pub stored: Option<ModelsStoreEntry>,
    pub allow_network: bool,
    pub force: Option<bool>,
    pub signal: CancellationToken,
    pub base_url: Option<String>,
    pub http: Result<crate::utils::http::HttpConfig, crate::types::StreamError>,
    pub(crate) publisher: PublishFn,
}

impl RefreshModelsContext {
    pub fn new(signal: CancellationToken, publisher: PublishFn) -> Self {
        Self {
            credential: None,
            stored: None,
            allow_network: true,
            force: None,
            signal,
            base_url: None,
            http: Ok(crate::utils::http::HttpConfig::default()),
            publisher,
        }
    }

    pub async fn publish(&self, publication: ModelsPublication) -> AuthResultValue<bool> {
        (self.publisher)(publication).await
    }
}

pub type RefreshFuture<'a> = BoxFuture<'a, AuthResultValue<()>>;

pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn name(&self) -> &str;

    fn base_url(&self) -> Option<&str> {
        None
    }

    fn headers(&self) -> Option<&ProviderHeaders> {
        None
    }

    fn auth(&self) -> &ProviderAuth;

    fn get_models(&self) -> AuthResultValue<Vec<Arc<Model>>>;

    fn get_all_models(&self) -> AuthResultValue<Vec<AnyModel>> {
        Ok(self.get_models()?.into_iter().map(AnyModel::Chat).collect())
    }

    fn classifier(&self) -> Option<Arc<dyn ProviderClassifier>> {
        None
    }

    fn images(&self) -> Option<Arc<dyn ProviderImages>> {
        None
    }

    fn refreshes_models(&self) -> bool {
        false
    }

    fn refresh_models_auth(&self) -> RefreshModelsAuth {
        RefreshModelsAuth::Credential
    }

    fn refresh_models(&self, _context: RefreshModelsContext) -> RefreshFuture<'_> {
        Box::pin(async { Ok(()) })
    }

    fn filter_models(
        &self,
        models: Vec<Arc<Model>>,
        _credential: Option<&Credential>,
    ) -> Vec<Arc<Model>> {
        models
    }

    fn has_filter_models(&self) -> bool {
        false
    }

    fn filter_all_models(
        &self,
        models: Vec<AnyModel>,
        _credential: Option<&Credential>,
    ) -> Option<Vec<AnyModel>> {
        Some(models)
    }

    fn has_filter_all_models(&self) -> bool {
        false
    }

    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError>;

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError>;

    fn fetch_deferred(
        &self,
        _model: Arc<Model>,
        _handle: crate::types::DeferredHandle,
        _options: crate::types::DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        None
    }

    fn cancel_deferred(
        &self,
        _model: Arc<Model>,
        _handle: crate::types::DeferredHandle,
        _options: crate::types::DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        None
    }
}

pub enum ProviderApis {
    Single(Arc<dyn ProviderStreams>),
    ByApi(IndexMap<String, Arc<dyn ProviderStreams>>),
}

pub type FetchModelsFuture = BoxFuture<'static, AuthResultValue<Vec<Value>>>;
pub type FetchModels = Arc<dyn Fn(RefreshModelsContext) -> FetchModelsFuture + Send + Sync>;
pub type FilterModels =
    Arc<dyn Fn(Vec<Arc<Model>>, Option<&Credential>) -> Vec<Arc<Model>> + Send + Sync>;
pub type FilterAllModels =
    Arc<dyn Fn(Vec<AnyModel>, Option<&Credential>) -> Vec<AnyModel> + Send + Sync>;

pub struct CreateProviderOptions {
    pub id: String,
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub headers: Option<ProviderHeaders>,
    pub auth: ProviderAuth,
    pub models: Vec<AnyModel>,
    pub fetch_models: Option<FetchModels>,
    pub filter_models: Option<FilterModels>,
    pub filter_all_models: Option<FilterAllModels>,
    pub api: Option<ProviderApis>,
    pub images: Option<IndexMap<String, Arc<dyn ProviderImages>>>,
    pub classifiers: Option<IndexMap<String, Arc<dyn ProviderClassifier>>>,
}

impl CreateProviderOptions {
    pub fn new(id: impl Into<String>, auth: ProviderAuth) -> Self {
        Self {
            id: id.into(),
            name: None,
            base_url: None,
            headers: None,
            auth,
            models: Vec::new(),
            fetch_models: None,
            filter_models: None,
            filter_all_models: None,
            api: None,
            images: None,
            classifiers: None,
        }
    }
}

struct ApiMapImages {
    provider: String,
    apis: IndexMap<String, Arc<dyn ProviderImages>>,
}

impl ProviderImages for ApiMapImages {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        match self.apis.get(&model.api) {
            Some(images) => images.generate_images(model, context, options),
            None => {
                let message = format!(
                    "Provider {} has no image generation implementation for \"{}\"",
                    self.provider, model.api
                );
                let result = image_error_result(&model, &message, &options.stream);
                Box::pin(async move { result })
            }
        }
    }
}

struct ApiMapClassifier {
    provider: String,
    apis: IndexMap<String, Arc<dyn ProviderClassifier>>,
}

impl ProviderClassifier for ApiMapClassifier {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        match self.apis.get(&model.api) {
            Some(classifier) => classifier.classify(model, context, options),
            None => {
                let message = format!(
                    "Provider {} has no classifier implementation for \"{}\"",
                    self.provider, model.api
                );
                let result = classifier_error_result(&model, &message, &options);
                Box::pin(async move { result })
            }
        }
    }
}

struct ModelLists {
    all: Vec<AnyModel>,
    chat: Vec<Arc<Model>>,
}

fn chat_models_of(models: &[AnyModel]) -> Vec<Arc<Model>> {
    models
        .iter()
        .filter_map(|model| match model {
            AnyModel::Chat(model) => Some(model.clone()),
            _ => None,
        })
        .collect()
}

fn model_key(model: &AnyModel) -> (ModelType, String) {
    (model.model_type(), model.id().to_owned())
}

pub struct ConfiguredProvider {
    id: String,
    name: String,
    base_url: Option<String>,
    headers: Option<ProviderHeaders>,
    auth: ProviderAuth,
    baseline: Vec<AnyModel>,
    lists: Arc<RwLock<ModelLists>>,
    fetch_models: Option<FetchModels>,
    filter_models: Option<FilterModels>,
    filter_all_models: Option<FilterAllModels>,
    api: Option<ProviderApis>,
    images: Option<Arc<dyn ProviderImages>>,
    classifier: Option<Arc<dyn ProviderClassifier>>,
}

pub fn create_provider(
    input: CreateProviderOptions,
) -> Result<Arc<ConfiguredProvider>, StreamError> {
    let has_streams = match &input.api {
        Some(ProviderApis::Single(_)) => true,
        Some(ProviderApis::ByApi(apis)) => !apis.is_empty(),
        None => false,
    };
    let has_images = input.images.as_ref().is_some_and(|apis| !apis.is_empty());
    let has_classifiers = input
        .classifiers
        .as_ref()
        .is_some_and(|apis| !apis.is_empty());
    if !has_streams && !has_images && !has_classifiers {
        return Err(StreamError::new(format!(
            "Provider {}: at least one of \"api\", \"images\", or \"classifiers\" is required.",
            input.id
        )));
    }
    let provider_id = input.id.clone();
    let lists = ModelLists {
        chat: chat_models_of(&input.models),
        all: input.models.clone(),
    };
    Ok(Arc::new(ConfiguredProvider {
        name: input.name.unwrap_or_else(|| input.id.clone()),
        id: input.id,
        base_url: input.base_url,
        headers: input.headers,
        auth: input.auth,
        baseline: input.models,
        lists: Arc::new(RwLock::new(lists)),
        fetch_models: input.fetch_models,
        filter_models: input.filter_models,
        filter_all_models: input.filter_all_models,
        api: input.api,
        images: input.images.filter(|apis| !apis.is_empty()).map(|apis| {
            Arc::new(ApiMapImages {
                provider: provider_id.clone(),
                apis,
            }) as Arc<dyn ProviderImages>
        }),
        classifier: input
            .classifiers
            .filter(|apis| !apis.is_empty())
            .map(|apis| {
                Arc::new(ApiMapClassifier {
                    provider: provider_id.clone(),
                    apis,
                }) as Arc<dyn ProviderClassifier>
            }),
    }))
}

impl ConfiguredProvider {
    fn streams_for(&self, api: &str) -> Result<&Arc<dyn ProviderStreams>, StreamError> {
        let found = match &self.api {
            Some(ProviderApis::Single(streams)) => Some(streams),
            Some(ProviderApis::ByApi(apis)) => apis.get(api),
            None => None,
        };
        found.ok_or_else(|| {
            StreamError::new(format!(
                "Provider {} has no API implementation for \"{api}\"",
                self.id
            ))
        })
    }
}

fn now_millis() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

impl Provider for ConfiguredProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    fn headers(&self) -> Option<&ProviderHeaders> {
        self.headers.as_ref()
    }

    fn auth(&self) -> &ProviderAuth {
        &self.auth
    }

    fn get_models(&self) -> AuthResultValue<Vec<Arc<Model>>> {
        Ok(self
            .lists
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .chat
            .clone())
    }

    fn get_all_models(&self) -> AuthResultValue<Vec<AnyModel>> {
        Ok(self
            .lists
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .all
            .clone())
    }

    fn classifier(&self) -> Option<Arc<dyn ProviderClassifier>> {
        self.classifier.clone()
    }

    fn images(&self) -> Option<Arc<dyn ProviderImages>> {
        self.images.clone()
    }

    fn refreshes_models(&self) -> bool {
        self.fetch_models.is_some()
    }

    fn refresh_models(&self, context: RefreshModelsContext) -> RefreshFuture<'_> {
        Box::pin(async move {
            let Some(fetch) = &self.fetch_models else {
                return Ok(());
            };
            if let Some(stored) = &context.stored {
                let restored: Vec<AnyModel> = stored
                    .models
                    .iter()
                    .filter_map(|value| AnyModel::from_value(value.clone()))
                    .filter(|model| model.provider() == self.id)
                    .collect();
                let lists = self.lists.clone();
                let baseline = self.baseline.clone();
                let published = context
                    .publish(ModelsPublication {
                        persist: ModelsPersistence::Keep,
                        update: Some(Box::new(move || {
                            apply_dynamic_models(&lists, &baseline, restored);
                        })),
                    })
                    .await?;
                if !published {
                    return Ok(());
                }
            }
            if !context.allow_network || context.signal.is_cancelled() {
                return Ok(());
            }
            let fetched = fetch(context.clone()).await?;
            if context.signal.is_cancelled() {
                return Ok(());
            }
            let (values, refreshed): (Vec<Value>, Vec<AnyModel>) = fetched
                .into_iter()
                .filter_map(|value| AnyModel::from_value(value.clone()).map(|model| (value, model)))
                .unzip();
            let lists = self.lists.clone();
            let baseline = self.baseline.clone();
            context
                .publish(ModelsPublication {
                    persist: ModelsPersistence::Write(ModelsStoreEntry {
                        models: values,
                        checked_at: Some(now_millis()),
                        ..Default::default()
                    }),
                    update: Some(Box::new(move || {
                        apply_dynamic_models(&lists, &baseline, refreshed);
                    })),
                })
                .await?;
            Ok(())
        })
    }

    fn filter_models(
        &self,
        models: Vec<Arc<Model>>,
        credential: Option<&Credential>,
    ) -> Vec<Arc<Model>> {
        match &self.filter_models {
            Some(filter) => filter(models, credential),
            None => models,
        }
    }

    fn has_filter_models(&self) -> bool {
        self.filter_models.is_some()
    }

    fn filter_all_models(
        &self,
        models: Vec<AnyModel>,
        credential: Option<&Credential>,
    ) -> Option<Vec<AnyModel>> {
        self.filter_all_models
            .as_ref()
            .map(|filter| filter(models, credential))
    }

    fn has_filter_all_models(&self) -> bool {
        self.filter_all_models.is_some()
    }

    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.streams_for(&model.api)?
            .stream(model, context, options)
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.streams_for(&model.api)?
            .stream_simple(model, context, options)
    }

    fn fetch_deferred(
        &self,
        model: Arc<Model>,
        handle: crate::types::DeferredHandle,
        options: crate::types::DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        match self.streams_for(&model.api) {
            Ok(streams) => streams.fetch_deferred(model, handle, options),
            Err(error) => Some(Err(error)),
        }
    }

    fn cancel_deferred(
        &self,
        model: Arc<Model>,
        handle: crate::types::DeferredHandle,
        options: crate::types::DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        match self.streams_for(&model.api) {
            Ok(streams) => streams.cancel_deferred(model, handle, options),
            Err(error) => Some(Box::pin(async move { Err(error) })),
        }
    }
}

fn apply_dynamic_models(lists: &RwLock<ModelLists>, baseline: &[AnyModel], dynamic: Vec<AnyModel>) {
    let mut merged = baseline.to_vec();
    let mut index_by_key: IndexMap<(ModelType, String), usize> = IndexMap::new();
    for (index, model) in merged.iter().enumerate() {
        index_by_key.entry(model_key(model)).or_insert(index);
    }
    for model in dynamic {
        let key = model_key(&model);
        match index_by_key.get(&key) {
            Some(&index) => merged[index] = model,
            None => {
                index_by_key.insert(key, merged.len());
                merged.push(model);
            }
        }
    }
    let chat = chat_models_of(&merged);
    let mut lists = lists
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    lists.all = merged;
    lists.chat = chat;
}

pub(crate) struct AuthOnlyProvider {
    id: String,
    auth: ProviderAuth,
}

impl AuthOnlyProvider {
    pub(crate) fn new(id: impl Into<String>, auth: ProviderAuth) -> Self {
        Self {
            id: id.into(),
            auth,
        }
    }
}

impl Provider for AuthOnlyProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.id
    }

    fn auth(&self) -> &ProviderAuth {
        &self.auth
    }

    fn get_models(&self) -> AuthResultValue<Vec<Arc<Model>>> {
        Ok(Vec::new())
    }

    fn stream(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Err(StreamError::new(format!(
            "Provider {} has no API implementation for \"{}\"",
            self.id, model.api
        )))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Err(StreamError::new(format!(
            "Provider {} has no API implementation for \"{}\"",
            self.id, model.api
        )))
    }
}
