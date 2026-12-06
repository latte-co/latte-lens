# Codex Hooks Integration

Latte Lens receives session, turn, tool, permission, and subagent status evidence from Codex through its official command hook interface. The adapter is compiled directly into `latte-lens` under observer `openai/codex-hook` and subject `openai/codex`—no separate daemon or external adapter binary is required.

## Installation

After user confirmation (or `-y` / `LATTE_LENS_YES=1`), the installer runs `latte-lens hooks setup`, which semantically merges the complete Codex command hook set into `$CODEX_HOME/hooks.json` (or `$HOME/.codex/hooks.json` when `CODEX_HOME` is unset). Setup runs only when the Codex configuration directory already exists, preserves unrelated fields and handlers, and never modifies `config.toml`, project-level configs, or hook trust state. See [Code Agent Hook Setup and Restore](./hook-setup.md) for transactional backup, rollback, and restore details.

## Command and Workspace Contract

Each configured event invokes the installed binary with the event name and `--workspace .`:

```text
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event SessionStart --workspace .
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event UserPromptSubmit --workspace .
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event PreToolUse --workspace .
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event PermissionRequest --workspace .
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event PostToolUse --workspace .
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event SubagentStart --workspace .
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event SubagentStop --workspace .
/absolute/path/to/latte-lens hook --observer openai/codex-hook --event Stop --workspace .
```

Codex runs command hooks in the session's working directory (the directory selected by `codex -C <path>`). Passing `--workspace .` binds each hook to that exact canonical directory without hardcoding raw paths in the config:

- A Latte Lens instance started at a parent directory does not receive live events from a Codex session started in a subdirectory.
- Multiple Codex sessions in the same directory appear independently via their own `SessionKey`.
- Multiple Latte Lens receivers watching the same canonical directory each receive live fan-out events.
- When no Latte Lens instance is running, the hook falls back to writing bounded private session metadata so a later Lens launch can still discover the session.

Hook invocations use a 1-second outer timeout. Inside `latte-lens hook`, live IPC and metadata fallback budgets are 5 ms and 2 ms respectively. Every path—success, unknown event, malformed payload, unavailable receiver, or fallback error—exits silently with status `0` and empty stdout/stderr so Codex execution is never disrupted.

## Event Mapping

| Codex Hook | Latte Lens State | Notes |
| --- | --- | --- |
| `SessionStart` | Session Observed, Lifecycle `Open` | Native session start boundary |
| `UserPromptSubmit` | Turn Started, Activity `Working` | Correlates turn via `turn_id` |
| `PreToolUse` | Tool Started, Activity `Working` | Uses `tool_use_id`; does not inspect tool inputs |
| `PermissionRequest` | Permission `Requested`, Activity `WaitingPermission` | Does not expose allow/deny/cancel resolution |
| `PostToolUse` | Tool `Completed`, Activity `Working` | Marks completion for intercepted tools without inferring success/failure from tool results |
| `SubagentStart` / `SubagentStop` | Agent `Observed` / `Released` | Incremental topology; no existing topology snapshot |
| `Stop` | Turn `Completed`, Activity `Idle` (30 s lease) | Ends the turn only; Codex has no `SessionEnd` hook, so `Stop` never terminates the session |

`PreCompact` and `PostCompact` undergo bounded JSON validation and are safely ignored because they do not prove new observable domain facts.

## Privacy and Data Boundary

The adapter selectively reads only bounded identity and state fields (`session_id`, `turn_id`, `tool_use_id`, `agent_id`, `source`, `trigger`, `tool_name`, `hook_event_name`). Raw native IDs are consumed exclusively inside `IdentityKeyer` to produce install-scoped HMAC digests; core state, IPC frames, metadata files, and UI views receive only safe digests.

The following fields are never stored or forwarded into Lens state, IPC, metadata, or logs: `prompt`, `tool_input`, `tool_response`, `last_assistant_message`, `transcript_path`, `agent_transcript_path`, `model`, and raw `cwd`.

## Capability Boundaries

| Domain | Support | Boundary |
| --- | --- | --- |
| Session | Confirmed | Every supported hook carries `session_id` |
| Lifecycle | Partial | `SessionStart` proves `Open`, but Codex has no `SessionEnd` hook or lifecycle snapshot |
| Activity | Partial | Event-driven state points carry a 30-second lease; missed hooks fall back to `Unknown` |
| Turn | Partial | Observed turn hooks carry `turn_id`, but missed or historical turns cannot be reconstructed |
| Permission | Partial | Proves `Requested` only; does not expose user allow/deny/cancel resolution |
| Tool | Partial | Official Codex tool interception is incomplete and `PostToolUse` does not infer tool success/failure |
| Agent Topology | Partial | Incremental `SubagentStart`/`SubagentStop` only; no pre-existing topology snapshot |

`Change`, `Artifact`, `Snapshot`, and replayable streams are currently `Unsupported`. When running inside Herdr alongside `herdr/cli-snapshot`, Codex sessions with matching native IDs merge provably under `openai/codex` and use Herdr's Observational current-state snapshot as fallback when hook activity leases expire (see [Herdr Read-Only Observation Provider](../design/herdr-observation-provider.md)).

## Verification

```sh
# Adapter unit tests, registry contracts, and final-binary exact-workspace hook E2E
make agent-ut
make agent-contract
make agent-e2e-hook

# Optional manual canary against a locally installed Codex binary
make codex-hooks-canary
```

`make codex-hooks-canary` uses an isolated `HOME`/`CODEX_HOME`, a temporary Git workspace, and a loopback mock Responses server. It does not read user Codex settings, send real credentials, or contact the public network. Passing the canary proves only that the installed Codex binary triggers `SessionStart` through the generated hook command—not a full event, version, or cross-platform compatibility matrix.
