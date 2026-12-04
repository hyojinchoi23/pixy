# Dispatch check

Run from the repository root. The checker uses Cargo's local registry cache.

```sh
export CARGO_BUILD_TARGET_DIR="$PWD/target"
cargo test --locked --offline --manifest-path tools/pixy/checks/dispatch/Cargo.toml
cargo run --locked --offline --release --manifest-path tools/pixy/checks/dispatch/Cargo.toml
cargo run --locked --offline --release --manifest-path tools/pixy/checks/dispatch/Cargo.toml -- prune
```

The default check emits a JSON array of issues and fails when any diagnostic count differs from the baseline. `prune` only lowers counts or removes entries. The initial seed command uses the same invocation with `-- generate` and requires the baseline file to be absent. `allow.json` holds rule-specific boundary files. An exception with zero matching diagnostics fails the check.

Rule 1 (`display-error-reclassification`) follows display text from recognized Rust error types within a function and its closures. Type evidence comes from local syntax such as type annotations, error constructors, and supported container and field shapes. A comparison that selects a value with `bool::then` or `bool::then_some` is reported.

Rule 2 (`name-based-dispatch`) follows `provider`, `api`, and `id` from the model types, `provider`, `api`, and `model` from `AssistantMessage`, and `name` from tool declarations. It recognizes accessors such as `AnyModel::id`, `ToolDefinition::name`, and `AgentTool::declaration`. It follows local bindings and resolves fixed string constants and immutable string arrays by declaration, including explicit imports. Comparisons, membership tests, string predicates, and the patterns and guards of `match` and `matches!` can produce diagnostics. Dynamic registry lookup, comparisons between two model names, user-provided search and allowlist inputs, and wire serialization are allowed.

Both rules report comparison results used as field values or passed as call arguments.

Provenance is local to a function and its closures. A helper accepting only `&str` can hide a model or tool name from the checker. The checker can also miss values that require general Rust name or type resolution, macro expansion, or tracking mutation through references.
