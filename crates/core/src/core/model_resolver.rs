use std::{collections::HashSet, sync::Arc};

use globset::GlobBuilder;
use indexmap::IndexMap;
use pixy_ai::{
    auth::types::{AuthOperationOptions, AuthResultValue},
    types::ThinkingLevel,
};
use thiserror::Error;

use crate::utils::text::trim_js;

use super::{model_config::ConfiguredModel, model_runtime::ModelRuntime};

pub const DEFAULT_MODEL_PER_PROVIDER: &[(&str, &str)] = &[
    ("amazon-bedrock", "us.anthropic.claude-opus-5-5"),
    ("ant-ling", "Ling-3.1-flash"),
    ("anthropic", "claude-opus-5-5"),
    ("openai", "gpt-6.2-sol"),
    ("azure", "gpt-6.2-sol"),
    ("openai-codex", "gpt-6.2-sol"),
    ("radius", "balanced"),
    ("nvidia", "nvidia/nemotron-3.5-super-vl-120b-a12b"),
    ("deepseek", "deepseek-v4-pro"),
    ("google", "gemini-4-argon"),
    ("google-vertex", "gemini-4-argon"),
    ("github-copilot", "gpt-6.1-sol"),
    ("openrouter", "moonshotai/kimi-k2.7-code"),
    ("vercel-ai-gateway", "zai/glm-5.3"),
    ("xai", "grok-4.7"),
    ("groq", "openai/gpt-oss-120b"),
    ("cerebras", "gpt-oss-120b"),
    ("zai", "glm-5.3"),
    ("zai-coding-cn", "glm-5.3"),
    ("mistral", "mistral-medium-latest"),
    ("minimax", "MiniMax-M3"),
    ("minimax-cn", "MiniMax-M3"),
    ("moonshotai", "kimi-k2.7-code"),
    ("moonshotai-cn", "kimi-k2.7-code"),
    ("huggingface", "moonshotai/Kimi-K2.7-Code"),
    ("fireworks", "accounts/fireworks/models/kimi-k3"),
    ("together", "moonshotai/Kimi-K3"),
    ("baseten", "zai-org/GLM-5.3"),
    ("opencode", "kimi-k3.1-pro"),
    ("opencode-go", "kimi-k3.1-pro"),
    ("kimi-coding", "kimi-for-coding"),
    ("meta", "muse-spark-1.3"),
    ("cloudflare-workers-ai", "@cf/zai-org/glm-5.3"),
    ("cloudflare-ai-gateway", "workers-ai/@cf/zai-org/glm-5.3"),
    ("qwen-token-plan", "qwen3.8-max"),
    ("qwen-token-plan-cn", "qwen3.8-max"),
    ("qwen-token-plan-individual", "qwen3.8-max"),
    ("qwen-token-plan-individual-cn", "qwen3.8-max"),
    ("xiaomi", "mimo-v2.6-pro"),
    ("xiaomi-token-plan-cn", "mimo-v2.6-pro"),
    ("xiaomi-token-plan-ams", "mimo-v2.6-pro"),
    ("xiaomi-token-plan-sgp", "mimo-v2.6-pro"),
];

#[derive(Clone, Debug)]
pub struct ScopedModel {
    pub model: Arc<ConfiguredModel>,
    pub thinking_level: Option<ThinkingLevel>,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum ThinkingSuffix {
    None,
    #[default]
    Strict,
    Lenient,
}

pub struct ModelReferenceRequest<'a> {
    pub text: &'a str,
    pub provider: Option<&'a str>,
    pub thinking_suffix: ThinkingSuffix,
    pub fuzzy: bool,
}

#[derive(Debug)]
pub enum ModelReferenceResult {
    Resolved {
        model: Arc<ConfiguredModel>,
        thinking_level: Option<ThinkingLevel>,
        warning: Option<String>,
    },
    Ambiguous {
        candidates: Vec<Arc<ConfiguredModel>>,
        usable_count: usize,
        thinking_level: Option<ThinkingLevel>,
        warning: Option<String>,
    },
    NotFound {
        target: Option<ModelReferenceTarget>,
    },
}

#[derive(Debug)]
pub struct ModelReferenceTarget {
    pub provider: String,
    pub provider_models: Vec<Arc<ConfiguredModel>>,
    pub model_text: String,
    pub model_id: String,
    pub thinking_level: Option<ThinkingLevel>,
}

impl ModelReferenceResult {
    fn resolved(model: &Arc<ConfiguredModel>) -> Self {
        Self::Resolved {
            model: model.clone(),
            thinking_level: None,
            warning: None,
        }
    }

    fn ambiguous(models: Vec<&Arc<ConfiguredModel>>, usable_count: usize) -> Self {
        Self::Ambiguous {
            candidates: models.into_iter().cloned().collect(),
            usable_count,
            thinking_level: None,
            warning: None,
        }
    }

    fn with_suffix(mut self, level: Option<ThinkingLevel>, invalid: Option<String>) -> Self {
        match &mut self {
            Self::Resolved {
                thinking_level,
                warning,
                ..
            }
            | Self::Ambiguous {
                thinking_level,
                warning,
                ..
            } => {
                if let Some(invalid) = invalid {
                    *warning = Some(invalid);
                }
                *thinking_level = if warning.is_none() { level } else { None };
            }
            Self::NotFound { .. } => {}
        }
        self
    }
}

fn split_thinking_suffix(text: &str) -> Option<(&str, ThinkingLevel)> {
    let (base, suffix) = text.rsplit_once(':')?;
    let level = match suffix {
        "off" => ThinkingLevel::Off,
        "minimal" => ThinkingLevel::Minimal,
        "low" => ThinkingLevel::Low,
        "medium" => ThinkingLevel::Medium,
        "high" => ThinkingLevel::High,
        "xhigh" => ThinkingLevel::Xhigh,
        "max" => ThinkingLevel::Max,
        _ => return None,
    };
    Some((base, level))
}

fn split_provider_prefix<'a, 'b>(
    text: &'a str,
    models: &[&'b Arc<ConfiguredModel>],
) -> Option<(&'b str, &'a str)> {
    let mut best: Option<(&str, &str)> = None;
    for model in models {
        let provider = trim_js(&model.provider);
        if provider.is_empty() || best.is_some_and(|(id, _)| id.len() >= model.provider.len()) {
            continue;
        }
        for (slash, _) in text.match_indices('/') {
            if trim_js(&text[..slash]).to_lowercase() == provider.to_lowercase() {
                let id = trim_js(&text[slash + 1..]);
                if !id.is_empty() {
                    best = Some((&model.provider, id));
                }
                break;
            }
        }
    }
    best
}

pub fn resolve_model_reference(
    request: ModelReferenceRequest<'_>,
    models: &[Arc<ConfiguredModel>],
    usable: impl Fn(&str) -> bool,
) -> ModelReferenceResult {
    let text = trim_js(request.text);
    if text.is_empty() {
        return ModelReferenceResult::NotFound { target: None };
    }
    let constraint = request.provider.map(str::to_lowercase);
    let pool: Vec<_> = models
        .iter()
        .filter(|model| {
            constraint
                .as_ref()
                .is_none_or(|provider| model.provider.to_lowercase() == *provider)
        })
        .collect();
    if let Some(result) = resolve_text(text, &request, &pool, &usable) {
        return result;
    }
    let split = split_provider_prefix(text, &pool);
    let provider = if constraint.is_some() {
        pool.first().map(|model| model.provider.as_str())
    } else {
        split.map(|(provider, _)| provider)
    };
    let target = provider.map(|provider| {
        let model_text = split.map_or(text, |(_, model_text)| model_text);
        let suffix = (request.thinking_suffix != ThinkingSuffix::None)
            .then(|| split_thinking_suffix(model_text))
            .flatten();
        ModelReferenceTarget {
            provider: provider.to_owned(),
            provider_models: pool
                .into_iter()
                .filter(|model| model.provider == provider)
                .cloned()
                .collect(),
            model_text: model_text.to_owned(),
            model_id: suffix.map_or(model_text, |(base, _)| base).to_owned(),
            thinking_level: suffix.map(|(_, thinking)| thinking),
        }
    });
    ModelReferenceResult::NotFound { target }
}

pub fn find_exact_model_reference_match(
    reference: &str,
    models: &[Arc<ConfiguredModel>],
) -> Option<Arc<ConfiguredModel>> {
    let request = ModelReferenceRequest {
        text: reference,
        provider: None,
        thinking_suffix: ThinkingSuffix::None,
        fuzzy: false,
    };
    match resolve_model_reference(request, models, |_| true) {
        ModelReferenceResult::Resolved { model, .. } => Some(model),
        _ => None,
    }
}

fn resolve_text(
    mut text: &str,
    request: &ModelReferenceRequest<'_>,
    pool: &[&Arc<ConfiguredModel>],
    usable: &impl Fn(&str) -> bool,
) -> Option<ModelReferenceResult> {
    let mut suffixes = Vec::new();
    loop {
        let matched = select_reference(text, pool, request.fuzzy, usable).or_else(|| {
            if request.fuzzy {
                select_fuzzy(fuzzy_matches(text, pool), usable)
            } else {
                None
            }
        });
        if let Some(result) = matched {
            return Some(
                suffixes
                    .into_iter()
                    .rev()
                    .fold(result, |result, (level, warning)| {
                        result.with_suffix(level, warning)
                    }),
            );
        }
        if request.thinking_suffix == ThinkingSuffix::None {
            return None;
        }
        if let Some((base, level)) = split_thinking_suffix(text) {
            suffixes.push((Some(level), None));
            text = base;
        } else if request.thinking_suffix == ThinkingSuffix::Lenient {
            let (base, invalid) = text.rsplit_once(':')?;
            let warning = format!(
                "Invalid thinking level \"{invalid}\" in pattern \"{text}\". Using default instead."
            );
            suffixes.push((None, Some(warning)));
            text = base;
        } else {
            return None;
        }
    }
}

fn select_reference(
    text: &str,
    pool: &[&Arc<ConfiguredModel>],
    fuzzy: bool,
    usable: &impl Fn(&str) -> bool,
) -> Option<ModelReferenceResult> {
    let lower_text = text.to_lowercase();
    let raw: Vec<_> = pool
        .iter()
        .copied()
        .filter(|model| model.id.to_lowercase() == lower_text)
        .collect();
    let named = split_provider_prefix(text, pool).and_then(|(provider, id)| {
        let provider_models: Vec<_> = pool
            .iter()
            .copied()
            .filter(|model| model.provider == provider)
            .collect();
        let id_lower = id.to_lowercase();
        provider_models
            .iter()
            .copied()
            .find(|model| model.id.to_lowercase() == id_lower)
            .or_else(|| raw.iter().copied().find(|model| model.provider == provider))
            .or_else(|| {
                if fuzzy {
                    best_fuzzy_match(&fuzzy_matches(id, &provider_models))
                } else {
                    None
                }
            })
    });
    let others: Vec<_> = raw
        .into_iter()
        .filter(|model| !named.is_some_and(|named| Arc::ptr_eq(model, named)))
        .collect();
    let candidates: Vec<_> = named.into_iter().chain(others.iter().copied()).collect();
    let first = *candidates.first()?;
    if candidates
        .iter()
        .all(|model| model.provider == first.provider)
    {
        return Some(ModelReferenceResult::resolved(first));
    }
    if let Some(named) = named.filter(|model| usable(&model.provider)) {
        return Some(ModelReferenceResult::resolved(named));
    }
    let usable_others: Vec<_> = others
        .into_iter()
        .filter(|model| usable(&model.provider))
        .collect();
    Some(match usable_others.as_slice() {
        [only] => ModelReferenceResult::resolved(only),
        [] if named.is_some() => ModelReferenceResult::resolved(first),
        _ => ModelReferenceResult::ambiguous(candidates, usable_others.len()),
    })
}

fn fuzzy_matches<'a>(
    text: &str,
    models: &[&'a Arc<ConfiguredModel>],
) -> Vec<&'a Arc<ConfiguredModel>> {
    let text = text.to_lowercase();
    models
        .iter()
        .copied()
        .filter(|model| {
            model.id.to_lowercase().contains(&text) || model.name.to_lowercase().contains(&text)
        })
        .collect()
}

fn select_fuzzy(
    matches: Vec<&Arc<ConfiguredModel>>,
    usable: &impl Fn(&str) -> bool,
) -> Option<ModelReferenceResult> {
    let first = *matches.first()?;
    let usable_matches: Vec<_> = if matches.iter().any(|model| model.provider != first.provider) {
        matches
            .iter()
            .copied()
            .filter(|model| usable(&model.provider))
            .collect()
    } else {
        Vec::new()
    };
    let pool = if usable_matches.is_empty() {
        &matches
    } else {
        &usable_matches
    };
    let best = best_fuzzy_match(pool)?;
    let tied: Vec<_> = pool
        .iter()
        .copied()
        .filter(|model| model.id == best.id)
        .collect();
    Some(
        if tied.iter().all(|model| model.provider == best.provider) {
            ModelReferenceResult::resolved(best)
        } else {
            let usable_count = if usable_matches.is_empty() {
                0
            } else {
                tied.len()
            };
            ModelReferenceResult::ambiguous(tied, usable_count)
        },
    )
}

fn best_fuzzy_match<'a>(matches: &[&'a Arc<ConfiguredModel>]) -> Option<&'a Arc<ConfiguredModel>> {
    matches.iter().copied().max_by(|a, b| {
        let alias = |id: &str| {
            !id.rsplit_once('-').is_some_and(|(_, last)| {
                last.len() == 8 && last.bytes().all(|byte| byte.is_ascii_digit())
            })
        };
        alias(&a.id)
            .cmp(&alias(&b.id))
            .then_with(|| a.id.to_lowercase().cmp(&b.id.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelScopeDiagnosticCode {
    NoMatch,
    InvalidThinkingLevel,
    Ambiguous,
}

#[derive(Debug)]
pub struct ModelScopeDiagnostic {
    pub code: ModelScopeDiagnosticCode,
    pub message: String,
    pub pattern: String,
}

#[derive(Default, Debug)]
pub struct ResolveModelScopeResult {
    pub scoped_models: Vec<ScopedModel>,
    pub diagnostics: Vec<ModelScopeDiagnostic>,
}

pub fn resolve_model_scope_from_models(
    patterns: &[String],
    models: &[Arc<ConfiguredModel>],
) -> ResolveModelScopeResult {
    let mut output = ResolveModelScopeResult::default();
    let mut added = HashSet::new();
    for pattern in patterns {
        let glob = pattern.contains(['*', '?', '[']);
        let (text, glob_level) = if glob {
            split_thinking_suffix(pattern).map_or((pattern.as_str(), None), |(text, level)| {
                (text, Some(level))
            })
        } else {
            (pattern.as_str(), None)
        };
        let result = resolve_model_reference(
            ModelReferenceRequest {
                text,
                provider: None,
                fuzzy: !glob,
                thinking_suffix: if glob {
                    ThinkingSuffix::None
                } else {
                    ThinkingSuffix::Lenient
                },
            },
            models,
            |_| true,
        );
        let (matches, level, warning, ambiguous) = match result {
            ModelReferenceResult::Resolved {
                model,
                thinking_level,
                warning,
            } => (vec![model], thinking_level, warning, false),
            ModelReferenceResult::Ambiguous {
                candidates,
                thinking_level,
                warning,
                ..
            } => (candidates, thinking_level, warning, true),
            ModelReferenceResult::NotFound { .. } => (
                if glob {
                    glob_matches(text, models)
                } else {
                    Vec::new()
                },
                None,
                None,
                false,
            ),
        };
        if let Some(warning) = warning {
            output.diagnostics.push(ModelScopeDiagnostic {
                code: ModelScopeDiagnosticCode::InvalidThinkingLevel,
                message: warning,
                pattern: pattern.clone(),
            });
        }
        if ambiguous {
            let mut providers: Vec<_> = matches
                .iter()
                .map(|model| model.provider.as_str())
                .collect();
            providers.sort_unstable();
            providers.dedup();
            output.diagnostics.push(ModelScopeDiagnostic {
                code: ModelScopeDiagnosticCode::Ambiguous,
                message: format!("Pattern \"{pattern}\" matches several providers: {}. Use provider/id to choose one.", providers.join(", ")),
                pattern: pattern.clone(),
            });
        }
        if matches.is_empty() {
            output.diagnostics.push(ModelScopeDiagnostic {
                code: ModelScopeDiagnosticCode::NoMatch,
                message: format!("No models match pattern \"{pattern}\""),
                pattern: pattern.clone(),
            });
        }
        for model in matches {
            if added.insert((model.provider.clone(), model.id.clone())) {
                output.scoped_models.push(ScopedModel {
                    model,
                    thinking_level: glob_level.or(level),
                });
            }
        }
    }
    output
}

fn glob_matches(text: &str, models: &[Arc<ConfiguredModel>]) -> Vec<Arc<ConfiguredModel>> {
    let Ok(glob) = GlobBuilder::new(text)
        .case_insensitive(true)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
    else {
        return Vec::new();
    };
    let matcher = glob.compile_matcher();
    models
        .iter()
        .filter(|model| {
            matcher.is_match(&model.id)
                || matcher.is_match(format!("{}/{}", model.provider, model.id))
        })
        .cloned()
        .collect()
}

pub async fn resolve_model_scope_with_diagnostics(
    patterns: &[String],
    runtime: &mut ModelRuntime,
    options: AuthOperationOptions,
) -> AuthResultValue<ResolveModelScopeResult> {
    let models = runtime.get_available(None, options).await?;
    Ok(resolve_model_scope_from_models(patterns, &models))
}

#[derive(Default)]
pub struct ResolveCliModelOptions<'a> {
    pub cli_provider: Option<&'a str>,
    pub cli_model: Option<&'a str>,
    pub cli_thinking: Option<ThinkingLevel>,
    pub inline_api_key: bool,
}

#[derive(Debug)]
pub struct ResolveCliModelResult {
    pub model: Arc<ConfiguredModel>,
    pub thinking_level: Option<ThinkingLevel>,
    pub warning: Option<String>,
}

#[derive(Debug, Error)]
#[error("{0}")]
pub struct ResolveCliModelError(String);

pub fn resolve_cli_model(
    runtime: &ModelRuntime,
    options: ResolveCliModelOptions<'_>,
) -> Result<Option<ResolveCliModelResult>, ResolveCliModelError> {
    let Some(text) = options.cli_model.filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let models = runtime.get_models(None);
    if models.is_empty() {
        return Err(ResolveCliModelError(
            "No models available. Check your installation or add models to models.json.".into(),
        ));
    }
    if let Some(provider) = options.cli_provider.filter(|id| !id.is_empty())
        && !models
            .iter()
            .any(|model| model.provider.to_lowercase() == provider.to_lowercase())
    {
        return Err(ResolveCliModelError(format!(
            "Unknown provider \"{provider}\". Use --list-models to see available providers/models."
        )));
    }
    let result = resolve_model_reference(
        ModelReferenceRequest {
            text,
            provider: options.cli_provider.filter(|id| !id.is_empty()),
            thinking_suffix: ThinkingSuffix::Strict,
            fuzzy: true,
        },
        &models,
        |provider| !options.inline_api_key && runtime.has_configured_auth(provider),
    );
    let result = match result {
        ModelReferenceResult::Resolved {
            model,
            thinking_level,
            warning,
        } => ResolveCliModelResult {
            model,
            thinking_level,
            warning,
        },
        ModelReferenceResult::Ambiguous {
            candidates,
            usable_count,
            ..
        } => {
            let mut matches: Vec<_> = candidates
                .iter()
                .map(|model| format!("{}/{}", model.provider, model.id))
                .collect();
            matches.sort_unstable();
            let hint = if options.inline_api_key {
                "--api-key does not choose a provider."
            } else if usable_count == 0 {
                "No matching provider is authenticated."
            } else {
                "More than one matching provider is authenticated."
            };
            return Err(ResolveCliModelError(format!(
                "Model \"{text}\" is ambiguous across providers: {}. {hint} Use --provider or provider/model.",
                matches.join(", ")
            )));
        }
        ModelReferenceResult::NotFound { target: None } => {
            return Err(ResolveCliModelError(format!(
                "Model \"{text}\" not found. Use --list-models to see available models."
            )));
        }
        ModelReferenceResult::NotFound {
            target: Some(target),
        } => {
            let (id, level) = if options.cli_thinking.is_some() {
                (target.model_text, None)
            } else {
                (target.model_id, target.thinking_level)
            };
            let base = default_model_id(&target.provider)
                .and_then(|default| {
                    target
                        .provider_models
                        .iter()
                        .find(|model| model.id == default)
                })
                .or_else(|| target.provider_models.first())
                .ok_or_else(|| {
                    ResolveCliModelError(format!("No models for provider \"{}\"", target.provider))
                })?;
            let mut model = base.as_ref().clone();
            let data = Arc::make_mut(&mut model.model);
            data.id.clone_from(&id);
            data.name.clone_from(&id);
            data.reasoning |= options
                .cli_thinking
                .or(level)
                .is_some_and(|level| level != ThinkingLevel::Off);
            ResolveCliModelResult {
                model: Arc::new(model),
                thinking_level: level,
                warning: Some(format!(
                    "Model \"{id}\" not found for provider \"{}\". Using custom model id.",
                    target.provider
                )),
            }
        }
    };
    Ok(Some(result))
}

pub fn default_model_id(provider: &str) -> Option<&'static str> {
    DEFAULT_MODEL_PER_PROVIDER
        .iter()
        .find(|(id, _)| *id == provider)
        .map(|(_, model)| *model)
}

#[derive(Default)]
pub struct InitialModelOptions<'a> {
    pub scoped_models: &'a [ScopedModel],
    pub is_continuing: bool,
    pub default_provider: Option<&'a str>,
    pub default_model_id: Option<&'a str>,
    pub default_thinking_level: Option<ThinkingLevel>,
    pub model_thinking_levels: Option<&'a IndexMap<String, ThinkingLevel>>,
}

pub fn find_initial_model(
    runtime: &ModelRuntime,
    options: InitialModelOptions<'_>,
) -> Option<(Arc<ConfiguredModel>, ThinkingLevel)> {
    let level_for = |model: &ConfiguredModel| {
        options
            .model_thinking_levels
            .and_then(|levels| levels.get(&format!("{}/{}", model.provider, model.id)))
            .copied()
            .or(options.default_thinking_level)
    };
    if !options.is_continuing
        && let Some(scoped) = options.scoped_models.first()
    {
        let level = scoped
            .thinking_level
            .or_else(|| level_for(&scoped.model))
            .unwrap_or(ThinkingLevel::Medium);
        return Some((scoped.model.clone(), level));
    }
    if let (Some(provider), Some(id)) = (options.default_provider, options.default_model_id)
        && runtime.has_configured_auth(provider)
        && let Some(model) = runtime.get_model(provider, id)
    {
        let level = level_for(&model).unwrap_or(ThinkingLevel::Medium);
        return Some((model, level));
    }
    let available = runtime.get_available_snapshot();
    let model = DEFAULT_MODEL_PER_PROVIDER
        .iter()
        .find_map(|(provider, id)| {
            available
                .iter()
                .find(|model| model.provider == *provider && model.id == *id)
        })
        .or_else(|| available.first())?;
    Some((model.clone(), ThinkingLevel::Medium))
}
