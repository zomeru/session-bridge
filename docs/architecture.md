# Architecture and development

The single-package Rust 2024 workspace builds a library and one executable. CLI arguments, terminal rendering, and client launch live in the binary. Library modules expose normalized sessions, readers, projections, platform discovery, transfer adapters, index, checkpoint store, and archives. Rust 1.100.1 is pinned. The normal build and test workflow uses Cargo, bundled SQLite and Zstandard, with the system toolchain needed by Cargo to compile those bundled libraries.

## Data model

Schema 1 contains a source agent, exact native ID, workspace, optional title and version, and ordered events. Events carry source and parent IDs, optional timestamps, and an active flag. Content is typed as message, historical observation, compaction summary, or omission. Imported native event blobs, unknown attachment bodies, and private reasoning do not enter this model. Projected historical observations and summaries use assistant-role JSON with explicit data provenance. The bridge cannot guarantee a model's interpretation of any imported text.

Claude and Codex readers stream bounded JSONL input and verify file metadata before and after reading. OpenCode readers use read-only SQL and recognized tables. Discovery uses bounded metadata inspection. The SQLite bridge index caches file metadata across invocations and indexes titles and paths using FTS5. `search --full` reads full transcripts on demand and keeps their text out of the index.

Bridge-native archives start with `SBRIDGE1` and contain a bounded Zstandard JSON payload with schema version and SHA-256 integrity. Legacy Python ZIP interchange reads the normalized conversation and verifies the manifest and entries. Restore imports no external paths or embedded files. Integrity checks detect modifications and corruption without authenticating the archive sender.

## Boundary and durability

The bridge runs locally and opens no listening port. Native conversion uses the destination's official Codex App Server or OpenCode CLI where exact readback is supported. It invokes the client directly with structured arguments and private staging. Session import requests are restricted to session data. No native SQLite writes go through the bridge. Explicit resume invokes the local agent normally, where its own network, authentication, tool and sandbox settings apply.

Bridge-managed directories and files use restrictive permissions on Unix. On Windows deployment locations inherit their parent ACLs. Exports redact recognized credential patterns. Review any exported conversation before moving or sharing it, especially free text that contains passwords, personal data or internal URLs. Inspect prints normalized transcript text to stdout when requested.

A durable transfer record precedes a native write. Native operations use unique IDs and restart readback. A repeat with matching inputs reconciles a previously pending operation without issuing a second write. Archive and handoff publication stage a private file on the destination filesystem, sync it, then publish without replacing an existing file. Profile and transfer updates replace only bridge-owned metadata. SQLite transactions serialize checkpoints and preserve divergent branches.

## Development

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo doc --locked --workspace --no-deps
cargo build --locked --release
cargo package --locked
```

Tests use disposable native homes and synthetic histories. Isolated native client probes and WSL interop are separate from the ordinary suite. Benchmark comparisons with the upstream implementation use the optional Python harness. [Benchmark methodology](../implementation_plans/rust-rewrite/benchmarks.md) · [Platform checks](compatibility.md) · [Release preparation](releasing.md)

The preserved upstream reference includes its own setup and testing documentation. Its Python files and workflows are excluded from the Rust package and routine Rust CI.
