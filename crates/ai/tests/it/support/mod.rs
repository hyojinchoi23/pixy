pub mod models;

use pixy_ai::auth::types::{AuthEvent, AuthFuture, AuthInteraction, AuthPrompt};
use tokio_util::sync::CancellationToken;

pub struct Interaction<P, N> {
    pub prompt: P,
    pub notify: N,
}

impl<P, N> AuthInteraction for Interaction<P, N>
where
    P: Fn(AuthPrompt, CancellationToken) -> AuthFuture<'static, String> + Send + Sync,
    N: Fn(AuthEvent) + Send + Sync,
{
    fn prompt(&self, prompt: AuthPrompt, signal: CancellationToken) -> AuthFuture<'_, String> {
        (self.prompt)(prompt, signal)
    }

    fn notify(&self, event: AuthEvent) {
        (self.notify)(event);
    }
}
pub mod local;
pub mod one_shot;
