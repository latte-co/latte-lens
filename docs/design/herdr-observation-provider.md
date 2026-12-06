# Herdr Read-Only Observation Provider Design (Session Awareness Enhancement)

Status: **S1 implemented (adapter, provider, Observational fallback arbitration, production registry registration, and §10 tests all landed). S2/S3 are not implemented.**

This document specifies how to integrate the aggregated terminal runtime Herdr as a read-only `ObservationProvider` into Latte Lens's Code Agent observability architecture, realizing the "aggregated terminal runtime read-only bridge" reserved in [Code Agent Observability Design](code-agent-observability.md) §3.3: field and capability mappings, adapter/provider implementation contracts, identity merging and arbitration with existing Hook evidence, polling runtime behavior, testing boundaries, and phased delivery.

## 1. Background and Goals

Lens's current agent awareness is **hook-event-driven with a lightweight collector**: each Code Agent's hook events are normalized through `latte-lens hook`, sent over live IPC when Lens is running, or written to session metadata as a fallback when Lens is offline. That path has four structural blind spots explicitly acknowledged in the observability design:

| # | Blind Spot (from the Observability Design) | Root Cause |
| --- | --- | --- |
| 1 | "Sessions already running that do not fire another Hook after Lens starts will not be confirmed live" | Event-triggered discovery only; no current-state snapshot |
| 2 | Activity "only provides event-driven state points with a 30-second lease, with no current-state snapshot" | Missed hooks can only fall back to `Unknown` |
| 3 | "`MetadataOnly` cannot prove that the process is still running" | No liveness/presence channel |
| 4 | "`AgentTopology` has no existing topology snapshot" | `SubagentStart`/`SubagentStop` are incremental events only |

Herdr (<https://herdr.dev>, a Rust terminal workspace manager) holds all four categories of missing evidence: it maintains pane-to-agent-session bindings through its own integration hooks, tracks each agent pane's current status via screen inspection, and owns full pane/workspace topology and liveness. [Send Selection to Agent](send-to-agent.md) (#26) already validated the execution discipline for "Lens as a Herdr CLI client" (direct `argv`, no shell, bounded, fail-closed). This design applies the same pattern in reverse for inbound observation, pairing with the existing Hook path for **snapshot-first + event reconcile** complementarity: Herdr supplies current-state snapshots while Lens's own Hooks supply precise incremental events, and both evidence streams are arbitrated in the existing reducer.

This phase delivers:

- A new observer `herdr/cli-snapshot`: bounded background polling of `herdr agent list`, decoded into `SnapshotEnvelope` (`AcquisitionMode::AggregatedSnapshot`);
- **Provable identity merging** with direct Hook evidence such as `anthropic/claude-code-hook` (same `SubjectNamespace` + same `AuthorityId` + same native session UUID → same `SessionKey`);
- Current-state awareness closing blind spots 1, 2, and 3 at once, plus pane-level topology attribution evidence for blind spot 4 (vendor subagent topology remains governed by Hook events). Closing blind spot 2 relies on the **new** Observational fallback arbitration rule for Activity (§6.3) — a scoped extension to `arbitrate_activity`, not pre-existing behavior.

Non-goals (out of scope for this phase):

- Calling any Herdr write or control command (`pane send-text`, `agent prompt/focus/start/attach`, etc.); the provider shares execution discipline with #26's outbound channel but shares no capabilities;
- Reading terminal screen contents via `herdr agent read`, or collecting `terminal_title` (which carries user-prompt-derived text; see §12 for the privacy boundary);
- Connecting directly to `herdr.sock`'s private protocol; only the CLI officially declared as the stable contract is used;
- Collecting sessions from remote `--machine` SSH hosts: current `AuthorityId` values are machine-independent static constants (§5.3), so colliding local and remote UUIDs would be unconditionally mis-merged, and identity ambiguity cannot be expressed in the current model (see §12);
- Changing `known_count`/`live_count` semantics, existing Agents UI contracts, or Hook-path behavior;
- Generating resume, attach, or control capabilities for Herdr (following Observability Design §10.10).

## 2. Empirical Constraints (Herdr 0.9.1, Linux, 2026-09)

### 2.1 Actual Output Shape of `herdr agent list`

Default output is single-line JSON (formatted below for readability):

```json
{
  "id": "cli:agent:list",
  "result": {
    "agents": [
      {
        "agent": "claude",
        "agent_session": {
          "agent": "claude",
          "kind": "id",
          "source": "herdr:claude",
          "value": "3aa69e02-a2ab-4f63-9398-e70f05fe5182"
        },
        "agent_status": "working",
        "cwd": "/data00/projects/latte-co",
        "focused": false,
        "foreground_cwd": "/data00/projects/latte-co",
        "pane_id": "w2A:p1",
        "revision": 12,
        "state_change_seq": 125,
        "tab_id": "w2A:t1",
        "terminal_id": "term_65bc277e8c8291",
        "terminal_title": "◑ …",
        "terminal_title_stripped": "…",
        "workspace_id": "w2A"
      }
    ],
    "type": "agent_list"
  }
}
```

Key field semantics (cross-checked empirically against Herdr 0.9.1 skill documentation):

| Field | Semantics | Lens Usage |
| --- | --- | --- |
| `agent` | Agent product name recognized by Herdr (`claude`/`codex`/`opencode`/…, 18 integrations total) | `SubjectNamespace` mapping (§5.2) |
| `agent_session.kind == "id"` | Native session ID (reported via Herdr's own hooks) | Provable merge with direct Hook evidence |
| `agent_session.source` | Evidence source tag (`herdr:claude`, etc.) | Diagnostic info for the merge proof chain |
| `agent_status` | `working`/`idle`/`blocked`/`done`/`unknown` | Activity current-state (`Observational`) |
| `pane_id`/`workspace_id`/`tab_id`/`terminal_id` | Server-scoped topology identifiers | `PresenceRef` and attribution evidence |
| `state_change_seq` | Per-agent monotonically increasing state-change sequence number | Change detection and epoch rollback detection |
| `revision` | Pane revision | Diagnostic only; not used semantically |
| `cwd`/`foreground_cwd` | Raw working directory | Matched only via `WorkspaceHint` keying; raw values are never persisted |
| `focused` | Currently focused pane | Diagnostic only; not collected |

### 2.2 Stability and Environment Boundaries

- Herdr officially declares its CLI to be the authoritative contract (skill: `The installed binary is the authority`), but makes no formal versioning promise on JSON shape → `InterfaceStability::VersionedExperimental`, with field validation during `probe()` and fail-closed handling on shape drift;
- No public event-subscription API exists; `herdr agent wait --until <status> --timeout <ms>` is a single-target bounded long-poll (an S2 candidate, unused in S1);
- Runtime environment gate: `HERDR_ENV == "1"` **and** a non-empty `HERDR_SOCKET_PATH` (the instance ID is derived from the socket path; if it is missing, the server cannot be located and the provider reports itself unavailable). Note the distinction from #26: outbound `HerdrProvider::available()` in `src/send_agent.rs` checks only `HERDR_ENV == "1"` without requiring `HERDR_SOCKET_PATH`. Binary resolution order is `HERDR_BIN_PATH` → `herdr` on `PATH` (for test injection);
- `pane`, `agent`, and `workspace` IDs are all scoped to a single server (the skill states: `IDs and live agent names are scoped to one server`); omitting `--machine` restricts access to local sessions only.

## 3. Capability Mapping and Evidence Boundaries

Following the capability mapping table in Observability Design §3.3, each rule maps onto `InstanceContract`:

| Herdr Evidence | Lens Capability | Notes |
| --- | --- | --- |
| Agent pane present in `agent list` | Presence: `Confirmed`, `Authoritative` (scope = this server's agent panes) | `PresenceOp::Seen`; does not automatically create a session |
| Entry disappears from a `Complete` snapshot | Presence tombstone for this observer → `PresenceOp::Released` | Pane terminal evidence; **not** vendor `SessionEnd` |
| `agent_status: working/idle/blocked` | Activity: `Partial`, **`Observational`**, provenance `AggregatedScreenInference`, with snapshot-refreshed lease | Herdr status comes from its hook binding plus screen inspection, with no per-domain authority proof |
| `agent_status: done` | Presence terminal evidence only | Process/screen-level terminal signal; Lifecycle stays `Unsupported` and never synthesizes `Ended`/`Failed` |
| `agent_session.kind == "id"` + mappable `agent` | Session identity: `Partial` → mergeable | Produces the same `SessionKey` as direct Hooks via `IdentityKeyer` (§5.3) |
| `cwd`/`foreground_cwd` | Observed workspace locator | Safely mapped via `WorkspaceHint`; entries without an exact match do not appear in the current workspace view |
| `subagent` / `change` / `artifact` / `turn` / `permission` / `tool` | `Unsupported` | No independently verifiable evidence; never guessed |
| `terminal_title` / `terminal_title_stripped` | Not collected | Derived from user prompts; privacy boundary undecided (§12) |

Impact across the five session dimensions:

- **Discovery**: Herdr evidence alone never downgrades Discovery; an existing `StartConfirmed` established by a Hook is preserved, and a pre-existing session first seen via Herdr without Hook evidence enters as `DiscoveredMidSession` (`first_observed_at` = snapshot `captured_at`, never masquerading as `started_at`);
- **ObservationMode**: arrival of a Herdr snapshot sets `LiveObserved` (it is live provider evidence observed during this Lens run);
- **Lifecycle**: Herdr provides no lifecycle evidence (`Unsupported`); `done` and entry disappearance affect presence/activity only;
- **Activity**: Herdr candidates are `Observational` and never override winning `Authoritative` Hook evidence (§6.3); only when no unexpired `Authoritative` candidate exists (precisely blind spot 2) does an `Observational` candidate win under the fallback rule added in §6.3, rather than being dropped to `Unknown` by the previous Authoritative-only filter in `arbitrate_activity`;
- **Freshness**: every snapshot refresh renews the lease; if no new snapshot arrives within the poll interval plus one tolerance cycle, Freshness becomes `Stale` and Activity falls back to `Unknown` (never synthesizing a terminal lifecycle state).

## 4. Provider Design

Add `src/agent/herdr_provider.rs` (production code, compiled unconditionally) and `src/agent/herdr.rs` (adapter, §5). The provider implements all methods of [`ObservationProvider`](../../src/agent/provider.rs):

```rust
pub const HERDR_SNAPSHOT_OBSERVER_ID: &str = "herdr/cli-snapshot";

pub struct HerdrSnapshotProvider { /* polling thread handle, bounded cache, draining flag */ }
```

### 4.1 Execution Discipline (Reusing the #26 Pattern)

- Subprocess arguments are passed directly as an `argv` array, with no shell;
- The `argv` allowlist permits exactly two shapes: `herdr agent list` (snapshot collection) and `herdr --version` (instance version source for `discover()` in §4.2); all other subcommands and flags (including `send-text`, `prompt`, `focus`, `read`, `wait`, and `--machine`) are forbidden. Fake-binary protocol tests lock down both allowed shapes (§10.2, following the `tests/send_agent_protocol.rs` pattern);
- Parsing bounds: 128 KiB stdout cap and 64 agent entries cap (well within `MAX_RAW_SNAPSHOT_ITEMS` = 256 and the 256 KiB snapshot aggregate cap); exceeding either cap sets `completeness = Truncated` and preserves a deterministically sorted prefix rather than silently truncating;
- Per-invocation timeout is 2 s (matching #26 discovery); failures return `ProviderError::{Unavailable, DeadlineExceeded, InvalidResponse}` and fail closed without affecting other observers;
- All polling runs on the provider's own background thread (§6.1); trait methods only read or update the bounded cache within their deadline, staying within the existing 10 ms / 100 ms provider operation budgets.

### 4.2 Trait Method Semantics

- `discover()`: applies the environment gate (§2.2). When available, returns exactly one `ProviderInstance`: instance ID = safe digest of the normalized `HERDR_SOCKET_PATH` (distinguishing multiple Herdr servers on the same host), version = bounded output of `herdr --version`, `endpoint_kind = LocalSocket`, and health derived from the latest poll result;
- `probe()`: runs one `herdr agent list` call and validates the outer shape (`result.type == "agent_list"`, `result.agents` is an array); narrows the static template into an `InstanceContract` (§3 table + §5.1 declaration). Shape mismatch returns `InvalidResponse`, downgrading the instance to `Unavailable` at the contract layer;
- `snapshot()`: returns the cache from the latest successful poll encoded as a `RawSnapshot`: one `RawProviderItem` per entry (`event_name = "agent.list.entry"`, payload = bounded raw JSON bytes for that entry, `observed_at = captured_at`), `complete = true` (within scope), `watermark = None` (§4.3), `cursor = None`. If the cache is empty and no poll has ever succeeded, returns `Unavailable`;
- **Workspace isolation happens at the delivery boundary, not in `discover()`**: a single Herdr server can return panes in arbitrary directories on the host, and the CLI has no `argv` flag to filter by workspace. Therefore the provider always reports that single instance, and the runtime filters decoded snapshot facts one by one at snapshot delivery (`emit_provider_snapshot`) against the active `WorkspaceSelector`: each fact's own workspace hint takes precedence, falling back to its session/presence reference if absent; facts that cannot be attributed to any workspace pass through, while facts attributed to an unselected workspace are dropped. Simultaneously, the snapshot scope is tightened from `Selected` (full pass-through in the reducer) to `Explicit(selected workspace)`, ensuring that tombstones on the next `Complete` snapshot apply only to the selected directory. `agents: []` is a valid empty `Complete` snapshot (carrying a real `captured_at`), whereas a missing `agents` key is a shape error (`InvalidResponse`). The two must never be conflated — a shape error must never produce an empty `Complete` snapshot that wipes out evidence;
- `next_event()`: always returns `Idle` in S1 (snapshot-only provider); starting in S2, emits per-entry `RawEvent` updates derived from `state_change_seq` diffs (§11);
- `begin_draining()`: stops the polling thread and clears the cache; sends no control message (including quit) to Herdr.

### 4.3 Sequence and Epoch

- Herdr has no global stream sequence number: `sequence` and `watermark` are always `None` and never fabricated (Observability Design §5.4: "if an adapter cannot guarantee sequence, it should always return `None`");
- `state_change_seq` is an internal provider optimization and invalidation signal — **not** a `StreamSequence` — and never enters an envelope;
- Epoch and Reset channel (**two-beat mechanism**): S1 is a snapshot-only provider (`next_event()` always returns `Idle`, and `RawSnapshot` carries no epoch field), so it does not signal resets via `ProviderEventOutcome::Reset` (reserved for the S2 differential event stream). Instead, it closes the signal channel in two beats:
  1. Beat 1 — when the polling thread observes `state_change_seq` regressing for the same `pane_id`, or observes a changed instance version, it classifies the event as a server restart: it invalidates the cache and increments an internal epoch counter. Subsequent `snapshot()` calls return `ProviderError::Unavailable`, hitting the runtime's existing `snapshot Err` → `ProviderRuntimeStatus::Reconciling` branch;
  2. Beat 2 — the next `probe()` folds the internal epoch counter into the contract revision; `provider_epoch` (= `digest(instance digest, revision)`) changes accordingly to produce a new `StreamEpoch`, and `Reconciling` converges on the next fresh snapshot;
- A provider restart (Lens restart) naturally produces a new epoch without requiring persistence.

## 5. Adapter Design

`src/agent/herdr.rs` registers as a `CodeAgentAdapter` under observer `herdr/cli-snapshot`, reusing the bounded selective JSON reader in `hook_json.rs`.

### 5.1 InstanceContractTemplate (Static Declaration)

- `subjects`: only the `SubjectNamespace` entries covered by the mapping table (§5.2);
- `acquisition`: `{AggregatedSnapshot}`;
- `capabilities`: declares `support`, `authority`, `provenance`, and `reason` per domain per the §3 table, with Activity `max_authority = Observational` and `provenance = AggregatedScreenInference`, and Presence `authority = Authoritative` with a reason stating that scope is limited to this server's agent panes;
- `snapshot_semantics`: scope = this local Herdr server's agent panes + mapped subjects + the `Presence`, `Session`, and `Activity` domains; `Complete` semantics = "full list within this scope";
- `stream_semantics`: no sequence, no native event stream; starting in S2, declares differential events as best-effort `Upsert`;
- `requires_instrumentation = false` (Herdr manages its own integrations; Lens never installs, validates, or modifies them);
- `stability = VersionedExperimental` (reason: 0.9.x, no JSON schema stability guarantee).

### 5.2 SubjectNamespace Mapping (Declarative, Conservative)

| Herdr `agent` | `SubjectNamespace` | Mergeable Direct Observer |
| --- | --- | --- |
| `claude` | `anthropic/claude-code` | `anthropic/claude-code-hook` |
| `codex` | `openai/codex` | `openai/codex-hook` |
| `opencode` | `opencode/opencode` | `opencode/plugin` |

- The mapping table is an explicit constant inside the adapter. Each entry requires a verification record confirming that the native ID collected by Herdr and the native ID collected by the direct Hook belong to the same product and identity scheme (`claude`: Claude Code session UUID on both sides; `codex`: Codex session ID on both sides; `opencode`: OpenCode session ID on both sides);
- **Hard contract for `AuthorityId` reuse**: for every mapped entry, `AuthorityId` must be **byte-for-byte identical** to the corresponding Hook adapter's `authority()` output (a `claude` entry ≡ `ClaudeHookAdapter::authority()`, and likewise for `codex` and `opencode`). Existing Hook-side `AuthorityId` values are static constant digests (e.g., `stable_hash(b"claude-session-authority", [namespace, b"session_id"])`), independent of host or install. The implementation must extract these three constructors into shared constants/functions reused by both sides and forbid the Herdr adapter from deriving its own `AuthorityId` from the socket path, the `source` field, or the install location — any self-derived value would cause `session_key` mismatch and silent failure to merge, splitting one session into two rows (locked by §10.1 contract tests);
- Unmapped `agent` values (the rest of Herdr's 18 integrations, such as `cursor`/`kimi`/`droid`/…) → emit **unattributed presence only**, creating no session and guessing no namespace; adding a new mapping later requires a verification record and a design revision;
- `agent_session.kind != "id"` (for example, path-based identifiers) → not accepted as identity evidence.

### 5.3 Identity-Merge Proof Chain

Using Claude Code as an example:

```text
Herdr entry:  agent="claude", agent_session={kind:"id", value:UUID_X}
  ──map──▶ SubjectNamespace = anthropic/claude-code
  ──authority──▶ AuthorityId = byte-identical reuse of ClaudeHookAdapter::authority()
                 (static constant digest, independent of host/install/source;
                  source="herdr:claude" is diagnostic only and never enters derivation)
  ──IdentityKeyer.session_key──▶ SessionKey_H

Lens hook:   session_id = UUID_X
  ──same SubjectNamespace + same AuthorityId + same native UUID──▶
  SessionKey_H (exact match with direct Hook evidence)
```

- Merging requires all three components to be simultaneously provable; `pane_id`, `cwd`, `terminal_title`, and `workspace_id` **never participate** in merging (Observability Design §5.1);
- Remote `--machine` entries are not collected: static `AuthorityId` values do not distinguish machines, so identical local and remote UUIDs would be unconditionally merged and identity ambiguity cannot be represented in the current model. Future remote collection requires extending the authority model first (remote-specific authority derivation or explicit cross-scope merge rejection), listed as an S3 prerequisite (§12);
- `cwd` passes solely through `IdentityKeyer.workspace_hint()` to produce a keyed hint; the raw `cwd` is discarded inside bounded adapter memory and never enters `AgentObservation`.

### 5.4 Decode Rules (Entry → `AgentObservation` Facts)

Each entry produces at most 3 facts sharing a single `EventId` (derived via `IdentityKeyer.event_id` from a bounded composite of `pane_id`, `state_change_seq`, and `captured_at`):

1. `Presence::Seen` (`PresenceRef` = instance digest + `pane_id`), carrying the keyed `WorkspaceHint` on the fact when `cwd` is present;
2. When the subject is mapped, `kind == "id"`, and `cwd` yields a `WorkspaceHint`: a `Session::Observed` upsert (`SessionRef`, with `DiscoveredMidSession` semantics governed by the reducer and `WorkspaceHint` attached);
3. When `Session::Observed` is emitted and `agent_status` maps to a known active state: `Activity::Set(working → Working | idle → Idle | blocked → WaitingPermission)` at `Observational` authority with a lease (`valid_until = captured_at + 60s`; the lease must span the runtime's 30 s re-probe interval plus one tolerance cycle — anything shorter would cause healthy candidates to flap to `Stale` between provider fetches). `unknown` and `done` emit no Activity op (absence is not a clear).

Never read or retained: `terminal_title`, `terminal_title_stripped`, `focused`, `foreground_cwd` (pick `cwd` instead of both), or any raw path strings.

## 6. Runtime Integration

### 6.1 Polling Model

- On construction, the provider spawns one background polling thread with a default cadence of 5 s (configurable 2–10 s as a pre-profiling baseline). Each tick spawns `herdr agent list` (2 s timeout) → performs bounded parsing → writes to a bounded cache (`Mutex<Option<LatestList>>`, sized to the §4.1 caps) → atomically replaces and drops the previous snapshot;
- Two consecutive failures degrade health to `Degraded` and mark the cache stale; upon recovery, the next successful poll refreshes the cache (handled on the reducer side per the §3 Freshness rules);
- Thread exit condition: `begin_draining()` or `AgentRuntime` shutdown, with no other side effects;
- This model does not alter `AgentRuntime` scheduling: the runtime keeps calling `snapshot()`/`next_event()` in its existing round-robin loop and re-probing contracts every 30 s, and the §4.3 two-beat Reset channel only reuses existing runtime branches. However, S1 is **not zero-core-change**: §6.3's fallback arbitration requires a scoped extension to `AgentState::arbitrate_activity` and its trace constructors (leaving existing `Authoritative` behavior byte-for-byte identical), with three concrete deliverables: (1) an `Observational` fallback pass; (2) recording competing candidates in the winner trace (previously `applied_trace` always left `competing` empty, so it is extended to collect losing unexpired candidates); and (3) an `Observational` conflict trace (previously `conflict_trace` hardcoded `authority` to `Authoritative`, which would mislabel conflicting observational sources). This is the explicitly declared core change surface of this design.

### 6.2 Registration

`src/agent/bootstrap.rs` registers `HerdrSnapshotProvider` plus its adapter in the production registry. **This revises Observability Design Decision Log #22**: the original decision named three adapters (Codex, Claude Code, OpenCode), whereas the production registry already registered four (`src/agent/mod.rs` included TraeX, and the test-gates document reflected four). The revision first records TraeX explicitly and then expands the list to five (adding `herdr/cli-snapshot`), while keeping the ban on fake and default decoders intact and synchronizing §11 of the observability design and the registry inventory in `docs/testing/code-agent-observability-test-gates.md`.

### 6.3 Arbitration with Hook Evidence

- **Activity**: the prior `arbitrate_activity` (`src/agent/state.rs`) was **Authoritative-only** — it filtered strictly to `Authoritative` candidates and fell back to `Unknown` + `Suppressed` when none existed; `EqualAuthorityConflict` occurred only when multiple `Authoritative` candidates disagreed, and `observed_at` selected the winner only when values agreed. Because direct Hook adapters declare Activity as `Authoritative` (true for all three direct mapped adapters: Claude Code, Codex, OpenCode) while Herdr declares `Observational`, the two sides are **never at the same authority level**, so "equal-authority conflict between Hook and Herdr" never arises. S1 therefore adds one fallback rule to `arbitrate_activity` (keeping the existing `Authoritative` path byte-for-byte unchanged):
  1. When unexpired `Authoritative` candidates exist → winner selection is completely unchanged: Hook evidence wins and Herdr candidates do not compete for the value; losing unexpired Herdr candidates are recorded in the winner trace's `competing` list (deliverable (2): previously `applied_trace` left `competing` empty with no non-conflict carrier, so it is extended to collect them). Disagreement among multiple `Authoritative` candidates still falls back to `Unknown` + conflict trace (unchanged);
  2. When no unexpired `Authoritative` candidate exists (blind spot 2: Hook missing or lease expired) → run a fallback pass over unexpired `Observational` candidates: if their values agree, that value wins, and `DecisionTrace` records `DecisionDisposition::Degraded` (`src/agent/explain.rs`) with `authority = Observational` and provenance `AggregatedScreenInference` — never claiming `Authoritative` and clearly distinguishing a fallback win from an `Authoritative` win;
  3. When multiple `Observational` candidates disagree → fall back to `Unknown` + an **Observational conflict trace** (deliverable (3): reusing `conflict_trace` directly would hardcode `authority` to `Authoritative` and mislabel the conflicting evidence tier), never breaking ties by observer name (cannot trigger under S1's single instance, reserved for multi-instance or future providers);
  4. When a Herdr candidate's own lease expires → it participates in neither pass and follows the existing `Stale` fallback.
- **Lifecycle**: Herdr provides no lifecycle evidence and does not participate in lifecycle arbitration; Hook `SessionEnd`/`Stop` behavior is untouched;
- **Presence**: Herdr is authoritative within its own scope; its tombstones remove only Herdr's own presence candidates and leave any Hook-side presence untouched.

## 7. UI Additions

In the Agents view:

- The `Observers` column displays `herdr/cli-snapshot` (display name `Herdr`);
- Session rows created or refreshed by Herdr snapshots show snapshot completeness, `captured_at`, and polling gaps in `Coverage`, and show winning observer, provenance (`screen inference`), and lease expiry in `Explain`;
- Agent panes with unmapped subjects appear in the existing "Unattributed agent presence" section with workspace-match filtering and freshness, and do not count toward `known_count` or `live_count`;
- `known_count`, `live_count`, `visible_count`, and completeness semantics remain unchanged.

## 8. Error States

| Condition | Behavior |
| --- | --- |
| Non-Herdr environment (missing env or binary) | `discover()` returns an empty list; no polling thread side effects; no UI trace |
| `herdr agent list` timeout or non-zero exit | Drop that tick; retain previous cached snapshot and mark stale; 2 consecutive failures degrade health to `Degraded` |
| JSON shape drift (missing fields or changed types) | Drop individual malformed entries + diagnostic; outer shape mismatch → `probe()`/`snapshot()` returns `InvalidResponse`, instance downgrades to `Unavailable` until the 30 s re-probe |
| Entry count or byte cap exceeded | `completeness = Truncated`; UI displays `Partial` |
| Herdr server restart (`state_change_seq` regression or version change) | Invalidate cache; `snapshot()` returns `Unavailable` → `Reconciling`; next `probe()` advances epoch → fresh snapshot recovers (§4.3 two-beat mechanism) |
| Lens's own pane appearing in the list | Handled naturally: Lens is not an agent process and does not appear in `agent list` |

## 9. Security and Privacy Boundaries

- **Read-only boundary**: the provider surface has no write or control methods; the `argv` allowlist permits only `agent list` (plus `--version` for discovery), locked down by protocol tests;
- **Separation from #26 outbound channel**: shares subprocess execution discipline and environment parsing, but types, registration, and capabilities remain strictly separate; `AgentTargetProvider`'s `send_draft`/`focus_pane` are unreachable from the observation provider;
- **Privacy**: `cwd`, `foreground_cwd`, `terminal_title`, `terminal_id`, and native UUIDs are strictly transient — they exist only in bounded adapter memory. `AgentObservation`, IPC, metadata, logs, and `DecisionTrace` carry only keyed digests and safe enums; byte-canary scans cover all new fixtures (§10);
- **Permissions**: Lens never reads or writes Herdr configuration and never installs or uninstalls Herdr integrations (`requires_instrumentation = false`). Herdr enforces current-user boundaries on its own socket; Lens never touches the socket directly (CLI only);
- **Coexistence in `~/.claude/settings.json`**: multi-party writes to `~/.claude/settings.json` (Lens, Herdr, and botmux hooks coexisting) are already the status quo. This design adds no new writes, and §10 adds a coexistence regression test verifying `latte-lens hooks setup` when Herdr hooks are already installed.

## 10. Test Plan

Following the tiering in `docs/testing/code-agent-observability-test-gates.md`:

1. **Adapter UT (inline in `src/agent/herdr.rs`, synthetic fixtures)**:
   - Decode fixtures matching the real §2.1 shape: full status enum mapping, `kind != "id"` downgrade, unmapped agent → presence-only, missing-field tolerance, and entry truncation;
   - Privacy canary: inject sentinel strings for raw `cwd`, native UUID, and `terminal_title` into fixtures and assert none appear in observations or metadata projections;
   - Mapping-table contract: bidirectional merge / non-merge checks for every `SubjectNamespace` mapping (same UUID merges, different UUIDs do not merge, missing identity creates no session);
   - `AuthorityId` byte-equality contract: assert that the Herdr-side `AuthorityId` for each of the three mapped subjects is byte-for-byte identical to the corresponding Hook adapter's `authority()` output (preventing self-derivation regressions, §5.2).
2. **Provider UT (`src/agent/herdr_provider.rs`, fake `herdr` script)**:
   - `argv` protocol: point `HERDR_BIN_PATH` to a deterministic fake script and lock down that only the two allowed shapes (`agent list` and `--version`) are invoked, argument-by-argument, with zero occurrence of `send-text`, `prompt`, `focus`, `read`, `wait`, or `--machine`;
   - Polling thread: cadence, 2 s timeout, consecutive-failure degradation, and `begin_draining()` shutdown;
   - Cache semantics: `snapshot()` returns the latest successful result, `Unavailable` path, and `Truncated` handling.
3. **Contract / Registry**: assert all five observers are registered in the production registry; assert `InstanceContractTemplate` does not overclaim (Activity capped at `Observational`, Lifecycle `Unsupported`); assert `probe()` only narrows and never widens the template.
4. **Reducer integration (synthetic envelopes, fake provider injected under `tests/`)**:
   - Herdr snapshot + matching-UUID Hook event → single session row, two observers, accurate `Coverage`;
   - Arbitration matrix (aligned with the new §6.3 rules): unexpired Authoritative Hook vs any Herdr value → Hook wins and Herdr appears in `competing`; missing/expired Hook + Herdr `working`/`idle`/`blocked` → fallback win with trace faithfully recording `Observational` (**blind spot 2 acceptance test**); both expired → `Unknown`/`Stale`; second synthetic `Observational` provider with conflicting value → `Unknown` + Observational conflict trace; snapshot refresh → Freshness returns from `Stale` to `Current` (`ObservationFreshness` has only `Unknown`/`Current`/`Stale`, with no `"Revived"` enum variant);
   - Entry disappearing from a `Complete` snapshot → presence tombstone, lifecycle unchanged;
   - `state_change_seq` regression → `snapshot()` returns `Unavailable` → `ProviderStatus::Reconciling` → next `probe()` advances epoch → recovery (§4.3 two-beat mechanism);
   - Cold-start blind-spot regression: fake provider holds two pre-existing sessions at Lens startup with zero Hook events → Agents view displays both immediately (acceptance test for blind spots 1 and 3).
5. **E2E**: headless journey (fake `herdr` script + metadata assertions) included in `make ci`; PTY journey deferred until after S1 lands as needed.
6. **Canary (optional, `#[ignore]` by default, not in CI)**: `make herdr-snapshot-canary` runs one live `herdr agent list` against a locally installed Herdr binary and validates the decoded shape without reading or writing user configuration.

## 11. Phased Implementation

| Phase | Scope | Acceptance |
| --- | --- | --- |
| **S1 (implemented)** | Adapter + provider (polling thread/cache, two-beat Reset) + `arbitrate_activity` Observational fallback arbitration and three trace deliverables (§6.1/§6.3) + production registry registration (Decision #22 revision) + §10.1–§10.5 tests + doc sync | Cold-start blind-spot test, blind-spot 2 fallback arbitration test, merge test, arbitration matrix, and `argv` protocol tests all green; `make ci` passes |
| **S2 (planned)** | `state_change_seq` diffing → per-entry `RawEvent` incremental stream; configurable cadence; (optional) `agent wait` long-poll thread | Event-path contract tests; zero envelopes emitted on unchanged ticks |
| **S3 (candidates)** | Public Herdr stream API integration; `terminal_title` as Presentation evidence (gated by privacy review); remote `--machine` scope (observer-isolated `AuthorityId`) | Separate design revision |

## 12. Risks and Open Questions

- **JSON shape drift**: Herdr 0.9.x iterates rapidly with no formal schema guarantee — mitigated via `probe()` validation, fail-closed handling, and the optional canary, with per-entry fault tolerance (dropping a bad entry rather than the entire tick);
- **Undocumented `state_change_seq` semantics**: used solely as a private derived signal (change and restart detection) off the correctness critical path; worst-case impact of semantic drift is one extra reconcile;
- **Screen-inspection accuracy of `agent_status`**: Herdr does not commit to exact `blocked` semantics (waiting for permission vs waiting for input) — mapping it to `WaitingPermission` is strictly an `Observational` candidate with provenance preserved in `DecisionTrace`. If empirical ambiguity proves high, S2 can collapse to two buckets (busy vs not-busy);
- **`terminal_title` privacy**: titles are often derived from user prompts, creating a weak prompt-leakage surface — omitted in S1 and gated on an independent privacy review in S3;
- **Polling overhead**: CPU and latency cost of spawning a subprocess every 5 s requires profiling; if needed, S2 can switch to `agent wait` or add idle backoff;
- **Open questions**: calibrating cadence and lease multiplier; whether `done` could ever serve as an `Observational` `Ended` lifecycle candidate (no in S1); Herdr env/CLI behavior on Windows is unverified (no `cfg` gate — runtime discovery naturally yields `Unavailable`); whether `discover()` should enumerate multiple Herdr servers on the same host when sockets differ (S1 targets only the server identified by `HERDR_SOCKET_PATH`); cross-machine semantics of static `AuthorityId` (prerequisite for `--machine` collection, see §5.3).
