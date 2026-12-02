# CLI usage

Run `session-bridge --help` or `session-bridge <command> --help` for arguments and defaults. Most commands accept `--json` for a schema-versioned response and report failures with a nonzero exit. The terminal session picker opens when both input and output are interactive.

| Workflow | Commands |
| --- | --- |
| Discover | `doctor`, `list`, `list --agent codex --archived`, `pick --query "build"` |
| Search and inspect | `search "workspace"`, `search "error message" --full`, `inspect claude:ID`, `index` |
| Preview and convert | `convert claude:ID --to codex --dry-run`, `convert claude:ID --to codex --context all` |
| Handoff | `handoff codex:ID --to claude`, `convert codex:ID --to claude --mode handoff` |
| Resume | `resume codex:ID --print-command`, `resume claude:ID` |
| Archive | `export claude:ID conversation.sbridge`, `import conversation.sbridge`, `import conversation.sbridge --to codex --cwd DIRECTORY --dry-run` |
| Journal | `transfers`, `recover OPERATION_UUID` |
| Checkpoints | `sync link claude:ID --name my-project`, `sync check my-project codex:ID`, `sync status my-project` |
| Profiles | `profile list`, `profile add other claude ABSOLUTE_DIRECTORY`, `--profile other list` |
| WSL | `wsl status`, `wsl identity DISTRO`, `wsl path PATH --distro DISTRO`, `wsl inventory DISTRO` |

An agent prefix disambiguates IDs. You can supply an unambiguous ID prefix. The same agent and ID in several rollout files requires narrower selection or a supported native export. `list` filters top-level sessions by default and accepts `--include-children`.

The current policy starts at the last recognized active compaction. `--context all` includes the retained branch's older events. Preview reports the number of projected messages, bytes, omissions, inactive events, historical observations, redactions, and warnings. Native imports use a new session ID. Codex requires a leading user turn. If a projection starts with an assistant message or compaction summary, pass `--add-opening-marker` to opt into a labeled marker from Session Bridge. The original messages retain their order and roles. The preview and transfer receipt show `codex_opening_marker: true` when a marker is included. Current-version acceptance runs inside the adapter. Preview can identify known blocking projection or configuration issues without touching the client.

A generated handoff is a private JSON file. Review it locally and point your new conversation to the file or paste the portions you intend to share. Verify the workspace separately, especially between operating systems. The file contains historical data and may contain sensitive free text. Attachments, historical approvals, system and developer instructions, and private reasoning are excluded from the projected conversation.

Use `transfers` and `recover` to locate an interrupted operation. Repeating the same conversion parameters with unchanged source data reconciles a pending native receipt against an existing target. A missing or mismatched target leaves the operation pending. `--new-copy` makes an independent transfer. Inspect the target store before requesting a fresh copy after an interrupted write.

## Synchronization and recovery

A link names explicit checkpoints in the bridge database. Use `sync check NAME agent:ID` after a completed turn. If a capture extends the selected projection it advances the link. Divergence stores a checkpoint while retaining the selected history. Inspect both choices and select one with `sync select NAME CHECKPOINT`. Equivalent projected histories do not advance the link. Start a fresh native replica using `sync open NAME --to codex --context all` or make a handoff using `--mode handoff`. Cross-client variations and compaction can make an equivalent history look divergent. Compare its checkpoints before selecting one.

Use `sync backup NAME FILE` to export the selected history and `sync restore NAME FILE` to recover it. `--checkpoint ID` selects a specific backup. Session Bridge never patches live agent history during checkpoint capture. Continuous background synchronization and deletion of native sessions are outside the implemented write paths.

## Roots and shells

`doctor` reports detected store paths. Set `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `CODEX_SQLITE_HOME`, `XDG_DATA_HOME`, or `OPENCODE_DB` for custom agent stores. `--data-dir` or `SESSION_BRIDGE_HOME` overrides the bridge's private data path. The selected directory must be private on Unix. Windows uses the user's local application data directory and inherited ACLs. For native agent executable overrides, set `SESSION_BRIDGE_CLAUDE_EXE`, `SESSION_BRIDGE_CODEX_EXE`, or `SESSION_BRIDGE_OPENCODE_EXE` to an absolute executable path.

Generate a script with `session-bridge completion bash`, `zsh`, `fish`, or `powershell`. Load the generated file in your shell using its standard completion setup.

## Troubleshooting

- If the CLI skips sources, confirm the agent root in `doctor` and close or finish the current turn before reading a transcript that is still changing.
- If a native adapter refuses the version or projection, use an explicit handoff or inspect a smaller context. Use `--add-opening-marker` for an assistant-first Codex projection when you want to keep the opening message in the new native session.
- If the bridge metadata index is damaged, move the bridge's `index.sqlite3` aside while the bridge is idle, then rerun `index`. Archives, sync checkpoints, transfer records, and original agent stores are separate.
- If WSL cannot map a foreign workspace, use an existing workspace in the destination environment and provide it with `--cwd` when importing.
