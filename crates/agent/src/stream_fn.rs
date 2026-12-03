use pixy_ai::types::StreamError;

use crate::types::StreamFn;

#[derive(Clone, Default)]
pub struct DefaultStreamFn(Option<StreamFn>);

impl DefaultStreamFn {
    pub fn set_default_stream_fn(&mut self, stream: Option<StreamFn>) {
        self.0 = stream;
    }

    pub fn get_default_stream_fn(&self) -> Result<StreamFn, StreamError> {
        self.0.clone().ok_or_else(|| {
            StreamError::new(
                "No default stream function configured. Pass streamFn explicitly or call setDefaultStreamFn().",
            )
        })
    }
}
