# Platform and client compatibility

| Workflow | Status |
| --- | --- |
| Claude Code JSONL discovery and projection | Local fixture tests. Parent lineage is used for captured transcripts. |
| Codex rollout JSONL and Zstandard | Local fixture tests. Ambiguous multi-segment IDs are refused. |
| Codex native CLI import | WSL Codex 0.171.0 synthetic import, cold readback, exact resume and loopback model-context probe. Native Windows packaged app-server protocol probed separately. |
| OpenCode native CLI import | WSL OpenCode v2.2.6 isolated import, exact cold list and export, resume to a mock model, and continuation re-export. |
| Claude native import | No supported foreign-history import route verified. Use the explicit handoff. |
| Windows Codex Desktop with Ubuntu WSL2 | Native Windows and WSL Codex candidates exist. Actual desktop thread ownership, history and restart acceptance remain open. |
| Claude Desktop under Ubuntu WSL2 | Linux desktop installation identified. Disposable Code-tab conversion and restart acceptance remain open. |
| macOS Apple Silicon desktop | Setup and verification procedure prepared. No results from a Mac host. |
| Other release platforms | Native builds and installation checks are configured in CI. See the migration ledger for executed checks. |

The Windows protocol probe used the packaged Codex App Server 0.173.0-alpha.4.1 in a disposable Windows profile. The WSL2 probe used Codex CLI 0.171.0.

## Windows 11 and WSL2

Install the Windows x86_64 binary in PowerShell and install the Linux x86_64 binary in Ubuntu. The [release guide](releasing.md) documents checksummed packages and local installation. To build inside either environment, use `cargo install --path . --locked` with the pinned toolchain.

Run these commands in Windows PowerShell. Substitute the name reported by `wsl status` for `Ubuntu` if needed.

```powershell
session-bridge doctor
session-bridge wsl status
session-bridge wsl identity Ubuntu
session-bridge wsl inventory Ubuntu --doctor
session-bridge wsl inventory Ubuntu
```

The companion protocol supports inventory and diagnostics through `wsl.exe` with JSON over stdio. If your installation is outside the detected path, use `--companion /absolute/linux/path/session-bridge`. The caller identifies the distribution and the command runs with its normal WSL user.

To move a transcript between stores, run `export` alongside the source and `import` alongside the destination. Put the archive in an existing private directory accessible to both systems. Resolve the shared directory and workspace with `wsl path PATH --distro DISTRO` or `wsl path PATH --to-windows --distro DISTRO`. Use `--cwd` with a path from the runtime executing the native import. Review archived data before moving it to a Windows filesystem with different file permissions.

The desktop app running on Windows may use the Windows store while some WSL configurations or CLI invocations use a Linux store. Both need to be inspected separately. The integrated terminal setting alone does not identify the app-server or session store. Use the Code tab for Claude coding sessions. Ordinary chat and cloud transcripts are outside these local file adapters. [Codex Windows configuration](https://learn.chatgpt.com/docs/windows/windows-app#share-config-auth-and-sessions-with-wsl) · [Claude Desktop](https://code.claude.com/docs/en/desktop)

### Disposable Windows and WSL checklist

1. Start a disposable Git workspace under the Ubuntu user home. Record `git status --porcelain --ignored --untracked-files=all` and file hashes. Use only synthetic markers and test accounts or disposable profiles where available.
2. Create one small coding thread in the Claude Code tab and one in Codex Desktop with the WSL agent environment selected. Use unique harmless marker strings in user and assistant history. Record each app version, workspace, thread ID, and OS runtime.
3. In Codex Desktop use **Copy conversation path** and **Copy working directory**. Compare the Windows and WSL inventories before and after each creation. If an app-specific store is involved, record the supported reader or API that exposes its exact thread. A session entry under Windows and a Linux-looking path are independent facts.
4. Run `convert --dry-run` from the detected source environment. Import only a fresh session into the target's verified runtime, with the expected target workspace. Confirm the requested output type and retain the receipt.
5. In the target Desktop history verify persistence, visibility, exact ID, project association, and presence of the synthetic history. Resume that exact ID, check the model can recover the markers, restart the app, then continue and re-open the same conversation. Confirm the original source and disposable Git workspace are unchanged.
6. Repeat in the opposite direction. If a client only supports handoff, record that outcome and exercise handoff in a new Code session. Keep desktop-native status open for any missing gate.

## macOS Apple Silicon

Use the `aarch64-apple-darwin` archive and the shell installer. Expect `uname -m` to return `arm64`. Run this in a working copy on the Mac if Rust is installed.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo build --locked --release
./target/release/session-bridge doctor
SESSION_BRIDGE_TEST_CODEX="$(command -v codex)" cargo test --locked codex_native_import_persists -- --ignored
SESSION_BRIDGE_TEST_OPENCODE="$(command -v opencode)" cargo test --locked opencode_native_import_and_cold_export -- --ignored
```

Use the installed client tests only when the version matches the adapter's verified version. They use scratch stores. Follow the six disposable steps above with both apps running natively on macOS. In step 3 compare the CLI and Desktop history entries within the same Mac user, including any app-specific project directory. Claude documents moving a supported local CLI session to the Desktop app via `claude --desktop --resume ID` on supported platforms. Bring over a disposable native CLI session to test that route separately from foreign import. [Claude Desktop resumption](https://code.claude.com/docs/en/desktop#move-a-cli-session-to-desktop)

Record results for persistence, history visibility, exact resume, model-visible context, cwd and project, source immutability, restart, and history after continuation. These are Desktop acceptance checks in addition to building and fixture testing.
