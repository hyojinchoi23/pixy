use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use pixy_ai::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthResult, AuthResultValue,
        ModelAuth, OAuthAuth, OAuthCredential, ProviderAuth,
    },
    models::{
        ApiStreamOptions, Provider, ProviderStreams, RefreshFuture, RefreshModelsAuth,
        RefreshModelsContext,
    },
    types::{
        AnyModel, AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Context,
        Model, SharedAssistantMessage, SimpleStreamOptions, StopReason, StreamError, StreamOptions,
        TranscriptContext, Usage,
    },
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub fn model_from(value: Value) -> Arc<Model> {
    Arc::new(serde_json::from_value(value).expect("model json"))
}

pub fn test_model(provider: &str, id: &str) -> Arc<Model> {
    api_model("test-api", provider, id)
}

pub fn api_model(api: &str, provider: &str, id: &str) -> Arc<Model> {
    model_from(json!({
        "id": id,
        "name": id,
        "api": api,
        "provider": provider,
        "baseUrl": "https://example.test/v1",
        "reasoning": false,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 10000,
        "maxTokens": 1000,
    }))
}

pub fn chat_context() -> Context {
    serde_json::from_value(json!({"messages": [{"role": "user", "content": "hi", "timestamp": 0}]}))
        .expect("context json")
}

pub fn done_message(model: &Model, text: &str) -> AssistantMessage {
    serde_json::from_value(json!({
        "role": "assistant",
        "content": [{"type": "text", "text": text}],
        "api": model.api,
        "provider": model.provider,
        "model": model.id,
        "usage": serde_json::to_value(Usage::default()).expect("usage"),
        "stopReason": "stop",
        "timestamp": 0,
    }))
    .expect("message json")
}

pub fn done_stream(model: &Model, text: &str) -> AssistantMessageEventStream {
    let (sender, stream) = AssistantMessageEventStream::channel();
    let message = SharedAssistantMessage::new(done_message(model, text));
    sender.push(AssistantMessageEvent::Start {
        partial: message.clone(),
    });
    sender.finish(
        AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: message.clone(),
        },
        message,
    );
    stream
}

pub struct FakeContext {
    pub env: HashMap<String, String>,
    pub files: Vec<String>,
}

impl FakeContext {
    pub fn new(env: &[(&str, &str)], files: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            env: env
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
            files: files.iter().map(|file| (*file).into()).collect(),
        })
    }
}

impl AuthContext for FakeContext {
    fn env(&self, name: &str) -> Option<String> {
        self.env
            .get(name)
            .filter(|value| !value.is_empty())
            .cloned()
    }

    fn file_exists(&self, path: &str) -> bool {
        self.files.iter().any(|file| file == path)
    }
}

pub struct AmbientAuth;

impl ApiKeyAuth for AmbientAuth {
    fn name(&self) -> &str {
        "Ambient"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async {
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth::default(),
                env: None,
                source: None,
            }))
        })
    }
}

pub fn ambient_auth() -> ProviderAuth {
    ProviderAuth {
        api_key: Some(Arc::new(AmbientAuth)),
        oauth: None,
    }
}

pub struct EnvKeyAuth(pub Option<&'static str>);

impl ApiKeyAuth for EnvKeyAuth {
    fn name(&self) -> &str {
        "Test API key"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            let stored = credential.and_then(|credential| credential.key.clone());
            let Some(key) = stored.clone().or_else(|| self.0.map(str::to_owned)) else {
                return Ok(None);
            };
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth {
                    api_key: Some(key),
                    ..Default::default()
                },
                env: None,
                source: Some(
                    if credential.is_some() {
                        "stored"
                    } else {
                        "env"
                    }
                    .into(),
                ),
            }))
        })
    }
}

pub fn env_key_auth(key: Option<&'static str>) -> ProviderAuth {
    ProviderAuth {
        api_key: Some(Arc::new(EnvKeyAuth(key))),
        oauth: None,
    }
}

type RefreshFn =
    Arc<dyn Fn(RefreshModelsContext) -> BoxFuture<'static, AuthResultValue<()>> + Send + Sync>;
type ModelsFn = Arc<dyn Fn() -> AuthResultValue<Vec<Arc<Model>>> + Send + Sync>;

#[derive(Clone)]
pub struct ProviderCall {
    pub model: Arc<Model>,
    pub options: StreamOptions,
}

pub struct TestProvider {
    pub id: String,
    pub auth: ProviderAuth,
    pub models: ModelsFn,
    pub refresh: Option<RefreshFn>,
    pub refresh_auth: RefreshModelsAuth,
    pub base_url: Option<String>,
    pub all_models_error: bool,
    pub calls: Arc<Mutex<Vec<ProviderCall>>>,
}

impl TestProvider {
    pub fn new(id: &str) -> Self {
        let models = vec![test_model(id, "model-a")];
        Self {
            id: id.into(),
            auth: ambient_auth(),
            models: Arc::new(move || Ok(models.clone())),
            refresh: None,
            refresh_auth: RefreshModelsAuth::Credential,
            base_url: None,
            all_models_error: false,
            calls: Arc::default(),
        }
    }

    pub fn with_models(mut self, models: Vec<Arc<Model>>) -> Self {
        self.models = Arc::new(move || Ok(models.clone()));
        self
    }

    pub fn with_refresh(
        mut self,
        refresh: impl Fn(RefreshModelsContext) -> BoxFuture<'static, AuthResultValue<()>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.refresh = Some(Arc::new(refresh));
        self
    }

    pub fn build(self) -> Arc<dyn Provider> {
        Arc::new(self)
    }

    fn respond(&self, model: Arc<Model>, options: StreamOptions) -> AssistantMessageEventStream {
        let stream = done_stream(&model, "ok");
        self.calls
            .lock()
            .expect("calls lock")
            .push(ProviderCall { model, options });
        stream
    }
}

impl Provider for TestProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.id
    }

    fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    fn auth(&self) -> &ProviderAuth {
        &self.auth
    }

    fn get_models(&self) -> AuthResultValue<Vec<Arc<Model>>> {
        (self.models)()
    }

    fn get_all_models(&self) -> AuthResultValue<Vec<AnyModel>> {
        if self.all_models_error {
            return Err(pixy_ai::auth::types::AuthError::new(
                pixy_ai::auth::types::AuthErrorKind::Provider,
                "all models unavailable",
            ));
        }
        Ok((self.models)()?.into_iter().map(AnyModel::Chat).collect())
    }

    fn refreshes_models(&self) -> bool {
        self.refresh.is_some()
    }

    fn refresh_models_auth(&self) -> RefreshModelsAuth {
        self.refresh_auth
    }

    fn refresh_models(&self, context: RefreshModelsContext) -> RefreshFuture<'_> {
        match &self.refresh {
            Some(refresh) => refresh(context),
            None => Box::pin(async { Ok(()) }),
        }
    }

    fn stream(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(self.respond(model, options.stream))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Ok(self.respond(model, options.stream))
    }
}

pub struct RecordingStreams {
    pub label: &'static str,
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl RecordingStreams {
    fn respond(&self, model: Arc<Model>) -> Result<AssistantMessageEventStream, StreamError> {
        self.calls
            .lock()
            .expect("calls lock")
            .push(format!("{}:{}", self.label, model.id));
        Ok(done_stream(&model, "ok"))
    }
}

impl ProviderStreams for RecordingStreams {
    fn stream(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.respond(model)
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _context: TranscriptContext,
        _options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.respond(model)
    }
}

pub struct TestOAuth {
    pub refreshed: Option<OAuthCredential>,
}

impl OAuthAuth for TestOAuth {
    fn name(&self) -> &str {
        "Test OAuth"
    }

    fn login<'a>(
        &'a self,
        _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
        _options: pixy_ai::auth::types::LoginOptions<'a>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async {
            Err(pixy_ai::auth::types::AuthError::new(
                pixy_ai::auth::types::AuthErrorKind::Auth,
                "not used",
            ))
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        let refreshed = self.refreshed.clone().unwrap_or_else(|| credential.clone());
        Box::pin(async move { Ok(refreshed) })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        let api_key = credential.access.clone();
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(api_key),
                ..Default::default()
            })
        })
    }
}

pub fn oauth_auth(refreshed: Option<OAuthCredential>) -> ProviderAuth {
    ProviderAuth {
        api_key: None,
        oauth: Some(Arc::new(TestOAuth { refreshed })),
    }
}

type OAuthRefresh = Arc<
    dyn Fn(OAuthCredential) -> BoxFuture<'static, AuthResultValue<OAuthCredential>> + Send + Sync,
>;

pub struct CallbackOAuth(pub OAuthRefresh);

impl OAuthAuth for CallbackOAuth {
    fn name(&self) -> &str {
        "Callback OAuth"
    }

    fn login<'a>(
        &'a self,
        _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
        _options: pixy_ai::auth::types::LoginOptions<'a>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async {
            Err(pixy_ai::auth::types::AuthError::new(
                pixy_ai::auth::types::AuthErrorKind::Auth,
                "not used",
            ))
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        (self.0)(credential.clone())
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        let api_key = credential.access.clone();
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(api_key),
                ..Default::default()
            })
        })
    }
}

pub fn callback_oauth(
    refresh: impl Fn(OAuthCredential) -> BoxFuture<'static, AuthResultValue<OAuthCredential>>
    + Send
    + Sync
    + 'static,
) -> ProviderAuth {
    ProviderAuth {
        api_key: None,
        oauth: Some(Arc::new(CallbackOAuth(Arc::new(refresh)))),
    }
}
