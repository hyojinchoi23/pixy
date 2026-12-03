//! JavaScript evaluated inside the QuickJS VM before the script runs (`prelude.js`).
//!
//! The VM is its own runtime, so nothing here guards a realm boundary. The prelude keeps the host
//! bridge in a closure so the script cannot call it directly, and builds `tools`, `ALL_TOOLS`, the
//! output helpers (`text`, `image`, `exit`, `console`), and globals on top of it. Tool arguments
//! and results cross as JSON strings and are parsed on this side.
//!
//! Before anything else the prelude freezes the built-ins and makes the built-in globals read-only.
//! The prelude shares them with the script, so a script that patched one (for example
//! `Array.prototype.toJSON`) could otherwise corrupt what the prelude reports to the host.

/// Largest JSON text one `store()` value may have, in characters.
pub const MAX_STORE_VALUE_CHARS: usize = 256 * 1024;
/// Largest total of keys and JSON texts the store may hold, in characters.
pub const MAX_STORE_TOTAL_CHARS: usize = 1024 * 1024;
/// Output one script may produce with `text()`, `image()`, and `console.*`: characters of text and
/// base64 image data, and items. The host keeps all output until the script ends, so without a
/// limit a script that prints in a loop grows the host's memory until it crashes. The item limit
/// covers loops that print empty strings.
pub const MAX_OUTPUT_CHARS: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_ITEMS: usize = 100_000;

pub const PRELUDE_SOURCE: &str = include_str!("prelude.js");
