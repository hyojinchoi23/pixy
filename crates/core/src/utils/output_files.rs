use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use rand::Rng;

/// Output can carry private data, so only the user may read the files.
#[cfg(unix)]
const OUTPUT_FILE_MODE: u32 = 0o600;

/// A new, unused path: `<dir>/<prefix>-<random hex><extension>`. `extension` includes the dot.
pub fn create_output_file_path(temp_dir: &Path, prefix: &str, extension: &str) -> PathBuf {
    let bytes: [u8; 8] = rand::rng().random();
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    temp_dir.join(format!("{prefix}-{hex}{extension}"))
}

fn open_new_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(OUTPUT_FILE_MODE);
    }
    options.open(path)
}

/// Write `data` to a new output file and return its path.
/// `create_new` never follows a link someone else placed at the path.
pub async fn write_output_file(
    temp_dir: &Path,
    prefix: &str,
    extension: &str,
    data: &[u8],
) -> io::Result<PathBuf> {
    let path = create_output_file_path(temp_dir, prefix, extension);
    let target = path.clone();
    let data = data.to_vec();
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut file = open_new_private(&target)?;
        file.write_all(&data)
    })
    .await
    .map_err(io::Error::other)??;
    Ok(path)
}

/// Where streamed output ended up: a complete file, or why it could not be saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputFileResult {
    Saved { path: PathBuf },
    Failed { error: String },
}

/// The writer behind an output file, replaceable to inject failures.
pub trait OutputFileWriter: Send {
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Flush and close the descriptor; closing can still fail (delayed ENOSPC or EDQUOT).
    fn close(&mut self) -> io::Result<()>;
}

pub trait OutputFileSystem: Send + Sync {
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn OutputFileWriter>>;
    fn remove(&self, path: &Path);
}

/// An error whose message starts with the errno code, as Node reports it and as the user-facing text shows it.
pub fn node_style_io_error(error: &io::Error, syscall: &str, path: Option<&Path>) -> io::Error {
    let (code, description) = match error.kind() {
        io::ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        io::ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        io::ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        io::ErrorKind::StorageFull => ("ENOSPC", "no space left on device"),
        io::ErrorKind::QuotaExceeded => ("EDQUOT", "disk quota exceeded"),
        _ => return io::Error::new(error.kind(), error.to_string()),
    };
    let location = path.map_or_else(String::new, |path| format!(" '{}'", path.display()));
    io::Error::new(
        error.kind(),
        format!("{code}: {description}, {syscall}{location}"),
    )
}

#[cfg(unix)]
fn sync_unsupported(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported
        || matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP))
}

#[cfg(not(unix))]
fn sync_unsupported(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported || error.kind() == io::ErrorKind::InvalidInput
}

struct StdWriter {
    file: Option<File>,
}

impl OutputFileWriter for StdWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        match &mut self.file {
            Some(file) => file
                .write_all(data)
                .map_err(|error| node_style_io_error(&error, "write", None)),
            None => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
        }
    }

    fn close(&mut self) -> io::Result<()> {
        match self.file.take() {
            Some(file) => match file.sync_all() {
                Err(error) if !sync_unsupported(&error) => {
                    Err(node_style_io_error(&error, "close", None))
                }
                _ => Ok(()),
            },
            None => Ok(()),
        }
    }
}

pub struct StdOutputFileSystem;

impl OutputFileSystem for StdOutputFileSystem {
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn OutputFileWriter>> {
        let file = open_new_private(path)
            .map_err(|error| node_style_io_error(&error, "open", Some(path)))?;
        Ok(Box::new(StdWriter { file: Some(file) }))
    }

    fn remove(&self, path: &Path) {
        let _ = fs::remove_file(path);
    }
}

/// An output file written while output streams in. Open and write failures (full disk, quota, unwritable temp
/// dir) never panic: the first failure drops the file, and `close()` reports why.
pub struct OutputFileStream<'a> {
    file_system: &'a dyn OutputFileSystem,
    path: PathBuf,
    writer: Option<Box<dyn OutputFileWriter>>,
    result: OutputFileResult,
    opened: bool,
    closed: bool,
}

/// Open a new output file for streamed output.
pub fn create_output_file_stream<'a>(
    file_system: &'a dyn OutputFileSystem,
    temp_dir: &Path,
    prefix: &str,
    extension: &str,
) -> OutputFileStream<'a> {
    let path = create_output_file_path(temp_dir, prefix, extension);
    let mut stream = OutputFileStream {
        file_system,
        path: path.clone(),
        writer: None,
        result: OutputFileResult::Saved { path },
        opened: false,
        closed: false,
    };
    match file_system.create_new(&stream.path) {
        Ok(writer) => {
            stream.writer = Some(writer);
            stream.opened = true;
        }
        Err(error) => stream.fail(&error),
    }
    stream
}

impl OutputFileStream<'_> {
    fn fail(&mut self, error: &io::Error) {
        if matches!(self.result, OutputFileResult::Saved { .. }) {
            self.result = OutputFileResult::Failed {
                error: error.to_string(),
            };
        }
        self.writer = None;
        if self.opened {
            self.file_system.remove(&self.path);
            self.opened = false;
        }
    }

    /// `Saved` while writing has not failed; the file is complete only once `close()` returned.
    pub fn result(&self) -> &OutputFileResult {
        &self.result
    }

    pub fn write(&mut self, data: &[u8]) {
        if self.closed || !matches!(self.result, OutputFileResult::Saved { .. }) {
            return;
        }
        let Some(writer) = self.writer.as_mut() else {
            return;
        };
        if let Err(error) = writer.write(data) {
            self.fail(&error);
        }
    }

    /// Flush and close the file. Never fails; the outcome is the returned result.
    pub fn close(&mut self) -> OutputFileResult {
        if !self.closed {
            self.closed = true;
            if let Some(mut writer) = self.writer.take()
                && let Err(error) = writer.close()
            {
                self.writer = None;
                self.fail(&error);
            }
        }
        self.result.clone()
    }
}
