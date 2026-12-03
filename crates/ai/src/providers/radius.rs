use std::{
    sync::{Arc, RwLock},
    time::SystemTime,
};

use serde_json::Value;

use crate::{
    auth::{
        context::EmptyAuthContext,
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::radius::{RadiusOAuth, RadiusOAuthOptions},
        types::{
            AuthContext, AuthError, AuthErrorKind, AuthResultValue, Credential, OAuthAuth,
            ProviderAuth,
        },
    },
    models::{
        ApiStreamOptions, ModelsPersistence, ModelsPublication, Provider, ProviderClassifier,
        ProviderImages, RefreshFuture, RefreshModelsContext,
    },
    models_generated::provider_catalog,
    models_store::ModelsStoreEntry,
    providers::api_streams::{pi_decision_api, pi_image_api, pi_messages_api},
    providers::radius_config::{
        DEFAULT_RADIUS_GATEWAY, get_radius_all_models_from_config, get_radius_models,
        load_radius_gateway_config, normalize_radius_gateway_url,
    },
    types::{
        AnyModel, AssistantMessageEventStream, Model, ModelType, SimpleStreamOptions, StreamError,
        TranscriptContext,
    },
    utils::http::{Fetch, ReqwestFetch},
};

#[derive(Default)]
pub struct RadiusProviderOptions {
    pub id: Option<String>,
    pub name: Option<String>,
    pub gateway: Option<String>,
    pub fetch: Option<Arc<dyn Fetch>>,
    pub auth_context: Option<Arc<dyn AuthContext>>,
}

struct RadiusProvider {
    id: String,
    name: String,
    gateway: String,
    auth: ProviderAuth,
    baseline: Vec<AnyModel>,
    dynamic: Arc<RwLock<Option<Vec<AnyModel>>>>,
    fetch: Option<Arc<dyn Fetch>>,
}

fn now_millis() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

fn is_radius_model(model: &AnyModel) -> bool {
    matches!(
        model.model_type(),
        ModelType::Chat | ModelType::Image | ModelType::Classifier
    )
}

impl RadiusProvider {
    fn current(&self) -> Vec<AnyModel> {
        self.dynamic
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| self.baseline.clone())
    }

    fn setter(&self, models: Vec<AnyModel>) -> Box<dyn FnOnce() + Send> {
        let dynamic = self.dynamic.clone();
        Box::new(move || {
            *dynamic
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(models);
        })
    }
}

fn to_values(models: &[AnyModel]) -> Vec<Value> {
    models.iter().map(AnyModel::to_value).collect()
}

impl Provider for RadiusProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn auth(&self) -> &ProviderAuth {
        &self.auth
    }

    fn get_models(&self) -> AuthResultValue<Vec<Arc<Model>>> {
        Ok(self
            .current()
            .into_iter()
            .filter_map(|model| match model {
                AnyModel::Chat(model) => Some(model),
                _ => None,
            })
            .collect())
    }

    fn get_all_models(&self) -> AuthResultValue<Vec<AnyModel>> {
        Ok(self.current())
    }

    fn refreshes_models(&self) -> bool {
        true
    }

    fn refresh_models(&self, context: RefreshModelsContext) -> RefreshFuture<'_> {
        Box::pin(async move {
            if let Some(stored) = &context.stored {
                let restored: Vec<AnyModel> = stored
                    .models
                    .iter()
                    .filter_map(|value| AnyModel::from_value(value.clone()))
                    .filter(|model| model.provider() == self.id && is_radius_model(model))
                    .collect();
                let published = context
                    .publish(ModelsPublication {
                        persist: ModelsPersistence::Keep,
                        update: Some(self.setter(restored)),
                    })
                    .await?;
                if !published {
                    return Ok(());
                }
            } else if let Some(Credential::OAuth(credential)) = &context.credential {
                let legacy = get_radius_models(&self.id, Some(credential));
                if !legacy.is_empty() {
                    let published = context
                        .publish(ModelsPublication {
                            persist: ModelsPersistence::Write(ModelsStoreEntry {
                                models: to_values(&legacy),
                                checked_at: Some(now_millis()),
                                ..Default::default()
                            }),
                            update: Some(self.setter(legacy)),
                        })
                        .await?;
                    if !published {
                        return Ok(());
                    }
                }
            }
            if !context.allow_network || context.signal.is_cancelled() {
                return Ok(());
            }
            let api_key = match &context.credential {
                Some(Credential::OAuth(credential)) => Some(credential.access.clone()),
                Some(Credential::ApiKey(credential)) => credential.key.clone(),
                None => None,
            };
            let fetch: Arc<dyn Fetch> = match &self.fetch {
                Some(fetch) => fetch.clone(),
                None => Arc::new(
                    context
                        .http
                        .clone()
                        .and_then(|config| ReqwestFetch::with_config(&config))
                        .map_err(|error| {
                            AuthError::new(AuthErrorKind::ModelSource, error.message)
                        })?,
                ),
            };
            let config = load_radius_gateway_config(
                &self.gateway,
                api_key.as_deref(),
                &context.signal,
                &*fetch,
            )
            .await
            .map_err(|message| AuthError::new(AuthErrorKind::ModelSource, message))?;
            if context.signal.is_cancelled() {
                return Ok(());
            }
            let refreshed = get_radius_all_models_from_config(&self.id, &config);
            context
                .publish(ModelsPublication {
                    persist: ModelsPersistence::Write(ModelsStoreEntry {
                        models: to_values(&refreshed),
                        checked_at: Some(now_millis()),
                        ..Default::default()
                    }),
                    update: Some(self.setter(refreshed)),
                })
                .await?;
            Ok(())
        })
    }

    fn classifier(&self) -> Option<Arc<dyn ProviderClassifier>> {
        Some(pi_decision_api())
    }

    fn images(&self) -> Option<Arc<dyn ProviderImages>> {
        Some(pi_image_api())
    }

    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        pi_messages_api().stream(model, context, options)
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        pi_messages_api().stream_simple(model, context, options)
    }
}

pub fn radius_provider(options: RadiusProviderOptions) -> Arc<dyn Provider> {
    let id = options.id.unwrap_or_else(|| "radius".into());
    let name = options.name.unwrap_or_else(|| "Radius".into());
    let gateway =
        normalize_radius_gateway_url(options.gateway.as_deref().unwrap_or(DEFAULT_RADIUS_GATEWAY));
    let baseline = if gateway == normalize_radius_gateway_url(DEFAULT_RADIUS_GATEWAY) {
        provider_catalog("radius")
            .map(|catalog| {
                let mut models = catalog.chat_and_classifier();
                models.extend(catalog.image_models.iter().cloned().map(AnyModel::Image));
                models
                    .iter()
                    .map(|model| {
                        if model.provider() == id {
                            model.clone()
                        } else {
                            model.with_provider(&id)
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let auth_context: Arc<dyn AuthContext> = options
        .auth_context
        .unwrap_or_else(|| Arc::new(EmptyAuthContext));
    let oauth_options = RadiusOAuthOptions {
        name: name.clone(),
        gateway: gateway.clone(),
    };
    let oauth_name = name.clone();
    Arc::new(RadiusProvider {
        auth: ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Radius API key",
                &["RADIUS_API_KEY"],
            ))),
            oauth: Some(Arc::new(LazyOAuth::new(
                oauth_name,
                false,
                None,
                move || {
                    let context = auth_context.clone();
                    let options = RadiusOAuthOptions {
                        name: oauth_options.name.clone(),
                        gateway: oauth_options.gateway.clone(),
                    };
                    Box::pin(async move {
                        RadiusOAuth::system(options, &*context)
                            .map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
                    })
                },
            ))),
        },
        id,
        name,
        gateway,
        baseline,
        dynamic: Arc::default(),
        fetch: options.fetch,
    })
}
