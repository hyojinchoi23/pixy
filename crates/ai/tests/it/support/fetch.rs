use bytes::Bytes;
use futures::{future::BoxFuture, stream};
use pixy_ai::{
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
};

pub struct FetchFn<F>(pub F);

impl<F: Fn(&HttpRequest) -> HttpResponse + Send + Sync> Fetch for FetchFn<F> {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move { Ok((self.0)(request)) })
    }
}

pub fn response(status: u16, body: impl Into<Bytes>) -> HttpResponse {
    let body = body.into();
    HttpResponse {
        info: HttpResponseInfo {
            status,
            headers: Default::default(),
        },
        body: Some(Box::pin(stream::once(async { Ok(body) }))),
    }
}
