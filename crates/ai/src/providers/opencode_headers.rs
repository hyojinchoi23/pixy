use std::sync::Arc;

use crate::{
    models::{ApiStreamOptions, ProviderStreams},
    types::{
        AssistantMessageEventStream, Model, SimpleStreamOptions, StreamError, StreamOptions,
        TranscriptContext,
    },
};

const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

fn with_session_header(options: &mut StreamOptions) {
    let Some(session_id) = options.session_id.clone().filter(|id| !id.is_empty()) else {
        return;
    };
    if options
        .headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case(OPENCODE_SESSION_HEADER))
    {
        return;
    }
    options
        .headers
        .insert(OPENCODE_SESSION_HEADER.into(), Some(session_id));
}

struct WithOpenCodeSessionHeader(Arc<dyn ProviderStreams>);

impl ProviderStreams for WithOpenCodeSessionHeader {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        mut options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        with_session_header(&mut options.stream);
        self.0.stream(model, context, options)
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        mut options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        with_session_header(&mut options.stream);
        self.0.stream_simple(model, context, options)
    }
}

pub fn with_open_code_session_header(
    streams: Arc<dyn ProviderStreams>,
) -> Arc<dyn ProviderStreams> {
    Arc::new(WithOpenCodeSessionHeader(streams))
}
