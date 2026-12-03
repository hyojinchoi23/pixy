use std::{process::Stdio, time::Duration};

use pixy_core::utils::{
    child_process::{StdioActivity, wait_for_child_process},
    zip::{ZipEntry, ZipTimestamp, create_zip_archive},
};
use tokio::{io::AsyncReadExt, process::Command, sync::mpsc};

#[test]
fn creates_a_classic_zip_archive_with_one_entry_per_file() {
    let entries = [
        ZipEntry {
            name: "a.txt".into(),
            data: b"hello hello hello".to_vec(),
        },
        ZipEntry {
            name: "b/c.txt".into(),
            data: Vec::new(),
        },
    ];
    let now = ZipTimestamp {
        year: 2026,
        month: 12,
        day: 3,
        hour: 3,
        minute: 10,
        second: 8,
    };
    let archive = create_zip_archive(&entries, now).unwrap();
    assert_eq!(&archive[..4], &[0x50, 0x4b, 0x03, 0x04]);
    let end = &archive[archive.len() - 22..];
    assert_eq!(&end[..4], &[0x50, 0x4b, 0x05, 0x06]);
    assert_eq!(u16::from_le_bytes([end[8], end[9]]), 2);
}

#[tokio::test]
async fn waits_for_exit_and_releases_when_an_inherited_pipe_stays_quiet() {
    let mut child = Command::new("sh")
        .args(["-c", "sleep 3 & echo done"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut buffer = [0u8; 64];
        loop {
            match stdout.read(&mut buffer).await {
                Ok(0) | Err(_) => {
                    let _ = sender.send(StdioActivity::StdoutEnded);
                    break;
                }
                Ok(_) => {
                    let _ = sender.send(StdioActivity::Data);
                }
            }
        }
    });
    let started = std::time::Instant::now();
    let code = wait_for_child_process(&mut child, &mut receiver, true, false)
        .await
        .unwrap();
    assert_eq!(code, Some(0));
    assert!(started.elapsed() < Duration::from_secs(2));
}
