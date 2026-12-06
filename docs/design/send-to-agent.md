# Send Selection to Agent Design

Status: Implemented. This document specifies the user interaction, outbound
channel abstraction, state machine, safety boundaries, and test coverage for
staging a Latte Lens content selection into the composer input of a running
Code Agent session.

## 1. Background and Goals

Latte Lens is a read-only repository viewer built for multi-agent terminals. A
single terminal workspace (such as Herdr) commonly runs several interactive
Code Agent sessions in parallel (Claude Code, Codex, OpenCode, TraeX, and
others). While inspecting code or diffs in Lens, users frequently want to drop
a snippet directly into an agent's input box, add follow-up context, and submit
it manually.

This feature provides:

- Opening an agent session picker from a content selection via **keyboard** or
  a **mouse modifier gesture**;
- Typing an optional single-line annotation directly in the picker and toggling
  between **Anchored** and **Plain** payload templates;
- Delivering the assembled message (anchor + `▎` annotation + fenced selection)
  to the target session composer with bracketed-paste semantics—**never
  appending Enter and never auto-submitting**;
- Delegating session discovery and text injection to the terminal workspace
  manager so Lens never couples to any individual agent's private protocol.

Non-goals:

- Never submitting on the user's behalf (never invoking "paste and press Enter"
  commands such as `agent prompt`);
- Single-line annotations only (multi-line/multi-hunk review notes are left to
  future work);
- Excluding edit-mode (`EditSession`) selections (raw unsanitized edit-buffer
  bytes require a separate terminal-injection review);
- Listing ordinary shell panes not recognized as agent sessions;
- Implementing workspace-manager backends beyond Herdr (the channel trait keeps
  other terminals addable);
- Right-click, middle-click, or `Ctrl+click` triggers (all empirically reserved
  by terminal emulators such as iTerm2).

## 2. Empirical Terminal Constraints (iTerm2 + Herdr, 2026-09)

Measured with an SGR 1006 mouse probe:

1. Mouse-down with `Ctrl` held (`Ctrl+click`) opens iTerm2's native context
   menu; the event never reaches the PTY.
2. Pressing `Ctrl` mid-drag reliably sets the ctrl bit on **motion events**
   (`cb = 32 + 16 = 48`).
3. Releasing the mouse while `Ctrl` is still held causes iTerm2 to swallow the
   mouse-up event (no release reaches the PTY).
4. Unmodified mouse-up always arrives reliably.
5. Keyboard `Ctrl+E` arrives reliably as `CSI 101;5u` under the kitty
   keyboard protocol (`DISAMBIGUATE_ESCAPE_CODES`, already enabled by Lens).
6. `Cmd` (`SUPER`) + letter is reserved by default iTerm2 menu bindings and
   never reaches the PTY.
7. SGR 1006 mouse encoding has no `super` modifier bit; mouse gestures can only
   observe `Ctrl`.

Design conclusions:

- The canonical keyboard entry uses `Ctrl` uniformly across all three platforms
  (matching the rest of the repository).
- The mouse gesture **must not** depend on a modified mouse-up; instead it uses
  sticky arming triggered on the rising edge of `Ctrl` during drag motion.
- `Cmd` (`SUPER`) is accepted opportunistically on terminals that forward it
  (kitty, WezTerm, Ghostty), matching `Ctrl+C`/`Cmd+C` and `Ctrl+S`/`Cmd+S`,
  without promising it as a canonical binding in docs.

## 3. User Interaction

### 3.1 Entry A: Keyboard (Canonical Primary Entry, Cross-Platform)

Preconditions (all must hold):

1. The outbound provider is available (`AgentTargetProvider::available()`,
   see §4);
2. The Content pane is focused;
3. Content is in `ContentMode::Preview` or `ContentMode::Diff`, and not in edit
   mode. Preview selections carry source coordinates and default to the
   Anchored template. Diff selections derive their anchor from the patch itself
   (the nearest preceding `diff --git a/... b/...` header plus hunk new-file
   line numbers), wrap in a ```` ```diff ```` fence, and omit line-number
   gutters on truncation so `+`/`-`/`@@` patch semantics stay intact; selections
   spanning multiple file headers have no single owner and fall back to Plain
   (annotations remain supported);
4. The active tab has a non-empty content selection
   (`selected_content_text().is_some()`).

Pressing `Ctrl+E` (or exact `SUPER` alias where forwarded) opens the agent
picker.

While a selection exists and the provider is available, the footer inserts
`^E send to agent` into normal help text (following the context-aware footer
convention in `keyboard-shortcuts.md` §4.6).

### 3.2 Entry B: Mid-Drag `Ctrl` Arming (Mouse Enhancement)

`ContentSelection` adds `send_armed: bool`, initialized to `false`:

- During an active left-button drag with motion, receiving the rising edge of
  `Ctrl` on a motion event toggles `send_armed` (tapping `Ctrl` again disarms);
- While armed, a status line at the bottom of the Content pane displays:
  `Release: send to agent · press Ctrl again to cancel`;
- On unmodified mouse-up (after `Ctrl` may already have been released):
  - If `send_armed == true` and the selection is non-empty, Lens **skips
    copy-on-release** and opens the agent picker;
  - Otherwise existing copy-on-release behavior runs unchanged;
  - In both cases `send_armed` resets to `false`.

This relies solely on modifier bits on motion events and an unmodified mouse-up
(respecting §2 item 3). On terminals that never report drag modifiers,
`send_armed` stays `false` and drag behavior is byte-for-byte unchanged.

### 3.3 Agent Picker

Reuses the navigation results popup and tab palette interaction model (isomorphic
keyboard and mouse controls). From top to bottom, the popup renders: agent rows
(up to 6 visible rows, scrolling beyond), the annotation input bar, the
template/truncation status line, a live payload preview, and the help line.

- **Title**: `Send selection to agent · <actual>/4096 B` (true assembled byte
  count).
- **Rows**: status glyph + agent name (`claude`/`codex`/...) + lifecycle label
  (`idle`/`working`/`blocked`/`done`/`unknown`) + sanitized pane title +
  `pane_id`.
- **Ordering**: sessions whose canonicalized `cwd` equals the Lens workspace
  root (`App::root`) pin to the top; remaining entries sort stably by agent
  name, title, and `pane_id`.
- **Filtering**: excludes Lens's own pane (`HERDR_PANE_ID`); `blocked` sessions
  render dimmed and unselectable; only recognized agent panes are listed.
- **Annotation bar focused by default**: typing begins immediately (with the
  real terminal cursor placed in the annotation input) without any mode-switch
  key; agent rows are navigated exclusively with `↑`/`↓` (arrow keys never
  collide with printable text).
- **Controls**:
  - Printable characters (including Shift) insert into the annotation;
    `Backspace` deletes; `←`/`→`/`Home`/`End` move the caret;
  - `↑`/`↓` move the selected agent (skipping `blocked` rows, wrapping around);
  - `Tab` toggles between Anchored and Plain templates (no-op when no anchor is
    available);
  - `Enter` confirms delivery; `Esc` or clicking outside cancels.
- **Always confirms**: even with only one eligible target, the picker stays open
  until explicit confirmation to prevent accidental sends.
- **Empty / all-blocked discovery**: if discovery returns no targets or only
  `blocked` targets, the picker closes and reports
  `No active agent sessions detected.` or
  `Every agent session is blocked; resolve its prompt first.` in the status bar
  (preserving the selection). When selectable and blocked agents coexist,
  `blocked` rows render dimmed and unselectable inside the picker.
- **Async discovery**: opening the picker refreshes targets asynchronously,
  showing `Discovering agents…` until results arrive while keeping annotation
  typing responsive.

### 3.4 Payload Templates, Annotations, and Truncation

On confirmation, pure function
`build_payload(selection, anchor, annotation, template)` assembles the message:

- **Anchor template (default when source coordinates are available)**:

  ````text
  src/app.rs:8415-8417
  ▎Why not use a buffer here?

  ```rust
  ...selected source text...
  ```
  ````

  - Anchors format as `path:line` for a single line or `path:start-end` for a
    multi-line inclusive 1-based range (matching compiler/grep notation and
    terminal cmd+click conventions).
  - The fence language is derived from the file extension (`fence_language`),
    leaving unknown extensions unfenced by language; if the selection itself
    contains a longer backtick run, the outer fence automatically lengthens.
  - Available only for coordinate-backed previews (successful Preview with line
    numbers and content identity); rendered Markdown and coordinate-free search
    snapshots force Plain. Diff mode derives its own anchor (§3.1 item 3): the
    new-side path from the nearest preceding `diff --git` header, new-file line
    numbers from the first and last patch body lines
    (`Context`/`Addition`/`Deletion`, falling back to the hunk's new start line
    for deletion-only selections), and a fixed `diff` fence language. Selections
    crossing a subsequent file header omit the anchor.
  - **Diff selection edge trimming**: drags often begin or end on file metadata
    lines (`index`, `---`, `+++`) or midway through the scope hint Git appends
    after `@@` headers (e.g., `@@ -56,8 +56,10 @@ fn foo`). Leading and
    trailing metadata lines are trimmed before assembly; boundary `@@` headers
    are trimmed only when partially selected (start byte > 0 or end before line
    end) while fully selected `@@` headers are kept as valid patch headers. If
    no `Context`, `Addition`, `Deletion`, or `NoNewline` line remains after
    trimming, the selection is treated as metadata-only and sent raw without an
    anchor.
- **Plain template (`Tab` toggle, or when no anchor exists)**: raw selection
  text preceded by the optional annotation block, never fabricating filenames
  or fences.
- **Annotation**: prefixed with `▎` so questions or instructions stay visually
  distinct from quoted code in composers and chat transcripts; single-line,
  hard-capped at 512 UTF-8 bytes (`MAX_ANNOTATION_BYTES`), rejecting control
  characters.
- **Truncation**: hard-capped at 4 KiB (`MAX_SEND_BYTES`, identical across
  platforms). Oversized selections keep whole lines from the head (~55%) and
  tail while omitting the middle:
  - **Anchor**: keeps the full original range in the header with a
    ` (N lines selected, M omitted)` suffix; source selections prefix retained
    lines with a `line│` gutter, whereas Diff anchors omit gutters to preserve
    patch syntax verbatim; inserts
    `⋮ ── omitted M lines (X B) see path:start-end ──` in the middle.
  - **Plain**: keeps head and tail lines similarly with a path-free omission
    marker.
  - Extreme single-line selections degrade to UTF-8 char-boundary truncation; a
    final length check guarantees output never exceeds 4096 bytes and never
    splits a UTF-8 character.
  - The picker preview and status line reflect truncation live
    (`⚠ M of N lines omitted (middle)`).

### 3.5 Delivery and Feedback

On confirmation:

1. The background worker runs `send-text` (without Enter) followed by focusing
   the target pane;
2. The picker enters `SendPhase::Sending` (displaying `Staging draft…`) and the
   status bar shows `Staging selection…` until completion closes the picker;
3. On success: displays `Sent <N> chars to <agent> · <pane_id>`, clears the
   content selection, and transfers terminal focus to the target pane so the
   user can review, add prose, and press Enter manually;
4. On failure: shows the status-bar error (see §6) and preserves the selection
   for easy retry.

## 4. Channel Abstraction

Top-level module `src/send_agent.rs` is compiled unconditionally and remains
decoupled from inbound observability in `src/agent/` (the outbound channel does
not depend on the `agent-observability` feature):

```rust
pub enum AgentLifecycle { Idle, Working, Blocked, Done, Unknown }

pub struct AgentTarget {
    pub agent: String,        // "claude" | "codex" | ...
    pub pane_id: String,      // unique delivery address
    pub title: String,        // control-sanitized pane title
    pub cwd: PathBuf,
    pub status: AgentLifecycle,
    pub selectable: bool,     // false when blocked
    pub same_workspace: bool, // canonicalized cwd == Lens workspace root
}

pub trait AgentTargetProvider: Send + Sync {
    /// Whether the environment exposes a usable backend (HERDR_ENV == "1").
    fn available(&self) -> bool;
    /// Discover all agent panes with bounded output and a hard timeout.
    fn discover(&self, workspace_root: &Path) -> anyhow::Result<AgentDiscovery>;
    /// Deliver literal text as an argv argument without appending Enter.
    fn send_draft(&self, pane_id: &str, text: &str) -> anyhow::Result<()>;
    /// Move workspace focus to the target pane.
    fn focus_pane(&self, pane_id: &str) -> anyhow::Result<()>;
}
```

`SendToAgentState` (`Closed` / `Discovering` / `Picking` / `Sending`) in the
same module is a pure I/O-free reducer; `App` owns request generations and the
runtime channels.

The sole production implementation is `HerdrProvider`:

- **Executable**: `HERDR_BIN_PATH` if set and non-empty, otherwise `herdr`
  resolved via `PATH` (never invoked through a shell).
- **Availability**: `HerdrProvider::available()` checks `HERDR_ENV == "1"`
  (unlike inbound `HerdrSnapshotProvider` in
  [herdr-observation-provider.md](./herdr-observation-provider.md), it does not
  require `HERDR_SOCKET_PATH`, letting the `herdr` CLI resolve its own local
  socket).
- **`discover()`**: runs `herdr agent list`, parses
  `result.agents[].{agent,pane_id,terminal_title_stripped,cwd,agent_status}`,
  and maps unrecognized statuses to `Unknown`.
- **`send_draft()`**: runs `herdr pane send-text <pane_id> <text>` (direct argv,
  no shell).
- **`focus_pane()`**: runs `herdr agent focus <pane_id>` (a focus error does
  not fail delivery; it degrades to status feedback only).
- All arguments pass as discrete argv entries; stdout/stderr are bounded (256
  KiB output cap), subprocesses enforce timeouts (`discover` 2 s, `send` 3 s),
  transient `ETXTBSY` retries boundedly on Unix, and failures fail closed with
  actionable errors.

Parsing, sanitization, and sorting live in pure helper functions unit-tested
against synthetic JSON fixtures (consistent with
`docs/testing/code-agent-observability-test-gates.md`: fake providers never
enter production registries).

Test injection: `App` holds `Arc<dyn AgentTargetProvider>`, defaulting to
`HerdrProvider`, and exposes `App::with_agent_provider` to inject a fake
provider without polluting production code paths.

## 5. Runtime and State Machine

Reuses the external-open generation, worker, and completion pattern in
`src/runtime.rs`:

```text
Idle
  -- Ctrl+E / armed release (non-empty selection, available) --> Discovering
Discovering
  -- targets arrive --> Picking(targets, selection + anchor snapshot,
  |                             annotation/template draft)
  -- discovery error / no selectable targets --> status message, back to Idle (selection preserved)
Picking (annotation input always focused; typing edits note, ↑/↓ picks agent, Tab toggles template)
  -- Enter(target) --> Sending(pane_id, build_payload result)
  -- Esc / click outside --> Idle (selection preserved)
Sending
  -- success --> Idle (clear selection, status "Sent ...", focus target pane)
  -- failure --> Idle (status error, selection preserved)
```

- Discovery requests carry a generation; switching tabs or resetting content
  while the picker is open invalidates stale completions.
- Duplicate confirmations during `Sending` are ignored.
- Every subprocess spawn runs on a background runtime worker thread; `src/ui.rs`
  never performs I/O (`AGENTS.md` §7).

## 6. Error States

| Condition | User-Visible Behavior |
| --- | --- |
| Outside Herdr (`HERDR_ENV != "1"`) | Entry points stay silently hidden (no footer hint) |
| `herdr` binary missing, times out, or returns malformed `agent list` JSON | Closes picker and displays `Agent discovery failed: <reason>` (selection preserved) |
| No agents or only `blocked` agents | Closes picker with `No active agent sessions detected.` or `Every agent session is blocked; resolve its prompt first.`; when mixed with selectable agents, `blocked` rows render dimmed and unselectable |
| `send-text` non-zero exit, timeout, or disappeared target pane | Closes picker and displays `Send failed: <reason>`; selection preserved for retry |

## 7. Keymap and Documentation Sync

Synchronized across:

- `docs/design/keyboard-shortcuts.md`:
  - §3.1 Global Commands includes `Ctrl+E` (send non-empty content selection to
    an agent);
  - §2 Scope table and §5 Red Line 3 document the `SUPER`/`Cmd` forwarding
    exception (`Ctrl` remains canonical across all platforms);
- `docs/usage.md` ("TUI Controls" section) and all width/mode branches of
  footer help in `src/ui.rs`.

## 8. Safety Boundaries

- The read-only repository boundary is unchanged: this feature spawns only the
  Herdr CLI with fixed subcommands and discrete argv arguments.
- Payloads come solely from the already-sanitized preview/diff buffer
  (`sanitize_terminal_text`), never re-reading disk or concatenating shell
  strings.
- Secrets, environment variables, tokens, and socket paths are never included in
  payloads or logs.
- Lens never exposes "auto-submit" or "auto-approve permission" capabilities.
- Edit-mode selections are explicitly excluded because raw file bytes in an
  active edit buffer are not terminal-sanitized.

## 9. Implemented Test Coverage

1. **Pure unit tests (inline `#[cfg(test)]` in `src/send_agent.rs`)**:
   - Parsing realistic `herdr agent list` JSON fixtures: all lifecycle enum
     variants, missing fields, title control-character sanitization,
     same-workspace pinning order, self-pane exclusion, and dimming of `blocked`
     sessions;
   - Payload assembly: single-line and multi-line anchor headers, `▎`
     annotation placement, Plain fallback without anchor, unfenced unknown
     extensions, fence lengthening when selection contains backticks, 4 KiB
     head/tail truncation (with gutters, omission marker, and strict byte cap),
     512-byte annotation cap and control-character rejection, `Tab` template
     gating, and char-boundary caret movement;
   - Picker reducer invariants: stale-generation rejection, keyboard navigation
     skipping `blocked` rows, and ignoring stale failures.
2. **App integration tests (`tests/send_to_agent_integration.rs`, injecting a
   fake provider over the real runtime worker and completion channel)**:
   - Complete silence of `Ctrl+E` and footer hints when unavailable;
   - `Ctrl+E` -> picker -> `Enter` delivering the default Anchored payload to
     the chosen pane, focusing it, and clearing selection; direct annotation
     typing producing anchor + `▎` note + fence; `Tab` switching to Plain;
     picker rendering of annotation input, placeholder, and live payload
     preview;
   - Git Diff selections inferring file anchors and new-file line numbers
     wrapped in `diff` code fences, deletion-only hunks anchoring to the hunk's new
     start line, multi-file selections falling back to Plain, boundary metadata
     and partial `@@` headers trimmed while complete `@@` headers are kept, and
     metadata-only selections omitting anchors;
   - `Esc` cancellation preserving selection without sending; picker behavior
     when only `blocked` sessions exist;
   - Mid-drag `Ctrl` rising-edge arming: unmodified release copies without
     opening the picker, whereas armed release opens the picker.
3. **Argv protocol tests (`tests/send_agent_protocol.rs`, POSIX)**:
   - Drives a deterministic fake `herdr` script via `HERDR_BIN_PATH` to lock the
     exact argv contract for `agent list`, `pane send-text <pane> <payload>`,
     and `agent focus <pane>`, proving multi-line payloads arrive byte-for-byte
     as a single argument with no trailing Enter and zero dependency on a live
     Herdr daemon.
4. Full `make ci` gate (`fmt`, `check`, `lint`, `test`, `script-test`, `e2e`,
   `agent-e2e-tui`, `agent-package-negative`).
