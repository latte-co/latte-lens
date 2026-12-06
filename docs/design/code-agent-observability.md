# Latte Lens Code Agent Observability Design: Session Metadata, Live Hooks, and Read-Only Providers

## 1. Core Decisions

The initial design does not persist full Hook event history and does not require a resident `lensd` daemon.

The initial design supports two classes of acquisition entry points across three data paths:

~~~text
Instrumented emitter, Lens not running:
vendor hook/plugin
→ latte-lens hook + registered CodeAgentAdapter
→ AgentObservation allowlist
→ bounded update to Session Metadata Beacon
→ exit 0

Instrumented emitter, Lens running:
vendor hook/plugin
→ latte-lens hook + registered CodeAgentAdapter
→ AgentObservation allowlist
→ current-user-only local IPC
→ Lens bounded AgentRuntime
→ in-memory reducer
→ Agents TUI
→ coalesced, rate-limited update to Session Metadata Beacon

Read-only provider, Lens running:
Terminal multiplexer / vendor server / local control plane
→ ObservationProvider
→ InstanceContract negotiation
→ SnapshotEnvelope + EventEnvelope
→ Lens bounded AgentRuntime
→ in-memory reducer
→ Agents TUI
~~~

On-disk state in the initial design is a lossy, overwrite-in-place, fixed-cap session index — not an event log, transcript, audit store, or historical database.

The initial design excludes offline full-event spooling, replay, checkpointing, sealed-segment compression, and cross-restart restoration of changes or artifacts. Those capabilities belong to a separate history enhancement plan and are not prerequisites for initial implementation.

Read-only providers operate only while Lens is running. Lens never starts external runtimes, vendor servers, or Code Agents to fill gaps in state, never attaches to existing processes, and never persists external provider state as full history. When a provider disconnects, experiences a stream `Gap`, or changes epoch, Lens recovers its current view via a bounded snapshot reconcile; if recovery fails, it explicitly degrades to `Partial`.

### 1.1 SessionStart Is Not the Only Entry Point

Whenever a Hook payload carries a stable `SessionRef`, any event may create or update a session:

- `SessionStart`;
- `UserPromptSubmit`;
- permission events;
- `PreToolUse`/`PostToolUse`;
- `Stop`/`StopFailure`;
- `SubagentStart`/`SubagentStop`;
- vendor session status/error/diff events;
- any other Hook confirmed by version mapping to carry a stable session identity.

`SessionStart` only supplies stronger start evidence, an actual start timestamp, and initial metadata. When Lens first observes any other event mid-session, it must create a `DiscoveredMidSession` session rather than waiting for a `SessionStart` that will never fire again.

If a Hook class lacks a stable session identity, it must never guess a binding using `cwd`, the most recent UI row, or "the only active session"; it may only emit a live diagnostic or be safely ignored.

### 1.2 Initial Scope

- Real-time observation of sessions, agents/subagents, turns, permissions, and tool activity while Lens is running.
- Bounded session/agent summary persistence when Lens is not running.
- Discovery from the metadata index of sessions previously observed by Hooks when Lens starts after an Agent.
- Session creation from any Hook carrying a `SessionRef`.
- Promotion of `MetadataOnly` sessions to `LiveObserved` once Lens comes online.
- Bounded current snapshots from read-only providers while Lens is online, kept converged by incremental events.
- Live changes, documents, and linked artifacts carrying provenance, scope, and confidence.
- Fast, fail-open, local, metadata-only Hooks that never control the Agent.
- Codex, Claude Code, OpenCode, and TraeX extending through the same normalized protocol while allowing distinct acquisition modes and evidence tiers.

### 1.3 Initial Non-Goals

- No persistence of turn, tool, change, or artifact events when Lens is not running.
- No restoration of prior complete live timelines after Lens restarts.
- No guarantee of a complete inventory of all running Code Agents on the system.
- Never presenting terminal pane, OS process, or provider instance counts as session counts.
- Sessions already running that do not trigger another Hook after Lens starts are not confirmed live.
- That Hook gap can only be supplemented when an available provider's snapshot covers the session; absent a stable `SessionRef`, speculative merging remains forbidden.
- `MetadataOnly` cannot prove that a process is still running.
- Never treating `Stop` as `SessionEnd`.
- Never presenting workspace Git diff as exact per-session changes.
- Never persisting prompts, responses, tool inputs/outputs, commands, diffs, message bodies, transcripts, or tokens.
- No resident daemon installation.
- No attaching to, injecting into, or taking over already-running Agents.

## 2. Product Semantics

### 2.1 The UI Displays Observed Sessions

Counts in the initial design are defined as:

> Sessions in the selected workspace that were observed by Hooks within the metadata retention window, or observed via live Hook/provider envelopes since this Lens instance started.

This is neither the OS process count nor a vendor's authoritative running-session inventory.

The UI must display:

- `known_count`: number of sessions known from metadata or live observation;
- `live_count`: number of sessions that have received live Hook/provider evidence during this Lens run and are not yet stale;
- `visible_count`: number of sessions visible under the current filter;
- `completeness`: `MetadataOnly`, `LivePartial`, or `LiveObserved`;
- `observing_since`: earliest time this Lens instance began live observation; shown per observer/instance in detail view;
- `truncated`: whether metadata or agent caps were hit.

`known_count` must never be labeled as "total running sessions."

### 2.2 Five Independent Session Dimensions

~~~rust
enum SessionDiscovery {
    StartConfirmed {
        started_at: Timestamp,
    },
    DiscoveredMidSession {
        first_observed_at: Timestamp,
    },
}

enum ObservationMode {
    MetadataOnly,
    LiveObserved,
}

enum SessionLifecycle {
    Open,
    Ended,
    Failed,
    Unknown,
}

enum ActivityState {
    Working,
    WaitingPermission,
    Idle,
    Unknown,
}

enum ObservationFreshness {
    Current,
    Stale,
    Unknown,
}
~~~

These five dimensions must not be collapsed:

- `Discovery` indicates whether real start evidence was observed.
- `ObservationMode` indicates whether information comes from metadata or live Hook/provider observation during this Lens run.
- `Lifecycle` describes only whether the session is still open, ended, or failed.
- `Activity` describes `Working`, `WaitingPermission`, or `Idle` from the latest reliable evidence.
- `Freshness` describes whether current activity/lifecycle evidence is still within its validity window.

`first_observed_at` must never masquerade as a real `started_at`. `MetadataOnly` must never directly render as `Working`; absence of terminal evidence means only "ending unknown." TTL expiration may only transition `Freshness` to `Stale` and fall expired `Activity` back to `Unknown` — it must never change `Lifecycle` to `Ended`, `Failed`, or any other terminal state.

### 2.3 Historical Coverage

Every session row carries coverage metadata:

~~~rust
struct ObservationCoverage {
    metadata_first_observed_at: Timestamp,
    live_observing_since: Option<Timestamp>,
    start_event_seen: bool,
    terminal_event_seen: bool,
    observers: BoundedVec<ObserverCoverage, 8>,
    observers_truncated: bool,
    agents_truncated: bool,
    dropped_live_events: u64,
}

struct ObserverCoverage {
    observer: ObserverId,
    instance: ObserverInstanceId,
    observing_since: Timestamp,
    snapshot_completeness: Option<SnapshotCompleteness>,
    last_reconciled_at: Option<Timestamp>,
    stream_gap_count: u64,
    dropped_events: u64,
}
~~~

UI example:

~~~text
Codex · Metadata only
First observed: 10:12
Actual start: Unknown
Last observed: 10:31
Live observation: Not started

Codex · Live · Partial
First observed: 10:12
Live observing since: 10:35
Last reconciled: 10:36 · snapshot partial
Earlier turn/change/artifact history unavailable
~~~

## 3. Feasibility Evidence

### 3.1 Codex Hook Verification

On Codex CLI 0.144.3, a standard `codex exec` run using a temporary, explicitly trusted project configuration with no `app-server` fired in practice:

~~~text
SessionStart → UserPromptSubmit → Stop
~~~

The sanitized records were 206 B, 226 B, and 214 B respectively, carrying consistent hashed session/turn identities with zero prompt, response, tool input/output, transcript path, assistant body, raw `cwd`, authorization header, or token data.

Verification also showed:

- project config trust and hook-definition trust are two distinct boundaries;
- the 64 KiB input cap and metadata allowlist are practical;
- failing Hooks can exit 0 with empty stdout/stderr;
- `SessionStart`, `UserPromptSubmit`, and `Stop` all carry session-correlation evidence.

Current evidence does not yet cover:

- the complete turn/tool/permission/subagent firing matrix of the Codex binary;
- exact Codex file changes;
- live trigger verification across platforms and Codex versions;
- an explicit, reversible Codex Hook installer (covered later by `latte-lens hooks setup`, see §11.1);
- a guarantee that every Hook event always includes a complete `SessionRef`.

Together with subsequent adapter unit tests and CLI/receiver E2E suites, this evidence underpins the current `openai/codex-hook` integration, but a `SessionStart` canary cannot be extrapolated into a full Codex compatibility matrix, nor into claims about other Code Agents.

### 3.2 Current Latte Lens Integration Seams

Existing code provides reusable boundaries:

- `src/runtime.rs` (`RequestGeneration`, `RequestSlot`, `WorkerRuntime`): request generations, stale-result rejection, and background worker/completion handling.
- `src/app.rs` (`App::poll_background`, row identities, preview registry wiring): reducer seam and UI view-model updates.
- `src/search.rs` (`SearchRuntime`): existing unbounded search channel must **not** be reused.
- `src/preview.rs` (`PreviewRegistry`): registry/factory/priority pattern.
- `src/repo_graph.rs` (`RepoId`, `RepoPath`, `RepoGraph`): nested repository ownership.
- `Makefile`: `make ci`, `make agent-ci`, coverage, E2E, and package gates.

`AgentRuntime` must use its own bounded channels; `src/ui.rs` renders only the view model and never opens metadata files, listens on IPC, or calls adapters.

### 3.3 Aggregated Terminal Runtime Comparative Constraints

Aggregated terminal runtimes typically own terminal panes, PTYs, foreground processes, and screen buffers; Latte Lens only observes Code Agents already launched by the user. We therefore adopt only transferable interface constraints without treating terminal ownership as a Lens capability.

Transferable constraints:

| Common implementation evidence in aggregated runtimes | Constraint on Latte Lens core |
|---|---|
| Status, session identity, and presentation metadata arrive on distinct events | Session identity, lifecycle, and presentation must be distinct evidence domains; receiving a session ID does not grant state authority |
| A single source uses sequence numbers to discard out-of-order reports | Observer stream sequence is needed alongside `EventId` deduplication; neither replaces the other |
| Authority clear, agent release, and metadata clear are explicit operations | Missing fields mean only "no new evidence" and must never be interpreted as clear or termination |
| Presentation metadata may carry a TTL | Ephemeral state requires an explicit validity window; expiry invalidates evidence only and never synthesizes `SessionEnd` |
| Lifecycle hooks gain state authority only when coverage is complete | `InstanceContract`/`CapabilityClaim` must model both support and authority, not merely a boolean support flag |
| Codex integration reports only session identity while status comes from screen detection | Similar Hook mechanics do not imply identical capabilities; each adapter declares capabilities based on real coverage |
| List snapshots and event subscriptions stitch together on an internal sequence and repair via entity snapshots | Provider integration must be snapshot-first, with events carrying deltas; `Gap`/`Reset` forces reconciliation |
| Aggregated records distinguish the agent product from the session evidence source | The observed product's identity namespace and the observer/provider identity must remain separate |
| Screen-derived and hook-derived authority vary dynamically per entity | Capability negotiation must be per-instance / per-observation, not purely static by adapter/version |
| Explain endpoints expose matched rules, fallbacks, skip reasons, and detector versions | Lens needs bounded `DecisionTrace` so `Partial`/`Unknown` states are explainable rather than opaque results |

Mechanisms from aggregated terminal runtimes that must **not** be copied:

- Lens does not own panes, processes, or screen buffers, so it must never backfill missing Hook state via pane IDs, foreground processes, or screen inspection.
- Terminal runtimes may store raw native session references to support session resume; Lens does not provide resume and stores only install-scoped HMAC keys.
- Terminal runtimes may use an `Agent` enum, source allowlists, and source-specific resume matching; Lens core preserves an `ObserverId` registry and `SubjectNamespace` value objects with zero vendor branches.
- Generic shell emitters may rely on temp files, scripting runtimes, and generous socket timeouts; those violate Lens Hook low-overhead targets.
- Pane lifecycle, pane revision, and process exit are not vendor `SessionEnd`; they qualify only as presence/activity evidence.
- Updatable detection manifests can tune detection rules, but Lens never loads remote executable adapters. Any future manifest support must be restricted to declarative, signed or release-bundled bounded mappings.

Aggregated runtimes also demonstrate that "shared Hook shape" does not imply "same Agent": even when TraeX shares parts of Codex's Hook format, it still requires its own `SubjectNamespace` and capability declaration. Lens's unit of reuse is a shared decoder/helper, never collapsing distinct products into one subject.

An aggregated terminal runtime may integrate as an optional read-only bridge via `ObservationProvider`, rather than acting as a dependency or source of truth for Lens. Recommended capability mapping:

| Aggregated runtime evidence | Lens capability |
|---|---|
| Agent/pane presence | `Confirmed` presence; does not automatically create a session |
| `Working`/`Blocked`/`Idle` | `Observational` by default; may claim `Authoritative` in the `Activity` domain only when full lifecycle hook authority is active for that pane |
| `agent_session` | `Partial` session identity; when absent, never guess a `SessionRef` from pane or `cwd` |
| Pane exit / `Done` | Presence terminal evidence; not vendor `SessionEnd` |
| `cwd`/`foreground_cwd` | Observed workspace locator, used only after safe `WorkspaceHint` keying |
| `subagent`/`change`/`artifact` | `Unsupported`, unless a future provider API supplies independently verifiable evidence |

An aggregated provider is therefore well suited to validating snapshot/event convergence, observer/subject separation, and dynamic authority, while leaving the real capability declarations of OpenCode, Codex, Claude Code, and TraeX adapters untouched.

## 4. End-to-End Initial Architecture

~~~mermaid
flowchart LR
    A["Codex / Claude / OpenCode / TraeX hooks"]
    H["Trusted Hook / Plugin"]
    E["Additional Approved Adapters"]
    P["Terminal Runtime / Vendor Server / Local Control Plane"]
    O["Read-only ObservationProvider"]
    C["InstanceContract"]
    S["SnapshotEnvelope + EventEnvelope"]
    M["Session Metadata Index"]
    I["Owner-only Local IPC"]
    R["Bounded AgentRuntime"]
    D["Idempotent In-memory Reducer"]
    U["Agents TUI"]

    A --> H --> E
    E -->|"Lens absent / IPC failed"| M
    E -->|"Lens live"| I --> R --> D --> U
    P --> O --> C --> S --> R
    D -->|"merged metadata writes"| M
    M -->|"startup bootstrap"| D
~~~

Both acquisition entry points converge on the same `ObservationEnvelope`, `AdapterRegistry` validation, and `AgentState`, without sharing external connection implementations. The Hook path prioritizes short deadlines and fail-open behavior; the Provider path runs inside Lens's background runtime with bounded connections, snapshots, subscriptions, and reconciliation.

### 4.1 When Lens Is Not Running

The generic Hook CLI and future adapters perform only:

1. Read at most 64 KiB + 1 byte.
2. Decode into `AgentObservation` via `CodeAgentAdapter`.
3. `ObservationDispatcher` attempts live publication and receives `Unavailable`.
4. The dispatcher projects a delta via `project_metadata`; if a `SessionRef` can be established, it updates the corresponding Session Metadata Beacon via `SessionMetadataStore.merge`.
5. Exit 0.

No turn, tool, change, or artifact events are written, and no event spool is created.

### 4.2 When Lens Is Running

The generic Hook CLI invokes the registered adapter and tries local IPC first:

1. Build `AgentObservation` via `CodeAgentAdapter`.
2. Using the event's exact `WorkspaceHint`, read the bounded receiver registry and fan out the same `EventId` to all Lens endpoints selecting that directory.
3. Each Lens instance independently validates the current-user peer, protocol, contract, and workspace membership before returning an ACK.
4. When all matching receivers return `ACK_ACCEPTED`, the Hook skips metadata writes; each Lens instance coalesces and rate-limits its own metadata updates.
5. When no receiver exists, delivery partially fails, or a receiver returns NACK, timeout, or version mismatch, the Hook falls back to updating only the Session Metadata Beacon; other Lens instances still converge at least to summary state via periodic metadata refreshes.
6. Every path exits 0 with empty stdout/stderr.

Complete live events exist solely in Lens's bounded in-memory state. The initial design does not persist timelines.

Read-only providers bypass Hook IPC:

1. `AgentRuntime` discovers and probes provider instances in the background.
2. `AdapterRegistry` establishes an `InstanceContract` from the probe result.
3. The provider performs a seamless handshake (subscribe-before-snapshot, cursor snapshot, or equivalent) yielding `SnapshotEnvelope` and subsequent `EventEnvelope` streams.
4. The snapshot establishes current state first; buffered events then apply relative to the watermark/sequence.
5. `Gap`, `Reset`, epoch change, or provider reconnect transitions the instance into `Reconciling`; it must not claim `Complete` until a fresh snapshot finishes.
6. When a provider becomes unavailable, evidence from other observers is preserved and the affected coverage degrades to `Partial`/`Unavailable`.

### 4.3 Lens Startup

Fixed startup sequence:

1. Resolve the selected workspace.
2. Enumerate matching workspace metadata and perform a bounded load of session beacons.
3. Construct `MetadataOnly` rows.
4. Start the dedicated `AgentRuntime` and its bounded channels.
5. Generate a receiver ID for this Lens instance and bind an independent, current-user-only IPC endpoint.
6. Publish a workspace-membership lease with heartbeat and TTL in the ephemeral receiver registry.
7. Discover provider instances in the background runtime, negotiate `InstanceContract`s, and initiate each snapshot/subscription handshake.
8. Publish the receiver manifest, generation, and heartbeat; providers independently publish their instance epochs and readiness.
9. Subsequent Hook events or provider envelopes promote matching rows to `LiveObserved`.

The IPC endpoint must not return `ACK_ACCEPTED` to Hooks before metadata bootstrap completes.

### 4.4 Normal Lens Shutdown

1. Transition the endpoint to draining and reject new events.
2. New Hooks fall back to updating metadata.
3. Boundedly drain already-queued events in Lens.
4. Coalesce and flush the final batch of session metadata.
5. Cancel provider subscriptions and close read-only connections; send no control messages to providers or Agents.
6. Remove the receiver manifest and endpoint.
7. Stop the receiver heartbeat.

If Lens crashes, the receiver lease expires, subsequent Hooks ignore stale manifests, and when no live receiver succeeds they automatically fall back to updating metadata. The initial design does not recover live-only events that had not been flushed to metadata before a crash.

## 5. Core Domain Model and Identity

### 5.1 SessionRef and AgentRef

~~~rust
struct SessionRef {
    key: SessionKey,
    workspace: WorkspaceHint,
}

struct AgentRef {
    key: AgentKey,
    parent: Option<AgentKey>,
    kind: Option<AgentKind>,
}

struct PresenceRef {
    stable_id: StableDigest,
    subject_hint: Option<SubjectNamespace>,
    workspace: Option<WorkspaceHint>,
}

struct SessionKey {
    subject: SubjectNamespace,
    install_id: InstallId,
    authority_id: AuthorityId,
    stable_id: StableDigest,
}

struct AgentKey {
    session: SessionKey,
    stable_id: StableDigest,
}

struct SubjectDescriptor {
    namespace: SubjectNamespace,
    display_name: BoundedString,
}

struct ObserverDescriptor {
    id: ObserverId,
    display_name: BoundedString,
    adapter_version: BoundedString,
}
~~~

`SubjectNamespace` identifies the observed product's native identity namespace, such as `openai/codex`, `anthropic/claude-code`, or `bytedance/traex`. `ObserverId` identifies the evidence source entry point, such as `openai/codex-hook`, `opencode/server`, or `terminal-runtime/socket`. Both are adapter-declared, stable, bounded namespace strings — never core enums — capped at 64 bytes and restricted to lowercase ASCII letters, digits, `.`, `_`, `-`, and `/`, with third parties using `organization/name`. Core never branches on source names.

Raw native session/agent IDs may exist only transiently inside an adapter decoder's bounded memory. Before constructing `SessionRef`/`AgentRef`, an adapter must compute an install-scoped HMAC stable digest over `(SubjectNamespace, InstallId, AuthorityId, native_id)` via the core-provided `IdentityKeyer`; `AgentObservation`, IPC, metadata, and logs carry only `SessionKey`/`AgentKey`.

Two observers produce the same `SessionKey` only when both can prove that the native ID belongs to the same `SubjectNamespace` and `AuthorityId`. For example, an aggregated provider explicitly exposing a Codex native session reference may merge with Codex Hooks; when only a pane ID, `cwd`, or agent label is available, it must remain independent presence evidence. IDs across distinct subjects, installs, or authorities never collide and must never be speculatively merged via recent activity, `cwd`, or "the sole current session."

`AuthorityId` represents the real scope of native identity — such as a vendor install, account, or control plane — rather than an observer connection. When a provider cannot prove it shares an authority with direct Hooks, `IdentityKeyer` must produce an observer-isolated `AuthorityId`: displaying two `Partial` rows is strictly preferable to mis-merging colliding native IDs from different users, containers, remote hosts, or sandboxes.

The fields of `EventId`, `PresenceRef`, `SessionKey`, `AgentKey`, `TurnKey`, `StableDigest`, `SubjectNamespace`, `ObserverId`, and `WorkspaceHint` remain private to adapters and can only be obtained through validating constructors in the `identity` module.

### 5.2 AgentObservation

~~~rust
struct AgentObservation {
    observed_at: Timestamp,
    valid_until: Option<Timestamp>,
    presence: Option<PresenceRef>,
    session: Option<SessionRef>,
    agent: Option<AgentRef>,
    turn: Option<TurnKey>,
    workspace: Option<WorkspaceHint>,
    kind: ObservationKind,
    evidence: EvidenceClaim,
}

enum ObservationKind {
    Presence(PresenceOp),
    Session(SessionOp),
    Lifecycle(LifecycleOp),
    Activity(ActivityOp),
    Turn(TurnOp),
    Permission(PermissionOp),
    Tool(ToolOp),
    Agent(AgentOp),
    Change(ChangeObservation),
    Artifact(ArtifactObservation),
    Presentation(PresentationOp),
    Diagnostic(SanitizedDiagnostic),
}

enum EvidenceDomain {
    Presence,
    Session,
    Lifecycle,
    Activity,
    Turn,
    Permission,
    Tool,
    AgentTopology,
    Change,
    Artifact,
    Presentation,
    Diagnostic,
}

enum LifecycleOp {
    Set(ReportedSessionLifecycle),
    Clear,
}

enum ReportedSessionLifecycle {
    Open,
    Ended,
    Failed,
}

enum ActivityOp {
    Set(ReportedActivityState),
    Clear,
}

enum ReportedActivityState {
    Working,
    WaitingPermission,
    Idle,
}

enum PresenceOp {
    Seen,
    Released,
}

struct EvidenceClaim {
    support: CapabilitySupport,
    authority: EvidenceAuthority,
    provenance: EvidenceProvenance,
}

impl AgentObservation {
    fn validate_shape(&self) -> Result<(), ObservationError>;
    fn domain(&self) -> EvidenceDomain;
}
~~~

`AgentObservation` is the sole normalized fact crossing between adapters and core. It carries no raw payloads, transport fields, observer identities, or source-specific enums; observer, instance, epoch, `EventId`, and sequence belong to the outer `ObservationEnvelope`. All fields must be bounded and fit completely inside a 4 KiB event frame. Observations lacking a stable `SessionRef` may only serve as `Diagnostic` or standalone `Presence` evidence and must never create a session.

`EvidenceClaim` states the actual evidence tier of an observation. It is capped by the corresponding `InstanceContract`: an adapter or provider may downgrade from `Authoritative` to `Observational`, never escalate beyond the contract ceiling. Different instances of the same adapter, different sessions within an instance, and even different domains within a single session may carry distinct authority levels.

`valid_until` is permitted only for `Presence::Seen`, `Activity`, `Presentation`, or a `Lifecycle::Set(Open)` explicitly declared lease-backed in the contract. Once evidence expires, the reducer marks `Freshness` as `Stale`, removes the observer's expired candidate, and re-arbitrates — never synthesizing `SessionEnd`, `AgentEnd`, or success/failure outcomes.

In `PresenceOp`, `SessionOp`, `LifecycleOp`, `ActivityOp`, `AgentOp`, and `PresentationOp`, any operation that clears, releases, or terminates prior state must be an explicit enum variant. Absence of an optional field never means clear.

`AgentObservation::validate_shape` enforces the following structural invariants at both dispatch and receive boundaries:

- `AgentKey.session` and `TurnKey.session` must match `observation.session`;
- when both `session.workspace` and `observation.workspace` are present, they must match;
- when `SessionRef` is absent, `kind` may only be `Diagnostic` or `Presence`, and `Presence` must carry an observer-scoped `PresenceRef`;
- `PresenceRef` must never be converted into a `SessionKey` or counted toward `known_count`/`live_count`;
- `valid_until` must be strictly later than `observed_at` and used only on expirable evidence kinds;
- `EvidenceClaim` must not exceed the active `InstanceContract`'s `support` or `authority` ceiling for that domain and subject;
- all strings, collections, and encoded sizes must stay within hard limits.

After structural validation, `AdapterRegistry` runs semantic validation against `ObserverId`, `ObserverInstanceId`, instance epoch, and `InstanceContract`. Any `Unsupported`/`Unknown` domain, unauthorized `Clear`/`Delete`, or observational evidence attempting an authoritative override fails with `UnsupportedCapability` and never reaches metadata, IPC, or the reducer.

### 5.3 Turn Identity

Turns must not rely on an implicit "current turn":

~~~rust
struct TurnKey {
    session: SessionKey,
    authority_id: AuthorityId,
    stable_id: StableDigest,
}
~~~

Events carrying a stable turn ID update the corresponding `TurnKey`. A `Stop` or failure without a stable turn ID may only record `UnattributedTurnEvidence` (affecting session activity/completeness) and must never close an arbitrary turn.

### 5.4 SnapshotEnvelope and EventEnvelope

~~~rust
struct StreamRef {
    observer: ObserverId,
    instance: ObserverInstanceId,
    epoch: StreamEpoch,
}

enum ObservationEnvelope {
    Snapshot(SnapshotEnvelope),
    Event(EventEnvelope),
}

struct SnapshotEnvelope {
    stream: StreamRef,
    snapshot_id: SnapshotId,
    chunk_index: u16,
    final_chunk: bool,
    captured_at: Timestamp,
    scope: SnapshotScope,
    completeness: SnapshotCompleteness,
    watermark: Option<StreamSequence>,
    observations: BoundedVec<AgentObservation, 64>,
}

enum SnapshotCompleteness {
    Complete,
    Partial,
    Truncated,
}

struct EventEnvelope {
    stream: StreamRef,
    event_id: EventId,
    sequence: Option<StreamSequence>,
    op: StreamOp,
}

enum StreamOp {
    Upsert(BoundedVec<AgentObservation, 8>),
    Delete {
        entity: ObservedEntityKey,
        domains: BoundedSet<EvidenceDomain, 8>,
    },
    Reset,
    Gap { expected: Option<StreamSequence>, received: Option<StreamSequence> },
}

enum ObservedEntityKey {
    Presence(PresenceRef),
    Session(SessionKey),
    Agent(AgentKey),
    Turn(TurnKey),
    Artifact(ArtifactKey),
}
~~~

`ObserverInstanceId` is a unified logical observation-instance identifier, distinct from OS processes or network connections. Read-only providers use it to distinguish endpoint/server instances; Hook emitters derive a logical instance from an install/authority digest, requiring no resident provider process.

`EventId` must remain stable across retries of the same observer delivery and must not be generated solely from `observed_at` or local randomness. `sequence` is monotonic only within a single `(ObserverId, ObserverInstanceId, StreamEpoch)`; a provider or emitter restart must advance the epoch or send `Reset`, never mixing new sequence numbers into an old epoch. If an adapter cannot guarantee sequence ordering, it must always return `None` rather than fabricating order from wall-clock time.

A single native event may normalize into at most 8 `AgentObservation` facts applied atomically within one `EventEnvelope` sharing one `EventId` and `sequence`. For example, a permission event may emit separate `Permission` and `Activity=WaitingPermission` facts rather than letting one `EvidenceDomain` mutate another implicitly. The entire `EventEnvelope` remains subject to the 4 KiB cap.

Facts inside a Hook `EventEnvelope` must all belong to the same `SessionKey`/`WorkspaceHint`, or else be entirely non-persisted `Diagnostic`/`Presence` facts, so they fold cleanly into a single metadata delta within the short deadline. Provider events may span multiple entities while still obeying the 8-item / 4 KiB limits.

`Delete` must enumerate the affected domains and removes only the sending observer/instance's candidate evidence in those domains. `Delete(Presence)`, pane close, or process exit must never escalate to `Lifecycle::Ended`; `SessionEnd` still requires an independent `Lifecycle` fact with appropriate authority.

`SnapshotScope` defines the workspace membership, subject namespaces, entity kinds, and evidence domains covered by a snapshot. All chunks of one snapshot must share `snapshot_id`, `stream`, `captured_at`, `scope`, `completeness`, and `watermark`, with `chunk_index` contiguous from 0 through `final_chunk`; missing, out-of-order, or duplicate chunks, or exceeding the aggregate cap, are treated as a `Gap`. Only a `Complete` snapshot that arrives intact through `final_chunk` may generate observer-scoped tombstones for missing entities within its scope; `Partial` and `Truncated` snapshots may only upsert and never delete. Tombstones remove only that observer's candidate evidence; valid evidence from other observers continues to participate in arbitration.

On `Gap`, `Reset`, epoch change, or inability to align with a watermark, the instance enters `Reconciling` and requests a fresh snapshot. Last known valid values may continue to render while reconciling, but `Freshness`/coverage must report `Partial` and must never claim a complete current inventory.

## 6. Session Metadata Index

### 6.1 Unified State Root

Resolution priority:

1. `LATTE_LENS_STATE_DIR` — must be an absolute, safe path.
2. `LATTE_HOME/lens/state` — `LATTE_HOME` must be an absolute path.
3. `<user-home>/.latte/lens/state`.

Default layout:

~~~text
~/.latte/lens/state/
  session-index/
    installs/<install-id>/
      install.meta
      workspaces/<workspace-key>/
        workspace.meta
        sessions/
          <session-key>.meta
          <session-key>.lock
~~~

Permissions: `0700` for directories and `0600` for files on Unix; current-user-only ACLs on Windows. Reject symlinks/reparse points, FIFOs/sockets/devices, and network shares. Hooks never write into the observed workspace.

### 6.2 Workspace Metadata

~~~rust
struct WorkspaceMetadata {
    workspace_key: WorkspaceKey,
    fingerprint_key_id: KeyId,
    last_observed_at: Timestamp,
    checksum: Checksum,
}
~~~

`workspace_key` is the install-keyed digest of the exact canonical directory selected when Lens or the Hook starts; it stores no raw `cwd` or absolute path, never walks upward to a Git root, and establishes no parent/child directory membership.

### 6.3 SessionMetadata

~~~rust
struct SessionMetadata {
    subject: SubjectNamespace,
    install_id: InstallId,
    workspace_key: WorkspaceKey,
    session_key: SessionKey,
    observers: BoundedVec<ObserverId, 4>,
    observers_truncated: bool,

    discovery: SessionDiscovery,
    first_observed_at: Timestamp,
    last_observed_at: Timestamp,
    lifecycle_hint: SessionLifecycleHint,
    last_activity_hint: ActivityStateHint,
    last_event_kind: ObservationKindTag,

    main_agent: Option<AgentSummary>,
    known_agents: BoundedVec<AgentSummary, 32>,
    agents_truncated: bool,

    start_observed: bool,
    terminal: Option<TerminalSummary>,
    generation: u64,
    checksum: Checksum,
}

struct AgentSummary {
    key: AgentKey,
    parent: Option<AgentKey>,
    kind: Option<AgentKind>,
    lifecycle_hint: AgentLifecycleHint,
    first_observed_at: Timestamp,
    last_observed_at: Timestamp,
}
~~~

A single encoded session metadata record has a hard cap of 4 KiB. 32 is the logical agent cap; if compact encoding hits 4 KiB earlier, truncation must happen earlier. When either cap is exceeded, retain the longest deterministically sorted prefix that encodes completely within the budget and set `agents_truncated = true`; the UI displays "at least N / Partial."

### 6.4 What Metadata Excludes

Permanently forbidden from `workspace.meta`, `session.meta`, locks/journals, fixtures, and logs:

- prompt, response, or message bodies;
- tool inputs or outputs;
- command or shell bodies;
- transcript paths or bodies;
- source code, diffs, or file contents;
- raw `cwd` or full environment variables;
- authorization headers, tokens, or URL query/fragment strings;
- raw native session/agent IDs;
- lists of changes or artifacts.

### 6.5 Upsert and Write Throttling

The persistence boundary accepts only deltas produced by `project_metadata`:

~~~rust
struct SessionMetadataDelta {
    workspace: WorkspaceHint,
    session: SessionKey,
    observer: ObserverId,
    observed_at: Timestamp,
    discovery: Option<SessionDiscovery>,
    lifecycle_hint: Option<SessionLifecycleHint>,
    activity_hint: Option<ActivityStateHint>,
    event_kind: ObservationKindTag,
    agent: Option<AgentSummaryDelta>,
    terminal: Option<TerminalSummary>,
    write_class: MetadataWriteClass,
}

enum MetadataWriteClass {
    Structural,
    Activity,
}
~~~

Events fall into two classes.

Structural events attempt an immediate upsert:

- first observation of a session;
- `SessionStart`/`SessionEnd`;
- failure terminals;
- `SubagentStart`/`SubagentStop`;
- workspace/session identity corrections;
- agent parent or type changes.

High-frequency activity events are rate-limited:

- `UserPromptSubmit`;
- `PreToolUse`/`PostToolUse`;
- permission events;
- `Stop`;
- routine activity updates.

Pre-profiling defaults:

~~~text
metadata_write_interval = 2s / session
per-session lock deadline = 2ms
~~~

The filesystem implementation of `SessionMetadataStore` inspects the metadata file's `mtime` first; if the file exists, was updated within 2 seconds, and `write_class == Activity`, it skips the disk write outright. When Lens is online, `AgentState` coalesces updates in memory and submits `PersistMetadata` requests under the same throttling rule.

### 6.6 Monotonic Merge

Under a short per-session lock, read at most 4 KiB of the prior record and apply:

- `first_observed_at` takes the minimum reliable timestamp;
- `last_observed_at` takes the maximum reliable timestamp;
- `Unknown` never overwrites `Known`;
- `StartConfirmed` is never downgraded to `DiscoveredMidSession`;
- terminal evidence is never erased by earlier activity;
- reliable events arriving later than terminal evidence record `Revival` evidence while preserving the original terminal record;
- `AgentSummary` entries merge by `AgentKey`;
- `ObserverId` entries are deterministically deduplicated under the 4-entry cap; metadata never persists full `DecisionTrace`;
- equal-authority, equal-generation conflicts emit a `Partial` diagnostic and never hardcode precedence by observer name;
- an older generation never overwrites a newer generation.

Writes use an exclusive, no-follow temporary file in the same directory, checksummed and verified byte-for-byte before atomic replacement. Metadata is an advisory index; by default the initial design skips per-update `fsync`. Corrupted records are quarantined or ignored and marked `Partial`, never blocking the Agent.

On lock contention, parse failure, or write failure, the Hook exits 0. Metadata updates may be dropped — they must never wait or retry unboundedly for completeness.

### 6.7 Capacity and Pruning

Pre-profiling defaults:

| Item | Cap |
|---|---:|
| Session metadata | 4 KiB |
| Agents / session | 32 |
| Sessions / workspace | 256 |
| Sessions / install | 4096 |
| Ended retention | 24 hours |
| Non-terminal retention | 7 days |

Lens runs bounded pruning in its background runtime after startup. Hooks never perform directory garbage collection.

`WorkspaceMetadata` persists only the exact canonical workspace fingerprint, never raw `cwd` or ancestor directories. The write path enforces install-wide gates of 256 workspaces, 4096 sessions, and 256 sessions per workspace; when pruning deletes the last session in a workspace, it reclaims the workspace metadata and capacity slot together. Existing sessions can still refresh when at capacity; creating a new session must never scan more than `cap + 1` entries. When a new session cannot be safely created, metadata is skipped and an online Lens emits a `MetadataCapacityExceeded` diagnostic.

## 7. Live IPC

### 7.1 ObservationFrame and ACK

~~~rust
struct ObservationFrame {
    protocol_major: u16,
    protocol_minor: u16,
    workspace_hints: BoundedVec<WorkspaceHint, 1>,
    event: EventEnvelope,
}

enum LiveAck {
    Accepted {
        receiver_generation: u64,
    },
    NotMember,
    Busy,
    VersionMismatch,
    Invalid,
}
~~~

`ObservationFrame` is the single-event framing for Hook emitters, capped strictly at 4 KiB and restricted to `StreamOp::Upsert` and `StreamOp::Reset`; Hooks never send snapshots over IPC. An unknown `protocol_major` returns `VersionMismatch`; unknown but safely ignorable minor fields never enter `AgentObservation`. An ACK proves only that Lens's bounded ingress queue accepted the event — not that it was persisted.

When a publisher fails to receive an ACK, Lens may still have accepted the observation while the reply was lost; the fallback metadata write and the live observation must therefore merge idempotently via stable `SessionKey`/`EventId`.

### 7.2 Receiver Registry and Multi-Lens Fan-Out

Each Lens process creates its own independent live receiver with no install-wide singleton owner:

- Linux/macOS: nonblocking current-user-only Unix domain socket.
- Windows: current-user-only named pipe.

Endpoints live under an ephemeral runtime root and never enter durable state:

| Platform | Runtime endpoint |
|---|---|
| Linux | `$XDG_RUNTIME_DIR/latte-lens`; falls back to a current-user-only `$TMPDIR` when unavailable |
| macOS | Current-user-only `$TMPDIR/latte-lens-<uid>` |
| Windows | Current-user named pipe |

The ephemeral registry is partitioned by install. Each receiver manifest contains only the receiver ID, endpoint, receiver generation, protocol version, and selected-workspace keyed hints — never event payloads or raw paths. Manifests use current-user-private permissions, a 3-second heartbeat, and a 15-second TTL; normal shutdown removes them proactively, and crashes expire via TTL.

A Hook enumerates at most 16 fresh manifests and fans out the same `EventId` to every workspace-matching endpoint under a shared total deadline. Every healthy Lens whose queue has room receives the live event; if any receiver fails, delivery is `Partial` and the Hook also writes a metadata fallback. Each Lens performs a bounded metadata refresh every 2 seconds, so any instance that missed live detail due to `Busy`, crash races, or completion backpressure still converges to `MetadataOnly` summaries without pretending to hold a full live timeline.

### 7.3 Publish Deadlines

Pre-profiling baseline:

~~~text
connect deadline = 2ms
send + ACK total deadline = 5ms
hard message cap = 4 KiB
Lens ingress queue = 256
~~~

Exceeding any live deadline falls back to updating metadata and exits 0. Live connect/send/ACK share the 5 ms deadline; metadata fallback gets its own independent 2 ms lock budget after live publication returns and must never inherit an already-expired live deadline. Hooks must never wait for Lens to start, retry connections, spawn processes, or print warnings.

### 7.4 Workspace Resolution and Membership

Lens and the Hook CLI must call the same workspace resolver: canonicalize their respective startup directory and directly produce an install-keyed `WorkspaceHint`. It accepts no explicit parent root, never walks upward to a Git worktree root, and never generates ancestor hints.

Receiver manifests store only the keyed hint for the exact directory selected by Lens; Hook frames carry only the single workspace hint of the event itself. A receiver ACKs only when both match exactly and event contract validation passes. If Lens starts at a repository root while Codex runs in a subdirectory, they are distinct workspaces: the subdirectory Hook writes only its own metadata fallback and never appears in the parent-directory Lens instance.

Multiple Code Agents in the same workspace are never merged by `cwd`. `SessionKey` remains determined by `SubjectNamespace`, authority, and stable native session identity; multiple sessions of the same product, distinct products, and their respective subagent topologies all stay independent. A Hook lacking a stable `SessionRef` must never guess attribution merely because "only one candidate exists in that workspace."

### 7.5 Backpressure

`AgentRuntime` uses a bounded queue. When full:

- Lens returns `Busy`;
- Lens increments `dropped_live_events` for that session if `SessionKey` can be safely parsed, otherwise increments an instance/global dropped counter;
- the Hook falls back to updating metadata;
- live tool/change/artifact details may be lost;
- the session row's completeness becomes `LivePartial`;
- the Code Agent is never blocked.

The initial design does not persist durable `Gap` records for dropped events. A Hook ingress drop without snapshot recovery leaves coverage at `LivePartial`; dropped counters exist only within the current Lens process, and after restart metadata still represents only `MetadataOnly`. By contrast, a provider event drop must emit an in-memory `Gap` and trigger a snapshot reconcile rather than continuing to claim `Current`/`Complete`.

### 7.6 Provider Transport and Reconciliation

`ObservationProvider` runs inside Lens's background runtime, outside the Hook 5 ms deadline, while obeying its own connect/read/reconcile budgets, cancellation, and byte/item caps. Individual observations remain capped at 4 KiB; each `SnapshotEnvelope` carries at most 64 items / 64 KiB, and an entire snapshot aggregates at most 256 items / 256 KiB. Exceeding the aggregate cap must mark the final chunk's `completeness` as `Truncated` — never silently truncating while claiming `Complete`.

Every provider instance must choose one seamless handshake:

1. subscribe first, record a cursor, buffer incoming events, then read a snapshot aligned to that cursor; or
2. fetch a snapshot with a watermark, then subscribe starting from that watermark; or
3. use an equivalent atomic snapshot+stream handshake natively provided by the backend.

If a backend can only execute `list` and `subscribe` separately, the adapter must re-verify snapshots across sequence boundaries; when seamless alignment cannot be proved, `InstanceContract` must declare snapshot/event consistency as `Partial` and perform bounded periodic reconciles.

Provider reconnects, epoch changes, sequence gaps, queue drops, `Reset`, or decode/version failures all enter `Reconciling`. Previous snapshot state remains visible only as a stale view; only a fresh `Complete` snapshot may apply tombstones within its declared scope. Providers must never call `agent.send`, `focus`, `start`, `resume`, or any write/control API.

## 8. Reducer and Agents UI

### 8.1 Any-Event Session Upsert

For every `Upsert` carrying a `SessionRef` (whether from a Hook event or a provider snapshot/event), the reducer first runs `ensure_session`:

~~~text
session already exists
→ monotonic merge of session/agent evidence

session does not exist + SessionStart
→ StartConfirmed + LiveObserved

session does not exist + any other event
→ DiscoveredMidSession + LiveObserved
~~~

Only after `ensure_session` does it apply the specific `SessionOp`/`LifecycleOp`/`ActivityOp`/`TurnOp`/`ToolOp`/`AgentOp`. Presence evidence without a stable `SessionRef` routes into a separate, low-confidence unattributed presence view and does not increment `known_count` or `live_count`.

### 8.2 Metadata Bootstrap

Rows created by Lens from metadata initialize as:

~~~text
observation_mode = MetadataOnly
lifecycle = Ended (only when terminal evidence is present) or Unknown
activity = Unknown
freshness = Unknown
completeness = Partial
changes/artifacts/turns = unavailable
~~~

`Working` or `Open` must never be inferred from `last_observed_at`. Upon receiving new live Hook/provider evidence:

~~~text
observation_mode = LiveObserved
live_observing_since = earliest time a matching Hook endpoint or provider instance began observing
lifecycle/activity/freshness = updated independently from current reliable evidence
~~~

### 8.3 Separation of Activity, Turn, and Session

- `UserPromptSubmit`: `Activity = Working`; opens a turn when a stable `TurnKey` is present.
- `Permission`: `Activity = WaitingPermission`.
- `PreToolUse`: `Activity = Working`; associates with turn/tool when stable keys are present.
- `PostToolUse`: completes the matching tool without automatically ending the session.
- `Stop`: completes only the matching `TurnKey`; without a key, records unattributed evidence.
- `SessionStart` or a reliable lease: `Lifecycle = Open`.
- `SessionEnd`: `Lifecycle = Ended`; failure terminal: `Lifecycle = Failed`.
- TTL expiry: `Freshness = Stale`, expired `Activity` falls back to `Unknown`; `Lifecycle` never terminates automatically.
- Later evidence after stale: `Freshness = Current`, recording revived coverage.

Codex has no `SessionEnd`, so a session may remain alive after `Stop`.

### 8.4 Evidence Authority and Out-of-Order Delivery

The reducer enforces a fixed acceptance order on live envelopes:

1. Reject on generation mismatch without touching current workspace state;
2. Return `WrongEpoch`/`UnknownInstance` if `ObserverId`/`ObserverInstanceId`/epoch does not match the active `InstanceContract`;
3. Return `Duplicate` if `EventId` has already been seen;
4. Return `StaleSequence` if `sequence` violates monotonicity for this `StreamRef`;
5. On `Gap`, `Reset`, or watermark alignment failure, mark `Reconciling` and block destructive deletes;
6. Return `Expired` if `valid_until` has already elapsed;
7. Run arbitration within the target evidence domain using `support`, `authority`, `provenance`, and `freshness`;
8. Apply observer-scoped tombstones for missing entities within `SnapshotScope` only on a `Complete` snapshot; `Partial`/`Truncated` snapshots never delete;
9. Finally, run metadata projection.

`Authoritative` means the observer may execute `Set`/`Clear`/`Delete` within that domain, instance, subject, and declared scope; `Observational` adds "observed" evidence, coverage, and timeline entries without overriding authoritative semantic state. For example, a session-only Hook may create a session row but cannot mark `Activity = Working`; a tool Hook can show tool activity without permanently pinning `Activity = Working` when activity coverage is incomplete.

When multiple candidates exist in the same domain, discard expired/suppressed evidence first, then compare authority tiers; within the same authority tier, order by explicit `sequence`/`watermark` rather than observer name. When two equal-authority authoritative observers report irreconcilable current values, the effective value falls back to `Unknown`/`Partial` with a conflict `DecisionTrace` — never silent last-write-wins.

`sequence` resolves out-of-order delivery, while `EventId` resolves retry duplicates. Neither orders events across sessions, and neither may be derived from wall clocks, randomness, or arrival order.

### 8.5 Agents View

The Agents view includes the following fields:

| Field | Description |
|---|---|
| Subject | `SubjectDescriptor.display_name` |
| Observers | List of `ObserverDescriptor` entries currently providing evidence |
| Session | Stable short key |
| Discovery | `Start confirmed` / `Mid-session` |
| Mode | `Metadata only` / `Live` |
| Lifecycle | `Open` / `Ended` / `Failed` / `Unknown` |
| Activity | `Working` / `WaitingPermission` / `Idle` / `Unknown` |
| Freshness | `Current` / `Stale` / `Unknown` |
| Agents | `known`/`live` count + `truncated` |
| Last observed | Metadata/live timestamp |
| Coverage | `observing since`, snapshot completeness, reconcile, gap, dropped |
| Evidence | `support` + `authority` + `provenance` for identity/lifecycle/activity/tool/topology/change/artifact |
| Changes | Live-only count |
| Artifacts | Live-only count |

Presence evidence lacking a stable `SessionRef` appears in a dedicated "Unattributed agent presence" section with observer, subject hint, workspace, freshness, and confidence; it is excluded from session list counts and never labeled as a running session.

Session detail view displays:

- known agent/subagent topology;
- turn/tool timeline since this Lens instance started;
- live changes;
- live artifacts;
- metadata vs live coverage boundary;
- why the current state holds, which observer produced it, and whether evidence has expired or been suppressed by competing evidence.

### 8.6 Explain and DecisionTrace

Lens does not retain raw screens, Hook payloads, or provider responses, but retains the latest bounded explanation per session/domain:

~~~rust
struct DecisionTrace {
    domain: EvidenceDomain,
    effective_value: BoundedValueSummary,
    winning_observer: Option<ObserverId>,
    authority: EvidenceAuthority,
    provenance: EvidenceProvenance,
    observed_at: Option<Timestamp>,
    valid_until: Option<Timestamp>,
    disposition: DecisionDisposition,
    competing: BoundedVec<CompetingEvidenceSummary, 4>,
}
~~~

`DecisionDisposition` distinguishes `Applied`, `Degraded`, `Expired`, `Suppressed`, `StaleSequence`, `WrongEpoch`, `AwaitingSnapshot`, `UnsupportedCapability`, and `EqualAuthorityConflict`. `CompetingEvidenceSummary` carries only observer, domain, authority, freshness, and a safe reason enum — never raw `cwd`, native IDs, matched screen text, payloads, diffs, or message bodies.

The `Explain` section in Agents detail answers "why is this `Unknown`/`Partial`/`Working`?" and displays sanitized diagnostics such as provider version, instance epoch, snapshot completeness, last reconcile, gaps/drops, and local override/manifest versions. It explains only Lens's own arbitration and never duplicates raw detection text from external runtimes.

## 9. Live Changes and Artifacts

The initial design never writes changes or artifacts to Session Metadata.

### 9.1 Change Attribution

~~~rust
enum Confidence {
    Exact,
    Observed,
    Inferred,
}

enum AttributionScope {
    Turn(TurnKey),
    Session(SessionKey),
    Workspace,
}
~~~

- `Exact`: vendor authoritative patch/file operations explicitly name both producer and path.
- `Observed`: direct Hooks unambiguously identify the producer but lack an authoritative final diff.
- `Inferred`: VCS/window heuristics, Bash, shell commands, unknown MCP tools, or workspace Git diffs.

Workspace scope must never masquerade as session attribution. When a stable `TurnKey` is absent, remain at `Session` or `Workspace` scope rather than binding to "the current turn."

### 9.2 Artifacts

Live artifacts are stored strictly in in-memory view state:

- stable/sanitized key;
- kind, title, and media type;
- safe workspace-relative path or opaque digest;
- producer `SessionKey`/`AgentKey`;
- optional `TurnKey`;
- observer, provenance, and confidence.

URLs must strip userinfo, query, and fragment components, restrict allowed schemes, and redact/hash path segments that could carry secrets. Assistant messages and tool outputs must never be retained solely to extract links.

When Lens exits, artifacts and changes disappear with in-memory state. Preserving them across restarts requires the follow-on history enhancement plan.

## 10. Core Interfaces

### 10.1 Dependency Direction

The core layer introduces traits only at true substitution boundaries: adapters, read-only providers, identity keying, metadata storage, and Hook live transport. Reducer, metadata projection, instance registry, and runtime orchestration remain concrete types without speculative traits for single-implementation internals.

~~~text
bounded Hook/provider input
→ CodeAgentAdapter
→ AgentObservation
→ ObservationEnvelope
→ AdapterRegistry validation
→ InstanceContract validation
→ ValidatedEnvelope

Hook emitter:
Validated EventEnvelope
→ ObservationDispatcher
   ├─ LiveObservationPublisher
   └─ SessionMetadataStore fallback

LiveObservationReceiver / ObservationProvider / SessionMetadataStore
→ AgentRuntimeCompletion
→ App::poll_background
→ AgentState
→ AgentViewState
→ UI
~~~

Invariants:

- Adapters perform only bounded decoding, identity keying, and normalization — they never connect to providers, write metadata, send IPC, or mutate `App` state.
- Providers run discovery, probing, reading, and subscription strictly inside the background runtime, never modifying Agents, external runtimes, or vendor configuration.
- `AdapterRegistry` and `InstanceRegistry` validate evidence domains and authority against observer, instance, epoch, and contract; only `ValidatedEnvelope` may enter persistence, transport, or the reducer.
- Transport handles only framing, peer verification, deadlines, and backpressure, with zero knowledge of session semantics.
- Metadata storage persists only bounded `SessionMetadata` and never receives raw payloads.
- `AgentState` is a pure, I/O-free deterministic reducer.
- The UI reads only `AgentViewState`.

### 10.2 CodeAgentAdapter

~~~rust
trait CodeAgentAdapter: Send + Sync {
    fn descriptor(&self) -> ObserverDescriptor;
    fn contract_template(
        &self,
        observer_version: Option<&str>,
    ) -> InstanceContractTemplate;
    fn decode(
        &self,
        input: AdapterInput<'_>,
        identity: &dyn IdentityKeyer,
    ) -> Result<DecodeOutcome, AdapterError>;
}

struct AdapterInput<'a> {
    delivery: AdapterDelivery,
    event_name: &'a str,
    observer_version: Option<&'a str>,
    observed_at: Timestamp,
    payload: &'a [u8],
}

enum AdapterDelivery {
    HookEvent,
    ProviderSnapshotItem,
    ProviderEvent,
}

enum DecodeOutcome {
    Observations(BoundedVec<AgentObservation, 8>),
    Ignore(IgnoreReason),
}

struct AdapterRegistry {
    adapters: BTreeMap<ObserverId, Arc<dyn CodeAgentAdapter>>,
}

impl AdapterRegistry {
    fn register(
        &mut self,
        adapter: Arc<dyn CodeAgentAdapter>,
    ) -> Result<(), DuplicateObserverId>;

    fn resolve(
        &self,
        observer: &ObserverId,
    ) -> Option<&dyn CodeAgentAdapter>;

    fn validate_envelope(
        &self,
        envelope: ObservationEnvelope,
        contract: &InstanceContract,
    ) -> Result<ValidatedEnvelope, ObservationError>;
}

struct ValidatedEnvelope {
    envelope: ObservationEnvelope,
    contract_revision: ContractRevision,
}
~~~

Callers cap `AdapterInput` at 64 KiB. `AdapterError` and `IgnoreReason` must be bounded, safely loggable enums that never include raw payloads, `cwd`, native IDs, or source error bodies. Core never receives raw JSON or source-specific enums.

`AdapterRegistry` is a concrete container, not another extension trait. Duplicate `ObserverId` registrations must be rejected; failed `resolve` calls return `UnknownObserver` with no fallback to a default decoder. `validate_envelope` performs structural validation of the envelope and observations first, then validates subject, scope, domain, support, authority, epoch, and destructive operations against the active `InstanceContract`. Adding a new Code Agent or aggregated entry point requires only implementing `CodeAgentAdapter` (and optionally `ObservationProvider`), without adding observer-specific branches to `AgentState`, `AgentRuntime`, or the UI. The production registry registers five explicitly approved real observers — `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and `herdr/cli-snapshot` (read-only snapshot provider gated by `HERDR_ENV` and `HERDR_SOCKET_PATH`) — and includes no default decoder or test adapter.

### 10.3 ObservationProvider

~~~rust
trait ObservationProvider: Send {
    fn observer_id(&self) -> ObserverId;

    fn discover(
        &mut self,
        selector: &WorkspaceSelector,
        limits: ProviderDiscoveryLimits,
        deadline: Instant,
    ) -> Result<Vec<ProviderInstance>, ProviderError>;

    fn probe(
        &mut self,
        instance: &ProviderInstance,
        deadline: Instant,
    ) -> Result<InstanceContract, ProviderError>;

    fn snapshot(
        &mut self,
        instance: &ProviderInstance,
        cursor: Option<&ProviderCursor>,
        limits: SnapshotLimits,
        deadline: Instant,
    ) -> Result<RawSnapshot, ProviderError>;

    fn next_event(
        &mut self,
        instance: &ProviderInstance,
        deadline: Instant,
    ) -> ProviderEventOutcome;

    fn begin_draining(&mut self);
}
~~~

`ObservationProvider` is the acquisition SPI; `CodeAgentAdapter` is the normalization SPI. Every `RawSnapshot` and `RawEvent` returned by a provider still passes through its corresponding adapter's bounded decoder before becoming an `ObservationEnvelope`. `ProviderInstance` carries only observer ID, opaque instance digest, version, endpoint kind, and a safe health summary — never exposing socket paths, raw `cwd`, tokens, or native IDs to `App` or the UI.

Providers must declare a read-only method allowlist. Aggregated terminal providers permit only design-approved read methods (`list`/`get`/`subscribe`, etc.); OpenCode/Codex providers likewise permit only design-approved `list`/`read`/`status`/`event` methods. Any `start`/`send`/`focus`/`resume`/config-mutation operation is forbidden on `ObservationProvider`.

The runtime enforces a 100 ms total budget and 10 ms per-operation deadline across `discover`/`probe`/`snapshot`/`reconcile`, polling one active instance per round-robin cycle and re-probing contracts every 30 seconds. Providers must honor deadlines cooperatively, and the runtime calls `begin_draining` on shutdown. A contract revision update first emits a `ContractUpdated` completion and then triggers a snapshot reconcile; `AgentState` re-validates lifecycle, activity, agent, turn, artifact, change, and presence evidence for that `observer + instance` source, revoking claims no longer backed by the new contract while preserving evidence from other sources.

### 10.4 IdentityKeyer

~~~rust
trait IdentityKeyer: Send + Sync {
    fn event_id(
        &self,
        observer: &ObserverId,
        instance: &ObserverInstanceId,
        epoch: &StreamEpoch,
        native_or_composite_id: SensitiveId<'_>,
    ) -> Result<EventId, IdentityError>;

    fn session_key(
        &self,
        subject: &SubjectNamespace,
        authority: &AuthorityId,
        native_id: SensitiveId<'_>,
    ) -> Result<SessionKey, IdentityError>;

    fn presence_ref(
        &self,
        observer: &ObserverId,
        instance: &ObserverInstanceId,
        native_presence_id: SensitiveId<'_>,
        subject_hint: Option<&SubjectNamespace>,
        workspace: Option<WorkspaceHint>,
    ) -> Result<PresenceRef, IdentityError>;

    fn agent_key(
        &self,
        session: &SessionKey,
        native_id: SensitiveId<'_>,
    ) -> Result<AgentKey, IdentityError>;

    fn turn_key(
        &self,
        session: &SessionKey,
        authority: &AuthorityId,
        native_id: SensitiveId<'_>,
    ) -> Result<TurnKey, IdentityError>;

    fn workspace_hint(
        &self,
        locator: SensitiveWorkspaceLocator<'_>,
    ) -> Result<WorkspaceHint, IdentityError>;
}
~~~

`SensitiveId` and `SensitiveWorkspaceLocator` do not implement `Debug`, `Display`, or `Serialize`. `IdentityKeyer` is the sole boundary where raw identities touch core; immediately upon successful return, the adapter must drop the raw values. Composite inputs to `event_id` may combine only bounded stable fields such as native delivery ID, event name, and provider cursor — never prompts, responses, wall-clock-only timestamps, or tool bodies.

### 10.5 SessionMetadataStore

~~~rust
struct MetadataLoadLimits {
    max_workspaces: usize,
    max_sessions: usize,
    max_total_bytes: usize,
}

struct MetadataSnapshot {
    workspaces: Vec<WorkspaceMetadata>,
    sessions: Vec<SessionMetadata>,
    truncated: bool,
    corrupt_records_ignored: u32,
}

trait SessionMetadataStore: Send + Sync {
    fn load_workspace(
        &self,
        selector: &WorkspaceSelector,
        limits: MetadataLoadLimits,
    ) -> Result<MetadataSnapshot, MetadataError>;

    fn merge(
        &self,
        delta: &SessionMetadataDelta,
        deadline: Instant,
    ) -> MetadataWriteOutcome;

    fn prune(
        &self,
        policy: &RetentionPolicy,
        budget: MaintenanceBudget,
    ) -> Result<PruneSummary, MetadataError>;
}
~~~

`load_workspace` must return a deterministically sorted snapshot and `truncated` flag within `MetadataLoadLimits`. `merge` never retries and returns `Updated`, `SkippedFresh`, `Contended`, `CapacityReached`, or `Failed`. `prune` may only be called by Lens's background runtime. `MetadataError` carries only a category and safe summary — never raw paths or file contents.

`SessionMetadataDelta` is produced exclusively by the pure function `project_metadata(&ValidatedEnvelope)`; adapters never construct metadata records directly.

~~~rust
fn project_metadata(
    envelope: &ValidatedEnvelope,
) -> BoundedVec<SessionMetadataDelta, 64>;
~~~

### 10.6 Live Transport and ObservationDispatcher

~~~rust
trait LiveObservationPublisher: Send + Sync {
    fn publish(
        &self,
        event: &EventEnvelope,
        deadline: Instant,
    ) -> PublishOutcome;
}

enum PublishOutcome {
    Accepted { receiver_generation: u64 },
    Partial { accepted: u16, attempted: u16 },
    Unavailable,
    NotMember,
    Busy,
    Incompatible,
    Rejected,
}

trait LiveObservationReceiver: Send {
    fn receive(&mut self, deadline: Instant) -> ReceiveOutcome;
    fn begin_draining(&mut self);
}

enum ReceiveOutcome {
    Event {
        receiver_generation: u64,
        event: EventEnvelope,
    },
    Idle,
    Closed,
    Rejected(TransportRejectReason),
}

enum DispatchOutcome {
    LiveAccepted { receiver_generation: u64 },
    Metadata(MetadataWriteOutcome),
    IgnoredNoSession,
    RejectedInvalid,
}

struct ObservationDispatcher<'a> {
    adapters: &'a AdapterRegistry,
    publisher: &'a dyn LiveObservationPublisher,
    metadata: &'a dyn SessionMetadataStore,
}

impl ObservationDispatcher<'_> {
    fn dispatch(
        &self,
        event: EventEnvelope,
        contract: &InstanceContract,
        deadline: Instant,
    ) -> DispatchOutcome;
}
~~~

`ObservationDispatcher` is a concrete type for the Hook emitter path, not a trait. Provider envelopes go straight through the same registry/contract validation inside `AgentRuntime` without passing through the metadata-fallback dispatcher. `dispatch(event, contract, deadline)` remains a single-deadline convenience entry point; Hooks call `dispatch_with_budget(event, contract, live_deadline, metadata_budget)` to keep live and fallback budgets independent. Fixed dispatch semantics:

1. Run `AdapterRegistry::validate_envelope`; on structural, epoch, or capability failure, return `RejectedInvalid`.
2. Attempt `LiveObservationPublisher.publish`, encoding only the validated `EventEnvelope` on the wire.
3. If all matching receivers return `Accepted`, return `LiveAccepted` without writing metadata from the emitter.
4. On `Partial` or any non-`Accepted` outcome, project deltas from `ValidatedEnvelope` via `project_metadata`, fold same-session facts from the Hook event into one delta, and invoke `SessionMetadataStore.merge`.
5. If no `SessionRef` is present, write no metadata and return `IgnoredNoSession`.
6. Every I/O failure produces a bounded outcome with zero panics, zero retries, and no impact on the Code Agent's exit status.

Emitter-side validation fails fast on malformed inputs but does not replace the trust boundary. Before returning `ACK_ACCEPTED`, `LiveObservationReceiver` must re-validate the envelope against current-user peer identity, install identity, `ObserverId`, `ObserverInstanceId`, epoch, and the active `InstanceContract`; install mismatch classifies as `StateRootMismatch`, and any other failure returns `Invalid`/`Rejected`. Authority claimed by the sender is never trusted unconditionally.

### 10.7 AgentRuntime

`AgentRuntime` is a concrete background runtime, not an extension SPI. It communicates with `App` strictly through bounded requests and completions:

~~~rust
enum AgentRuntimeRequest {
    SelectWorkspace {
        generation: u64,
        selector: WorkspaceSelector,
    },
    RefreshProviders {
        generation: u64,
    },
    PersistMetadata {
        generation: u64,
        delta: SessionMetadataDelta,
    },
    ScheduleExpiry {
        generation: u64,
        expiry: EvidenceExpiry,
    },
}

enum AgentRuntimeCompletion {
    MetadataLoaded {
        generation: u64,
        snapshot: MetadataSnapshot,
    },
    EnvelopeReceived {
        generation: u64,
        envelope: ValidatedEnvelope,
    },
    EvidenceExpired {
        generation: u64,
        keys: BoundedVec<EvidenceExpiryKey, 64>,
    },
    ProviderStatus {
        generation: u64,
        status: ProviderRuntimeStatus,
    },
    RuntimeStatus {
        generation: u64,
        status: AgentRuntimeStatus,
    },
}

impl AgentRuntimeHandle {
    fn submit(
        &self,
        request: AgentRuntimeRequest,
    ) -> Result<(), RuntimeBackpressure>;

    fn try_next(&self) -> Option<AgentRuntimeCompletion>;

    fn begin_shutdown(&self);
}
~~~

Both request and completion queues are bounded. `submit` never blocks the UI thread and immediately returns `RuntimeBackpressure` when full. `AgentRuntime` maintains a bounded task set and min-heap for provider connections, reconciles, and evidence expiry without adding timers to the UI thread. When evidence expires, it emits `EvidenceExpired`, allowing `App` to downgrade `Freshness`/`Activity` accurately even when no new Agent events arrive.

`App::poll_background` drains completions boundedly via `try_next`, checks `generation` first, and forwards envelopes and expiries to `AgentState`; completions from a stale workspace generation must never mutate current state. A provider queue drop must emit `ProviderStatus::GapDetected` and schedule a reconcile rather than merely incrementing a counter and continuing.

### 10.8 AgentState and AgentViewState

~~~rust
impl AgentState {
    fn bootstrap_metadata(
        &mut self,
        generation: u64,
        snapshot: MetadataSnapshot,
    ) -> ApplyResult;

    fn apply_envelope(
        &mut self,
        generation: u64,
        envelope: ValidatedEnvelope,
    ) -> ApplyResult;

    fn expire_evidence(
        &mut self,
        generation: u64,
        keys: &[EvidenceExpiryKey],
    ) -> ApplyResult;

    fn view(&self) -> AgentViewState;
}

struct ApplyResult {
    disposition: ApplyDisposition,
    changed: bool,
    metadata_deltas: BoundedVec<SessionMetadataDelta, 64>,
    expiry_updates: BoundedVec<EvidenceExpiryUpdate, 64>,
}

enum ApplyDisposition {
    Applied,
    Duplicate,
    StaleSequence,
    UnsequencedAfterSequenced,
    Expired,
    WrongGeneration,
    WrongEpoch,
    GapDetected,
    AwaitingSnapshot,
    UnsupportedCapability,
    EqualAuthorityConflict,
}
~~~

`AgentState` reads no files, touches no IPC, and calls no adapters. `apply_envelope` enforces the fixed acceptance order from §8.4 — snapshot/event reconciliation, idempotency, epoch/sequence, expiry, and authority rules — then atomically applies the bounded facts inside `EventEnvelope` with any-event session upsert and monotonic merge. `expire_evidence` removes only expired candidates and re-arbitrates without synthesizing terminal states. `App` forwards `ApplyResult.metadata_deltas` and `expiry_updates` back to `AgentRuntime` as bounded requests. The UI consumes only `AgentViewState`, which carries neither raw identities nor I/O handles.

### 10.9 InstanceContract and Dynamic Capabilities

~~~rust
struct InstanceContract {
    observer: ObserverId,
    instance: ObserverInstanceId,
    revision: ContractRevision,
    observer_version: Option<BoundedString>,
    subjects: BoundedVec<SubjectNamespace, 32>,
    acquisition: BoundedSet<AcquisitionMode>,
    capabilities: BoundedMap<EvidenceDomain, CapabilityClaim>,
    snapshot_semantics: SnapshotSemantics,
    stream_semantics: StreamSemantics,
    requires_instrumentation: bool,
    stability: InterfaceStability,
}

struct CapabilityClaim {
    support: CapabilitySupport,
    max_authority: EvidenceAuthority,
    provenance: EvidenceProvenance,
    reason: BoundedReason,
}

enum EvidenceProvenance {
    NativeControlPlane,
    InstrumentedHook,
    AggregatedHookAuthority,
    AggregatedScreenInference,
    ProcessPresence,
    VcsInference,
}

enum EvidenceAuthority {
    Authoritative,
    Observational,
    None,
}

enum AcquisitionMode {
    HookEvent,
    NativeSnapshot,
    NativeEventStream,
    AggregatedSnapshot,
    AggregatedEventStream,
    ProcessPresence,
}
~~~

`InstanceContract` is produced jointly from an adapter's static template and an actual provider/emitter probe; probing may only narrow the template, never widen it. Self-reported authority inside Hook payloads or remote provider responses is never trusted directly — it must be backed by local adapter/provider code and verified version mappings. Covered fields include:

- presence identity and liveness;
- `session_ref_events`;
- `agent_ref_events`;
- `native_session_start` / `session_end`;
- `native_turn_id` and `stable_turn_key_across_events`;
- `permission_events` and `tool_coverage`;
- `subagent_topology`;
- `change_evidence` and `artifact_evidence`;
- snapshot scope, completeness, and watermark;
- stream epoch, sequence, reset, and gap semantics;
- reload, trust, and instrumentation requirements;
- interface stability and live delivery.

`CapabilitySupport` is strictly `Confirmed`, `Partial`, `Unsupported`, or `Unknown`; `EvidenceAuthority` is strictly `Authoritative`, `Observational`, or `None`; `InterfaceStability` distinguishes at minimum `Stable`, `VersionedExperimental`, `PrivateExperimental`, and `Unknown`, each with a bounded reason. The contract defines the instance ceiling, while `AgentObservation.evidence` records the actual level of an individual fact, which must be equal to or lower than that ceiling.

Contracts are per-instance and updatable by revision. For example, in an aggregated runtime that combines screen inference with lifecycle hook authority, the server instance contract may declare "Activity up to `Authoritative`, with per-record authority/provenance flags," while each pane observation still emits an `Authoritative` or `Observational` `EvidenceClaim` according to its current flag. A hook clear or process takeover on a single pane alters only that pane's evidence without lifting the whole instance; only provider, manifest, or protocol version changes — or global semantic shifts — advance `ContractRevision`. A contract downgrade re-validates or expires affected evidence and triggers a snapshot reconcile without fabricating replacement states. Core and UI derive completeness strictly from `InstanceContract`, `EvidenceClaim`, and `DecisionTrace`, never branching on observer or subject names.

### 10.10 Integration Management Boundary

Real adapters may require `install`/`remove`/`status`/`doctor`/`reload`, but that control plane does not belong in `CodeAgentAdapter` or `ObservationProvider`. The core keeps an independent boundary without coupling installation management into the observation path:

- `ObservationProvider` must never implicitly install Hooks, modify configuration, or enable feature flags;
- `status`/`doctor` are read-only diagnostics that may produce a sanitized `IntegrationHealth`;
- `install`/`remove`/`reload` must be triggered by an explicit user action, generate a plan first, apply atomic merges with reversible backups, and preserve unrelated user configuration;
- executable assets ship with and are verified by the Latte Lens release — never downloaded dynamically from detection manifests or remote providers;
- `IntegrationHealth` may inform `InstanceContract`'s `requires_instrumentation` and availability, but may never fabricate `AgentObservation` facts.

This follows mature terminal runtimes' separation of detection, integration, and resume, while Lens provides no resume and keeps installation management decoupled from the reducer and runtime.

## 11. Current Implementation Boundary

The vendor-neutral core and five explicitly approved real observers are currently implemented and registered in the production registry: four hook/plugin adapters (`openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, and `bytedance/traex-hook`) plus the read-only snapshot provider `herdr/cli-snapshot` (gated at bootstrap by `HERDR_ENV` + `HERDR_SOCKET_PATH`). The four hook/plugin adapters share the same Hook CLI, exact-workspace routing, live fan-out, metadata fallback, `IdentityKeyer`, and bounded JSON safety boundary, while `herdr/cli-snapshot` enters the same `AdapterRegistry`, `InstanceContract`, and `AgentState` reducer via the `ObservationProvider` snapshot path. Core, runtime, and UI contain no observer-specific branches.

### 11.1 Codex Hooks

- The Codex adapter registers under `openai/codex-hook`, without creating a default decoder;
- `latte-lens hook --observer openai/codex-hook --event <Event> --workspace .` decodes Codex's official command-hook JSON;
- Supports `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `PostToolUse`, `SubagentStart`, `SubagentStop`, and `Stop`; `PreCompact`/`PostCompact` are safely ignored after bounded JSON validation;
- Never reads or persists `prompt`, `tool_input`, `tool_response`, `last_assistant_message`, `transcript_path`, `agent_transcript_path`, `model`, or raw `cwd`; Codex explicitly documents transcript formats as unstable interfaces;
- `session_id`, `turn_id`, `tool_use_id`, and `agent_id` cross only into `IdentityKeyer` for install-scoped HMAC derivation; core, metadata, IPC, and UI receive only stable digests;
- `SessionStart` proves `Lifecycle = Open`, whereas Codex has no `SessionEnd` Hook, so `Stop` completes only the turn and sets short-lived `Idle` evidence without ever ending the session;
- `PermissionRequest` proves only `Requested`; `PostToolUse` proves only completion of supported tools and never inspects tool results to guess success/failure. Because Codex documents that tool interception is incomplete, `Activity`, `Turn`, `Permission`, `Tool`, and `AgentTopology` all declare `Partial`;
- Activity evidence carries a 30-second lease; absent fresh Hooks, it falls back to `Unknown` rather than making a past `Working`/`Idle` permanent;
- `latte-lens hooks setup` is a standalone, explicit, reversible product command that semantically merges user-level `.codex/hooks.json` without modifying `config.toml`, project configuration, or Hook trust state. For full configuration, exact-workspace scoping, and recovery boundaries, see [Codex Hooks Integration](../integrations/codex-hooks.md) and [Code Agent Hook Setup and Recovery](../integrations/hook-setup.md).

`Partial` denotes concrete capability boundaries rather than vague degradation:

| Domain | Proven | Incomplete |
|---|---|---|
| Lifecycle | `SessionStart` proves `Open` | No `SessionEnd` or lifecycle snapshot; cannot confirm exit |
| Activity | Prompt/tool/permission/`Stop` events provide lease-backed state points | No current-state snapshot; missed Hooks fall back to `Unknown` |
| Turn | Observed turn hooks carry stable `turn_id` | No history/snapshot; cannot recover unobserved turns |
| Permission | `PermissionRequest` proves `Requested` | Does not expose allow/deny/cancel resolution |
| Tool | Pre/Post for intercepted tools prove `Started`/`Completed` | Codex tool interception is incomplete; does not infer success/failure or recover missed events |
| AgentTopology | `SubagentStart`/`Stop` prove direct starts/stops | No topology snapshot; cannot recover pre-existing or missed subagents |

`Change` and `Artifact` are currently `Unsupported`; the Codex Hook adapter never reads diffs, file contents, or artifacts. `Snapshot` and replayable streams are likewise `Unsupported`, so process restarts recover only metadata summaries and not live timelines.

Verification covers adapter unit tests, official release-doc shape fixtures, production registry contracts, offline metadata-fallback CLI E2E, and live E2E from a `latte-lens hook` subprocess to a running receiver. All process-level tests isolate `HOME`, state root, runtime root, and workspace, and run byte-canary scans for prompts, transcripts, raw `cwd`, and native IDs; they never read or modify real user Codex configuration. `make codex-hooks-canary` additionally verifies final `SessionStart` wiring using an isolated `CODEX_HOME`, a loopback mock Responses provider, and a locally installed Codex binary; that canary is `#[ignore]` by default, excluded from regular CI, and does not substitute for a full turn/tool/subagent compatibility matrix.

Future single-agent or aggregated-runtime integrations must remain independent work items wired solely through `CodeAgentAdapter`, optional `ObservationProvider`, `LiveObservationPublisher`, and the separate installer boundary, with no observer- or subject-specific branches in `AgentState` or the UI.

#### Codex Configuration Contract

After interactive confirmation or `-y` automation confirmation, `latte-lens hooks setup` merges the following command Hooks into `$CODEX_HOME/hooks.json` (or `$HOME/.codex/hooks.json` when `CODEX_HOME` is unset). Setup preserves unrelated fields and handlers and restores from a transactional backup on failure. For manual verification in an isolated Codex config directory, each event can also be configured directly as:

~~~text
latte-lens hook --observer openai/codex-hook --event SessionStart --workspace .
latte-lens hook --observer openai/codex-hook --event UserPromptSubmit --workspace .
latte-lens hook --observer openai/codex-hook --event PreToolUse --workspace .
latte-lens hook --observer openai/codex-hook --event PermissionRequest --workspace .
latte-lens hook --observer openai/codex-hook --event PostToolUse --workspace .
latte-lens hook --observer openai/codex-hook --event SubagentStart --workspace .
latte-lens hook --observer openai/codex-hook --event SubagentStop --workspace .
latte-lens hook --observer openai/codex-hook --event Stop --workspace .
~~~

Codex executes hook commands in the session `cwd`, which is the directory selected by `codex -C <path>`. Every command must therefore pass `--workspace .` explicitly: this binds the Hook to the exact directory chosen by `-C` without writing raw `cwd` values into configuration. Both Lens and the Hook CLI use their exact canonical startup directory as the workspace, so live observation triggers only when both directories match identically. Multiple Codex sessions in the same directory still appear independently via their distinct `SessionKey`s. Hooks must keep stdout/stderr empty and always fail open; a 1-second configured timeout is recommended while internal live and metadata budgets remain capped at 5 ms and 2 ms respectively.

### 11.2 Claude Code Hooks

The Claude Code adapter registers under observer `anthropic/claude-code-hook` and supports the following official command-hook events:

- `SessionStart`, `SessionEnd`;
- `UserPromptSubmit`, `Stop`, `StopFailure`;
- `PreToolUse`, `PostToolUse`, `PostToolUseFailure`;
- `PermissionRequest`, `PermissionDenied`;
- `SubagentStart`, `SubagentStop`.

`PreCompact` and `PostCompact` are safely ignored after bounded JSON validation; any other undeclared event returns `UnsupportedEvent` without speculative mapping. The adapter reads only `session_id`, optional `prompt_id`, `tool_use_id`, `agent_id`, `agent_type`, `source`, `trigger`, and `tool_name`. `prompt`, `tool_input`, `tool_response`, `error`, `error_details`, `reason`, `last_assistant_message`, `transcript_path`, `agent_transcript_path`, `model`, `permission_mode`, and raw `cwd` are syntax-validated and skipped.

| Domain | Support | Evidence boundary |
|---|---|---|
| Session | Confirmed | Every supported Hook carries `session_id` |
| Lifecycle | Confirmed | `SessionStart`/`SessionEnd` prove `Open`/`Ended` respectively |
| Activity | Partial | Event-driven state points with a 30 s lease only; no current-state snapshot |
| Turn | Partial | `prompt_id` is available starting in Claude Code 2.1.196; older versions and missed events cannot recover turns |
| Permission | Partial | Observes `Requested` and auto-mode `Denied`, not interactive user allow/deny/cancel decisions |
| Tool | Confirmed | `PreToolUse`, `PostToolUse`, and `PostToolUseFailure` prove `Started`/`Completed`/`Failed` |
| AgentTopology | Partial | `SubagentStart`/`Stop` are incremental events with no topology snapshot |

`Change`, `Artifact`, `Snapshot`, and replayable streams are currently `Unsupported`. `Stop` and `StopFailure` only complete or fail the current turn and emit short-lived `Idle` evidence; only `SessionEnd` ends the session. When `prompt_id` is absent, `UserPromptSubmit` emits only `UnattributedEvidence`, and `Stop`/`StopFailure` never fabricate a `TurnKey` or close an arbitrary turn.

Claude Code command Hooks expose `${CLAUDE_PROJECT_DIR}` as the session project root. Configuration must pass it via exec-form `args` to `--workspace` so that a mid-session `cd` does not misattribute the Agent to a different Lens workspace. `latte-lens hooks setup` semantically merges user-level `~/.claude/settings.json` or `$CLAUDE_CONFIG_DIR/settings.json`, without touching project `.claude/settings.json` or `.claude/settings.local.json`. For full configuration and recovery boundaries, see [Claude Code Hooks Integration](../integrations/claude-code-hooks.md) and [Code Agent Hook Setup and Recovery](../integrations/hook-setup.md).

Verification covers official-doc shape unit tests, production registry contracts, final-binary exact-workspace offline/live E2E, and `make claude-hooks-canary`. The canary uses an isolated `HOME`, an explicit temporary settings file, a dummy API key, a loopback failure backend, and a locally installed Claude CLI; it proves only end-to-end `SessionStart` wiring and not the full event/version/platform matrix.

### 11.3 OpenCode Plugins

The OpenCode adapter registers under observer `opencode/plugin`. A local JavaScript bridge obtains the exact `directory` from the official plugin context, trims native events down to bounded identity/state fields, and invokes the same `latte-lens hook`:

- `session.created`, `session.updated`, and `session.deleted` map to `Session`/`Lifecycle`;
- `session.status` (`busy`/`retry`/`idle`) maps to authoritative `Activity`; `session.idle` is not double-forwarded because it immediately follows `status: idle`;
- user `message.updated` opens a `Turn`, `status: idle` completes the associated turn, and `session.error` fails only the current turn;
- `permission.asked`/`permission.replied` map to `Requested`, `Granted`, and `Denied`;
- `tool.execute.before`/`tool.execute.after` map to `Started`/`Completed`, while tool-error `message.part.updated` supplies `Failed`;
- child session `parentID` maps to subagent `Observed`/`Released` under the parent session.

| Domain | Support | Evidence boundary |
|---|---|---|
| Session | Confirmed | Supported native events carry `sessionID` |
| Lifecycle | Confirmed | `session.created`/`session.deleted` are native lifecycle boundaries |
| Activity | Confirmed | `session.status` explicitly distinguishes `busy`/`retry`/`idle` |
| Turn | Partial | Completion/failure relies on in-plugin user-message correlation with no turn snapshot |
| Permission | Partial | Interactive `asked`/`replied` are visible; rule-based auto-decisions are not |
| Tool | Confirmed | `before`/`after` and error parts cover start plus success/failure terminal states |
| AgentTopology | Partial | `parentID` is authoritative, but no existing topology snapshot is available |

The plugin never forwards prompts/messages, titles, models, tool args/outputs, permission patterns/metadata, error text, diffs/file paths, or raw directory/worktree strings. Because `session.diff` represents a current snapshot while the Hook reducer's `Change` semantics are incremental, `Change` remains `Unsupported` to avoid double-counting repeated snapshots until an OpenCode read-only provider/snapshot slice lands. `Artifact`, `Snapshot`, and replayable streams are likewise `Unsupported`.

The plugin spawns `latte-lens hook` with a shell-free argument array, discards stdout/stderr, enforces a 1-second timeout, and always fails open. `latte-lens hooks setup` installs or upgrades user-level `~/.config/opencode/plugins/latte-lens.js` while refusing to overwrite an unrecognized file at that path. For full installation, exact-workspace, multi-session/multi-Lens behavior, and data boundaries, see [OpenCode Plugin Integration](../integrations/opencode-plugins.md). Verification covers adapter unit tests, production registry contracts, final-binary exact-workspace offline/live E2E, and `make opencode-plugin-canary`; the live canary uses an isolated `HOME`, a temporary local plugin, and a loopback server to create an empty session without reading user config, calling models, or accessing public networks.

### 11.4 TraeX Hooks

The TraeX adapter registers under its own observer `bytedance/traex-hook` and subject `bytedance/traex`. Partial structural similarity to Codex Hooks does not prove identity equivalence: native sessions must never merge across namespaces, and TraeX declares its contract, authority, instance, and epoch independently.

- `SessionStart` / `SessionEnd` map to `Lifecycle` `Open` / `Ended`;
- `UserPromptSubmit` / `Stop` map to `Turn` `Started` / `Completed`;
- `PreToolUse` / `PostToolUse` / `PostToolUseFailure` map to `Tool` `Started` / `Completed` / `Failed`;
- `PermissionRequest` maps only to `Requested` without inferring the final decision;
- `SubagentStart` / `SubagentStop` map to `Agent` `Observed` / `Released`;
- `Notification`, `PreCompact`, and `PostCompact` are ignored after bounded JSON validation.

| Domain | Support | Evidence boundary |
|---|---|---|
| Session | Confirmed | Every supported event carries `session_id` |
| Lifecycle | Confirmed | `SessionStart`/`SessionEnd` are native lifecycle boundaries |
| Activity | Partial | Event-driven state with a 30 s lease only; no current-state snapshot |
| Turn | Partial | Turn-scoped Hooks carry `turn_id`, but missed events and historical turns cannot be recovered |
| Permission | Partial | Observes `Requested` only; does not expose allow/deny/cancel resolution |
| Tool | Confirmed | Pre, successful Post, and failed Post cover start and both terminal states |
| AgentTopology | Partial | Incremental start/stop only; no topology snapshot |

The adapter selectively reads only bounded identity/state fields; prompts, tool inputs/outputs, error text, assistant messages, transcripts, thread names, models, permission modes, and raw `cwd` never enter core, IPC, or metadata. Interface stability is declared `PrivateExperimental`, and `Change`, `Artifact`, `Snapshot`, and replayable streams remain `Unsupported`.

User-level configuration uses `$HOME/.trae/hooks.json`; when `.trae` already exists, `latte-lens hooks setup` semantically merges the complete handler set. Project-level configuration may still use workspace `.trae/hooks.json`. Each handler runs `latte-lens hook --observer bytedance/traex-hook --event <Event> --workspace .` in the session workspace. For full setup, trust, exact-workspace, and version details, see [TraeX Hooks Integration](../integrations/traex-hooks.md). Verification covers adapter unit tests, production registry contracts, final-binary offline/live exact-workspace E2E, and `make traex-hooks-canary TRAEX_BIN=/path/to/traex`; the canary proves only `SessionStart` wiring for the specified TraeX binary.

### 11.5 Herdr Read-Only Snapshot Provider

The Herdr observation bridge registers under observer `herdr/cli-snapshot` (`HerdrSnapshotProvider` + `herdr` adapter) and is activated in production bootstrap only when both `HERDR_ENV == "1"` and `HERDR_SOCKET_PATH` is non-empty. **S1 is implemented** (adapter, polling provider, Observational Activity fallback arbitration, production registry registration, and full contract/reducer/headless tests); **S2** (`state_change_seq` differential event stream) and **S3** (public stream API, privacy-reviewed `terminal_title` presentation evidence, remote `--machine` scope) are not yet implemented.

- Executes only the read-only `argv` allowlist `herdr agent list` and `herdr --version` (no shell, 2 s timeout, 128 KiB / 64-entry caps, `AcquisitionMode::AggregatedSnapshot`, `InterfaceStability::VersionedExperimental`, `requires_instrumentation = false`);
- Maps `claude` → `anthropic/claude-code`, `codex` → `openai/codex`, and `opencode` → `opencode/opencode`, reusing the exact byte-identical `AuthorityId` constants of the corresponding direct Hook adapters so native session UUIDs merge provably onto the same `SessionKey`; unmapped agent names emit unattributed `Presence` only;
- Declares `Presence` (`Confirmed`, `Authoritative` scoped to this local server's agent panes), `Session` (`Partial`, entering as `DiscoveredMidSession` when first seen via snapshot), and `Activity` (`Partial`, `Observational` with provenance `AggregatedScreenInference` and a 60 s lease); `Lifecycle`, `Turn`, `Permission`, `Tool`, `AgentTopology`, `Change`, and `Artifact` remain `Unsupported`;
- Participates in `Activity` arbitration via the bounded Observational fallback rule: unexpired `Authoritative` Hook evidence always wins (recording Herdr in `DecisionTrace.competing`), while Herdr's `Observational` evidence wins only when no unexpired `Authoritative` candidate exists;
- Excludes `terminal_title`/`terminal_title_stripped` and remote `--machine` sessions, filters facts by exact `WorkspaceSelector` at snapshot delivery, and signals server restarts (`state_change_seq` regression or version change) via a two-beat `Unavailable` → `probe()` revision bump mechanism.

For full field mappings, arbitration rules, polling behavior, and phased milestones, see [Herdr Read-Only Observation Provider Design](./herdr-observation-provider.md).

## 12. Latte Lens Module Layout

~~~text
src/
  main.rs                  latte-lens CLI, fail-open hook subcommand, and TUI startup dispatch
  agent/
    mod.rs                 Public agent module exports and production adapter registry assembly
    bounded.rs             Fixed-capacity BoundedString and BoundedVec privacy/memory primitives
    error.rs               Typed adapter, IPC, metadata, and provider error enums
    model.rs               AgentObservation and Session/Agent/Turn/Change/Artifact types
    envelope.rs            SnapshotEnvelope/EventEnvelope/StreamRef
    adapter.rs             CodeAgentAdapter/AdapterRegistry contract
    hook_setup.rs          User-level hook config transactions, two-layer backups, rollback, and recovery
    codex.rs               Codex command-hook bounded decode and normalization
    claude.rs              Claude Code command-hook bounded decode and normalization
    opencode.rs            OpenCode plugin-event bounded decode and normalization
    traex.rs               TraeX command-hook bounded decode and normalization
    herdr.rs               Herdr CLI snapshot bounded decode, SubjectNamespace mapping, and normalization
    herdr_provider.rs      Read-only HerdrSnapshotProvider polling, bounded cache, and two-beat reset
    hook_json.rs           Shared bounded selective JSON reader for vendor hooks and snapshots
    provider.rs            ObservationProvider and provider instance lifecycle
    contract.rs            InstanceContract/CapabilityClaim
    identity.rs            IdentityKeyer and SessionKey/AgentKey/TurnKey
    crypto.rs              SHA-256/HMAC and install-scoped identity
    workspace.rs           Canonical exact-directory identity
    live.rs                Receiver registry, lease/TTL, and multi-Lens fan-out
    hook.rs                Generic Hook invocation → adapter → dispatcher
    bootstrap.rs           Production AgentRuntime/IPC startup wiring
    dispatcher.rs          Live-first and metadata-fallback routing
    state.rs               Snapshot/event reconciliation and evidence arbitration
    explain.rs             Bounded DecisionTrace
    runtime.rs             Bounded request/completion, provider, expiry, and generation management
    metadata.rs            Metadata model, state root, store, and retention
    transport.rs           Frame/ACK, in-memory, Unix socket, and Windows named pipe
  bin/
    agent_observability_harness.rs
                           Required-feature synthetic PTY binary
scripts/
  agent_e2e_tui.py         POSIX current-screen journey from metadata-only to live
~~~

Integration rules:

- `AgentRuntime` is independent of the existing serialized `WorkerRuntime`.
- Use bounded channels — never copy `SearchRuntime`'s unbounded channel.
- `App::poll_background` is the sole reducer mutation seam.
- Workspace switches increment `generation`; stale IPC and runtime results are rejected before mutation.
- Provider instances use independent epochs; `Gap`, `Reset`, and reconnects must reconcile.
- `src/ui.rs` consumes only `AgentViewState`.
- `RepoPath` owns safe relative paths across nested repositories.
- `FakeAdapter`, `FakeProvider`, `InMemoryMetadataStore`, and `FakePublisher` live strictly under `tests/support`.
- Do not create production `adapters/` or `vendors/` directories.

## 13. Security and Privacy

- Metadata-only by default.
- Install-scoped secrets are used solely for HMAC identity keying (`0600` / current-user ACL).
- Unified state root priority: `LATTE_LENS_STATE_DIR` → `LATTE_HOME/lens/state` → `<user-home>/.latte/lens/state`.
- Hook CLI and Lens must resolve the same root identity for a given install ID; mismatches reject merges and report `StateRootMismatch`.
- Unified runtime root priority: `LATTE_LENS_RUNTIME_DIR` → `$XDG_RUNTIME_DIR/latte-lens` → current-user `$TMPDIR`; receiver manifests and endpoints never enter durable state.
- IPC verifies current-user peer identity, protocol version, receiver generation, and workspace membership.
- Hard caps: 4 KiB per IPC message, 64 KiB on stdin.
- Hard provider caps: 64 KiB decode input per item; 256 items / 256 KiB default per snapshot, marking `Truncated` explicitly when exceeded.
- Providers enforce a read-only method allowlist and never call `start`, `send`, `focus`, `resume`, or config-mutation APIs.
- Hard metadata file cap: 4 KiB; bounded startup scan and entry counts.
- Reject symlinks, reparse points, network shares, and special files.
- Never log raw `cwd` or native IDs.
- Hook CLI logs and stdout/stderr remain strictly empty.
- Lens TUI performs no direct file or IPC I/O.

## 14. Phased Implementation

### C0: Core Contracts

Deliverables:

- `AgentObservation`, `ObservationEnvelope`, `SubjectNamespace`/`ObserverId`, and all reference types;
- `CodeAgentAdapter`, `ObservationProvider`, `InstanceContract`, `IdentityKeyer`, `SessionMetadataStore`, and live transport traits;
- `ObservationDispatcher`, `AgentRuntime` request/completion types, and `AgentState`/`AgentViewState` signatures;
- Fake implementations and synthetic fixtures under `tests/support`;
- Production `agent-observability` enabled by default; synthetic harness built only behind a required test feature.

Acceptance:

- `FakeAdapter` can output only bounded `AgentObservation` facts or `Ignore`; `FakeProvider` can output only bounded raw snapshots/events;
- `AdapterRegistry` rejects duplicate `ObserverId`s, and unknown `ObserverId`s never fall back to a default decoder;
- `InstanceContract` caps per-instance support/authority, and `EvidenceClaim` cannot exceed it;
- `SubjectNamespace` and `ObserverId` stay separate; the same native session merges across observers only when identity namespace and authority are provably identical;
- Adapters cannot bypass `IdentityKeyer` to inject raw identities into the core model;
- `AgentState` has no dependency on adapters, filesystem, IPC, or UI;
- UI entry points accept only `AgentViewState`;
- The production registry contains only the five explicitly approved real observers (`openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and the `HERDR_ENV` + `HERDR_SOCKET_PATH`-gated `herdr/cli-snapshot` read-only snapshot provider), with no fake or default decoder.

### C1: Domain State and Metadata

Deliverables:

- Identity and HMAC keying;
- Filesystem store for `SessionMetadata`/`WorkspaceMetadata`;
- `project_metadata` and `ObservationDispatcher`;
- Any-event session upsert and monotonic merge;
- Bounded caps and retention model;
- `MetadataOnly` → `LiveObserved` transition;
- Separation of lifecycle, activity, freshness, turn, and session;
- Per-domain evidence candidates, tombstones, `DecisionTrace`, and expiry arbitration.

Acceptance:

- Any synthetic observation class (`SessionStart`, `Prompt`, `Tool`, `Stop`, `SubagentStart`) can establish a session independently;
- Mid-session discovery never fabricates `started_at`;
- Accepted live deliveries do not write metadata from the dispatcher;
- `Unavailable`/`Busy`/`Incompatible` paths fall back to updating metadata;
- Equal-authority conflicts fall back to `Unknown`/`Partial` without last-write-wins by observer name;
- Concurrent/out-of-order merges, 32-agent truncation, and corruption/lock-timeout fail-open behavior pass;
- Metadata privacy byte scans pass.

### C2: Live Transport, Provider Runtime, and Agents UI

Deliverables:

- Current-user-only IPC;
- `ObservationFrame`, bounded queues, and ACKs;
- Provider `discover`/`probe`/`snapshot`/`subscribe`/`reconcile`;
- `AgentRuntime` generation, epoch, backpressure, expiry, and draining;
- Wiring `AgentState` into `App::poll_background`;
- Agents list and detail views.

Acceptance:

- In-memory publisher/receiver and loopback IPC both pass the same contract suite;
- Synthetic observations flow into the UI when Lens is running and write only metadata when Lens is absent;
- `Busy`/drops transition completeness to `LivePartial`;
- `Complete` snapshots tombstone missing evidence within their declared scope, while `Partial`/`Truncated` snapshots never delete;
- `Gap`/`Reset`/epoch changes enter `Reconciling` and return to `Current` after a fresh snapshot completes;
- `EvidenceExpired` drives `Freshness`/`Activity` degradation even when no new events arrive;
- `Explain` displays winning observer, authority, provenance, expiry, and gap/reconcile details without raw payloads;
- Workspace switches reject stale generations;
- After a Lens crash, the dispatcher restores the metadata fallback path;
- No test launches or modifies any real Code Agent.

Following C0–C2, five explicitly approved real observers have been registered as independent slices without changing the core's vendor-neutral contract: the four hook/plugin adapters (`openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, and `bytedance/traex-hook`) plus the S1 read-only snapshot provider `herdr/cli-snapshot` (gated by `HERDR_ENV` + `HERDR_SOCKET_PATH`; see [Herdr Read-Only Observation Provider Design](./herdr-observation-provider.md)). Further real integrations still require standalone designs, permission approval, and verification plans. Recommended next verification order: complete turn/tool/subagent compatibility matrices for the four hook/plugin adapters → Herdr S2 differential event stream (`state_change_seq`) → OpenCode read-only provider/snapshot vertical slice → Codex app-server read-only enrichment. Neither the OpenCode plugin-event slice nor the Herdr S1 snapshot provider replaces single-agent native providers or adapters.

### History Enhancement Plan: Optional Durable Event History

If offline changes/artifacts, full replay, or cross-restart timelines are needed later, design them separately as a history enhancement plan covering:

- Hook offline event spool;
- Lens-online batch spool;
- Event checkpoint/snapshot;
- Sealed compression;
- Retention, quotas, and GC;
- Crash recovery;
- Durable multi-consumer history API.

That history enhancement plan must define its own protocol and storage layout rather than turning the initial Session Metadata files into an unbounded event log.

## 15. Test Matrix

Project-wide blocking gates are governed by [Latte Lens Project Test Gates](../testing/test-gates.md), where production E2E coverage for Files and Git Changes is always retained. This section enumerates Agent-domain test coverage; tier ownership, the fake-only E2E harness, phased entry criteria, and test-card templates are governed by [Code Agent Observability Test Gates](../testing/code-agent-observability-test-gates.md). C0–C2 never launch or modify any real Code Agent.

### 15.1 Interface Contracts

- `FakeAdapter`, `FakeProvider`, `InMemoryMetadataStore`, and `FakePublisher` pass contract tests.
- `AdapterRegistry` `register`/`resolve` and duplicate/unknown observer handling are deterministic.
- `InstanceRegistry` revision updates, epoch changes, and contract downgrades are deterministic.
- `AdapterError` and `IgnoreReason` leak zero raw payloads.
- `AgentObservation` carries no transport or source-specific fields.
- `SubjectNamespace`/`ObserverId` separation: both provable cross-observer merges and unprovable non-merges for the same subject native ID are tested.
- `ObservationDispatcher` routing table for `Accepted`, fallback, and no-session outcomes.
- `AgentState` and `project_metadata` produce deterministic outputs for identical inputs.
- Production builds register only the five explicitly approved real observers (`openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and the `HERDR_ENV` + `HERDR_SOCKET_PATH`-gated `herdr/cli-snapshot` read-only snapshot provider).

### 15.2 Metadata

- Any synthetic observation with a stable `SessionRef` creates a session.
- `SessionStart` confirmation vs mid-session discovery.
- `first = min`, `last = max`, and `Unknown` never overwriting `Known`.
- Post-terminal revival.
- `AgentKey` merge, parent correction, and 32-agent / 4-observer truncation.
- 2-second write throttling and immediate structural-event writes.
- 2 ms lock-timeout fail-open behavior.
- Temp/replace crash safety and checksum corruption handling.
- 4 KiB / 256 / 4096 capacity caps.
- Ended and non-terminal retention windows.
- Exact-workspace isolation, canonical alias deduplication, and no cross-discovery between parent and child directories.

### 15.3 IPC

- Test-only emitter executed as a real subprocess with the exact CLI command, verifying stdin/stdout/stderr/exit status and the 5 ms total budget.
- Absent endpoint.
- Partial/oversized frames, connect/ACK timeouts, and missing/malformed ACKs.
- `Accepted`/`NotMember`/`Busy`/`VersionMismatch`/`Invalid`.
- Queue-256 backpressure.
- Idempotency between lost ACKs and fallback metadata writes.
- Session identity reported before activity; consistent `EventId`, receiver generation, and sequence correlation.
- Lens draining and crash handling.
- Peer identity and ACL checks.
- Workspace membership checks.
- `A → B → A` generation races.

### 15.4 Provider and Reconciliation

- Contract fixtures for subscribe-before-snapshot, watermark-then-subscribe, and atomic handshakes.
- `Complete`/`Partial`/`Truncated` snapshot scope and tombstones.
- Provider snapshot limits (64 items / 64 KiB per chunk, 256 items / 256 KiB aggregate), chunk ordering, and cancellation.
- Reconnect/epoch change, `Reset`, `Gap`, sequence discontinuity, and decode/version failures.
- Provider queue drops must trigger `Reconciling` and never continue claiming `Complete`.
- Per-instance capability/authority upgrades and downgrades.
- Aggregated terminal-runtime fixtures: presence, optional session identity, and per-pane activity authority.
- Read-only method allowlist rejecting `start`/`send`/`focus`/`resume`/config-mutation calls.

### 15.5 Reducer / UI

- `MetadataOnly` never displays `Working`.
- Live events promote rows to `LiveObserved`.
- `Lifecycle`, `Activity`, and `Freshness` remain independent; TTL only degrades `Freshness` to `Stale` and `Activity` to `Unknown`.
- Idle/stale/revival transitions and expiry timers with no new events.
- `Stop` affects turns only.
- Unattributed `Stop` never closes an arbitrary turn.
- Equal-authority conflicts render `Unknown`/`Partial` with a `DecisionTrace`.
- `known`/`live`/`visible`/`completeness`/`truncated` counts and flags.
- Per-observer aggregation of `observing_since`, snapshot, reconcile, gap, and drop coverage.
- Live changes/artifacts do not pretend to survive Lens exit.
- Dropped counters render `LivePartial`.

### 15.6 Privacy

Search metadata, IPC/provider fixtures, `DecisionTrace`, and logs for canary sentinels covering:

- prompt;
- response;
- tool input/output;
- command;
- transcript;
- source/diff;
- raw `cwd` / native IDs;
- auth/env/token.

None may appear anywhere.

### 15.7 Platforms

| Target | Metadata | IPC | Provider contracts | Core contracts | Package |
|---|---|---|---|---|---|
| Linux x86_64 | required | Unix required | required | required | required |
| Linux arm64 | required | Unix required | required | required | required |
| macOS x86_64 | required | Unix required | required | required | required |
| macOS arm64 | required | Unix required | required | required | required |
| Windows x86_64 | required | named pipe required | required | required | required |

Run `make ci` at every phase, `make coverage` when production logic changes, and `make package-smoke` when CLI or packaging changes.

### 15.8 E2E Evidence and Isolation

- Hook process, loopback ingress, headless reducer/view, and PTY presentation are verified in separate tiers; PTY screen text is never treated as proof of Hook receipt.
- Every runner first passes `--self-test` for its sandbox, recorder, watchdog, and cleanup hooks.
- `HOME`, XDG directories, state/runtime roots, and workspaces are fully isolated; real user Lens and Agent configs must retain identical digests (or identical "absent" state) before and after every run.
- Every CI run emits a bounded structured summary; failures additionally capture sanitized events, screen/terminal tails, and cleanup receipts.
- Real integration canaries run strictly under an isolated `HOME`, local mock backends, and first-party structured lifecycle surfaces — never with real accounts, tokens, or developer daily configs.

## 16. Decision Log

1. Both Hook/plugin payloads and provider snapshots/events must normalize through `CodeAgentAdapter` into `AgentObservation`; Lens never starts Agents, attaches to them, or calls provider control APIs.
2. `SubjectNamespace` identifies the observed product and `ObserverId` identifies the evidence entry point; the two must never be collapsed.
3. Session identity merges across observers only when subject, authority, and native identity are provably identical; pane, `cwd`, and recent activity never participate in speculative merges.
4. `SessionLifecycle`, `ActivityState`, `ObservationFreshness`, `Discovery`, and `ObservationMode` are independent; TTL never synthesizes terminal states.
5. The initial design persists only bounded Session Metadata, never full `AgentObservation`, `SnapshotEnvelope`, `EventEnvelope`, or `DecisionTrace` records.
6. Live Hook events travel over local IPC; read-only providers run snapshot-first + event reconciliation inside `AgentRuntime`; both feed only the bounded in-memory reducer.
7. When Lens is offline or Hook IPC fails, `ObservationDispatcher` updates only metadata; providers do not run when Lens is offline.
8. `SessionStart` is strengthening evidence, not the sole entry point for session creation; any `Upsert` carrying a stable `SessionRef` may create a `DiscoveredMidSession` row.
9. `MetadataOnly` cannot prove `Working`/`Open` and cannot supply turn, change, or artifact history.
10. Providers declare per-instance capabilities via `InstanceContract`; individual `EvidenceClaim`s may only downgrade and never exceed contract authority.
11. `Complete` snapshots tombstone missing evidence for that observer only within the declared scope; `Partial`/`Truncated` snapshots never delete.
12. `Gap`, `Reset`, epoch changes, provider queue drops, or reconnects force `Reconciling`; `Current`/`Complete` must not be claimed before a fresh snapshot finishes.
13. Native session and agent IDs are persisted only as install-scoped HMAC stable keys.
14. One overwrite-in-place metadata file per session, capped at 4 KiB / 32 agents / 4 observers.
15. High-frequency activity writes coalesce on a 2-second interval; structural events attempt immediate updates.
16. Metadata is advisory and fail-open; per-update `fsync` is skipped so Agents are never blocked.
17. Each Lens instance owns an independent receiver lease; Hooks fan out by keyed workspace membership to at most 16 matching receivers. Multiple Code Agents in the same workspace still isolate by `SessionKey`/`AgentKey`.
18. `Stop` ends only turns; `SessionEnd`, failure terminals, and lease evidence are handled separately.
19. Changes and artifacts live solely in memory with `Exact`/`Observed`/`Inferred` confidence and observer provenance.
20. `PreviewProvider` handles only safe workspace file previews and never carries Agent or provider live state.
21. Durable spooling, compression, checkpointing, and long-term history belong to the history enhancement plan; the metadata index must never turn into an unbounded log.
22. The production registry currently registers five explicitly approved real observers: `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook` (recorded retroactively in this entry), and `herdr/cli-snapshot` (read-only snapshot provider gated at bootstrap by `HERDR_ENV` + `HERDR_SOCKET_PATH`, see [Herdr Read-Only Observation Provider Design](./herdr-observation-provider.md)). Test fakes, default decoders, and any other unapproved production adapters or providers are excluded.

## 17. Risks and Open Questions

### 17.1 Key Risks

- Metadata file `stat`/lock/replace operations may jitter under high frequency or slow disks.
- The 2-second write throttle can expose a slightly stale `last_observed_at` when Lens starts.
- `MetadataOnly` cannot tell whether an idle session is still running.
- When Lens is online but its queue fills, live changes and artifacts may be dropped.
- Multi-Lens fan-out shares the 5 ms total budget; slow receivers may receive only later metadata summaries and cannot recover dropped live details.
- Synthetic contract tests validate only core behavior and do not prove compatibility with any real Code Agent.
- Future adapters/providers may lack stable session, agent, or turn identities, forcing `InstanceContract` to stay `Partial`/`Unknown` and potentially yielding unmerged rows for the same real session.
- A provider's `list` and `subscribe` endpoints may lack an atomic cursor; flawed handshakes can drop events or issue false tombstones.
- Rapidly oscillating dynamic authority/contracts can cause state flapping without revision, expiry, and reconcile debouncing.
- Bugs in a provider's read-only allowlist or endpoint authentication would widen Lens's privilege boundary.
- Bounded/truncated agent lists cannot claim complete topology.
- Bugs in workspace fingerprinting or canonicalization could cause false exact-directory matches or missed sessions.

### 17.2 Parameters to Validate

- Are 2 ms lock, 2 ms connect, and 5 ms total ACK deadlines viable across all five platforms?
- Which compact encoding is best for session metadata?
- What is the actual crash behavior of atomic metadata replacement without per-update `fsync`?
- Which APIs should verify peer identity and ACLs on Windows named pipes?
- How should the UI further explain partial fan-out when receiver counts exceed 16, a receiver remains `Busy`, or lease heartbeats jitter?
- How should stale TTLs be calibrated across observer, activity, and evidence types?
- Should first-event metadata creation move from before ACK to after ACK?
- Are provider connect/read/reconcile deadlines and the 256-item / 256 KiB snapshot baseline appropriate for real aggregated terminal runtimes, OpenCode, and Codex?
- What periodic reconcile interval should providers without atomic snapshot+cursor handshakes use?
- How should dynamic authority between screen-derived and full-lifecycle-hook-derived activity in aggregated terminal runtimes be safely expressed in `InstanceContract`?

### 17.3 Unverified Claims

The following claims lack verification evidence and must not be stated as current core capabilities:

- That any real Code Agent beyond the five currently registered observers (`openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and the S1 `herdr/cli-snapshot` read-only snapshot provider) is integrated through `CodeAgentAdapter`.
- That any real `ObservationProvider` beyond Herdr S1's snapshot-only provider (`herdr/cli-snapshot`, where `next_event()` returns `Idle`) — such as Herdr S2 differential events, an OpenCode read-only provider, or a Codex app-server provider — has passed the full snapshot + event-stream contract.
- That every real Agent event carries a `SessionRef`.
- That `MetadataOnly` proves a session process is still alive.
- That live subagent, change, or artifact coverage is complete.
- Five-platform performance of timeouts, atomic replacement, and ACL enforcement.
- Latency distribution of simultaneous 16-Lens live fan-out across all five platforms; current tests cover receiver caps, membership filtering, dual-Lens Unix fan-out, and Windows named-pipe loopback via synthetic contract tests.
- The necessity and design of durable event history.

## 18. Core Milestone Completion Criteria

The core milestone is complete only when every item below holds:

- `CodeAgentAdapter`, `ObservationProvider`, `IdentityKeyer`, `SessionMetadataStore`, `LiveObservationPublisher`, and `LiveObservationReceiver` all have fake contract tests.
- `AdapterRegistry` registers explicitly by `ObserverId`, rejects duplicate/unknown observers, and uses neither observer/subject enums nor a default decoder.
- `SubjectNamespace` and `ObserverId` are separate; both provable cross-observer merges and unprovable non-merges have deterministic tests.
- `AgentObservation` carries no raw payloads, observer-specific enums, or transport fields, and never guesses bindings without `SessionRef`.
- `SnapshotEnvelope`/`EventEnvelope`, epoch/sequence/watermark, `Complete`/`Partial`/`Truncated`, tombstones, and `Reset`/`Gap`/reconcile have deterministic tests.
- `InstanceContract` is per-instance and revisioned; `EvidenceClaim` cannot exceed contract ceilings, and contract downgrades trigger re-arbitration.
- `SessionMetadata` and `WorkspaceMetadata` encoding shape, 4 KiB / 32-agent / 4-observer bounds, HMAC identity, checksums, merge, truncation, and retention have deterministic tests.
- `ObservationDispatcher`'s `Accepted` path skips metadata writes; `Unavailable`/`Busy`/`Incompatible`/timeout paths fall back to bounded metadata updates.
- `AgentState` is an I/O-free deterministic reducer; `App::poll_background` rejects stale generations and epochs.
- `AgentRuntime`'s bounded expiry scheduler drives evidence expiry even with zero new events.
- `MetadataOnly`, `LiveObserved`, `Discovery`, `Lifecycle`, `Activity`, `Freshness`, and `Coverage` remain independent across reducer and UI.
- `MetadataOnly` never displays `Working`/`Open`; session counts expose `known`/`live`/`visible`/`completeness`.
- Equal-authority conflicts fall back to `Unknown`/`Partial` and emit a `DecisionTrace` free of raw data.
- `Stop` never ends a session; terminal evidence without a `TurnKey` never closes an arbitrary turn.
- Live changes and artifacts are never persisted, and attribution never misrepresents `Workspace`/`Inferred` as `Session`/`Exact`.
- IPC passes ACL, peer identity, version, membership, timeout, backpressure, draining/crash, and generation-race checks across all five targets.
- The provider path passes cancellation, read-only allowlist, byte/item caps, `Gap`/reconnect, and snapshot reconcile contracts across all five targets; unsupported real providers on a platform explicitly report `Unsupported`.
- Unified state root (`LATTE_LENS_STATE_DIR` → `LATTE_HOME/lens/state` → `<user-home>/.latte/lens/state`) and no-follow/reparse/network-share tests pass.
- Privacy byte scans prove metadata, IPC fixtures, and logs contain no prompts, tool bodies, transcripts, raw IDs, or tokens.
- Synthetic envelopes cover mid-session discovery, turn/tool/subagent, change/artifact, stale/revival, tombstones, `Gap`, and `LivePartial`.
- The production registry contains only the five explicitly approved real observers (`openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and the `HERDR_ENV` + `HERDR_SOCKET_PATH`-gated `herdr/cli-snapshot` read-only snapshot provider); the CLI exposes no synthetic observers, and default builds exclude the test harness.
- `make ci` and `make coverage` pass; `make package-smoke` passes when CLI or packaging changes.
- All interface dependency-direction, reliability, privacy, and five-platform checks pass with no unresolved blockers.

## 19. References

- [Codex Hooks](https://learn.chatgpt.com/docs/hooks)
- [Claude Code Hooks](https://code.claude.com/docs/en/hooks)
- [OpenCode Plugins](https://opencode.ai/docs/plugins/)
- TraeX Hooks internal specification (see [TraeX Hooks Integration](../integrations/traex-hooks.md) for the implemented contract)
- [Latte Lens runtime](../../src/runtime.rs)
- [Latte Lens App reducer seam](../../src/app.rs)
- [Latte Lens nested repositories](../../src/repo_graph.rs)
- [Latte Lens Preview Provider Safety Boundary](./preview-providers.md)
