# Session Bridge

Use `session-bridge` when you need to pick up a coding conversation in another tool. It reads local Claude Code, Codex, and OpenCode sessions. You can search them, save an archive, or move the conversation to another client.

## Install from the checkout

Run this in the repo with Rust and a C compiler installed. Use the [release binaries](docs/releasing.md) if you want to install without a build toolchain.

```sh
cargo install --path . --locked
session-bridge doctor
session-bridge list --agent claude
```

## Move a session

Copy a Claude ID from `list` and replace `your_session_id` below. This creates an entry in your Codex session history.

```sh
session-bridge convert claude:your_session_id --to codex
```

Use the `target_id` from the receipt with `session-bridge resume codex:your_target_id`. The transfer includes the full retained branch. Add `--resume` to open the new session immediately, or `--dry-run` to preview the messages and omissions.

For Codex to Claude, use `session-bridge handoff codex:your_session_id --to claude`. Review the file at the `handoff` path, then open a new Claude session in your project and ask it to read the file as context.

Codex and OpenCode have native import paths for supported versions. Claude uses handoff. Check the [compatibility guide](docs/compatibility.md) if you use either Desktop app or keep your projects in WSL.

## More commands

- [Search, export, restore, and manage checkpoints](docs/usage.md)
- [Run the tests and work on the Rust code](docs/architecture.md)
- [Install a binary or package a release](docs/releasing.md)
