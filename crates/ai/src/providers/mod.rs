pub mod all;
pub mod amazon_bedrock;
pub mod ant_ling;
pub mod anthropic;
pub mod api_streams;
pub mod azure;
pub mod baseten;
pub mod cerebras;
pub mod cloudflare_ai_gateway;
pub mod cloudflare_auth;
pub mod cloudflare_stream;
pub mod cloudflare_workers_ai;
pub mod compat_schema;
pub mod deepseek;
pub mod faux;
pub mod fireworks;
pub mod github_copilot;
pub mod google;
pub mod google_vertex;
pub mod groq;
pub mod huggingface;
pub mod kimi_coding;
pub mod meta;
pub mod minimax;
pub mod minimax_cn;
pub mod mistral;
pub mod model_schema;
pub mod moonshotai;
pub mod moonshotai_cn;
pub mod nvidia;
pub mod openai;
pub mod openai_codex;
pub mod opencode;
pub mod opencode_go;
pub mod opencode_headers;
pub mod openrouter;
pub mod openrouter_api;
pub mod qwen_token_plan;
pub mod qwen_token_plan_cn;
pub mod qwen_token_plan_individual;
pub mod qwen_token_plan_individual_cn;
pub mod radius;
pub mod radius_config;
pub mod together;
pub mod typesafe;
pub mod vercel_ai_gateway;
pub mod xai;
pub mod xiaomi;
pub mod xiaomi_token_plan_ams;
pub mod xiaomi_token_plan_cn;
pub mod xiaomi_token_plan_sgp;
pub mod zai;
pub mod zai_coding_cn;

use std::sync::Arc;

use crate::models::{CreateProviderOptions, Provider, create_provider};

pub(crate) fn builtin(options: CreateProviderOptions) -> Arc<dyn Provider> {
    match create_provider(options) {
        Ok(provider) => provider,
        // INFALLIBLE: 내장 제공자는 비어 있지 않은 api 지도만 넘기고, 시험이 43개를 모두 만든다.
        Err(error) => panic!("{error}"),
    }
}
