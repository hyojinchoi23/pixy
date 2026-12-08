pub mod bridge;
mod commands;
#[cfg(target_os = "macos")]
mod menu;
mod navigation;
mod reveal;

use std::{path::PathBuf, sync::Arc};

use tauri::webview::PageLoadEvent;
use tauri::{Manager, Runtime, WebviewWindow, ipc::Invoke};
use tokio::sync::Notify;

use bridge::{Bridge, EXECUTABLE, Environment};

fn sidecar_path() -> Option<PathBuf> {
    let app = std::env::current_exe().ok()?;
    Some(app.parent()?.join(EXECUTABLE))
}

fn show(window: Option<WebviewWindow>) {
    let Some(window) = window else {
        eprintln!("pixy-desktop: the main window does not exist");
        return;
    };
    if let Err(error) = window.show() {
        eprintln!("pixy-desktop: showing the window failed: {error}");
    }
}

fn desktop_commands<R: Runtime>() -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        commands::connect,
        commands::next_batch,
        commands::list_sessions,
        commands::list_stored,
        commands::create_session,
        commands::attach_session,
        commands::detach_session,
        commands::close_session,
        commands::session_request,
        commands::set_open_sessions,
        commands::quit_and_stop_sessions,
    ]
}

pub fn run() {
    let environment = Environment::of_process();
    let loaded = Arc::new(Notify::new());
    let builder = tauri::Builder::default()
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .plugin(navigation::guard())
        .on_page_load({
            let loaded = loaded.clone();
            move |webview, payload| {
                if webview.label() == "main" && payload.event() == PageLoadEvent::Finished {
                    loaded.notify_one();
                }
            }
        })
        .setup(move |app| {
            let window = app.get_webview_window("main");
            tauri::async_runtime::spawn(reveal::when_loaded_or_late(
                async move { loaded.notified().await },
                move || show(window),
            ));
            app.manage(Bridge::new(environment, sidecar_path()));
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = handle.state::<Bridge>().connect().await {
                    eprintln!("pixy-desktop: connecting to pixy serve failed: {error}");
                }
            });
            Ok(())
        })
        .invoke_handler(desktop_commands());
    #[cfg(target_os = "macos")]
    let builder = builder.menu(menu::build).on_menu_event(menu::handle);
    if let Err(error) = builder.run(tauri::generate_context!()) {
        eprintln!("pixy-desktop: the app stopped with an error: {error}");
        std::process::exit(1);
    }
}
