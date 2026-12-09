# Work on Session Bridge

This is a Rust 2024 workspace with one package. `zomeru-session-bridge` builds the `session-bridge` binary and the `zomeru_session_bridge` library. The binary handles arguments, output, and client launch. The library handles session reads, transfer planning, storage, and platform paths.

## Run the checks

Install the Rust version in `rust-toolchain.toml` with rustup. You'll also need a C compiler and linker to build SQLite and Zstandard. Run these from the repo.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo doc --locked --workspace --no-deps
cargo package --locked
```

The regular tests use synthetic conversations and temporary stores. The live tests open local client binaries with disposable stores. Run each group only when you have the supported client installed.

```sh
SESSION_BRIDGE_TEST_CODEX="$(command -v codex)" \
  cargo test --locked --all-targets codex_import -- --ignored

SESSION_BRIDGE_TEST_OPENCODE="$(command -v opencode)" \
  cargo test --locked --all-targets opencode_import -- --ignored

cargo test --locked live_wsl_round_trip_and_default_user -- --ignored
```

The client checks cover import, exact resume instructions, and handoff back to Claude. Follow the [Desktop checklist](compatibility.md) when you need to verify the apps themselves. Run `python3 benches/compare.py --help` for the optional reference benchmark.

## Follow a session through the code

The Claude and Codex readers stream JSONL within size limits and check whether the file changes during a read. The OpenCode reader queries supported tables in read-only mode. The SQLite metadata index stores titles and paths for search. When you run `search --full`, the CLI reads transcripts on demand.

Schema 1 stores the agent, native ID, workspace, and ordered events. An event can carry its source ID, parent ID, timestamp, and active status. Keep ordinary messages separate from compaction summaries, historical observations, and records the bridge omits. The projection sends summaries and observations as labeled assistant text. Imported text still needs review before you use it as context.

An archive starts with `SBRIDGE1`, followed by size-limited Zstandard JSON with a schema version and a SHA-256 digest. For legacy ZIP archives, the importer validates the manifest and entries before reading the conversation. The digest detects data changes. It doesn't identify who sent the archive.

## Write to the right place

Native imports use the Codex App Server or OpenCode command. Before preparing a real Codex transfer, the bridge tests the installed App Server with synthetic history in a disposable profile. The bridge stages input in a private directory and verifies the target after restarting the client. It records the operation before writing so a matching retry can reconcile an interrupted transfer. The bridge leaves the agent's databases to the agent.

The archive and handoff writers sync a temporary file before publishing it under a new name. Checkpoints use SQLite transactions to keep both branches when histories diverge. On Unix, bridge data uses private permissions. On Windows, data inherits permissions from its parent folder.

The bridge works locally. If you explicitly resume a session, the client uses its usual authentication, network, and sandbox settings. Review exported text before moving or sharing it, even after recognized credential patterns have been redacted. Use the [release guide](releasing.md) to build a distributable binary.
