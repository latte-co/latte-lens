# OpenCode Plugin Integration

Latte Lens receives session, activity, turn, permission, tool, and child-session status from OpenCode via OpenCode's official local plugin API. The plugin is a thin JavaScript bridge to `latte-lens hook`; the adapter, local IPC transport, metadata fallback, and multi-Lens fan-out are all compiled into `latte-lens` with no extra daemon.

## Installation

After user confirmation, the installer runs `latte-lens hooks setup`, installing the bundled plugin at `~/.config/opencode/plugins/latte-lens.js` (or `$XDG_CONFIG_HOME/opencode/plugins/latte-lens.js` when `XDG_CONFIG_HOME` is set). An existing file at that path is upgraded only when it is recognized as a Latte Lens plugin; otherwise setup refuses to overwrite it. See [Code Agent Hook Setup and Restore](./hook-setup.md) for transactional backup, rollback, and restore details.

To enable the integration for a single project only, place the plugin in `.opencode/plugins/` inside that OpenCode workspace:

```sh
mkdir -p .opencode/plugins
cp /path/to/latte-lens/integrations/opencode/latte-lens.js \
  .opencode/plugins/latte-lens.js
```

OpenCode automatically loads JavaScript and TypeScript files from user-level and project-level plugin directories on startup. The `latte-lens` binary must be on the `PATH` inherited by OpenCode, or specified explicitly:

```sh
LATTE_LENS_BIN=/absolute/path/to/latte-lens opencode
```

The plugin has zero npm dependencies and never reads or modifies `opencode.json`. When copying manually, preserve any existing plugins rather than replacing `.opencode/`.

## Workspace Ownership

The plugin invokes `latte-lens hook` using the `directory` provided in OpenCode's plugin initialization context:

```text
latte-lens hook \
  --observer opencode/plugin \
  --event <native-event> \
  --workspace <OpenCode directory>
```

`latte-lens hook` canonicalizes that directory. Only Lens instances launched from the exact same canonical directory receive events:

- A Lens instance at the repository root and an OpenCode session in a subdirectory do not share a workspace.
- Multiple OpenCode sessions in the same directory appear independently via their native `sessionID`.
- Multiple Lens receivers watching the same directory each receive live events.
- When no Lens instance is running, events fall back to writing private metadata so a subsequent Lens launch still discovers the session.

The plugin spawns `latte-lens` with argv arrays (no shell interpolation), discards stdout/stderr, and terminates a stalled hook process after 1 second. Any spawn, parse, or delivery error fails open without affecting OpenCode.

## Event Mapping

| OpenCode Entrypoint | Latte Lens State | Notes |
| --- | --- | --- |
| `session.created` / `session.updated` / `session.deleted` | Session, Lifecycle | `created`/`deleted` are native lifecycle boundaries |
| `session.status` | Activity | `busy`, `retry`, and `idle` are authoritative states |
| User `message.updated` | Turn `Started` | Forwards only session/message IDs |
| `session.status: idle` | Turn `Completed` | Correlated with the active user message ID tracked in plugin memory |
| `session.error` | Turn `Failed` | Fails the turn without marking the entire session failed |
| `permission.asked` / `permission.replied` | `Requested`, `Granted`, `Denied` | `once`/`always` map to `Granted`; `reject` maps to `Denied` |
| `tool.execute.before` / `tool.execute.after` | Tool `Started`, `Completed` | `after` represents successful completion only |
| Tool error `message.part.updated` | Tool `Failed` | Captures tool failure terminals not covered by the direct `after` hook |
| Child session `parentID` | Agent `Observed`, `Released` | Displays child sessions as subagents under their parent session |

`session.idle` is intentionally not forwarded because OpenCode emits it immediately after `session.status: idle` for backwards compatibility. `session.diff` is also not forwarded yet: it represents a current diff snapshot, whereas the hook event reducer only models incremental `Change` counts and would double-count repeated snapshots. Latte Lens's Git Changes view independently inspects the working tree, while OpenCode `Change` remains `Unsupported` pending a dedicated snapshot/provider contract.

## Data Boundary

The plugin forwards only these bounded fields to the adapter:

- `session_id` and optional `parent_session_id`
- `turn_id`
- `tool_call_id` and `tool_name`
- `permission_id` and `reply`
- `status`, `hook_event_name`, and a per-bridge `event_id`

The following raw data never enters hook stdin, IPC, metadata, logs, or TUI state: prompt/message text, session titles, model names, tool arguments/output, permission patterns/metadata, error text, diffs/file paths, or raw directory/worktree paths.

## Capability Declaration

| Domain | Support | Boundary |
| --- | --- | --- |
| Session | Confirmed | Every supported native event carries `sessionID` |
| Lifecycle | Confirmed | `session.created`/`deleted` cover lifecycle boundaries explicitly |
| Activity | Confirmed | `session.status` distinguishes `busy`, `retry`, and `idle` |
| Tool | Confirmed | `before`/`after` and error parts cover start and both terminals |
| Turn | Partial | Completion/failure relies on in-process message correlation; no historical snapshot |
| Permission | Partial | Interactive `asked`/`replied` are visible; automatic rule allow/deny decisions are not |
| Agent Topology | Partial | `parentID` is authoritative, but no pre-existing topology snapshot is available |
| Change, Artifact | Unsupported | Not inferred or accumulated from the current event bridge |

## Verification

```sh
# Adapter unit tests, registry contracts, and final-binary hook E2E
make agent-ut
make agent-contract
make agent-e2e-hook

# Optional real-plugin compatibility canary when OpenCode is installed locally
make opencode-plugin-canary
```

The canary uses a temporary `HOME`, temporary plugin directory, loopback OpenCode server, and an empty `session.create` request. It never reads user OpenCode settings, sends provider keys, prompts a model, or contacts the public network.
