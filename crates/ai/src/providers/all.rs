use std::sync::Arc;

use crate::{
    auth::{context::EmptyAuthContext, types::AuthContext},
    models::{CreateModelsOptions, Models, Provider, create_models},
    models_generated::{builtin_provider_ids, model_data_generated_at, provider_catalog},
    providers::*,
    types::{AnyModel, ClassifierModel, ImageModel, Model},
};

pub use super::radius::radius_provider;

pub fn get_builtin_model(provider: &str, model_id: &str) -> Option<Arc<Model>> {
    provider_catalog(provider)?
        .models
        .iter()
        .find(|model| model.id == model_id)
        .cloned()
}

pub fn get_builtin_image_model(provider: &str, model_id: &str) -> Option<Arc<ImageModel>> {
    provider_catalog(provider)?
        .image_models
        .iter()
        .find(|model| model.id == model_id)
        .cloned()
}

pub fn get_builtin_classifier_model(
    provider: &str,
    model_id: &str,
) -> Option<Arc<ClassifierModel>> {
    provider_catalog(provider)?
        .classifier_models
        .iter()
        .find(|model| model.id == model_id)
        .cloned()
}

pub fn get_builtin_providers() -> Vec<&'static str> {
    builtin_provider_ids()
}

pub fn get_builtin_model_data_generated_at() -> Option<i64> {
    model_data_generated_at()
}

pub fn get_builtin_models(provider: &str) -> Vec<Arc<Model>> {
    provider_catalog(provider)
        .map(|catalog| catalog.models.clone())
        .unwrap_or_default()
}

pub fn get_builtin_image_models(provider: &str) -> Vec<Arc<ImageModel>> {
    provider_catalog(provider)
        .map(|catalog| catalog.image_models.clone())
        .unwrap_or_default()
}

pub fn get_builtin_classifier_models(provider: &str) -> Vec<Arc<ClassifierModel>> {
    provider_catalog(provider)
        .map(|catalog| catalog.classifier_models.clone())
        .unwrap_or_default()
}

pub fn get_all_builtin_models(provider: &str) -> Vec<AnyModel> {
    provider_catalog(provider)
        .map(|catalog| catalog.all())
        .unwrap_or_default()
}

pub fn builtin_providers(auth_context: Arc<dyn AuthContext>) -> Vec<Arc<dyn Provider>> {
    vec![
        amazon_bedrock::amazon_bedrock_provider(),
        ant_ling::ant_ling_provider(),
        anthropic::anthropic_provider(auth_context.clone()),
        azure::azure_provider(),
        baseten::baseten_provider(),
        cerebras::cerebras_provider(),
        cloudflare_ai_gateway::cloudflare_ai_gateway_provider(),
        cloudflare_workers_ai::cloudflare_workers_ai_provider(),
        deepseek::deepseek_provider(),
        fireworks::fireworks_provider(),
        github_copilot::github_copilot_provider(auth_context.clone()),
        google::google_provider(),
        google_vertex::google_vertex_provider(),
        groq::groq_provider(),
        huggingface::huggingface_provider(),
        kimi_coding::kimi_coding_provider(auth_context.clone()),
        meta::meta_provider(auth_context.clone()),
        minimax::minimax_provider(),
        minimax_cn::minimax_cn_provider(),
        mistral::mistral_provider(),
        moonshotai::moonshotai_provider(),
        moonshotai_cn::moonshotai_cn_provider(),
        nvidia::nvidia_provider(),
        openai::openai_provider(auth_context.clone()),
        openai_codex::openai_codex_provider(auth_context.clone()),
        opencode::opencode_provider(),
        opencode_go::opencode_go_provider(),
        openrouter::openrouter_provider(auth_context.clone()),
        qwen_token_plan::qwen_token_plan_provider(),
        qwen_token_plan_cn::qwen_token_plan_cn_provider(),
        qwen_token_plan_individual::qwen_token_plan_individual_provider(),
        qwen_token_plan_individual_cn::qwen_token_plan_individual_cn_provider(),
        radius::radius_provider(super::radius::RadiusProviderOptions {
            auth_context: Some(auth_context.clone()),
            ..Default::default()
        }),
        together::together_provider(),
        typesafe::typesafe_provider(),
        vercel_ai_gateway::vercel_ai_gateway_provider(),
        xai::xai_provider(auth_context.clone()),
        xiaomi::xiaomi_provider(),
        xiaomi_token_plan_ams::xiaomi_token_plan_ams_provider(),
        xiaomi_token_plan_cn::xiaomi_token_plan_cn_provider(),
        xiaomi_token_plan_sgp::xiaomi_token_plan_sgp_provider(),
        zai::zai_provider(),
        zai_coding_cn::zai_coding_cn_provider(),
    ]
}

pub fn builtin_models(mut options: CreateModelsOptions) -> Models {
    let auth_context = options
        .auth_context
        .get_or_insert_with(|| Arc::new(EmptyAuthContext))
        .clone();
    let mut models = create_models(options);
    for provider in builtin_providers(auth_context) {
        models.set_provider(provider);
    }
    models
}
