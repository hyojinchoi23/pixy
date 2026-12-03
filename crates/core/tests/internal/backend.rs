use super::*;

#[tokio::test]
async fn surfaces_a_compromised_file_storage_lock() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("auth.json");
    let lock_path = dir.path().join("auth.json.lock");
    let original = r#"{"anthropic":{"type":"api_key","key":"stored"}}"#;
    fs::write(&path, original)?;
    let lock = file_lock::acquire_async(&path, None).await?;
    fs::remove_dir(&lock_path)?;

    let error = FileAuthStorageBackend::with_acquired_lock::<(), _>(lock, false, None, |_| async {
        unreachable!("a compromised lock cannot invoke the mutation")
    })
    .await
    .expect_err("a compromised lock must be reported");
    assert!(error.message.contains("ECOMPROMISED"));
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}
