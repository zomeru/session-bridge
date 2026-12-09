# Check your platform and clients

Use this page to see which transfers have been tested and check which store an installed client is using.

| Workflow | What passed |
| --- | --- |
| Claude Code reads | Fixtures for discovery, titles, compaction, and conversation branches |
| Codex reads | Plain and Zstandard-compressed rollouts in fixtures. Duplicate rollout IDs require a narrower profile or a native export. |
| Codex native import | WSL CLI versions 0.171.0 and 0.174.0 imported and read back disposable sessions. The packaged Windows App Server 0.173.0-alpha.4.1 passed its own import and cold resume probe. |
| OpenCode native import | WSL CLI 2.2.6 imported and read back a disposable session. |
| Codex or OpenCode to Claude | WSL CLI tests preserved the exported messages in a handoff file. Claude native import is unavailable. |
| Windows Desktop with WSL2 | The CLI and store inventory passed. Desktop thread visibility and restart still need testing. |
| Apple Silicon Desktop | The checklist is ready for a Mac. Desktop results are pending. |

## Check Windows and WSL stores

If you use both environments, install the Windows binary in Windows and the Linux binary in your WSL distribution. Run these in Windows PowerShell. Replace `Ubuntu` with the distro name shown by `wsl status`.

```powershell
session-bridge doctor
session-bridge wsl status
session-bridge wsl identity Ubuntu
session-bridge wsl inventory Ubuntu --doctor
session-bridge wsl inventory Ubuntu
```

Use `--companion /absolute/linux/path/session-bridge` if the Windows binary can't find the Linux one. The Linux command runs as the selected distro's usual user.

To move an archive between stores, run `export` in the source runtime and `import` in the target. Pick a private directory you can reach from both. Run `wsl path` with `--distro` to translate a Windows path, or add `--to-windows` for a Linux path. Set `--cwd` to a workspace that exists on the import side.

Check Windows and WSL stores separately for Codex Desktop. The terminal setting alone leaves the session store ambiguous. In Claude Desktop, use the **Code** tab to create your test session. [Codex on Windows](https://learn.chatgpt.com/docs/windows/windows-app#share-config-auth-and-sessions-with-wsl) · [Claude Desktop](https://code.claude.com/docs/en/desktop)

## Check Desktop with disposable sessions

1. Make a disposable Git workspace. Save its initial `git status --porcelain --ignored --untracked-files=all` and file hashes.
2. Start a Code-tab session in Claude Desktop and a Codex Desktop session. On Windows, select the WSL agent environment for the Codex test. Use a unique marker in each conversation so you can identify it later.
3. Record the app version, session ID, and workspace. In Codex, use **Copy conversation path** and **Copy working directory** to identify the owning store.
4. Run `convert --dry-run` from the source runtime. Check the destination and import into a new session. For Claude, use `handoff` and open a new Code-tab session to read the file.
5. For a native import, find the target ID in Desktop history and check that it opens in the expected project. Ask the model to repeat the marker. Restart the app, reopen that ID, continue the conversation, and check that the earlier messages remain visible.
6. Recheck the source and workspace hashes. Record which steps passed, then try the other direction with a fresh disposable session.

## Check Apple Silicon

Install the `aarch64-apple-darwin` binary. If you're testing from a checkout, run the [regular and live tests](architecture.md) first. Use the Desktop checklist above with both apps running on macOS. Compare their session locations with the matching command-line clients.

To test opening an existing local Claude session in Desktop, use a disposable ID with `claude --desktop --resume your_session_id` on a supported setup. Record that result separately from the handoff. [Claude Desktop resumption](https://code.claude.com/docs/en/desktop#move-a-cli-session-to-desktop)
