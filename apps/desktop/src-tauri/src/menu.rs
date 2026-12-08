use tauri::{
    AppHandle, Emitter, Runtime,
    menu::{Menu, MenuEvent, MenuItem, MenuItemKind},
};

use crate::commands::quit_and_stop;

const QUIT_AND_STOP: &str = "quit-and-stop-sessions";
const QUIT_FAILED: &str = "pixy://quit-failed";

pub fn build<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let menu = Menu::default(app)?;
    if let Some(MenuItemKind::Submenu(app_menu)) = menu.items()?.into_iter().next() {
        let item = MenuItem::with_id(
            app,
            QUIT_AND_STOP,
            "Quit Pixy and stop sessions",
            true,
            None::<&str>,
        )?;
        let before_quit = app_menu.items()?.len().saturating_sub(1);
        app_menu.insert(&item, before_quit)?;
    }
    Ok(menu)
}

pub fn handle(app: &AppHandle, event: MenuEvent) {
    if event.id() == QUIT_AND_STOP {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { quit_from_menu(&app).await });
    }
}

async fn quit_from_menu<R: Runtime>(app: &AppHandle<R>) {
    if let Err(error) = quit_and_stop(app).await {
        eprintln!("pixy-desktop: {error}");
        if let Err(error) = app.emit(QUIT_FAILED, error) {
            eprintln!("pixy-desktop: reporting native quit failure: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use tauri::{Listener, test};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;
    use crate::bridge::tests::memory_bridge;

    #[tokio::test(start_paused = true)]
    async fn the_native_menu_emits_a_quit_failure_when_serve_rejects_shutdown() {
        let (client, mut host) = tokio::io::duplex(4096);
        host.write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
            .await
            .unwrap();
        let app = test::mock_builder()
            .manage(memory_bridge(client).await)
            .build(test::mock_context(test::noop_assets()))
            .unwrap();
        let observed = Arc::new(Mutex::new(Vec::new()));
        app.listen("pixy://quit-failed", {
            let observed = observed.clone();
            move |event| {
                let failure: Value = serde_json::from_str(event.payload()).unwrap();
                observed.lock().unwrap().push(failure);
            }
        });

        let serve = async {
            let request: Value = serde_json::from_str(
                &BufReader::new(&mut host)
                    .lines()
                    .next_line()
                    .await
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(request["type"], "host.shutdown");
            let response = json!({
                "type": "response", "id": request["id"], "command": "host.shutdown",
                "success": false, "error": "Serve could not stop.",
            });
            host.write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        };
        tokio::join!(quit_from_menu(app.handle()), serve);

        assert_eq!(
            *observed.lock().unwrap(),
            [json!({
                "kind": "command",
                "message": "Serve could not stop."
            })]
        );
    }
}
