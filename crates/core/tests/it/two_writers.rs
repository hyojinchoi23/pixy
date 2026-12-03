use std::sync::{Arc, Barrier};

use pixy_ai::auth::types::{ApiKeyCredential, Credential, CredentialStore};
use pixy_core::core::auth_storage::{AuthStorage, AuthStorageContext};
use serde_json::json;

#[test]
fn independent_threads_keep_both_changes_to_a_new_auth_file()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let start = Arc::new(Barrier::new(2));
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };
    let writers = [("anthropic", runtime()?), ("openai", runtime()?)];
    std::thread::scope(|scope| {
        let threads = writers.map(|(provider, runtime)| {
            let start = start.clone();
            let agent_dir = dir.path();
            scope.spawn(move || {
                start.wait();
                let storage = AuthStorage::create(agent_dir, AuthStorageContext::empty());
                start.wait();
                runtime.block_on(storage?.modify(
                    provider,
                    Box::new(move |_| {
                        Box::pin(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                            Ok(Some(Credential::ApiKey(ApiKeyCredential {
                                key: Some(provider.into()),
                                env: None,
                            })))
                        })
                    }),
                    Default::default(),
                ))?;
                Ok::<_, pixy_ai::auth::types::AuthError>(())
            })
        });
        for thread in threads {
            thread.join().expect("writer thread panicked")?;
        }
        Ok::<_, pixy_ai::auth::types::AuthError>(())
    })?;
    let raw = std::fs::read_to_string(dir.path().join("auth.json"))?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw)?,
        json!({
            "anthropic": {"type": "api_key", "key": "anthropic"},
            "openai": {"type": "api_key", "key": "openai"}
        })
    );
    assert!(raw.ends_with("}\n"));
    Ok(())
}
