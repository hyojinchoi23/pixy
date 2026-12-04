use std::{io, ops::Deref, path::Path, sync::Arc};

use indexmap::IndexMap;
use pixy_ai::{
    providers::model_schema::{
        MODEL_INPUT_MODALITIES, MODEL_PROMPT_CACHE_RETENTIONS, MODEL_THINKING_LEVELS,
    },
    types::{JsonObject, Model, OpenAICompletionsCompat, ThinkingLevel},
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::utils::{json::strip_json_comments, paths::normalize_path, text::strip_bom};

use super::session_environment::SessionEnvironment;

#[derive(Clone, Debug)]
pub struct ConfiguredModel {
    pub model: Arc<Model>,
    pub input_limits: Option<Arc<JsonObject>>,
    pub prompt_cache: Option<Arc<JsonObject>>,
    pub wire_order: Option<Arc<[String]>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfiguredModelWire {
    #[serde(flatten)]
    model: Arc<Model>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_limits: Option<Arc<JsonObject>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache: Option<Arc<JsonObject>>,
}

impl<'de> Deserialize<'de> for ConfiguredModel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let wire_order = value
            .as_object()
            .map(|object| object.keys().cloned().collect::<Vec<_>>().into());
        let wire: ConfiguredModelWire =
            serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        let mut model = wire.model;
        if model.input_limits.is_none()
            && let Some(limits) = wire.input_limits.as_ref().and_then(|limits| {
                serde_json::from_value::<pixy_ai::types::ModelInputLimits>(Value::Object(
                    (**limits).clone(),
                ))
                .ok()
            })
        {
            Arc::make_mut(&mut model).input_limits = Some(limits);
        }
        Ok(Self {
            model,
            input_limits: wire.input_limits,
            prompt_cache: wire.prompt_cache,
            wire_order,
        })
    }
}

impl Serialize for ConfiguredModel {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = ConfiguredModelWire {
            model: self.model.clone(),
            input_limits: self.input_limits.clone(),
            prompt_cache: self.prompt_cache.clone(),
        };
        let mut value = serde_json::to_value(wire).map_err(serde::ser::Error::custom)?;
        if let (Some(order), Value::Object(object)) = (&self.wire_order, &mut value) {
            let mut ordered = serde_json::Map::new();
            for key in order.iter() {
                if let Some(entry) = object.shift_remove(key) {
                    ordered.insert(key.clone(), entry);
                }
            }
            ordered.append(object);
            value = Value::Object(ordered);
        }
        value.serialize(serializer)
    }
}

impl ConfiguredModel {
    pub fn supported_thinking_levels(&self) -> impl Iterator<Item = ThinkingLevel> + '_ {
        use ThinkingLevel::{Max, Off, Xhigh};
        ThinkingLevel::VARIANTS.into_iter().filter(|level| {
            if !self.reasoning {
                return *level == Off;
            }
            self.thinking_level_map
                .get(level)
                .map_or(!matches!(level, Xhigh | Max), Option::is_some)
        })
    }
}

impl Deref for ConfiguredModel {
    type Target = Model;

    fn deref(&self) -> &Model {
        &self.model
    }
}

impl From<Model> for ConfiguredModel {
    fn from(model: Model) -> Self {
        Self {
            model: Arc::new(model),
            input_limits: None,
            prompt_cache: None,
            wire_order: None,
        }
    }
}

pub type ConfiguredHeaders = IndexMap<String, String>;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsJsonProvider {
    #[serde(default, deserialize_with = "present")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub base_url: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub api_key: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub api: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub headers: Option<ConfiguredHeaders>,
    #[serde(default, deserialize_with = "present")]
    pub compat: Option<JsonObject>,
    #[serde(default, deserialize_with = "present")]
    pub auth_header: Option<bool>,
    #[serde(default)]
    pub models: Vec<ModelsJsonModel>,
    #[serde(default)]
    pub model_overrides: IndexMap<String, ModelFields>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsJsonModel {
    pub id: String,
    #[serde(default, deserialize_with = "present")]
    pub api: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub base_url: Option<String>,
    #[serde(flatten)]
    pub fields: ModelFields,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ModelFields {
    #[serde(default, deserialize_with = "present")]
    pub headers: Option<ConfiguredHeaders>,
    #[serde(flatten)]
    pub values: JsonObject,
}

#[derive(Default, Deserialize)]
pub struct ModelConfig {
    #[serde(rename = "$schema", default, deserialize_with = "present")]
    _schema: Option<String>,
    providers: IndexMap<String, ModelsJsonProvider>,
    #[serde(skip)]
    error: Option<String>,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl ModelConfig {
    pub async fn load(path: Option<&Path>, environment: &SessionEnvironment) -> Self {
        let Some(path) = path else {
            return Self::default();
        };
        let path = match normalize_path(path, Some(environment.home_dir()), Some(environment.cwd()))
        {
            Ok(path) => path,
            Err(error) => return Self::failure("Failed to load models.json", &error, path),
        };
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(error) => return Self::failure("Failed to load models.json", &error, &path),
        };
        let text = String::from_utf8_lossy(&bytes);
        let data: serde_json::Value =
            match serde_json::from_str(&strip_json_comments(strip_bom(&text))) {
                Ok(data) => data,
                Err(error) => return Self::failure("Failed to parse models.json", &error, &path),
            };
        if data.get("$schema").is_some_and(|value| !value.is_string()) {
            return Self {
                error: Some(format!(
                    "Invalid models.json schema:\n  - $schema: Expected string\n\nFile: {}",
                    path.display()
                )),
                ..Self::default()
            };
        }
        match Self::from_value(data) {
            Ok(config) => config,
            Err(error) => Self::failure("Invalid models.json schema", error.as_ref(), &path),
        }
    }

    fn failure(prefix: &str, error: &dyn std::error::Error, path: &Path) -> Self {
        Self {
            error: Some(format!("{prefix}: {error}\n\nFile: {}", path.display())),
            ..Self::default()
        }
    }

    fn from_value(data: serde_json::Value) -> Result<Self, Box<dyn std::error::Error>> {
        if let Some((id, _)) =
            data.get("providers")
                .and_then(Value::as_object)
                .and_then(|providers| {
                    providers
                        .iter()
                        .find(|(_, provider)| provider.get("oauth").is_some())
                })
        {
            return Err(
                format!("providers.{id}.oauth: OAuth configuration is not supported").into(),
            );
        }
        let config: Self = serde_json::from_value(data)?;
        for (id, provider) in &config.providers {
            validate_strings([
                &provider.name,
                &provider.base_url,
                &provider.api,
                &provider.api_key,
            ])
            .map_err(|error| format!("providers.{id}: {error}"))?;
            if let Some(compat) = &provider.compat {
                serde_json::from_value::<OpenAICompletionsCompat>(serde_json::Value::Object(
                    compat.clone(),
                ))?;
            }
            for (index, model) in provider.models.iter().enumerate() {
                if model.id.is_empty() {
                    return Err(format!("providers.{id}.models: model id must not be empty").into());
                }
                validate_strings([&model.api, &model.base_url])?;
                model
                    .fields
                    .invalid_property(false)
                    .map_or(Ok(()), |name| {
                        Err(format!(
                            "providers.{id}.models.{index}.{name}: Invalid model property"
                        ))
                    })?;
            }
            for (model_id, fields) in &provider.model_overrides {
                fields.invalid_property(true).map_or(Ok(()), |name| {
                    Err(format!(
                        "providers.{id}.modelOverrides.{model_id}.{name}: Invalid model property"
                    ))
                })?;
            }
        }
        Ok(config)
    }

    pub fn get_provider(&self, id: &str) -> Option<&ModelsJsonProvider> {
        self.providers.get(id)
    }

    pub fn get_provider_ids(&self) -> impl Iterator<Item = &str> {
        self.providers.keys().map(String::as_str)
    }

    pub fn get_error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

impl ModelFields {
    pub(crate) fn validate(&self, partial: bool) -> Result<(), String> {
        self.invalid_property(partial)
            .map_or(Ok(()), |name| Err(format!("Invalid model property {name}")))
    }

    fn invalid_property(&self, partial: bool) -> Option<&str> {
        for (name, value) in &self.values {
            let valid = match name.as_str() {
                "name" => value.as_str().is_some_and(|name| !name.is_empty()),
                "reasoning" => value.is_boolean(),
                "contextWindow" | "maxTokens" => value.as_f64().is_some_and(|n| n > 0.0),
                "input" => value.as_array().is_some_and(|items| {
                    items.iter().all(|item| {
                        item.as_str()
                            .is_some_and(|name| MODEL_INPUT_MODALITIES.contains(&name))
                    })
                }),
                "thinkingLevelMap" => value.as_object().is_some_and(|map| {
                    map.iter().all(|(name, value)| {
                        !is_thinking_level(name) || value.is_string() || value.is_null()
                    })
                }),
                "samplingParamsByThinkingLevel" => value.as_object().is_some_and(|map| {
                    map.iter()
                        .all(|(name, value)| !is_thinking_level(name) || value.is_object())
                }),
                "compat" => {
                    serde_json::from_value::<OpenAICompletionsCompat>(value.clone()).is_ok()
                }
                "samplingParams" => value.is_object(),
                "inputLimits" => valid_input_limits(value),
                "promptCache" => value.as_object().is_some_and(|cache| {
                    MODEL_PROMPT_CACHE_RETENTIONS.into_iter().all(|key| {
                        cache
                            .get(key)
                            .is_none_or(|value| value.as_f64().is_some_and(|seconds| seconds > 0.0))
                    })
                }),
                "cost" => value.as_object().is_some_and(|cost| {
                    valid_cost_rates(cost, partial)
                        && cost.get("imageOutput").is_none_or(Value::is_number)
                        && cost.get("tiers").is_none_or(|tiers| {
                            tiers.as_array().is_some_and(|tiers| {
                                tiers.iter().all(|tier| {
                                    tier.as_object().is_some_and(|tier| {
                                        valid_cost_rates(tier, false)
                                            && tier
                                                .get("inputTokensAbove")
                                                .is_some_and(Value::is_number)
                                    })
                                })
                            })
                        })
                }),
                _ => true,
            };
            if !valid {
                return Some(name);
            }
        }
        None
    }
}

fn valid_cost_rates(cost: &JsonObject, partial: bool) -> bool {
    ["input", "output", "cacheRead", "cacheWrite"]
        .into_iter()
        .all(|key| cost.get(key).map_or(partial, Value::is_number))
}

fn valid_input_limits(value: &Value) -> bool {
    value.as_object().is_some_and(|limits| {
        valid_positive_integers(limits, &["maxRequestBytes"])
            && limits.get("images").is_none_or(|images| {
                images.as_object().is_some_and(|images| {
                    valid_positive_integers(images, &["maxPerMessage", "maxPerRequest"])
                        && images.get("resize").is_none_or(|resize| {
                            resize.as_object().is_some_and(|resize| {
                                valid_positive_integers(
                                    resize,
                                    &["maxWidth", "maxHeight", "maxBytes", "jpegQuality"],
                                ) && resize.get("jpegQuality").is_none_or(|quality| {
                                    quality.as_f64().is_some_and(|quality| quality <= 100.0)
                                })
                            })
                        })
                })
            })
    })
}

fn valid_positive_integers(object: &JsonObject, keys: &[&str]) -> bool {
    keys.iter().all(|key| {
        object.get(*key).is_none_or(|value| {
            value
                .as_f64()
                .is_some_and(|value| value >= 1.0 && value.fract() == 0.0)
        })
    })
}

fn is_thinking_level(name: &str) -> bool {
    MODEL_THINKING_LEVELS.contains(&name)
}

fn validate_strings<'a>(
    fields: impl IntoIterator<Item = &'a Option<String>>,
) -> Result<(), &'static str> {
    if fields.into_iter().flatten().any(String::is_empty) {
        return Err("String must not be empty");
    }
    Ok(())
}
