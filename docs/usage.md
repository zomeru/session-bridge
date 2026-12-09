# Work with local sessions

Use the agent prefix you see in `list`, such as `claude:` or `codex:`. A short ID works when it matches one session. If an ID appears in multiple rollouts, use a narrower profile or export it through the source client.

## Find the right conversation

Use `doctor` to check which stores Session Bridge sees. Run `list` to browse them or `search` when you remember a project or a phrase.

```sh
session-bridge doctor
session-bridge list --agent codex --archived
session-bridge search "build error" --full
session-bridge inspect claude:your_session_id
```

Search starts with titles and paths. Add `--full` to search the transcript. Run `index` to refresh the local metadata cache. Use `pick --query "build"` for an interactive list, or add `--include-children` to `list` to include child sessions.

## Preview, import, and resume

Start with a dry run. Check the workspace, message count, omissions, and warnings before creating a new session.

```sh
session-bridge convert claude:your_session_id --to codex --dry-run
session-bridge resume codex:your_target_id --print-command
```

Transfers include the full retained branch by default, including messages before compaction. Use `--context current` to start at the latest recognized compaction summary. If the history starts with an assistant message, Session Bridge adds a labeled opening turn for Codex and keeps the original messages in order. The preview and receipt report this as `codex_opening_marker: true`.

Remove `--dry-run` to create a session in the target client. Codex and OpenCode imports carry over the source title when available. Use the `target_id` with `resume`, or add `--resume` to `convert` to open the session immediately. The printed resume command includes the workspace and store environment so you can launch it in the same profile.

For Codex, both preview and conversion first test the installed client with synthetic history in a disposable profile. The test checks import and readback without writing to your Codex history.

## Hand off or archive a session

`handoff` exports a private context file. Open a new session in the destination client and ask the agent to read the file. For a Claude destination, this is the supported workflow. Review the file first because it can contain project details and sensitive text.

```sh
session-bridge handoff codex:your_session_id --to claude
session-bridge export claude:your_session_id conversation.sbridge
session-bridge import conversation.sbridge
```

Use the `handoff` path from the receipt. The file carries the projected conversation and its source title under `projection.title`. The projection excludes attachment bodies, old approvals, private reasoning, and system or developer instructions. To transfer from an archive, pass `--to` to `import`. Add `--dry-run` to preview or `--cwd` to pick a workspace in the target environment.

## Keep checkpoints and recover transfers

Use a named link when you want to save progress from more than one session. Run `sync check` after a completed turn. A matching history keeps the current checkpoint, an extension advances it, and a diverging history creates another branch. Use `sync status` to see both and `sync select` to choose one.

```sh
session-bridge sync link claude:your_session_id --name my-project
session-bridge sync check my-project codex:your_target_id
session-bridge sync status my-project
session-bridge sync select my-project your_checkpoint_id
session-bridge sync backup my-project checkpoint.sbridge
session-bridge sync restore restored checkpoint.sbridge
session-bridge sync open restored --to claude --mode handoff
```

Use `--checkpoint` with `sync backup` to save a specific branch. Session Bridge writes checkpoints to its own database and leaves the live sessions alone. This workflow runs when you call it.

If a transfer stops partway through, run `transfers` and then `recover your_operation_id` to check its receipt. Rerun the same command with the same source to reconcile a pending receipt. If the target is missing or differs, the receipt stays pending. If you deleted a previously imported session, check the target store and rerun the import with `--new-copy` to create a replacement.

## Choose a store or shell

Use `profile add work claude /path/to/claude-home` to register a custom store. Run `profile list` to see your profiles, then use `--profile work list` to browse it.

You can also set `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `CODEX_SQLITE_HOME`, `XDG_DATA_HOME`, or `OPENCODE_DB`. Use `--data-dir` or `SESSION_BRIDGE_HOME` to move the bridge's data. Keep that directory private on Unix. On Windows, it inherits permissions from its parent.

Set `SESSION_BRIDGE_CLAUDE_EXE`, `SESSION_BRIDGE_CODEX_EXE`, or `SESSION_BRIDGE_OPENCODE_EXE` to an absolute executable path when the agent is outside your `PATH`. Run `completion bash`, `completion zsh`, `completion fish`, or `completion powershell` to generate a shell completion script.

Run `session-bridge --help` for the full list of commands. Use `--json` for script output. Failed operations return a nonzero exit code.

## Fix a failed command

- If a session is missing, check `doctor`. If a transcript is changing, wait for the agent to finish its turn and retry.
- If the client fails the native import check, use a handoff to carry context into a new session.
- If search reports a damaged index, close Session Bridge, move its `index.sqlite3` aside, and run `index` again. Checkpoints, receipts, and original sessions live separately.
- If the target can't use the source workspace path, set `--cwd` to a folder that exists in the target runtime.
