use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    api::{openrouter_chat_images, openrouter_images},
    models::ProviderImages,
    types::{AssistantImages, ImageModel, ImagesContext, ImagesOptions, StreamError},
};

#[derive(Clone)]
pub struct ImagesApiProvider {
    pub api: String,
    pub images: Arc<dyn ProviderImages>,
}

struct RegisteredImagesApiProvider {
    provider: ImagesApiProvider,
    source_id: Option<String>,
}

#[derive(Default)]
pub struct ImagesApiRegistry {
    providers: IndexMap<String, RegisteredImagesApiProvider>,
}

struct ChatImagesApi;

impl ProviderImages for ChatImagesApi {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> futures::future::BoxFuture<'static, AssistantImages> {
        Box::pin(openrouter_chat_images::generate_images(
            model, context, options,
        ))
    }
}

struct ImagesApi;

impl ProviderImages for ImagesApi {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> futures::future::BoxFuture<'static, AssistantImages> {
        Box::pin(openrouter_images::generate_images(model, context, options))
    }
}

impl ImagesApiRegistry {
    pub fn with_builtins() -> Self {
        let mut registry = Self::default();
        registry.register(
            ImagesApiProvider {
                api: "openrouter-chat-images".into(),
                images: Arc::new(ChatImagesApi),
            },
            None,
        );
        registry.register(
            ImagesApiProvider {
                api: "openrouter-images".into(),
                images: Arc::new(ImagesApi),
            },
            None,
        );
        registry
    }

    pub fn register(&mut self, provider: ImagesApiProvider, source_id: Option<String>) {
        self.providers.insert(
            provider.api.clone(),
            RegisteredImagesApiProvider {
                provider,
                source_id,
            },
        );
    }

    pub fn get(&self, api: &str) -> Option<&ImagesApiProvider> {
        self.providers
            .get(api)
            .map(|registered| &registered.provider)
    }

    pub fn source_id(&self, api: &str) -> Option<&str> {
        self.providers.get(api)?.source_id.as_deref()
    }

    pub fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> Result<futures::future::BoxFuture<'static, AssistantImages>, StreamError> {
        let provider = self.get(&model.api).ok_or_else(|| {
            StreamError::new(format!("No API provider registered for api: {}", model.api))
        })?;
        Ok(provider.images.generate_images(model, context, options))
    }
}
