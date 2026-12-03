use std::fs;

use super::*;

struct OfflineOAuth;

impl OAuthAuth for OfflineOAuth {
    fn name(&self) -> &str {
        "Offline OAuth"
    }

    fn login<'a>(
        &'a self,
        _: &'a dyn AuthInteraction,
        _: LoginOptions<'a>,
        _: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        unreachable!("the example never logs in")
    }

    fn refresh<'a>(
        &'a self,
        _: &'a OAuthCredential,
        _: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        unreachable!("the imported marker must be intercepted before refresh")
    }

    fn to_auth<'a>(&'a self, _: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        unreachable!("the expired credential cannot authorize the call")
    }
}

#[tokio::test]
async fn rejects_the_imported_refresh_marker_before_invoking_the_adapter()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("auth.json");
    let content = json!({"openai-codex": {
        "type": "oauth", "access": "expired-access", "refresh": "disabled-for-tests", "expires": 0
    }})
    .to_string();
    fs::write(&path, &content)?;
    let store = AuthStorage::create(dir.path(), AuthStorageContext::empty())?;
    let mut models = Models::new(Arc::new(store), Arc::new(EmptyAuthContext));
    models.set_provider_auth(
        "openai-codex",
        ProviderAuth {
            api_key: None,
            oauth: Some(Arc::new(ImportAwareOAuth(OfflineOAuth))),
        },
    );

    let error = models
        .get_auth("openai-codex", Default::default())
        .await
        .err()
        .expect("expired imported auth must fail");
    assert_eq!(auth_error(error), "access token expired, re-import");
    assert_eq!(fs::read_to_string(path)?, content);
    assert!(!dir.path().join("auth.json.lock").exists());
    Ok(())
}
