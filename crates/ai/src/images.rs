use std::sync::Arc;

use crate::{
    images_api_registry::ImagesApiRegistry,
    types::{AssistantImages, ImageModel, ImagesContext, ImagesOptions, StreamError},
};

pub async fn generate_images(
    registry: &ImagesApiRegistry,
    model: Arc<ImageModel>,
    context: ImagesContext,
    options: ImagesOptions,
) -> Result<AssistantImages, StreamError> {
    Ok(registry.generate_images(model, context, options)?.await)
}
