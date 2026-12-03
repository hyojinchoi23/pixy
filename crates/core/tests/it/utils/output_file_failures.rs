use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use pixy_core::utils::output_files::{
    OutputFileResult, OutputFileSystem, OutputFileWriter, StdOutputFileSystem,
    create_output_file_stream,
};
use tempfile::TempDir;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    Write,
    Close,
    Exists,
}

struct FaultyFileSystem {
    failure: Failure,
    created: Mutex<Vec<PathBuf>>,
}

struct FaultyWriter {
    failure: Failure,
}

impl OutputFileWriter for FaultyWriter {
    fn write(&mut self, _data: &[u8]) -> io::Result<()> {
        if self.failure == Failure::Write {
            Err(io::Error::other("ENOSPC: no space left on device, write"))
        } else {
            Ok(())
        }
    }

    fn close(&mut self) -> io::Result<()> {
        if self.failure == Failure::Close {
            Err(io::Error::other("EDQUOT: disk quota exceeded, close"))
        } else {
            Ok(())
        }
    }
}

impl OutputFileSystem for FaultyFileSystem {
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn OutputFileWriter>> {
        if self.failure == Failure::Exists {
            fs::write(path, "partial").unwrap();
            self.created.lock().unwrap().push(path.to_owned());
            return Err(io::Error::other(format!(
                "EEXIST: file already exists, open '{}'",
                path.display()
            )));
        }
        fs::write(path, "partial").unwrap();
        self.created.lock().unwrap().push(path.to_owned());
        Ok(Box::new(FaultyWriter {
            failure: self.failure,
        }))
    }

    fn remove(&self, path: &Path) {
        let _ = fs::remove_file(path);
    }
}

fn saved_path(result: &OutputFileResult) -> PathBuf {
    match result {
        OutputFileResult::Saved { path } => path.clone(),
        OutputFileResult::Failed { error } => panic!("a new output file starts as saved: {error}"),
    }
}

fn failed_with(result: &OutputFileResult, code: &str) {
    match result {
        OutputFileResult::Failed { error } => assert!(error.contains(code), "{error}"),
        OutputFileResult::Saved { .. } => panic!("expected a failure containing {code}"),
    }
}

#[test]
fn reports_an_open_failure_from_close_instead_of_crashing() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing");
    let mut file = create_output_file_stream(&StdOutputFileSystem, &missing, "pi-test", ".log");
    file.write(b"data");
    failed_with(&file.close(), "ENOENT");
}

#[test]
fn drops_a_partially_written_file_and_does_not_hang_on_close() {
    let dir = TempDir::new().unwrap();
    let system = FaultyFileSystem {
        failure: Failure::Write,
        created: Mutex::new(Vec::new()),
    };
    let mut file = create_output_file_stream(&system, dir.path(), "pi-test", ".log");
    let path = saved_path(file.result());
    file.write(b"data");
    failed_with(file.result(), "ENOSPC");
    file.write(b"more");
    failed_with(&file.close(), "ENOSPC");
    assert!(!path.exists());
}

#[test]
fn reports_a_failure_while_closing_the_file_not_saved() {
    let dir = TempDir::new().unwrap();
    let system = FaultyFileSystem {
        failure: Failure::Close,
        created: Mutex::new(Vec::new()),
    };
    let mut file = create_output_file_stream(&system, dir.path(), "pi-test", ".log");
    let path = saved_path(file.result());
    file.write(b"data");
    failed_with(&file.close(), "EDQUOT");
    assert!(!path.exists());
}

#[test]
fn leaves_a_file_it_did_not_create_in_place() {
    let dir = TempDir::new().unwrap();
    let system = FaultyFileSystem {
        failure: Failure::Exists,
        created: Mutex::new(Vec::new()),
    };
    let mut file = create_output_file_stream(&system, dir.path(), "pi-test", ".log");
    let path = system.created.lock().unwrap()[0].clone();
    file.write(b"data");
    failed_with(&file.close(), "EEXIST");
    assert!(path.exists());
}

#[test]
fn saves_the_full_output_when_writing_succeeds() {
    let dir = TempDir::new().unwrap();
    let mut file = create_output_file_stream(&StdOutputFileSystem, dir.path(), "pi-test", ".log");
    let path = saved_path(file.result());
    file.write(b"data");
    assert_eq!(file.close(), OutputFileResult::Saved { path: path.clone() });
    assert_eq!(
        file.result(),
        &OutputFileResult::Saved { path: path.clone() }
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "data");
}

#[test]
fn ignores_writes_once_closing_started() {
    let dir = TempDir::new().unwrap();
    let mut file = create_output_file_stream(&StdOutputFileSystem, dir.path(), "pi-test", ".log");
    let path = saved_path(file.result());
    file.write(b"data");
    let closed = file.close();
    file.write(b"late");
    assert_eq!(closed, OutputFileResult::Saved { path: path.clone() });
    assert_eq!(fs::read_to_string(path).unwrap(), "data");
}
