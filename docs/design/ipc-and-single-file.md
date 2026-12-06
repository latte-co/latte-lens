# IPC, Instance Discovery, and Single-File Opening

Status: Implemented (`src/ipc.rs`, `src/main.rs`, `tests/cli_e2e.rs`). Wire types and inbox structures compile cross-platform; Unix-domain socket transport (`latte-lens ps` and `latte-lens --attach`) is Unix-only (`cfg(unix)`).

Latte Lens supports opening a single file directly, listing running user instances (`latte-lens ps`), and routing paths into an already-running viewer (`latte-lens --attach`).

## 1. Single-File Opening

Passing a regular file to `latte-lens <file>` opens a single-file view rather than a full repository tree:

- The workspace root becomes the file's containing directory (canonicalized).
- The active `Files` tab shows only that file entry, loads its preview immediately, and focuses the Content pane.
- Edit mode (`i`), Markdown rendering (`m`), folding, and Send to Agent (`Ctrl+E`) work identically to repository mode.

When an out-of-workspace file (for example `~/.bashrc`) is delivered to an existing instance via `--attach`, the receiving instance opens it in a dedicated **detached preview tab**: that tab displays only the single file, routes preview reads through the same bounded content-safety path used for dependency sources, and never adds the file to the workspace tree or Git views. Out-of-workspace directories and missing paths are rejected (with similar-filename typo suggestions for missing paths).

## 2. Per-User Socket Runtime Directory (Unix)

Each running Unix instance binds a Unix-domain socket named `<pid>-<salt>.sock` inside a private, current-user-only directory:

1. `$LATTE_LENS_RUNTIME_DIR/instances` (must be absolute and free of `..` components), otherwise
2. `$XDG_RUNTIME_DIR/latte-lens/instances` when `XDG_RUNTIME_DIR` is non-empty, otherwise
3. `$TMPDIR/latte-lens-<uid>/instances`.

The directory is created with owner-only permissions (`0700`) and verified before binding; if owner-only permissions cannot be guaranteed, serving is refused so other local users cannot send commands to the instance.

## 3. Wire Protocol v1

`PROTOCOL_VERSION = 1`. Every request uses a single short-lived Unix-domain socket connection carrying one newline-terminated JSON `Request` and at most one `Response` terminated by connection close:

```json
// Info handshake (powers discovery and `latte-lens ps`)
{ "proto": 1, "cmd": "info" }
// Reply:
{
  "proto": 1,
  "result": "info",
  "info": {
    "proto": 1,
    "pid": 12345,
    "root": "/path/to/workspace",
    "version": "0.3.0",
    "started_at_ms": 1760000000000
  }
}

// Forwarded open request (powers `latte-lens --attach`)
{ "proto": 1, "cmd": "open", "paths": ["/abs/path/to/file"], "focus": "active" }
// Reply:
{ "proto": 1, "result": "opened", "opened": ["/abs/path/to/file"] }
// Or error:
{ "proto": 1, "result": "error", "message": "..." }
```

`focus` is either `"active"` (default: reveal in the active `Files` tab) or `"new-tab"` (`--new-tab`: open in a fresh `Files` tab; out-of-workspace files always open in a new detached tab).

### Bounds and Safety

| Constant | Value | Purpose |
| --- | --- | --- |
| `MAX_REQUEST_BYTES` | `64 KiB` | Upper bound on one serialized request or reply |
| `MAX_ACTIVE_CONNECTIONS` | `4` | Maximum concurrent client connections served by an instance |
| `MAX_DISCOVERED_INSTANCES` | `64` | Maximum `*.sock` entries probed per discovery pass (sorted order) |
| `DISCOVERY_TIMEOUT` | `500 ms` | Per-socket deadline during discovery fan-out |
| `IO_TIMEOUT` | `2 s` | Per-I/O deadline for request/reply exchange |
| `OPEN_REPLY_TIMEOUT` | `5 s` | Maximum wait for the TUI main loop to drain its inbox and reply |
| `ACCEPT_POLL_INTERVAL` | `50 ms` | Non-blocking accept loop cadence |

- **Liveness by handshake**: Discovery probes every `*.sock` file with `cmd: "info"`. Stale sockets from crashed instances, foreign sockets, mismatched protocol versions, and hung listeners fail the handshake and are skipped.
- **Version mismatch fail-loud**: Requests or replies whose `proto` differs from `PROTOCOL_VERSION` are rejected rather than silently misinterpreted.
- **Bounded drain**: Oversized requests are drained up to `MAX_DRAIN_BYTES` (`64 KiB`) before returning an error reply so peers can read the error cleanly.

## 4. Instance Routing (`--attach` and `ps`)

### `latte-lens ps [--json]`

Discovers all live instances for the current user and prints either a human-readable table (`PID`, `UPTIME`, `VERSION`, `ROOT`) or a JSON array of `PsEntry` records (`InstanceInfo` fields flattened alongside `"socket"`) (`--json`).

### `latte-lens --attach [--target <pid|root>] [--new-tab] <path>`

1. Canonicalizes and validates `<path>` first (reporting typo suggestions on missing paths).
2. Discovers live instances in `runtime_dir()`. If none are running, falls back to launching a fresh TUI viewer for `<path>`.
3. Selects the target instance (`select_instance`):
   - **Explicit `--target`**: A numeric value matches exact PID; a path value matches the deepest covering workspace root (ties pick the newest instance at equal depth).
   - **Automatic covering root**: Finds every instance whose workspace root contains `<path>` and chooses the deepest covering root.
   - **No covering instance**: If exactly one instance is running, delivers to it automatically (files outside its workspace open as a detached single-file tab). If multiple instances are running, an interactive terminal displays a numbered picker; a non-interactive shell lists the running instances and suggests `--target <pid>`.
4. Sends `RequestBody::Open` and prints `opened <path> in instance <pid>` on success.

## 5. Platform Status

Stable Rust on Windows does not expose `AF_UNIX` in `std::os::unix::net`. On Windows, the TUI runs normally without binding a socket, and `latte-lens ps` / `latte-lens --attach` fail explicitly with a clear platform-unavailable message instead of silently succeeding or degrading unexpectedly.
