use std::path::Path;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};

pub const FS_WATCH_RETRY_DELAY_MS: u64 = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchEventType {
    Rename,
    Change,
}

pub fn close_watcher(watcher: Option<RecommendedWatcher>) {
    drop(watcher);
}

/// Watch `path`; `listener` gets the event type and the changed file name. `on_error` runs when the watcher
/// cannot start or reports a failure; in the first case no watcher is returned.
pub fn watch_with_error_handler(
    path: &Path,
    listener: impl Fn(WatchEventType, Option<String>) + Send + 'static,
    on_error: impl Fn() + Send + Sync + Clone + 'static,
) -> Option<RecommendedWatcher> {
    let error_handler = on_error.clone();
    let handler = move |result: notify::Result<Event>| match result {
        Ok(event) => {
            let kind = match event.kind {
                EventKind::Create(_)
                | EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Name(_)) => WatchEventType::Rename,
                _ => WatchEventType::Change,
            };
            let name = event
                .paths
                .first()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned());
            listener(kind, name);
        }
        Err(_) => error_handler(),
    };
    let started = notify::recommended_watcher(handler).and_then(|mut watcher| {
        watcher.watch(path, RecursiveMode::NonRecursive)?;
        Ok(watcher)
    });
    match started {
        Ok(watcher) => Some(watcher),
        Err(_) => {
            on_error();
            None
        }
    }
}
