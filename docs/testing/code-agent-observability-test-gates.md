# Latte Lens Code Agent Observability Test Gates

Status: The core test baseline, `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook` L0/L1 gates, `herdr/cli-snapshot` snapshot/arbitration gates, user-level Hook Setup transaction E2E, and manual real-agent canaries for Codex, Claude Code, OpenCode, TraeX, and Herdr are implemented; the full real-agent compatibility matrix is not yet enabled.

This document is the Code Agent observability supplement to [Latte Lens Project Test Gates](./test-gates.md). Production E2E gates for Files, Git Changes, Search/Preview, Code Navigation, and Tab Shell are defined in the project-wide document and are never downgraded or replaced by Agent tests.

This document defines the blocking test gates for Code Agent observability from C0 core through C2 Agents UI. It specifies what must pass before implementation proceeds or merges rather than repeating product protocol prose. Domain semantics are defined in [Code Agent Observability Design](../design/code-agent-observability.md).

## 1. Core Decisions

1. All UT, contract, and E2E suites for C0–C2 use synthetic fixtures; they never launch, configure, or modify any real Code Agent.
2. UTs verify single pure-logic invariants; contract tests verify trait/registry/contract composition boundaries; E2E tests verify real processes, runtime wiring, App reducers, and rendered UI. Large UI E2E suites never substitute for reducer UTs.
3. `scripts/e2e_tui.py` remains the blocking production E2E gate for Files, Git Changes, Search/Preview, Code Navigation, and Tab Shell. Agent scenarios run through a dedicated test harness and script without hiding test entry points inside the production CLI, environment variables, or registry.
4. The production registry admits only explicitly approved real observers: currently `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and `herdr/cli-snapshot` (a read-only snapshot provider registered at bootstrap only when gated by `HERDR_ENV` and `HERDR_SOCKET_PATH`). `FakeAdapter`, `FakeProvider`, `FakePublisher`, `FakeIdentityKeyer`, and fault injection exist exclusively under `tests/` or the dedicated test binary.
5. A single failure in any blocking gate blocks merge; gates never auto-retry. Reruns are for diagnosis only and never treat a second green run as proof that the underlying failure is fixed.
6. Tests use explicit `Timestamp`, sequence, epoch, and generation values; wall-clock sleeps are prohibited outside PTY screen-convergence waits.
7. Every bug gets a regression test at the lowest layer capable of reproducing it; only cross-process or terminal behavior enters E2E.
8. Whether a Hook fired, whether IPC received it, and whether the UI rendered it accurately are three distinct pieces of evidence. Structured headless evidence precedes PTY tests; seeing a label in historical terminal output never proves the Hook pipeline worked.
9. Every E2E that spawns an emitter, receiver, or test binary must isolate `HOME`, XDG directories, state root, runtime root, and temporary workspace, and prove that real user configurations did not change before or after the run.
10. Hook Setup must verify full preflight validation, semantic merging, idempotent upgrades, two-layer backups, rollback on mid-commit failure, restore-digest conflicts, and symlink/reparse-point rejection; installer `-y` invocations are blocked by script E2E, while real config transactions are blocked by final `latte-lens` binary E2E.

## 2. Gate Pipeline

~~~mermaid
flowchart LR
    G0["G0 Static / Build"] --> G1["G1 Deterministic UT"]
    G1 --> G2["G2 Contract Tests"]
    G2 --> G3["G3 Headless E2E"]
    G3 --> G4["G4 PTY / UI E2E"]
    G4 --> M["C0 / C1 / C2 milestone"]
    G2 -. "future integration only" .-> G5["G5 Real-agent Compatibility"]
~~~

| Gate | Verification Scope | C0 | C1 | C2 | Current Status |
|---|---|---:|---:|---:|---|
| G0 | Formatting, all-features check, Clippy, MSRV, default-feature and production negative guards | required | required | required | Implemented and enforced in CI |
| G1 | Deterministic UTs for bounded models, identity, envelopes, reducer, metadata, and runtime | required | required | required | Core suites implemented |
| G2 | Composed contract suites over fake adapters, providers, stores, and publishers | required | required | required | Synthetic suites implemented |
| G3 | Non-PTY in-process or child-process synthetic vertical slices | not required | metadata slice | required | Runtime/App baseline implemented |
| G4 | Real terminal loop, Agent list/detail views, keyboard/mouse input, and clean exit | not required | not required | required | Dedicated PTY baseline implemented |
| G5 | Version compatibility and permission checks for a specific real Code Agent | independent | independent | independent | Manual canaries implemented for Codex, Claude Code, OpenCode, TraeX, and Herdr; full matrix pending |

G5 is not a completion requirement for the C0–C2 core. Official-shape fixtures for the four hook adapters, fake-herdr argv/JSON protocol tests (`agent::herdr` / `agent::herdr_provider`), and production CLI/receiver E2E serve as pre-integration evidence. Each manual canary proves one narrow live path:

- `make codex-hooks-canary`: proves an installed local Codex binary triggers `SessionStart` from an isolated config;
- `make claude-hooks-canary`: proves an installed local Claude binary triggers `SessionStart` from isolated settings;
- `make opencode-plugin-canary`: proves an installed local OpenCode binary loads the production plugin and triggers `session.created` via loopback `session.create`;
- `make traex-hooks-canary TRAEX_BIN=/path/to/traex`: proves an explicitly selected TraeX binary triggers `SessionStart` from an isolated config;
- `make herdr-snapshot-canary` (requiring exported `HERDR_ENV=1` and `HERDR_SOCKET_PATH`): proves the production env gate completes one real `herdr agent list` discover/probe/snapshot/decode round trip against a local running Herdr server.

No single canary may be represented as full turn/tool/subagent or cross-platform compatibility.

### 2.1 Current Baseline and Gaps

The repository currently enforces all-features `make test`, `make ci`, three independent line-coverage gates (UT 93%, production PTY E2E 85%, Agent Core 80%), Agent contract/state/metadata/transport suites, runtime/App headless vertical slices (including Unix-only Herdr fake-binary journeys), and Linux/macOS repository-browsing, Code Navigation, Tab Shell, and dedicated Agent PTY journeys. MSRV and Windows CI jobs run with `--all-features`; the default build also runs the production negative gate (`make agent-package-negative`) proving the synthetic harness compiles only under its required feature flag.

Recent core regression coverage includes exact-workspace offline/live isolation, write-side global capacity enforcement, 24h/7d production retention scheduling, empty-workspace capacity reclamation, independent live/fallback deadlines, `StateRootMismatch`, source-aware re-arbitration on contract downgrade, provider round-robin/deadline/draining behavior, filter-before-truncate 16-receiver capping, Herdr snapshot arbitration, and Windows named-pipe loopback (executed on Windows CI).

This evidence proves the core seams, synthetic vertical slices, official payload-to-production-CLI offline/live paths for `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, and `bytedance/traex-hook`, and fake-binary snapshot/decode arbitration for `herdr/cli-snapshot`. It does not prove full compatibility with real Agent binaries. Full L0 emitter fault matrices, five-platform 16-receiver fan-out latency distributions, expanded provider/PTY combinations, and full real-agent G5 compatibility remain incremental follow-up slices.

## 3. Selecting Blocking Gates by Change Type

| Change Scope | Mandatory Gates | Additional Requirements |
|---|---|---|
| Identity / model / envelope / contract | G0 + G1 + G2 | Privacy canary; no default/fake decoder in the production registry |
| `AgentState`, metadata projection / merge | G0 + G1 + G2 + G3 | `make coverage`; deterministic permutation tests |
| Metadata filesystem store | G0 + G1 + G2 + G3 | Platform security, crash/corruption, and no-follow tests |
| IPC, provider runtime, expiry scheduler | G0 + G1 + G2 + G3 | Transport matrix for Linux, macOS, and Windows |
| Agents App / UI | G0–G4 | Ratatui `TestBackend` before PTY; current-screen assertions |
| CLI, test binary, packaging | G0–G4 | `make package-smoke`; production package negative check |
| Hook Setup, installer interaction, and restore | G0–G3 | Isolated `HOME`; fault-injected rollback; POSIX/Windows installer E2E; never overwrite concurrent user edits |
| Production adapter / provider | G0–G5 | Separate design and permission sign-off; never reuse fake-suite conclusions |

## 4. Test Injectability Boundaries

### 4.1 Allowed Seams

- Adapters, providers, identity keyers, metadata stores, and publishers inject fakes through defined traits and registries.
- `AgentState` stays a pure reducer accepting `Timestamp`, `ValidatedEnvelope`, and expiry keys directly; never add I/O traits for testing.
- `AgentRuntime`'s timer/scheduler uses a minimal clock/wakeup seam; only the scheduler uses `FakeClock`, while domain state keeps explicit `Timestamp` values.
- Faults are injected via scripted fake outcomes (such as `MetadataFault::Contended`, `ProviderStep::Gap`, `PublishOutcome::Busy`), never by reading test environment variables in production branches.
- All synthetic inputs pass through the same `AdapterRegistry`, `InstanceContract`, and envelope validation as production inputs.

### 4.2 Forbidden Seams

- Hidden `--test-agent` flags, test sockets, fixture paths, or auto-registered fakes in the default binary.
- `cfg!(test)` branches that alter reducer, contract, metadata merge, or runtime backpressure semantics.
- E2E tests that mutate private App fields, bypass `AdapterRegistry`, or fabricate "validated" states.
- Converting bounded queues into unbounded queues or disabling timeout, ACL, or no-follow checks to stabilize tests.
- Tests that merge identities by observer name, `cwd`, pane label, or "sole active session" when production code does not.

### 4.3 C2 Test Binary

PTY E2E uses a dedicated test binary so the production registry remains uncontaminated:

~~~text
src/bin/
  agent_observability_harness.rs     Cargo required-feature test binary
tests/
  support/agent.rs
  agent_observability_contract.rs
  agent_metadata_integration.rs
  agent_state_integration.rs
  agent_herdr_arbitration.rs
  agent_runtime_e2e.rs
  agent_herdr_e2e.rs
  agent_transport_contract.rs
scripts/
  agent_e2e_tui.py
~~~

The test binary must share the exact same terminal loop, `App`, `AgentRuntime`, `AgentState`, and UI renderer as the production binary, replacing only service construction. It builds exclusively behind an explicit non-default feature (`agent-observability-harness`); release archive and installer tests must assert that no test binary, fixture, synthetic observer, or test control entry exists in shipped packages.

### 4.4 Hermetic Harness and Self-Test

The E2E runner itself is under test and is never trusted merely because it lives under `scripts/`. Both headless and PTY runners must provide a fast `--self-test` that proves at minimum:

- Test dependencies, temp directories, sockets/named pipes, and test binaries are available;
- `HOME`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `LATTE_HOME`, `LATTE_LENS_STATE_DIR`, and the runtime root all point into a single isolated sandbox;
- The sandbox is cleaned up after normal exit, assertion failure, timeout, and child crash;
- Every listener, emitter, Lens, and PTY child PID is registered and verified gone after teardown;
- Real user Lens state roots and observed Agent config files retain identical digests (or identical absent status) before and after execution;
- The local recorder can return `Accepted`, `Busy`, `NotMember`, `VersionMismatch`, `Invalid`, delayed ACKs, dropped ACKs, and malformed ACKs;
- The deadline watchdog terminates an intentionally hung child while preserving bounded failure evidence;
- Privacy canaries never enter stdout, stderr, traces, screen captures, or persisted files.

Tests should pass isolation variables through child-specific environments rather than mutating process-global state in parallel cases. Contract tests that genuinely must mutate process-global environment variables must serialize under a lock and restore original values on teardown. Every run emits a cleanup receipt listing terminated PIDs, closed endpoints, removed temp directories, and unchanged external oracles.

## 5. G1: Unit Test Gates

### 5.1 General Rules

- Use table-driven cases placing positive, rejection, and downgrade paths for a state machine in the same case table.
- Drive out-of-order inputs from fixed permutation sets or fixed seeds rather than thread scheduling.
- Exercise channel backpressure with `try_send` and barriers rather than `sleep` waiting for queues to fill.
- Drive expiration with `FakeClock` or explicit `EvidenceExpired` events rather than real TTL waits.
- Assert error enums and safe dispositions; never assert by substring-matching raw payload data in error strings.
- Enforce negative API contracts such as `SensitiveId` and `SensitiveWorkspaceLocator` with compile-fail doctests executed explicitly via `cargo test --doc --all-features`.

### 5.2 C0 Core Required Coverage

| ID | Invariant | Required Cases |
|---|---|---|
| UT-BND-001 | All protocol containers fail closed | `N-1`, `N`, `N+1`; no silent truncation; aggregate byte overflow |
| UT-ID-001 | Bounded, vendor-neutral namespaces | Empty, uppercase, illegal separators, 65 bytes, valid `organization/name` |
| UT-ID-002 | Raw identity never enters core | Sensitive types lack `Debug`/`Display`; safe digest `Debug` is redacted |
| UT-ID-003 | Merge depends only on subject/authority/native identity | Same observer, cross-observer, distinct subject, distinct authority, distinct install |
| UT-MOD-001 | Self-consistent observation shape | Missing session/presence/agent/turn; workspace/session/parent mismatch |
| UT-MOD-002 | TTL never fabricates terminal state | Permitted Presence/Activity/Presentation/Open leases; all other kinds rejected |
| UT-CON-001 | Probe can only narrow template | Independent downgrade/upgrade checks for support, authority, provenance, lease, snapshot/stream semantics |
| UT-CON-002 | Destructive operations require authority | `Clear`/`Delete`/`Released` vs. observational/authoritative matrix |
| UT-REG-001 | No default decoder in registry | Duplicate, unknown, descriptor mismatch, approved-only production registry |
| UT-REG-002 | Monotonic instance revision and epoch | Insert, same-revision identical body, same-revision mutation, stale revision, epoch switch |
| UT-ENV-001 | Atomic, bounded events | Empty `Upsert`, `1`/`8`/`9` facts, empty `Delete` domains, mixed safe facts |
| UT-ENV-002 | Snapshot items stay in scope | Positive and negative cases across subject, workspace, entity, and domain dimensions |
| UT-RAW-001 | Bounded provider raw data | 64 KiB item cap, 256 KiB aggregate cap, cursor and event-name bounds |
| UT-DSP-001 | Fixed dispatcher routing table | `Accepted` skips metadata write; `Unavailable`/`Busy`/`Incompatible` fall back; no-session ignores; invalid rejects |
| UT-RUN-001 | Non-blocking, bounded UI/runtime channels | Empty/full/disconnected, full completion queue, shutdown flag |
| UT-PRIV-001 | Safe errors leak no raw data | Payload, `cwd`, native ID, and token canaries absent from `Debug`/`Display` |

`tests/agent_observability_contract.rs` serves as the foundation for this table; every row in `UT-BND`, `UT-MOD`, `UT-CON`, `UT-ENV`, `UT-DSP`, and `UT-PRIV` must stay covered before expanding C1/C2 features.

### 5.3 C1 Reducer and Metadata Required Coverage

| ID | Invariant | Required Cases |
|---|---|---|
| UT-STATE-001 | Any-event session upsert | `SessionStart`, `Prompt`, `Tool`, `Permission`, `Stop`, and `SubagentStart` each arriving as the first event |
| UT-STATE-002 | Separation of lifecycle, activity, freshness, and turn | `Stop` is not `SessionEnd`; TTL degrades only freshness/activity; terminal vs. revival |
| UT-STATE-003 | Deterministic evidence arbitration | Identical outcomes across all observer input permutations; authority/freshness/sequence/expiry/conflict matrix |
| UT-STATE-004 | Fixed sequence/epoch/gap semantics | Duplicate, stale, unsequenced-after-sequenced, `Reset`, `Gap`, awaiting snapshot |
| UT-STATE-005 | Scoped snapshot tombstones | `Complete` deletes missing evidence for its own scope only; `Partial`/`Truncated` never delete; other observers unaffected |
| UT-STATE-006 | Bounded topology and counts | Parent correction, 32 agents, 4 observers, known/live/visible/truncated counts |
| UT-META-001 | Metadata-only projection | No prompt/response/tool body/diff; facts for the same session fold into one delta |
| UT-META-002 | Monotonic merge | `first = min`, `last = max`, `Known` never overwritten by `Unknown`, revival after terminal |
| UT-META-003 | Fail-open filesystem store | Contention, permissions, corruption, checksums, temp/replace crash, capacity caps |
| UT-META-004 | Bounded retention | Workspace/session caps, deterministic ordering, ended vs. non-terminal retention, prune budgets |
| UT-EXP-001 | Expiry without new events | Schedule, cancel/reschedule, tied deadlines, multiple generations, shutdown |
| UT-TRACE-001 | Explainable, safe `DecisionTrace` | Winner, conflict, gap, expiry, reconcile; zero raw input |

Reducer permutation tests must cover at minimum: all arrival permutations of an evidence set, valid interleavings of snapshots and events, and both arrival orders for equal-authority conflicts. When combinatorics grow too large, sample with a fixed seed and print that seed on failure.

### 5.4 C2 Runtime and View Required Coverage

| ID | Invariant | Required Cases |
|---|---|---|
| UT-RT-001 | Workspace generation isolation | `A → B`, `A → B → A`, stale metadata/provider/expiry completions |
| UT-RT-002 | Provider failures force reconcile | Reconnect, epoch change, `Reset`, `Gap`, queue drop, decode/version failure |
| UT-RT-003 | Bounded draining | Reject new live events, drain accepted items, cancel providers, handle full completion queue |
| UT-VIEW-001 | UI consumes only `AgentViewState` | `MetadataOnly`, `LiveObserved`, `Partial`, `Unknown`, unattributed presence |
| UT-VIEW-002 | Honest counts and coverage | Known/live/visible counts, truncation, per-observer gap/drop/reconcile |
| UT-VIEW-003 | Explain matches reducer state | Visible reasons for `Working`/`Unknown`/`Partial` match reducer `DecisionTrace` |

## 6. G2: Contract Tests

Contract tests execute the same behavioral suite across multiple implementations so traits cannot silently diverge in semantics.

### 6.1 Required Suites

1. `AdapterContractSuite`
   - 64 KiB input cap, at most 8 output facts, `Ignore` and safe errors, template-to-probe narrowing.
2. `ProviderContractSuite`
   - Deadlines and hard caps on discover/probe/snapshot/event, `Reset`/`Gap` handling, zero write/control methods.
3. `MetadataStoreContractSuite`
   - In-memory and filesystem stores share load/merge/prune, ordering, truncation, and fail-open cases.
4. `PublisherReceiverContractSuite`
   - In-memory and loopback IPC share `Accepted`/`Busy`/`NotMember`/`Incompatible`/draining cases; loopback adds partial frames, oversize frames, slow/missing/malformed ACKs, and duplicate `EventId`s.
5. `IdentityKeyerContractSuite`
   - Fake and production HMAC keyers share stability, namespace/authority isolation, and raw-value disposal cases, comparing semantics rather than raw digests.
6. `RuntimeChannelContractSuite`
   - Fake and production runtime endpoints share bounded, non-blocking, and shutdown cases.

### 6.2 Contract Suite Rules

- Suites take factories and never duplicate assertions.
- Fakes may be simpler than production code, but may never relax hard caps, authority checks, or privacy contracts.
- Provider contracts verify read-interface behavior only, never external product compatibility.
- OS-specific implementations are marked available only after passing the shared suite.
- Recorders must capture sanitized structured frames, ACKs, connection counts, and monotonic timestamps rather than returning "a log line appeared".

## 7. G3: Headless E2E Gates

### 7.1 Hook Pipeline Evidence Ladder

Hook integrations must furnish evidence layer by layer; outer smoke tests never replace inner contracts:

| Layer | Entrypoint and Boundary | Proves | Does Not Prove |
|---|---|---|---|
| L0 Emitter process contract | Exact `latte-lens hook` invocation; real stdin/stdout/stderr/exit | Payload decode, output discipline, deadline, fail-open, no TUI launch | Lens received the event or updated UI |
| L1 Loopback ingress | Emitter child → real socket/named pipe → recorder/receiver | Framing, peer/version/membership checks, ACK, `EventId` idempotency | Reducer or view converged |
| L2 Headless vertical slice | Emitter/provider → validation → runtime → `App::poll_background` → reducer/view | Structured state, fallback, reconciliation, privacy | Terminal layout or input handling |
| L3 PTY presentation | Same scenario service → real Lens terminal loop | User-visible rows/details, keyboard/mouse input, exit restoration | A real Agent version actually fires the Hook |
| L4 Compatibility canary | Isolated real Agent + local mock backend + first-party event stream | Installation and live wiring for one supported version | Other versions, platforms, or undeclared capabilities |

L0–L3 use synthetic fixtures and belong to C0–C2. L4 belongs to G5: it is neither a merge requirement for core changes nor a replacement for L0–L3.

Structured events must correlate at least scenario ID, `ObserverInstanceId`, receiver generation, `EventId`, `SessionKey`, and sequence. Grepping only for an event type or terminal label can mistake another session, a stale event, or a duplicate delivery for success and is not blocking evidence. Because an ACK may be lost after the receiver already accepted a frame, fallback metadata and live delivery must converge idempotently via `EventId`/`SessionKey`.

### 7.2 Headless Scenario Gates

Headless E2E skips PTY rendering but spans `Adapter`/`Provider` → validation → runtime → `App::poll_background` → `AgentState` → `AgentViewState`. It is the primary state-machine and fault-path E2E layer and runs on Linux, macOS, and Windows.

| ID | Scenario | Final Assertions | Explicitly Forbidden |
|---|---|---|---|
| E2E-H-001 | Metadata bootstrap | Row is `MetadataOnly`, activity is `Unknown` | Displaying `Working` or `Open` |
| E2E-H-002 | Mid-session live event | Creates `DiscoveredMidSession` and upgrades to `LiveObserved` | Fabricating `started_at` |
| E2E-H-003 | Live `Accepted` | UI updates; emitter writes no metadata | Duplicate fallback write |
| E2E-H-004 | Live `Busy`/`Unavailable` | Metadata fallback succeeds; Agent path fails open | Panic or retry storm |
| E2E-H-005 | Provider snapshot → events | `Current` snapshot followed by sequential incremental updates | Event-first claiming `Complete` |
| E2E-H-006 | Gap/Reset/reconnect | Enters `Reconciling`/`Partial`, recovers after `Complete` snapshot | Claiming `Current` across a gap |
| E2E-H-007 | `Complete` vs. `Partial` tombstone | Only `Complete` deletes missing evidence within its own scope | Deleting other observers or out-of-scope items |
| E2E-H-008 | Expiry without new events | Activity → `Unknown`, freshness → `Stale` | Synthesizing `SessionEnd` |
| E2E-H-009 | `A → B → A` generation race | Accepts only current generation | Stale completion polluting current view |
| E2E-H-010 | Queue drop / backpressure | Drop/gap is visible and triggers reconcile | Incrementing only a hidden counter |
| E2E-H-011 | Identity merge | Provable identities merge; presence-only remains separate | Guessing merge from `cwd` or recent activity |
| E2E-H-012 | Graceful drain / crash | Bounded drain; subsequent Hooks take metadata fallback | Modifying Agent or provider config |
| E2E-H-013 | Privacy canary | State, metadata, traces, and logs contain zero canaries | Leaking raw payloads or native IDs |
| E2E-H-014 | Read-only invariant | Workspace Git and config bytes are identical before and after | Stage, reset, or config mutation |
| E2E-H-015 | Emitter stdio/exit contract | `latte-lens hook` exits 0 within budget with empty stdout/stderr on valid, unknown-adapter, and bad-arg calls | Launching TUI, printing warnings, blocking, or reading real Agent `HOME` |
| E2E-H-016 | ACK ambiguity | When receiver accepts but ACK is lost, live + metadata converge idempotently | Duplicate rows, evidence, or counts |
| E2E-H-017 | Session/activity ordering | Session identity report precedes `Working`; correlation IDs and generations align | Transient unattributed `Working` |
| E2E-H-018 | Hermetic cleanup | Real `HOME`/config/state digests unchanged; all children, endpoints, and temp dirs cleaned | Orphans, stale sockets, external writes |
| E2E-H-019 | Two-Lens fan-out | One `EventId` is independently ACKed and reduced by both matching receivers | Single-owner or load-balanced delivery to only one |
| E2E-H-020 | Partial fan-out | When one receiver is `Busy`/crashed, healthy Lens stays live, Hook writes metadata, failed Lens sees summary on refresh | Treating partial success as full live delivery |
| E2E-H-021 | Exact workspace match | Lens and Hook match only on identical canonical directory; parent Lens rejects child-directory Hook | Git-root, path-prefix, or ancestor guessing |
| E2E-H-022 | Multiple sessions/agents | Distinct `SubjectNamespace`/`SessionKey`/`AgentKey` in one workspace display and count independently | Merging solely due to shared `cwd` |

Every headless E2E scenario uses a temporary workspace, temporary `HOME`, temporary state/runtime roots, and an explicit synthetic timeline, verifying Git status, config digests, state-root allowlists, real user config oracles, and cleanup receipts on completion.

### 7.3 Emitter/Receiver Fault Matrix

L0/L1 tests run real child processes over real local transports without launching a real Code Agent. Every transport implementation must cover:

- Valid frame → `Accepted`; `Accepted` path performs no metadata write;
- Absent endpoint, connection refused, `Busy`, `NotMember`, `VersionMismatch`, and `Invalid`;
- Peer accepts without reading, partial read, reads without ACKing, ACK delayed past total deadline, malformed ACK, and disconnect before ACK write;
- `N-1`/`N`/`N+1` frames around the 4 KiB boundary, rejecting oversize frames before decode;
- Duplicate delivery of the same `EventId`, and idempotent reconciliation of metadata fallback with live delivery after ACK loss;
- Strict ordering between session identity and activity so activity never overtakes an incomplete session identity report;
- Receiver crash, restart, generation change, stale manifest, heartbeat TTL, and clean-exit lease removal;
- Fan-out across 1, 2, and 16 receivers in one workspace, partial ACK handling, and explicit bounded behavior at the 17th receiver;
- Stdout/stderr silence, exit 0, single connection attempt, zero retries, 5 ms total publish budget, and 2 ms connect budget.

Readiness uses endpoint/health condition polling rather than fixed sleeps. Only explicitly transient driver actions (such as connect/EOF while waiting for test infrastructure) may retry within the scenario deadline; the production Hook publisher strictly enforces single-attempt, no-retry semantics. Structured parse, version, or authority failures fail immediately rather than waiting for a generic timeout.

## 8. G4: PTY / UI E2E Gates

PTY E2E covers key user-visible journeys while boundary combinations remain in G1–G3. The corresponding L2 structured scenario must pass before PTY counts as presentation evidence. Scripts reuse the shared `TerminalScreen` current-screen model: historical ANSI matches never count as passing, and screen markers never replace Hook receipt, ACK, or `EventId` evidence.

### 8.1 Initial Required Scenarios

| ID | User Journey | Current-Screen Assertions |
|---|---|---|
| E2E-T-001 | Open Agents view | Tab, known/live counts, `MetadataOnly` row, no fabricated `Working` |
| E2E-T-002 | Synthetic live event | Row upgrades to `LiveObserved`; Activity and Freshness columns render accurately |
| E2E-T-003 | Open detail / Explain | Observer, authority, provenance, and gap/reconcile reason visible; zero raw canaries |
| E2E-T-004 | Provider Gap → snapshot | `Partial`/`Reconciling` visible; state and counts converge on recovery |
| E2E-T-005 | Workspace switch | Workspace A/B rows never bleed across; switching back to A never flashes stale generations |
| E2E-T-006 | Keyboard / mouse / resize | Selection, hitboxes, clipping, and detail panel stay aligned with active row |
| E2E-T-007 | Graceful quit | Terminal restored, runtime drained, child exits, and PTY completely drained |

### 8.2 Harness Execution Sequence

1. Run harness `--self-test` to confirm sandbox, recorder, deadline watchdog, and cleanup oracle readiness.
2. Build the dedicated test binary without enabling any synthetic entry in the production binary.
3. Create isolated `HOME`/XDG roots, a temporary Git workspace, state/runtime roots, and scenario files, and record external oracle digests.
4. Start recorder/test services, launch the PTY session, and wait for semantic readiness, mouse mode, and initial Agents screen markers.
5. Feed correlated scenario steps; wait for structured receipt/view checkpoints first, then wait for current-screen convergence without fixed sleeps.
6. Execute keyboard/mouse actions and assert both positive and absent markers on the current screen.
7. Send quit and continuously drain the PTY until child exit using the same deadlock-free drain loop as the main E2E harness.
8. Verify exit code, terminal restoration, sanitized trace, state root, read-only invariant, external oracle, and cleanup receipt.

Linux and macOS run the PTY suite. Windows blocks C2 via Ratatui `TestBackend` plus headless E2E; if a reliable ConPTY harness is added later, it may graduate to a real-terminal gate, but POSIX PTY results never substitute for Windows named-pipe/ACL verification.

## 9. Production Negative Gate

Default and release builds must satisfy all of the following:

- The default build includes production `agent-observability` and the generic Hook CLI, and compiles and runs cleanly;
- The production `AdapterRegistry` contains only explicitly approved real observers: currently `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and `herdr/cli-snapshot`;
- The production registry, CLI `--help`, and release archives contain zero synthetic/test observers or fakes;
- CLI help, config schemas, and environment variables expose no synthetic/test observer entry points;
- Release archives contain only the production binary, `README`, `LICENSE`, and declared assets;
- Binary/string scans detect no fixture canaries, scenario names, or test socket markers;
- `make package-smoke` uses default production features while the test binary builds under its required test feature (`agent-observability-harness`); the two artifacts are never conflated.

This gate carries equal weight with fake E2E: a passing synthetic vertical slice may never come at the cost of shipping fakes in production.

## 10. G5: Real Integration Compatibility E2E

G5 activates only after a specific production integration is formally scoped. It verifies that a declared Agent version installs, fires, and delivers events to Lens, and never gates C0–C2 core completion. Current pre-matrix status across all five production observers:

- `openai/codex-hook` and `anthropic/claude-code-hook`: verified against official payload shapes, production CLI metadata fallback, production CLI → live receiver, and manual `SessionStart` canaries (`make codex-hooks-canary`, `make claude-hooks-canary`) in isolated `HOME`/config with a loopback mock backend.
- `opencode/plugin`: verified against official plugin/local-source shapes, real plugin artifacts, production CLI offline/live paths, and a manual `session.created` canary (`make opencode-plugin-canary`) in isolated `HOME` with a loopback server and empty `session.create`.
- `bytedance/traex-hook`: verified against docs/local-source shapes, checked-in `hooks.json`, production CLI offline/live paths, and a manual `SessionStart` canary (`make traex-hooks-canary`) in isolated `HOME`/config with a loopback mock backend.
- `herdr/cli-snapshot`: verified against fake-herdr argv/JSON protocol tests, cold-start arbitration, and a manual live `agent list` discover/probe/snapshot/decode canary (`make herdr-snapshot-canary`) against a local running Herdr server (`HERDR_ENV=1` and `HERDR_SOCKET_PATH`).

Full turn/tool/subagent, version, and cross-platform trigger matrices are not yet implemented.

### 10.1 Installation Manager Contract

Every integration manager must pass this matrix inside an isolated `HOME`/config root:

- First install writes the exact executable asset, hook manifest, and feature flag;
- Running install twice is idempotent and produces no duplicate hook entries;
- Upgrading migrates known older integration versions cleanly and never silently overwrites unknown newer versions;
- Removal deletes only Latte Lens assets/entries while preserving unrelated user hooks, configs, comments, and profile scopes;
- Custom home/config env vars, missing directories, read-only directories, symlinks/reparse points, and invalid schemas fail closed;
- `status`/`doctor` distinguishes `absent`, `current`, `outdated`, `modified`, `unsupported`, and `permission denied`;
- Install/remove emits a plan, change summary, and reversible backup evidence without touching real user configs.

Installation tests must execute the final generated hook command rather than merely comparing JSON/TOML strings or invoking internal functions. The L0 process contract re-runs empty, malformed, valid, `N-1`/`N`/`N+1`, timeout, and output-discipline cases against that generated command.

### 10.2 First-Party Live Wiring Proof

When a target Agent offers a structured app-server, server event stream, or equivalent first-party surface, compatibility E2E should:

1. Install local integration assets into an isolated `HOME`;
2. Run against a local loopback mock model/backend with zero real API keys, real model calls, or public network access;
3. Launch the target Agent's final binary and drive a minimal session/turn via its public protocol;
4. Capture the target Agent's hook started/completed or equivalent lifecycle event;
5. Simultaneously capture the Lens receiver receipt, `ValidatedEnvelope`, and final `AgentViewState`;
6. Prove via session/event correlation that both sides observed the same trigger, and verify real user config oracles and cleanup receipts.

Seeing only the target Agent's structured event proves only that it "fires a hook"; proving that the exact same trigger reaches Lens receiver and reducer proves end-to-end wiring. Real TUI/tmux sessions serve only as boot/render/input smoke tests and never own hook-correctness assertions.

If a target Agent cannot use a local mock backend, cannot isolate user config, or lacks structured lifecycle evidence, its canary remains a manual or nightly non-blocking job and is explicitly downgraded in the support matrix. Real accounts, real tokens, or developer `HOME` directories may never be used to force a merge gate.

### 10.3 Versioning and Rollout Policy

- Pin minimum, current, and next-unknown version fixtures per integration; claim compatibility only for tested versions.
- Land G5 gates as `draft`, collect flake and duration data in `shadow`, and promote to `required` for that integration only after stability is proven.
- Uncovered platforms, versions, or feature flags report `Unknown`/`Unsupported` rather than extrapolating from another platform.
- Real compatibility canary failures may never be overridden by PTY smoke tests, unit probes, or manual reruns.

## 11. Milestone Gates

### C0 hardening gate

Before entering C1:

1. Complete all remaining C0 cases in Section 5.2.
2. Consolidate repeated fixture builders under `tests/support/agent.rs` while keeping fakes out of production `src/agent`.
3. Add compile-fail privacy and API doctests.
4. Pass `make ci`, `make coverage`, and default-feature checks cleanly.

G3 and G4 do not block C0 because neither the `AgentState` vertical slice nor the Agents UI exists yet at C0.

### C1 slice gate

Every C1 slice merges in this fixed order:

1. Write failing local UT/contract cases reproducing the target invariant; failure must be "capability not yet implemented", not a fixture compilation error.
2. Implement minimal production logic to pass the slice's G1/G2 gates.
3. Add minimal G3 scenarios alongside metadata store or dispatcher slices.
4. Pass `make ci` and `make coverage` without lowering any of the three coverage floors (UT 93%, production PTY E2E 85%, Agent Core 80%).

C1 completion requires `E2E-H-001` through `E2E-H-004`, `E2E-H-008`, `E2E-H-011`, `E2E-H-013`, and `E2E-H-015` through `E2E-H-018` to pass.

### C2 slice gate

1. Provider/runtime passes `E2E-H-005` through `E2E-H-010`, `E2E-H-012`, and `E2E-H-014`.
2. App reducer wiring passes Ratatui `TestBackend` before adding PTY assertions.
3. Agents UI completion makes `E2E-T-001` through `E2E-T-007` blocking.
4. The production package negative gate and three-platform headless matrix must pass.

Real Code Agent integrations may never be used to fill synthetic C1/C2 core test gaps.

## 12. Implemented Commands and CI Mapping

The following targets are defined in `Makefile`:

| Target | Scope | Budget |
|---|---|---:|
| `make agent-ut` | Agent module UTs + compile-fail doctests | 15 s |
| `make agent-contract` | Fake contract suites + production Codex/Claude/OpenCode/TraeX/Herdr adapter contracts and Herdr downgrade-arbitration reducer | 15 s |
| `make agent-harness-self-test` | Sandbox, recorder, watchdog, and cleanup oracle self-test | 10 s |
| `make agent-e2e-hook` | Synthetic loopback + production Codex/Claude/OpenCode/TraeX CLI offline/live contracts | 30 s |
| `make codex-hooks-canary` | Manual `SessionStart` canary with installed Codex binary + isolated `HOME` + mock provider | 15 s |
| `make claude-hooks-canary` | Manual `SessionStart` canary with installed Claude binary + temp settings + isolated `HOME` + mock provider | 15 s |
| `make opencode-plugin-canary` | Manual `session.created` canary with installed OpenCode + temp plugin + isolated `HOME` + loopback health/`session.create` (allows first-run local DB migration) | 45 s |
| `make traex-hooks-canary TRAEX_BIN=/path/to/traex` | Manual `SessionStart` canary with explicit TraeX binary + isolated `HOME`/config + mock provider | 15 s |
| `make herdr-snapshot-canary` | Manual real `herdr agent list` discover/probe/snapshot/decode canary via production env gate against a local Herdr server (requires `HERDR_ENV=1`, `HERDR_SOCKET_PATH`) | 20 s |
| `make agent-e2e` | L2 all-platform headless scenarios (`agent_runtime_e2e` + Unix-only Herdr cold-start fake-binary journey in `agent_herdr_e2e`) | 60 s |
| `make agent-e2e-tui` | POSIX test-binary PTY scenarios (`scripts/agent_e2e_tui.py`) | 180 s |
| `make agent-package-negative` | Proves default build ships `latte-lens` without `latte-lens-agent-harness` or synthetic/harness CLI help entries | 30 s |
| `make agent-ci` | Aggregates all current G0–G4 synthetic Agent observability gates | 240 s |

Recommended CI mapping:

- **Linux quality**: G0 + G1 + G2.
- **Linux/macOS agent-headless**: `make agent-harness-self-test` + G3 (`make agent-e2e`).
- **Windows**: G0 + G1 + G2 + G3, including named-pipe/ACL contract cases.
- **Linux/macOS agent-pty**: G4 (`make agent-e2e-tui`).
- **`coverage-e2e`**: Runs production PTY (`--scenario all`: Files, Git Changes, Search/Preview, Code Navigation, Tab Shell), all Rust integration tests (including production Hook CLI E2E), and Agent PTY under one LLVM profile, holding the 85% line floor. The denominator follows `E2E_COVERAGE_IGNORE_REGEX` in `Makefile` (covering `app.rs`, `config.rs`, `edit.rs`, `folding.rs`, `ipc.rs`, `lsp.rs`, `lsp_process.rs`, target backend, `main.rs`, `navigation.rs`, `send_agent.rs`, `theme.rs`, and `ui.rs`). Live CLI cases may also emit an idempotent metadata fallback when coverage instrumentation consumes the fixed 5 ms ACK budget, but must still prove the receiver received the frame.
- **`coverage-agent`**: Measures all `src/agent/**` modules across G1–G3 under `--all-features`, holding the 80% line floor (`AGENT_COVERAGE_IGNORE_REGEX`); new Agent modules must never be excluded to sustain the percentage.
- **Package**: Production negative gate (`make agent-package-negative` and `make package-smoke`).
- **Integration jobs**: Only G5 real-agent canaries promoted to `required` block their respective integration without replacing main `agent-headless`/`agent-pty` jobs; `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, and `bytedance/traex-hook` L0/L1 hook contracts plus `herdr/cli-snapshot` snapshot/arbitration contracts remain blocked by standard test jobs.

Time budgets are regression alarms, never permission to raise timeouts to hide blocking I/O or deadlocks. Single PTY screen waits remain capped at 10 seconds, capturing bounded terminal tails, final screens, scenario IDs, and sanitized traces on failure.

## 13. Flake Policy and Failure Evidence

- CI configures zero automatic retries.
- Failures must emit scenario/test ID, seed, generation, epoch, sequence, contract revision, and safe disposition.
- PTY failures preserve at most 200 KiB of raw terminal tail plus the current screen; never upload full prompt/payload fixtures.
- Headless E2E emits bounded transition traces containing no raw `cwd` or native IDs.
- Every CI run writes bounded `summary.json`; failures additionally write sanitized `events.ndjson`, `screen.txt`, terminal tail, stdout/stderr tail, and `cleanup.json`.
- `summary.json` records entrypoint command, production/test binary digest, scenario ID, protocol/contract revision, correlation IDs, step timings, external oracle results, and final assertions; it never records raw prompts, tokens, native IDs, or absolute user paths.
- `cleanup.json` must prove child PIDs exited, endpoints closed, temp roots were removed, and real config digests stayed unchanged. A cleanup failure is as blocking as a functional assertion failure.
- Runners distinguish readiness timeout, scenario timeout, screen-convergence timeout, and child-exit timeout rather than collapsing failures into "marker not seen".
- Platform-specific failures keep that platform's gate red; passing on another OS never overrides them.
- When fixing flakes, preserve original semantic assertions and eliminate sleeps, shared global state, undrained channels/PTYs, and non-isolated state roots first.

## 14. Test Card Template

Complete this template before adding a new test:

~~~text
ID:
Milestone: C0 / C1 / C2 / future integration
Invariant:
Layer: UT / Contract / Headless E2E / PTY E2E
Fixture:
Entrypoint / exact command:
Input timeline:
Fault injection:
Structured correlation:
Expected state/view:
Negative assertions:
Privacy assertions:
External isolation oracle:
Platforms:
Timeout budget:
Failure evidence:
Cleanup receipt:
~~~

If a test card cannot state explicit negative assertions or failure evidence, it is not yet a blocking gate.

## 15. Follow-Up Hardening

Incremental risk-driven hardening beyond the core baseline:

1. Expand the L0/L1 emitter subprocess matrix for missing/malformed/delayed ACKs and `N-1`/`N`/`N+1` deadline boundaries.
2. Add native Windows runner assertions for named-pipe peer/ACL verification and replace/lock semantics; POSIX PTY cannot substitute for them.
3. Add headless permutations for provider queue saturation, dynamic contract downgrade, and multi-chunk snapshots.
4. Add dedicated current-screen PTY journeys for `Gap → snapshot`, workspace switching, and keyboard/mouse/resize alignment.
5. Keep future real adapters/providers scoped independently under G5; `openai/codex-hook`, `anthropic/claude-code-hook`, `opencode/plugin`, `bytedance/traex-hook`, and `herdr/cli-snapshot` real-agent canaries must never extrapolate full compatibility from synthetic fixture or core passes alone.
