use std::sync::Arc;

use crate::auth::types::{AuthContext, AuthFuture, OAuthAuth};

use super::{
    anthropic::AnthropicOAuth,
    github_copilot::GitHubCopilotOAuth,
    kimi_coding::KimiCodingOAuth,
    meta::MetaOAuth,
    openai_chatgpt::OpenAIChatGPTOAuth,
    openai_codex::OpenAICodexOAuth,
    openrouter::OpenRouterOAuth,
    radius::{RadiusOAuth, RadiusOAuthOptions},
    xai::XaiOAuth,
};

pub type OAuthFlow = Arc<dyn OAuthAuth>;
pub type OAuthFlowLoader = Arc<dyn Fn() -> AuthFuture<'static, OAuthFlow> + Send + Sync>;
pub type RadiusOAuthLoader =
    Arc<dyn Fn(RadiusOAuthOptions) -> AuthFuture<'static, OAuthFlow> + Send + Sync>;
pub type KnownModel = Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[derive(Clone)]
pub struct OAuthFlowLoaders {
    pub anthropic: OAuthFlowLoader,
    pub openai_codex: OAuthFlowLoader,
    pub openai_chatgpt: OAuthFlowLoader,
    pub github_copilot: OAuthFlowLoader,
    pub openrouter: OAuthFlowLoader,
    pub kimi_coding: OAuthFlowLoader,
    pub meta: OAuthFlowLoader,
    pub xai: OAuthFlowLoader,
    pub radius: RadiusOAuthLoader,
}

fn loader<T: OAuthAuth + 'static>(
    build: impl Fn() -> crate::auth::types::AuthResultValue<T> + Send + Sync + 'static,
) -> OAuthFlowLoader {
    Arc::new(move || {
        let result = build().map(|flow| Arc::new(flow) as OAuthFlow);
        Box::pin(async move { result })
    })
}

fn context_loader<T: OAuthAuth + 'static>(
    context: &Arc<dyn AuthContext>,
    build: fn(Arc<dyn AuthContext>) -> crate::auth::types::AuthResultValue<T>,
) -> OAuthFlowLoader {
    let context = context.clone();
    loader(move || build(context.clone()))
}

impl OAuthFlowLoaders {
    pub fn system(context: Arc<dyn AuthContext>, is_known_copilot_model: KnownModel) -> Self {
        Self {
            anthropic: context_loader(&context, AnthropicOAuth::system),
            openai_codex: context_loader(&context, OpenAICodexOAuth::system),
            openai_chatgpt: context_loader(&context, OpenAIChatGPTOAuth::system),
            github_copilot: {
                let context = context.clone();
                loader(move || {
                    GitHubCopilotOAuth::system(&*context, is_known_copilot_model.clone())
                })
            },
            openrouter: context_loader(&context, OpenRouterOAuth::system),
            kimi_coding: context_loader(&context, KimiCodingOAuth::system),
            meta: context_loader(&context, MetaOAuth::system),
            xai: context_loader(&context, XaiOAuth::system),
            radius: {
                let context = context.clone();
                Arc::new(move |options| {
                    let result = RadiusOAuth::system(options, &*context)
                        .map(|flow| Arc::new(flow) as OAuthFlow);
                    Box::pin(async move { result })
                })
            },
        }
    }

    pub fn load_anthropic_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.anthropic)()
    }

    pub fn load_openai_codex_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.openai_codex)()
    }

    pub fn load_openai_chatgpt_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.openai_chatgpt)()
    }

    pub fn load_github_copilot_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.github_copilot)()
    }

    pub fn load_openrouter_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.openrouter)()
    }

    pub fn load_kimi_coding_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.kimi_coding)()
    }

    pub fn load_meta_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.meta)()
    }

    pub fn load_xai_oauth(&self) -> AuthFuture<'static, OAuthFlow> {
        (self.xai)()
    }

    pub fn load_radius_oauth(&self, options: RadiusOAuthOptions) -> AuthFuture<'static, OAuthFlow> {
        (self.radius)(options)
    }
}
