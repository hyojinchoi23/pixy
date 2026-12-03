use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
};

use indexmap::IndexMap;
use serde_json::Value;

use crate::types::{AnyModel, ClassifierModel, ImageModel, JsonObject, Model};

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

#[derive(Default)]
pub struct BuiltinProviderCatalog {
    catalog: ProviderCatalog,
    chat_metadata: Vec<ChatModelMetadata>,
    other_models: Vec<AnyModel>,
    copilot_keys: HashSet<String>,
}

pub struct ChatModelMetadata {
    pub wire_order: Arc<[String]>,
    pub input_limits: Option<Arc<JsonObject>>,
    pub prompt_cache: Option<Arc<JsonObject>>,
}

type Catalog = IndexMap<&'static str, BuiltinProviderCatalog>;

static CATALOG: LazyLock<Result<Catalog, String>> = LazyLock::new(parse_catalog);

fn parse_catalog() -> Result<Catalog, String> {
    let mut catalogs = IndexMap::with_capacity(PROVIDER_DATA.len());
    let mut wire_orders = HashSet::new();
    let mut objects = HashMap::new();
    for &(provider, data) in PROVIDER_DATA {
        let groups: IndexMap<String, IndexMap<String, Value>> = serde_json::from_str(data)
            .map_err(|error| format!("Invalid {provider} catalog: {error}"))?;
        let mut entry = BuiltinProviderCatalog::default();
        let mut chat = IndexMap::new();
        let mut images = IndexMap::new();
        let mut classifiers = IndexMap::new();
        for (key, value) in groups.into_values().flatten() {
            if provider == "github-copilot" {
                entry.copilot_keys.insert(key);
            }
            if value.get("type").is_none_or(|kind| kind == "chat") {
                let object = value
                    .as_object()
                    .ok_or_else(|| format!("Invalid {provider} model: expected object"))?;
                let keys: Vec<_> = object.keys().cloned().collect();
                let wire_order = match wire_orders.get(keys.as_slice()) {
                    Some(order) => Arc::clone(order),
                    None => {
                        let order: Arc<[String]> = keys.into();
                        wire_orders.insert(order.clone());
                        order
                    }
                };
                let metadata = ChatModelMetadata {
                    wire_order,
                    input_limits: share_object(object.get("inputLimits"), &mut objects),
                    prompt_cache: share_object(object.get("promptCache"), &mut objects),
                };
                let model: Arc<Model> = serde_json::from_value(value)
                    .map_err(|error| format!("Invalid {provider} model: {error}"))?;
                chat.insert(model.id.clone(), (model, metadata));
            } else if let Some(model) = AnyModel::from_value(value) {
                match &model {
                    AnyModel::Image(image) => {
                        images.insert(image.id.clone(), image.clone());
                    }
                    AnyModel::Classifier(classifier) => {
                        classifiers.insert(classifier.id.clone(), classifier.clone());
                    }
                    AnyModel::Chat(_) => {}
                }
                entry.other_models.push(model);
            }
        }
        (entry.catalog.models, entry.chat_metadata) = chat.into_values().unzip();
        entry.catalog.image_models = images.into_values().collect();
        entry.catalog.classifier_models = classifiers.into_values().collect();
        catalogs.insert(provider, entry);
    }
    Ok(catalogs)
}

fn share_object(
    value: Option<&Value>,
    objects: &mut HashMap<String, Arc<JsonObject>>,
) -> Option<Arc<JsonObject>> {
    let value = value?;
    let object = value.as_object()?;
    Some(
        objects
            .entry(value.to_string())
            .or_insert_with(|| Arc::new(object.clone()))
            .clone(),
    )
}

pub fn builtin_catalog() -> Result<&'static Catalog, &'static str> {
    CATALOG.as_ref().map_err(String::as_str)
}

pub fn builtin_provider_ids() -> Vec<&'static str> {
    PROVIDER_DATA.iter().map(|&(id, _)| id).collect()
}

pub fn provider_catalog(provider: &str) -> Option<&'static ProviderCatalog> {
    builtin_catalog()
        .ok()?
        .get(provider)
        .map(|entry| &entry.catalog)
}

pub fn is_copilot_catalog_key(id: &str) -> bool {
    builtin_catalog()
        .ok()
        .and_then(|catalog| catalog.get("github-copilot"))
        .is_some_and(|entry| entry.copilot_keys.contains(id))
}

pub fn model_data_generated_at() -> Option<i64> {
    static GENERATED_AT: LazyLock<Option<i64>> = LazyLock::new(|| {
        let manifest: Value = serde_json::from_str(MANIFEST).ok()?;
        parse_iso_millis(manifest.get("generatedAt")?.as_str()?)
    });
    *GENERATED_AT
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

impl BuiltinProviderCatalog {
    pub fn chat_with_metadata(&self) -> impl Iterator<Item = (&Arc<Model>, &ChatModelMetadata)> {
        self.catalog.models.iter().zip(&self.chat_metadata)
    }

    pub fn other_models(&self) -> &[AnyModel] {
        &self.other_models
    }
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
