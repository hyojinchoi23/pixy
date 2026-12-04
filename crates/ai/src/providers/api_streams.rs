use std::sync::Arc;

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    api::{
        anthropic_messages::{self, AnthropicOptions},
        azure_openai_responses::{self, AzureOpenAIResponsesOptions},
        bedrock_converse_stream::{self, BedrockOptions},
        cloudflare_workers_ai_system_one, google_generative_ai,
        google_shared::GoogleOptions,
        google_vertex::{self, GoogleVertexOptions},
        llama_cpp_classify,
        mistral_conversations::{self, MistralOptions},
        openai_codex_responses::{self, OpenAICodexResponsesOptions},
        openai_completions::{self, OpenAICompletionsOptions},
        openai_decisions,
        openai_responses::{self, OpenAIResponsesOptions},
        openrouter_chat_images, openrouter_images, typesafe_system_one,
    },
    models::{ApiStreamOptions, ProviderClassifier, ProviderImages, ProviderStreams},
    types::{
        AssistantImages, AssistantMessageEventStream, ClassifierContext, ClassifierModel,
        ClassifierOptions, ClassifierResult, ImageModel, ImagesContext, ImagesOptions, Model,
        SimpleStreamOptions, StreamError, StreamOptions, TranscriptContext,
    },
};

type StreamFn<O> = fn(Arc<Model>, TranscriptContext, O) -> AssistantMessageEventStream;
type StreamSimpleFn = fn(
    Arc<Model>,
    TranscriptContext,
    SimpleStreamOptions,
) -> Result<AssistantMessageEventStream, StreamError>;
type StreamFactory = fn() -> Arc<dyn ProviderStreams>;

const CHAT_STREAMS: &[(&str, StreamFactory)] = &[
    ("anthropic-messages", anthropic_messages_api),
    ("azure-openai-responses", azure_openai_responses_api),
    ("bedrock-converse-stream", bedrock_converse_stream_api),
    ("google-generative-ai", google_generative_ai_api),
    ("google-vertex", google_vertex_api),
    ("mistral-conversations", mistral_conversations_api),
    ("openai-codex-responses", openai_codex_responses_api),
    ("openai-completions", openai_completions_api),
    ("openai-responses", openai_responses_api),
];

pub fn chat_streams(api: &str) -> Result<Arc<dyn ProviderStreams>, StreamError> {
    CHAT_STREAMS
        .iter()
        .find_map(|(id, factory)| (*id == api).then(factory))
        .ok_or_else(|| StreamError::new(format!("No API provider registered for api: {api}")))
}

struct TypedStreams<O> {
    stream: StreamFn<O>,
    stream_simple: StreamSimpleFn,
    with_stream: fn(&mut O, StreamOptions),
}

impl<O: DeserializeOwned + Send + Sync> ProviderStreams for TypedStreams<O> {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let mut typed: O = serde_json::from_value(Value::Object(options.api))
            .map_err(|error| StreamError::new(error.to_string()))?;
        (self.with_stream)(&mut typed, options.stream);
        Ok((self.stream)(model, context, typed))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        (self.stream_simple)(model, context, options)
    }
}

pub fn anthropic_messages_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<AnthropicOptions> {
        stream: anthropic_messages::stream,
        stream_simple: anthropic_messages::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn azure_openai_responses_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<AzureOpenAIResponsesOptions> {
        stream: azure_openai_responses::stream,
        stream_simple: azure_openai_responses::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn bedrock_converse_stream_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<BedrockOptions> {
        stream: bedrock_converse_stream::stream,
        stream_simple: bedrock_converse_stream::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn openai_completions_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<OpenAICompletionsOptions> {
        stream: openai_completions::stream,
        stream_simple: openai_completions::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn openai_responses_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<OpenAIResponsesOptions> {
        stream: openai_responses::stream,
        stream_simple: openai_responses::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn openai_codex_responses_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<OpenAICodexResponsesOptions> {
        stream: openai_codex_responses::stream,
        stream_simple: openai_codex_responses::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn google_generative_ai_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<GoogleOptions> {
        stream: google_generative_ai::stream,
        stream_simple: google_generative_ai::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn google_vertex_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<GoogleVertexOptions> {
        stream: google_vertex::stream,
        stream_simple: google_vertex::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

pub fn mistral_conversations_api() -> Arc<dyn ProviderStreams> {
    Arc::new(TypedStreams::<MistralOptions> {
        stream: mistral_conversations::stream,
        stream_simple: mistral_conversations::stream_simple,
        with_stream: |options, stream| options.stream = stream,
    })
}

struct PendingApi(&'static str);

impl ProviderStreams for PendingApi {
    fn stream(
        &self,
        _model: Arc<Model>,
        _context: TranscriptContext,
        _options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Err(StreamError::new(format!(
            "API implementation is not ported yet: {}",
            self.0
        )))
    }

    fn stream_simple(
        &self,
        _model: Arc<Model>,
        _context: TranscriptContext,
        _options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Err(StreamError::new(format!(
            "API implementation is not ported yet: {}",
            self.0
        )))
    }
}

pub fn pending_api(api: &'static str) -> Arc<dyn ProviderStreams> {
    Arc::new(PendingApi(api))
}

struct TypedImages(
    fn(Arc<ImageModel>, ImagesContext, ImagesOptions) -> BoxFuture<'static, AssistantImages>,
);

impl ProviderImages for TypedImages {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        (self.0)(model, context, options)
    }
}

struct TypedClassifier(
    fn(
        Arc<ClassifierModel>,
        ClassifierContext,
        ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult>,
);

impl ProviderClassifier for TypedClassifier {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        (self.0)(model, context, options)
    }
}

pub fn openrouter_chat_images_api() -> Arc<dyn ProviderImages> {
    Arc::new(TypedImages(|model, context, options| {
        Box::pin(openrouter_chat_images::generate_images(
            model, context, options,
        ))
    }))
}

pub fn openai_decisions_api() -> Arc<dyn ProviderClassifier> {
    Arc::new(TypedClassifier(|model, context, options| {
        Box::pin(openai_decisions::classify(model, context, options))
    }))
}

pub fn llama_cpp_classify_api() -> Arc<dyn ProviderClassifier> {
    Arc::new(TypedClassifier(|model, context, options| {
        Box::pin(llama_cpp_classify::classify(model, context, options))
    }))
}

pub fn openrouter_images_api() -> Arc<dyn ProviderImages> {
    Arc::new(TypedImages(|model, context, options| {
        Box::pin(openrouter_images::generate_images(model, context, options))
    }))
}

pub fn typesafe_system_one_api() -> Arc<dyn ProviderClassifier> {
    Arc::new(TypedClassifier(|model, context, options| {
        Box::pin(typesafe_system_one::classify(model, context, options))
    }))
}

pub fn cloudflare_workers_ai_system_one_api() -> Arc<dyn ProviderClassifier> {
    Arc::new(TypedClassifier(|model, context, options| {
        Box::pin(cloudflare_workers_ai_system_one::classify(
            model, context, options,
        ))
    }))
}
