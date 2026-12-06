# TraeX Hooks Integration

Latte Lens receives session, turn, tool, permission, and subagent status from TraeX via TraeX command hooks. The adapter is compiled into `latte-lens` under observer `bytedance/traex-hook` and subject `bytedance/traex`. Even though parts of the hook payload resemble Codex, TraeX maintains a completely separate identity namespace, authority, and capability declaration.

## Installation

TraeX supports user-level configuration at `$HOME/.trae/hooks.json`. After user confirmation, the installer runs `latte-lens hooks setup` to semantically merge the full hook set into that file while preserving existing fields and handlers. Setup only wires TraeX when `$HOME/.trae` already exists; it never creates the directory to guess whether TraeX is installed. See [Code Agent Hook Setup and Restore](./hook-setup.md) for transactional backup, rollback, and restore details.

To scope configuration to a single workspace, install the project-level config instead:

```sh
mkdir -p .trae
cp /path/to/latte-lens/integrations/traex/hooks.json .trae/hooks.json
```

If `.trae/hooks.json` already exists, merge the per-event handlers from `integrations/traex/hooks.json` into the existing `hooks` object rather than overwriting unrelated hooks. Ensure `latte-lens` is on the `PATH` inherited by TraeX, or replace the leading `latte-lens` in each `command` with the absolute binary path.

TraeX enforces hook-source trust checks. On first enablement, review the config and confirm when prompted by TraeX rather than disabling trust verification. Latte Lens never stores or bypasses hook trust state.

## Command and Workspace Contract

Each event handler runs:

```text
latte-lens hook \
  --observer bytedance/traex-hook \
  --event <Event> \
  --workspace .
```

TraeX executes command hooks in the session's workspace directory, so `.` represents the exact directory selected when TraeX started. `latte-lens hook` canonicalizes that path, and only Lens instances started from the same canonical directory receive events:

- A Lens instance at the repository root and a TraeX session in a subdirectory do not share a workspace.
- Multiple TraeX sessions in the same directory appear independently via their own `session_id`.
- Multiple Lens receivers watching the same directory each receive live events.
- When no Lens instance is running, the hook falls back to writing private metadata so a subsequent Lens launch can still discover the session.

Hook configs use a 1-second outer timeout. Internally, Latte Lens enforces 5 ms live IPC and 2 ms metadata budgets; success, unknown events, malformed payloads, unavailable receivers, and fallback failures all fail open silently with empty stdout/stderr so TraeX execution is unaffected.

## Event Mapping

| TraeX Hook | Latte Lens State | Notes |
| --- | --- | --- |
| `SessionStart` | Session Observed, Lifecycle `Open` | Native session start boundary |
| `UserPromptSubmit` | Turn `Started`, Activity `Working` | Correlates turn via `turn_id` |
| `PreToolUse` | Tool `Started`, Activity `Working` | Uses `tool_use_id`; does not inspect tool inputs |
| `PermissionRequest` | Permission `Requested`, Activity `WaitingPermission` | Does not expose final user allow/deny decision |
| `PostToolUse` | Tool `Completed`, Activity `Working` | Native successful completion boundary |
| `PostToolUseFailure` | Tool `Failed`, Activity `Working` | Native failed completion boundary |
| `SubagentStart` / `SubagentStop` | Agent `Observed` / `Released` | Incremental topology; no existing topology snapshot |
| `Stop` | Turn `Completed`, Activity `Idle` | Ends the current turn only; does not end the session |
| `SessionEnd` | Lifecycle `Ended`, Activity cleared | Native session end boundary |

`Notification`, `PreCompact`, and `PostCompact` pass bounded JSON validation and are ignored because they do not prove new observable domain facts.

## Data Boundary

The adapter selectively reads only bounded `session_id`, `turn_id`, `tool_use_id`, `agent_id`, `agent_type`, `source`, `trigger`, `tool_name`, and `hook_event_name` fields. Native IDs are used solely inside `IdentityKeyer` for install-scoped HMAC keying; core state, IPC, metadata, and UI views receive only digests.

The following fields never enter Lens state or persistence: prompts, tool inputs/outputs, error bodies, last assistant messages, transcript paths, thread names, model names, permission modes, and raw `cwd`.

## Capability Boundaries

| Domain | Support | Boundary |
| --- | --- | --- |
| Session | Confirmed | Every supported hook carries `session_id` |
| Lifecycle | Confirmed | `SessionStart`/`SessionEnd` cover lifecycle boundaries |
| Activity | Partial | Event states carry a 30-second lease; no current-state snapshot |
| Turn | Partial | Turn-scoped hooks carry `turn_id`; missed/historical turns cannot be restored |
| Permission | Partial | Proves `Requested` only; does not expose allow/deny/cancel resolution |
| Tool | Confirmed | `PreToolUse`, `PostToolUse`, and `PostToolUseFailure` cover start and both terminals |
| Agent Topology | Partial | Incremental start/stop only; no pre-existing topology snapshot |

`Change`, `Artifact`, `Snapshot`, and replayable streams are `Unsupported`. The TraeX hook interface is tracked as `PrivateExperimental`; re-run the local compatibility canary after upgrading TraeX.

## Verification

```sh
# Adapter unit tests, registry contracts, and final-binary exact-workspace hook E2E
make agent-ut
make agent-contract
make agent-e2e-hook

# Optional manual SessionStart canary against a matching local TraeX binary
make traex-hooks-canary TRAEX_BIN=/absolute/path/to/traex
```

The canary uses an isolated `HOME`, TraeX config, Lens state/runtime roots, and a temporary Git workspace; model traffic hits a loopback failure server only, without reading user config, carrying provider keys, or reaching the public network. It proves only that the selected TraeX binary triggers `SessionStart` from isolated config—not a full event, version, or platform matrix.

`TRAEX_BIN` selects only the TraeX executable under test; Latte Lens does not probe, adapt, or claim compatibility with other products. The authoritative upstream event contract is maintained in the internal TraeX Hooks Manual.
