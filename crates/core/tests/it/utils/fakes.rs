use std::{
    collections::HashMap,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use futures::{FutureExt, Stream, StreamExt, future::BoxFuture};
use pixy_core::utils::management_http::{FetchError, FetchRequest, FetchResponse, Fetcher};

#[derive(Clone)]
pub enum Step {
    Response {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
        dropped: Option<Arc<AtomicBool>>,
    },
    Error(FetchError),
    Hang,
}

impl Step {
    pub fn json(value: serde_json::Value) -> Self {
        Self::Response {
            status: 200,
            headers: vec![("content-type", "application/json".into())],
            body: value.to_string().into_bytes(),
            dropped: None,
        }
    }

    pub fn status(status: u16, body: &str) -> Self {
        Self::Response {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
            dropped: None,
        }
    }

    pub fn failure(message: &str) -> Self {
        Self::Error(FetchError::new(message))
    }
}

struct TrackedBody {
    chunk: Option<Bytes>,
    dropped: Option<Arc<AtomicBool>>,
}

impl Stream for TrackedBody {
    type Item = Result<Bytes, FetchError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.chunk.take().map(Ok))
    }
}

impl Drop for TrackedBody {
    fn drop(&mut self) {
        if let Some(flag) = &self.dropped {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

pub struct ScriptedFetcher {
    steps: Mutex<Vec<Step>>,
    pub requests: Mutex<Vec<FetchRequest>>,
}

impl ScriptedFetcher {
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: Mutex::new(steps),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn repeating(step: Step) -> Self {
        Self::new(vec![step])
    }

    pub fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Fetcher for ScriptedFetcher {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, FetchError>> {
        self.requests.lock().unwrap().push(request);
        let step = {
            let mut steps = self.steps.lock().unwrap();
            if steps.len() > 1 {
                steps.remove(0)
            } else {
                steps[0].clone()
            }
        };
        async move {
            match step {
                Step::Response {
                    status,
                    headers,
                    body,
                    dropped,
                } => Ok(FetchResponse {
                    status,
                    headers: headers
                        .into_iter()
                        .map(|(name, value)| (name.to_owned(), value))
                        .collect::<HashMap<_, _>>(),
                    body: TrackedBody {
                        chunk: Some(Bytes::from(body)),
                        dropped,
                    }
                    .boxed(),
                }),
                Step::Error(error) => Err(error),
                Step::Hang => std::future::pending().await,
            }
        }
        .boxed()
    }
}
