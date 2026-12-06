# Code Agent Hook Setup and Restore

`latte-lens hooks setup` wires the absolute path of the installed `latte-lens` binary into existing user-level Code Agent configurations. After the installer downloads, verifies, and installs the binary, an interactive terminal prompts whether to run this command. Pass `-y` / `--yes` for unattended POSIX installation; a saved PowerShell installer accepts `-y` / `-Yes`, and piped PowerShell automation accepts `LATTE_LENS_YES=1`.

Setup modifies only Agent configuration directories that already exist—it never creates directories to guess whether an Agent is installed:

| Agent | User-Level Target |
| --- | --- |
| Codex | `$CODEX_HOME/hooks.json` (defaults to `$HOME/.codex/hooks.json`) |
| Claude Code | `$CLAUDE_CONFIG_DIR/settings.json` (defaults to `$HOME/.claude/settings.json`) |
| OpenCode | `$XDG_CONFIG_HOME/opencode/plugins/latte-lens.js` (defaults to `$HOME/.config/opencode/plugins/latte-lens.js`) |
| TraeX | `$HOME/.trae/hooks.json` |

Codex, Claude Code, and TraeX use semantic JSON merging: only command hook entries carrying the corresponding Latte Lens observer ID are replaced, preserving all other fields, events, and handlers. OpenCode uses a dedicated `latte-lens.js` plugin file; if a file with that name already exists and cannot be recognized as a Latte Lens plugin, setup refuses to overwrite it. Repeated runs are idempotent and never append duplicate entries.

Codex command hooks explicitly pass `--workspace .`. Codex executes command hooks in the session's working directory, so `.` resolves to the exact directory selected by `codex -C <path>`; the local compatibility canary verifies that the resulting metadata workspace matches that directory.

## Transactions and Backups

Setup parses and validates every target before writing anything. If any configuration file is malformed, exceeds 1 MiB, is a symlink/reparse point, or is not a regular file, the entire transaction fails before any modification occurs.

When writes are needed, setup creates two byte-for-byte backups of the original files:

- A private temporary directory `TMPDIR/latte-lens-hooks-<transaction-id>` for immediate rollback if commit fails mid-flight.
- A persistent backup under the Latte Lens state root at `hook-backups/<transaction-id>` storing the restore manifest and retaining up to five recent transactions.

Configuration files are replaced atomically via same-directory temporary files. If any commit step fails, already-written files are restored in reverse order while the binary itself remains installed. If a file was modified concurrently by another process before rollback, Latte Lens does not overwrite it and retains the persistent backup for manual recovery.

On success, the command prints the transaction ID and persistent backup directory. To restore the pre-setup state:

```sh
latte-lens hooks restore <transaction-id>
```

Restore executes only when every target file still matches the post-setup digest recorded by that transaction. If the user subsequently edited a config file, whole-file restore is refused to avoid clobbering newer settings.

Setup never modifies project-level `.claude/`, `.opencode/`, or `.trae/` configurations, and never bypasses an Agent's hook trust confirmation. Project-scoped integrations remain explicit per-workspace user configuration.
