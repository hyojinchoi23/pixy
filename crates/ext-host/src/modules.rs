use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use crate::transpile::transpile;

const NODE_BUILTINS: &[&str] = &[
    "assert",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "domain",
    "events",
    "fs",
    "http",
    "http2",
    "https",
    "inspector",
    "module",
    "net",
    "os",
    "path",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "repl",
    "stream",
    "string_decoder",
    "sys",
    "timers",
    "tls",
    "trace_events",
    "tty",
    "url",
    "util",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
];

const EXTENSIONS: &[&str] = &["ts", "mts", "js", "mjs"];

pub const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_TOTAL_SOURCE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct ModuleTable {
    virtuals: HashMap<String, String>,
    read: Arc<AtomicUsize>,
}

impl ModuleTable {
    pub fn new(virtuals: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            virtuals: virtuals.into_iter().collect(),
            read: Arc::default(),
        }
    }

    pub fn resolve(&self, base: &str, specifier: &str) -> Result<String, String> {
        if self.virtuals.contains_key(specifier) {
            return Ok(specifier.to_owned());
        }
        let bare = specifier.strip_prefix("node:").unwrap_or(specifier);
        let head = bare.split('/').next().unwrap_or(bare);
        if !is_path_specifier(specifier)
            && (specifier.starts_with("node:") || NODE_BUILTINS.contains(&head))
        {
            return Err(format!(
                "Node module \"{specifier}\" is not supported by Pixy extensions"
            ));
        }
        if !is_path_specifier(specifier) {
            return Err(format!(
                "Cannot resolve \"{specifier}\": npm packages and Pi packages other than the Pixy extension API are not available to Pixy extensions yet"
            ));
        }
        let target = if Path::new(specifier).is_absolute() {
            PathBuf::from(specifier)
        } else {
            let dir = Path::new(base).parent().unwrap_or_else(|| Path::new(""));
            dir.join(specifier)
        };
        find_file(&target)
            .map(|found| found.to_string_lossy().into_owned())
            .ok_or_else(|| format!("Cannot find module \"{specifier}\" imported from \"{base}\""))
    }

    pub fn source(&self, name: &str) -> Result<String, String> {
        if let Some(source) = self.virtuals.get(name) {
            return Ok(source.clone());
        }
        source_of_file(Path::new(name), &self.read)
    }
}

fn is_path_specifier(specifier: &str) -> bool {
    specifier.starts_with('.')
        || specifier.starts_with('/')
        || specifier.starts_with('\\')
        || Path::new(specifier).is_absolute()
}

fn is_file(path: &Path) -> bool {
    path.metadata().is_ok_and(|meta| meta.is_file())
}

fn find_file(target: &Path) -> Option<PathBuf> {
    let mut candidates = vec![target.to_path_buf()];
    for extension in EXTENSIONS {
        let mut name = target.as_os_str().to_owned();
        name.push(".");
        name.push(extension);
        candidates.push(PathBuf::from(name));
    }
    for extension in EXTENSIONS {
        candidates.push(target.join(format!("index.{extension}")));
    }
    candidates
        .into_iter()
        .find(|candidate| is_file(candidate))
        .map(|found| std::fs::canonicalize(&found).unwrap_or(found))
}

pub fn source_of_file(path: &Path, budget: &AtomicUsize) -> Result<String, String> {
    use std::io::Read;

    let unreadable = |error: std::io::Error| format!("Cannot read \"{}\": {error}", path.display());
    let not_regular = || format!("\"{}\" is not a regular file", path.display());
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) if path.is_dir() => return Err(not_regular()),
        Err(error) => return Err(unreadable(error)),
    };
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(not_regular());
    }
    let used = budget.load(Ordering::Relaxed);
    let remaining = MAX_TOTAL_SOURCE_BYTES.saturating_sub(used) as u64;
    let allowed = MAX_SOURCE_BYTES.min(remaining);
    let mut bytes = Vec::new();
    file.take(allowed + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(format!(
            "\"{}\" is larger than the {MAX_SOURCE_BYTES} byte limit for extension sources",
            path.display()
        ));
    }
    if bytes.len() as u64 > remaining {
        return Err(format!(
            "Extension sources exceed the {MAX_TOTAL_SOURCE_BYTES} byte limit while loading \"{}\"",
            path.display()
        ));
    }
    budget.fetch_add(bytes.len(), Ordering::Relaxed);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("ts" | "mts") => transpile(text, path),
        Some("js" | "mjs") => Ok(text.to_owned()),
        Some("json") => Ok(format!("export default {text};")),
        _ => Err(format!(
            "\"{}\" is not a supported extension source (.ts, .mts, .js, .mjs, .json)",
            path.display()
        )),
    }
}
