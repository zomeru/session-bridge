# @zomeru/session-bridge

Session Bridge is a local Rust CLI for finding Claude Code, Codex, and OpenCode conversations, exporting portable archives, and moving selected history to another coding agent. The Cargo package is `zomeru-session-bridge`, the library is `zomeru_session_bridge`, and the executable is `session-bridge`.

```sh
cargo install --path . --locked
session-bridge doctor
session-bridge list
session-bridge search "project name"
session-bridge inspect claude:SESSION_ID
session-bridge convert claude:SESSION_ID --to codex --dry-run
session-bridge handoff codex:SESSION_ID --to claude
```

`convert` can create a fresh CLI session through Codex App Server or the OpenCode CLI after adapter checks. `handoff` saves private history for you to review and supply to the destination client. Claude native history import and desktop resumption have separate compatibility limits. See the [compatibility guide](docs/compatibility.md).

Install from a native artifact with the [shell or PowerShell installer](docs/releasing.md). Apple Silicon is the supported macOS architecture. A native release executable runs without Rust, Python, or Node.js.

- [CLI and workflows](docs/usage.md)
- [Windows and WSL2, plus Apple Silicon verification](docs/compatibility.md)
- [Architecture, session format, and development](docs/architecture.md)
- [Release process](docs/releasing.md)
- [Migration, upstream parity, and requirements](implementation_plans/rust-rewrite/README.md)

The original Python project is preserved in [session-bridge-py](session-bridge-py) at [upstream revision 00f802f](https://github.com/pma1999/session-bridge/tree/00f802f52a3a2a91cdbd76a949a859ae7dc76070). Session Bridge is distributed under the [MIT License](LICENSE), including Pablo Miguel Argudo’s upstream copyright notice.
