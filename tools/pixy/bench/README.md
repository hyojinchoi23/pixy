# Pixy benchmarks

## E17 session memory

Use an existing Pixy executable on macOS or Linux. Put the repository's Node
version on `PATH` (`nvm use` if you use nvm). The harness launches its own
local mock LLM and keeps it and `pixy serve` running after preparation.

Run the host-only baseline and the 1- and 10-session states from the repository
root. Run each command separately to measure one state at a time.

```sh
bin=/path/to/pixy
bench=tools/pixy/bench/sessions.py

python3 "$bench" --bin "$bin" --sessions 0
python3 "$bench" --bin "$bin" --sessions 1  --conversation short
python3 "$bench" --bin "$bin" --sessions 10 --conversation short
python3 "$bench" --bin "$bin" --sessions 1  --conversation long
python3 "$bench" --bin "$bin" --sessions 10 --conversation long
python3 "$bench" --bin "$bin" --sessions 1  --conversation ring
python3 "$bench" --bin "$bin" --sessions 10 --conversation ring
```

`short` sends five text prompts. `long` sends 50 prompts with one `bash` call
and 4,160 bytes of tool output per prompt. `ring` sends text prompts until each
session's event sequence exceeds 4096. The harness disables auto-compaction in
its isolated HOME to retain the workload.

Each command prints a JSON report. Give the desktop runner the reported
`socket` path or use the reported `home` as `HOME` when launching a client that
derives its endpoint from HOME. Unset `PIXY_CODING_AGENT_DIR` in that client.
The `sessions` array lists the hosted `session` IDs to attach to, their
`sessionFile` paths, user `turns`, last event sequence (`events`), and stored
message counts (`messages`).

Use the reported `root` to sample the same host before or after desktop
attachment. Measure the desktop process tree separately.

```sh
root=/tmp/pixy-e17-REPLACE
python3 "$bench" --measure --root "$root"
python3 "$bench" --stop --root "$root"
```

`footprint_mb` is the sum of macOS physical footprints or Linux PSS for the
serve process tree. If macOS `footprint` is unavailable, the report uses RSS
and sets `footprint_source` to `rss`. `rss_mb` always reports the tree's total
RSS. Values use 1024² bytes per MB. `--measure` refreshes the memory fields
and returns the session metadata saved at preparation. `--stop` terminates
the serve tree and its mock, leaving the run directory and its files intact.

The default run directory is private and created under `/tmp`. Use
`--root DIR` with a fresh, short path to choose a location. `--keep` is
optional and behaves the same as the default.

Release builds do not search the repository for the package assets: set `PIXY_PACKAGE_DIR=<repo>/packages/coding-agent` when `--bin` points at `target/release/pixy`; the script passes it to the serve.
