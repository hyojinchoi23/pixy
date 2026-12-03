use std::{collections::HashMap, sync::Arc, sync::LazyLock};

use indexmap::IndexMap;

use crate::{
    model_catalog::{
        flatten_chat_model_catalog, flatten_classifier_model_catalog, flatten_image_model_catalog,
    },
    types::{AnyModel, ClassifierModel, ImageModel, JsonObject, Model},
};

const MANIFEST: &str = include_str!("../../../packages/ai/src/providers/data/.manifest.json");

const PROVIDER_DATA: &[(&str, &str)] = &[
    (
        "amazon-bedrock",
        include_str!("../../../packages/ai/src/providers/data/amazon-bedrock.json"),
    ),
    (
        "ant-ling",
        include_str!("../../../packages/ai/src/providers/data/ant-ling.json"),
    ),
    (
        "anthropic",
        include_str!("../../../packages/ai/src/providers/data/anthropic.json"),
    ),
    (
        "azure",
        include_str!("../../../packages/ai/src/providers/data/azure.json"),
    ),
    (
        "baseten",
        include_str!("../../../packages/ai/src/providers/data/baseten.json"),
    ),
    (
        "cerebras",
        include_str!("../../../packages/ai/src/providers/data/cerebras.json"),
    ),
    (
        "cloudflare-ai-gateway",
        include_str!("../../../packages/ai/src/providers/data/cloudflare-ai-gateway.json"),
    ),
    (
        "cloudflare-workers-ai",
        include_str!("../../../packages/ai/src/providers/data/cloudflare-workers-ai.json"),
    ),
    (
        "deepseek",
        include_str!("../../../packages/ai/src/providers/data/deepseek.json"),
    ),
    (
        "fireworks",
        include_str!("../../../packages/ai/src/providers/data/fireworks.json"),
    ),
    (
        "github-copilot",
        include_str!("../../../packages/ai/src/providers/data/github-copilot.json"),
    ),
    (
        "google-vertex",
        include_str!("../../../packages/ai/src/providers/data/google-vertex.json"),
    ),
    (
        "google",
        include_str!("../../../packages/ai/src/providers/data/google.json"),
    ),
    (
        "groq",
        include_str!("../../../packages/ai/src/providers/data/groq.json"),
    ),
    (
        "huggingface",
        include_str!("../../../packages/ai/src/providers/data/huggingface.json"),
    ),
    (
        "kimi-coding",
        include_str!("../../../packages/ai/src/providers/data/kimi-coding.json"),
    ),
    (
        "meta",
        include_str!("../../../packages/ai/src/providers/data/meta.json"),
    ),
    (
        "minimax-cn",
        include_str!("../../../packages/ai/src/providers/data/minimax-cn.json"),
    ),
    (
        "minimax",
        include_str!("../../../packages/ai/src/providers/data/minimax.json"),
    ),
    (
        "mistral",
        include_str!("../../../packages/ai/src/providers/data/mistral.json"),
    ),
    (
        "moonshotai-cn",
        include_str!("../../../packages/ai/src/providers/data/moonshotai-cn.json"),
    ),
    (
        "moonshotai",
        include_str!("../../../packages/ai/src/providers/data/moonshotai.json"),
    ),
    (
        "nvidia",
        include_str!("../../../packages/ai/src/providers/data/nvidia.json"),
    ),
    (
        "openai-codex",
        include_str!("../../../packages/ai/src/providers/data/openai-codex.json"),
    ),
    (
        "openai",
        include_str!("../../../packages/ai/src/providers/data/openai.json"),
    ),
    (
        "opencode-go",
        include_str!("../../../packages/ai/src/providers/data/opencode-go.json"),
    ),
    (
        "opencode",
        include_str!("../../../packages/ai/src/providers/data/opencode.json"),
    ),
    (
        "openrouter",
        include_str!("../../../packages/ai/src/providers/data/openrouter.json"),
    ),
    (
        "qwen-token-plan-cn",
        include_str!("../../../packages/ai/src/providers/data/qwen-token-plan-cn.json"),
    ),
    (
        "qwen-token-plan-individual-cn",
        include_str!("../../../packages/ai/src/providers/data/qwen-token-plan-individual-cn.json"),
    ),
    (
        "qwen-token-plan-individual",
        include_str!("../../../packages/ai/src/providers/data/qwen-token-plan-individual.json"),
    ),
    (
        "qwen-token-plan",
        include_str!("../../../packages/ai/src/providers/data/qwen-token-plan.json"),
    ),
    (
        "radius",
        include_str!("../../../packages/ai/src/providers/data/radius.json"),
    ),
    (
        "together",
        include_str!("../../../packages/ai/src/providers/data/together.json"),
    ),
    (
        "typesafe",
        include_str!("../../../packages/ai/src/providers/data/typesafe.json"),
    ),
    (
        "vercel-ai-gateway",
        include_str!("../../../packages/ai/src/providers/data/vercel-ai-gateway.json"),
    ),
    (
        "xai",
        include_str!("../../../packages/ai/src/providers/data/xai.json"),
    ),
    (
        "xiaomi-token-plan-ams",
        include_str!("../../../packages/ai/src/providers/data/xiaomi-token-plan-ams.json"),
    ),
    (
        "xiaomi-token-plan-cn",
        include_str!("../../../packages/ai/src/providers/data/xiaomi-token-plan-cn.json"),
    ),
    (
        "xiaomi-token-plan-sgp",
        include_str!("../../../packages/ai/src/providers/data/xiaomi-token-plan-sgp.json"),
    ),
    (
        "xiaomi",
        include_str!("../../../packages/ai/src/providers/data/xiaomi.json"),
    ),
    (
        "zai-coding-cn",
        include_str!("../../../packages/ai/src/providers/data/zai-coding-cn.json"),
    ),
    (
        "zai",
        include_str!("../../../packages/ai/src/providers/data/zai.json"),
    ),
];

#[derive(Default)]
pub struct ProviderCatalog {
    pub models: Vec<Arc<Model>>,
    pub image_models: Vec<Arc<ImageModel>>,
    pub classifier_models: Vec<Arc<ClassifierModel>>,
}

static CATALOG: LazyLock<IndexMap<&'static str, ProviderCatalog>> = LazyLock::new(|| {
    PROVIDER_DATA
        .iter()
        .map(|(provider, data)| {
            // INFALLIBLE: 번들된 모델 데이터는 시험(models_generated::tests)이 모든 항목의 파싱을 확인한다.
            let groups: JsonObject = serde_json::from_str(data).unwrap_or_default();
            (
                *provider,
                ProviderCatalog {
                    models: flatten_chat_model_catalog(&groups),
                    image_models: flatten_image_model_catalog(&groups),
                    classifier_models: flatten_classifier_model_catalog(&groups),
                },
            )
        })
        .collect()
});

pub fn builtin_provider_ids() -> Vec<&'static str> {
    CATALOG.keys().copied().collect()
}

pub fn provider_catalog(provider: &str) -> Option<&'static ProviderCatalog> {
    CATALOG.get(provider)
}

pub fn model_data_generated_at() -> Option<i64> {
    let manifest: HashMap<String, serde_json::Value> = serde_json::from_str(MANIFEST).ok()?;
    let generated_at = manifest.get("generatedAt")?.as_str()?;
    parse_iso_millis(generated_at)
}

fn parse_iso_millis(text: &str) -> Option<i64> {
    let text = text.strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    let (clock, millis) = time.split_once('.').unwrap_or((time, "0"));
    let mut clock = clock.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next()?.parse().ok()?;
    let millis: i64 = format!("{millis:0<3}").get(..3)?.parse().ok()?;
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + millis)
}

impl ProviderCatalog {
    pub fn chat(&self) -> Vec<AnyModel> {
        self.models.iter().cloned().map(AnyModel::Chat).collect()
    }

    pub fn chat_and_classifier(&self) -> Vec<AnyModel> {
        let mut models = self.chat();
        models.extend(
            self.classifier_models
                .iter()
                .cloned()
                .map(AnyModel::Classifier),
        );
        models
    }

    pub fn all(&self) -> Vec<AnyModel> {
        let mut models = self.chat();
        models.extend(self.image_models.iter().cloned().map(AnyModel::Image));
        models.extend(
            self.classifier_models
                .iter()
                .cloned()
                .map(AnyModel::Classifier),
        );
        models
    }
}

pub fn provider_models(provider: &str) -> Vec<AnyModel> {
    provider_catalog(provider)
        .map(ProviderCatalog::chat)
        .unwrap_or_default()
}
