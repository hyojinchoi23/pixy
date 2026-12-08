use std::{error::Error, ffi::OsString, io::Write, path::PathBuf, process::ExitCode, sync::Arc};

use futures::StreamExt;
use pixy_ai::{
    api::openai_codex_responses::stream_simple,
    auth::{
        context::EmptyAuthContext,
        helpers::LazyOAuth,
        oauth::openai_codex::OpenAICodexOAuth,
        types::{
            AuthError, AuthErrorKind, AuthFuture, AuthInteraction, LoginOptions, ModelAuth,
            OAuthAuth, OAuthCredential, ProviderAuth,
        },
    },
    models::Models,
    types::{
        AssistantMessageEvent, Content, Message, Model, SimpleStreamOptions, StreamOptions,
        TranscriptContext, UserMessage,
    },
    utils::event_stream::{SharedAssistantMessage, now_ms},
};
use pixy_core::core::auth_storage::{AuthStorage, AuthStorageContext};
use serde_json::json;
use tokio_util::sync::CancellationToken;

const MISSING_AUTH: &str = "No API key found for \"openai-codex\"";
const EXPIRED_IMPORTED_TOKEN: &str = "access token expired, re-import";

struct Args {
    agent_dir: PathBuf,
    model: Option<String>,
    prompt: String,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, &'static str> {
        let mut args = args.into_iter();
        let mut agent_dir = None;
        let mut model = None;
        let mut prompt = None;
        while let Some(option) = args.next() {
            match option.to_str() {
                Some("--agent-dir") => {
                    agent_dir = Some(PathBuf::from(
                        args.next()
                            .filter(|value| !value.is_empty())
                            .ok_or("--agent-dir requires a path")?,
                    ));
                }
                Some("--model") => {
                    model = Some(
                        args.next()
                            .and_then(|value| value.into_string().ok())
                            .filter(|value| !value.is_empty())
                            .ok_or("--model requires a model ID")?,
                    );
                }
                Some("--prompt") => {
                    prompt = Some(
                        args.next()
                            .and_then(|value| value.into_string().ok())
                            .ok_or("--prompt requires text")?,
                    );
                }
                _ => return Err("Expected --agent-dir <path> [--model <id>] [--prompt <text>]"),
            }
        }
        Ok(Self {
            agent_dir: agent_dir.ok_or("--agent-dir is required")?,
            model,
            prompt: prompt.unwrap_or_else(|| "Reply with exactly: pixy ok".into()),
        })
    }
}

pub fn run(
    args: impl IntoIterator<Item = OsString>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let result = Args::parse(args).and_then(|args| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "Unable to start the async runtime")?;
        runtime.block_on(call(args, out))
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(err, "{message}");
            ExitCode::FAILURE
        }
    }
}

async fn call(args: Args, out: &mut impl Write) -> Result<(), &'static str> {
    let context = Arc::new(EmptyAuthContext);
    let storage = AuthStorage::create(
        args.agent_dir,
        AuthStorageContext::new(context.clone()).with_paths(dirs::home_dir(), None),
    )
    .map_err(|_| "Unable to open auth.json")?;
    let mut models = Models::new(Arc::new(storage), context.clone());
    let oauth = LazyOAuth::new("OpenAI (ChatGPT Plus/Pro)", true, None, move || {
        let context = context.clone();
        Box::pin(async move {
            let adapter = OpenAICodexOAuth::system(context)?;
            Ok(Arc::new(ImportAwareOAuth(adapter)) as Arc<dyn OAuthAuth>)
        })
    });
    models.set_provider_auth(
        "openai-codex",
        ProviderAuth {
            api_key: None,
            oauth: Some(Arc::new(oauth)),
        },
    );
    let mut model: Model = serde_json::from_str(include_str!("gpt-6-luna.json"))
        .map_err(|_| "Unable to load the OpenAI Codex model")?;
    if let Some(id) = args.model {
        model.id = id;
    }
    let auth = models
        .get_auth(&model.provider, Default::default())
        .await
        .map_err(auth_error)?
        .ok_or(MISSING_AUTH)?
        .auth;
    if let Some(base_url) = auth.base_url {
        model.base_url = base_url;
    }
    let options = SimpleStreamOptions {
        stream: StreamOptions {
            api_key: auth.api_key,
            headers: auth.headers,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut stream = stream_simple(
        Arc::new(model),
        TranscriptContext {
            messages: vec![Message::User(Arc::new(UserMessage {
                content: Content::Text(args.prompt),
                timestamp: now_ms(),
                host_context: false,
            }))],
        },
        options,
    )
    .map_err(|_| "Unable to start the OpenAI Codex request")?;
    let mut needs_newline = false;
    while let Some(event) = stream.next().await {
        match event {
            AssistantMessageEvent::TextDelta { delta, .. } if !delta.is_empty() => {
                write!(out, "{delta}")
                    .and_then(|()| out.flush())
                    .map_err(|_| "Unable to write the model response")?;
                needs_newline = !delta.ends_with('\n');
            }
            AssistantMessageEvent::Done { message, .. } => {
                return write_usage(out, &message, needs_newline);
            }
            AssistantMessageEvent::Error { error, .. } => {
                write_usage(out, &error, needs_newline)?;
                return Err("OpenAI Codex request failed");
            }
            _ => {}
        }
    }
    Err("OpenAI Codex stream ended without a result")
}

fn write_usage(
    out: &mut impl Write,
    message: &SharedAssistantMessage,
    needs_newline: bool,
) -> Result<(), &'static str> {
    let usage =
        message.read(|message| json!({"stopReason": message.stop_reason, "usage": message.usage}));
    if needs_newline {
        writeln!(out).map_err(|_| "Unable to write the model response")?;
    }
    writeln!(out, "{usage}").map_err(|_| "Unable to write the model response")
}

fn auth_error(error: AuthError) -> &'static str {
    let mut cause = Some(&error as &(dyn Error + 'static));
    while let Some(error) = cause {
        if error
            .downcast_ref::<AuthError>()
            .is_some_and(|error| error.message == EXPIRED_IMPORTED_TOKEN)
        {
            return EXPIRED_IMPORTED_TOKEN;
        }
        cause = error.source();
    }
    "OpenAI Codex authentication failed"
}

struct ImportAwareOAuth<O>(O);

impl<O: OAuthAuth> OAuthAuth for ImportAwareOAuth<O> {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn is_subscription(&self) -> bool {
        self.0.is_subscription()
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        self.0.login(interaction, options, signal)
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        if credential.refresh == "disabled-for-tests" {
            return Box::pin(async {
                Err(AuthError::new(AuthErrorKind::OAuth, EXPIRED_IMPORTED_TOKEN))
            });
        }
        self.0.refresh(credential, signal)
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        self.0.to_auth(credential)
    }
}

#[cfg(test)]
#[path = "../../tests/internal/imported_oauth.rs"]
mod tests;
