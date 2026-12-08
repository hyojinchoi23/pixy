use std::{future::Future, time::Duration};

use tokio::time::timeout;

pub const SHOW_FALLBACK: Duration = Duration::from_secs(3);

pub async fn when_loaded_or_late(loaded: impl Future<Output = ()>, show: impl FnOnce()) {
    if timeout(SHOW_FALLBACK, loaded).await.is_err() {
        eprintln!("pixy-desktop: the page did not finish loading in time, showing the window");
    }
    show();
}

#[cfg(test)]
mod tests {
    use std::{
        future::{pending, ready},
        sync::atomic::{AtomicU32, Ordering},
    };

    use tokio::time::Instant;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn shows_the_window_as_soon_as_the_page_has_loaded() {
        let shown = AtomicU32::new(0);
        let start = Instant::now();
        when_loaded_or_late(ready(()), || {
            shown.fetch_add(1, Ordering::SeqCst);
        })
        .await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(shown.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn shows_the_window_after_three_seconds_when_the_page_never_loads() {
        let shown = AtomicU32::new(0);
        let start = Instant::now();
        when_loaded_or_late(pending(), || {
            shown.fetch_add(1, Ordering::SeqCst);
        })
        .await;
        assert_eq!(start.elapsed(), Duration::from_secs(3));
        assert_eq!(shown.load(Ordering::SeqCst), 1);
    }
}
