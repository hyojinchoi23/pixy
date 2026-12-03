use std::sync::Arc;

use futures::future::BoxFuture;

use crate::{
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse},
};

pub trait AiBinding: Send + Sync {
    fn exposes_fetch(&self) -> bool {
        true
    }

    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>>;
}

pub const CLOUDFLARE_GATEWAY_BINDING_AUTH_SENTINEL: &str = "cloudflare-gateway-binding";

struct BindingFetch(Arc<dyn AiBinding>);

impl Fetch for BindingFetch {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.0.fetch(request)
    }
}

pub fn create_ai_binding_fetch(binding: Arc<dyn AiBinding>) -> Result<Arc<dyn Fetch>, StreamError> {
    if !binding.exposes_fetch() {
        return Err(StreamError::named(
            "TypeError",
            "createAiBindingFetch: the AI binding does not expose fetch()",
        ));
    }
    Ok(Arc::new(BindingFetch(binding)))
}
