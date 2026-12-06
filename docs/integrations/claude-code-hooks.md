# Claude Code Hooks Integration

Latte Lens receives session, turn, tool, permission, and subagent status evidence from Claude Code via its official command hooks. The adapter is compiled into `latte-lens` (`anthropic/claude-code-hook`); there is no separate daemon or standalone adapter executable.

## 1. Prerequisites

- Install `latte-lens` with the built-in `anthropic/claude-code-hook` adapter.
- Know the absolute path to the `latte-lens` binary.
- Start Latte Lens and Claude Code from the same canonical project directory.

After user confirmation, the installer runs `latte-lens hooks setup` to semantically merge the full hook set into `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json` when `CLAUDE_CONFIG_DIR` is set). Existing settings and unrelated hooks are preserved; setup never clobbers the entire file. See [Code Agent Hook Setup and Restore](./hook-setup.md) for transactional backups, rollback, and restore behavior. Project-level `.claude/settings.json` or `.claude/settings.local.json` files remain explicit user configuration; whichever layer you choose defines the hook scope.

## 2. Command Contract

Every hook invokes the same binary and selects the event via `--event`:

```text
/absolute/path/to/latte-lens hook \
  --observer anthropic/claude-code-hook \
  --event <Event> \
  --workspace "${CLAUDE_PROJECT_DIR}"
```

With exec-form `args`, Claude Code substitutes `${CLAUDE_PROJECT_DIR}` as a single argument without shell word-splitting on spaces or special characters. Because `${CLAUDE_PROJECT_DIR}` names the project root, hooks continue to target the original workspace even if Claude runs `cd` during a session.

Hooks always fail open silently: success, unknown events, malformed payloads, unavailable receivers, and metadata fallback failures all exit `0` with empty stdout and stderr. Use a 1-second outer timeout; Latte Lens enforces internal 5 ms live IPC and 2 ms metadata budgets.

## 3. Settings Example

Replace every `/absolute/path/to/latte-lens` with the actual absolute binary path. The example below covers the complete event set declared by the adapter; omitting `matcher` matches all valid values for that event.

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "SessionStart", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "UserPromptSubmit": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "UserPromptSubmit", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "PreToolUse": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "PreToolUse", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "PermissionRequest": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "PermissionRequest", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "PermissionDenied": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "PermissionDenied", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "PostToolUse", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "PostToolUseFailure": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "PostToolUseFailure", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "SubagentStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "SubagentStart", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "SubagentStop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "SubagentStop", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "Stop", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "StopFailure": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "StopFailure", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ],
    "SessionEnd": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/absolute/path/to/latte-lens",
            "args": ["hook", "--observer", "anthropic/claude-code-hook", "--event", "SessionEnd", "--workspace", "${CLAUDE_PROJECT_DIR}"],
            "timeout": 1
          }
        ]
      }
    ]
  }
}
```

If an event already defines other hooks, merge the new handler or matcher group into the existing array instead of replacing it.

## 4. Workspace and Multi-Instance Semantics

- Live delivery matches only when Latte Lens's workspace root and `${CLAUDE_PROJECT_DIR}` canonicalize to the exact same directory.
- A parent-directory Lens instance does not receive events from a Claude Code session launched in a subdirectory project.
- Multiple Claude sessions in the same workspace appear independently via their own `SessionKey`.
- Multiple Lens receivers watching the same workspace all receive each live event.
- When no Lens instance is running, only exact-workspace metadata summaries are persisted; raw `cwd`, prompts, tool payloads, transcripts, and native IDs are never written to disk.

## 5. Verification

Repository verification commands:

```bash
make agent-e2e-hook
make claude-hooks-canary
```

`make agent-e2e-hook` runs the final `latte-lens` binary with isolated directories and real local transport to verify offline, live, exact-workspace, and privacy contracts. `make claude-hooks-canary` runs only when Claude Code is installed locally; it uses temporary settings, an isolated `HOME`, a dummy API key, and a loopback failure backend to verify that the real CLI triggers `SessionStart` without invoking a model or reading/modifying user Claude settings.

Full engineering handoff still requires `make ci`, `make coverage`, and (when packaging changes) `make package-smoke`.

## 6. Capability Boundaries

- `Session`, `Lifecycle`, and `Tool` are `Confirmed`.
- `Activity`, `Turn`, `Permission`, and `AgentTopology` are `Partial`.
- `Change`, `Artifact`, `Snapshot`, and replayable streams are `Unsupported`.
- The compatibility canary validates `SessionStart` on the locally installed Claude Code version only; it does not certify every event, version, or platform.
