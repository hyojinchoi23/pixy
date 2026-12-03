use super::*;

fn eperm() -> io::Error {
    io::Error::from_raw_os_error(5)
}

#[tokio::test(start_paused = true)]
async fn retries_transient_eperm_on_windows_async() -> AuthResultValue<()> {
    let mut attempts = 0;
    retry_async(true, None, || {
        attempts += 1;
        if attempts == 1 { Err(eperm()) } else { Ok(()) }
    })
    .await?;
    assert_eq!(attempts, 2);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn surfaces_persistent_eperm_on_windows_after_five_retries() {
    use std::error::Error;

    let mut attempts = 0;
    let error = retry_async(true, None, || {
        attempts += 1;
        Err::<(), _>(eperm())
    })
    .await
    .expect_err("persistent Windows EPERM");
    assert_eq!(attempts, 6);
    let io = error
        .source()
        .and_then(|error| error.downcast_ref::<io::Error>())
        .expect("I/O cause");
    assert_eq!(io.raw_os_error(), Some(5));
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_eperm_on_other_platforms() {
    use std::error::Error;

    let mut attempts = 0;
    let error = retry_async(false, None, || {
        attempts += 1;
        Err::<(), _>(io::Error::from_raw_os_error(1))
    })
    .await
    .expect_err("Unix EPERM");
    assert_eq!(attempts, 1);
    let io = error
        .source()
        .and_then(|error| error.downcast_ref::<io::Error>())
        .expect("I/O cause");
    assert_eq!(io.raw_os_error(), Some(1));
}

#[test]
fn retries_transient_eperm_on_windows_sync() -> AuthResultValue<()> {
    let mut attempts = 0;
    retry_sync(true, || {
        attempts += 1;
        if attempts == 1 { Err(eperm()) } else { Ok(()) }
    })?;
    assert_eq!(attempts, 2);
    Ok(())
}

#[tokio::test]
async fn releases_a_file_lock_acquired_concurrently_with_cancellation_before_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let auth = dir.path().join("auth.json");
    let lock = dir.path().join("auth.json.lock");
    let original = r#"{"anthropic":{"type":"api_key","key":"stored"}}"#;
    fs::write(&auth, original)?;
    let signal = CancellationToken::new();

    let result = retry_async(false, Some(&signal), || {
        let lock = DirectoryLock::try_acquire(&auth, STALE)?;
        signal.cancel();
        Ok(lock)
    })
    .await;
    assert_eq!(
        result.err().expect("cancelled after acquiring").kind,
        AuthErrorKind::Cancelled
    );
    assert!(!lock.exists());
    assert_eq!(fs::read_to_string(auth)?, original);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn async_lock_refreshes_its_mtime_and_reclaims_only_stale_directories()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let auth = dir.path().join("auth.json");
    let path = dir.path().join("auth.json.lock");
    fs::write(&auth, "{}")?;
    fs::create_dir(&path)?;
    set_mtime(&path, SystemTime::now() - Duration::from_secs(29))?;
    assert_eq!(
        DirectoryLock::try_acquire(&auth, STALE)
            .err()
            .expect("fresh lock")
            .kind(),
        io::ErrorKind::AlreadyExists
    );

    set_mtime(&path, SystemTime::now() - Duration::from_secs(31))?;
    let lock = acquire_async(&auth, None).await?;
    let simulated_previous_update = now_rounded(false) - Duration::from_secs(20);
    set_mtime(&path, simulated_previous_update)?;
    lock.state.lock().revision = file_revision(&path)?;

    tokio::time::advance(Duration::from_secs(15)).await;
    tokio::task::yield_now().await;
    assert!(fs::metadata(&path)?.modified()? > simulated_previous_update);
    lock.check()?;
    lock.release()?;
    assert!(!path.exists());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn keeps_active_locks_live_for_pi_sync_and_async_observers()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let auth = dir.path().join("auth.json");
    let path = dir.path().join("auth.json.lock");
    fs::write(&auth, "{}")?;
    fs::create_dir(&path)?;

    let pi_async_stamp = now_rounded(false) - Duration::from_secs(12);
    set_mtime(&path, pi_async_stamp)?;
    let error = acquire_sync(&auth)
        .err()
        .expect("Pi async owner has not reached its first heartbeat");
    assert!(error.message.contains("ELOCKED"));
    assert_eq!(file_revision(&path)?.modified, pi_async_stamp);
    fs::remove_dir(&path)?;

    let lock = acquire_async(&auth, None).await?;
    let stamp = now_rounded(false) - Duration::from_secs(6);
    set_mtime(&path, stamp)?;
    lock.state.lock().revision = file_revision(&path)?;

    tokio::time::advance(Duration::from_secs(6)).await;
    tokio::task::yield_now().await;
    assert!(file_revision(&path)?.modified > stamp);
    assert!(
        DirectoryLock::try_acquire(&auth, Duration::from_secs(10))
            .err()
            .is_some_and(|error| error.kind() == io::ErrorKind::AlreadyExists)
    );
    lock.release()?;
    Ok(())
}
