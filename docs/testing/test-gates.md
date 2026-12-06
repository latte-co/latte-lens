# Latte Lens Project Test Gates

Status: Project-wide test gate baseline. This document covers shipped Files, Git Changes, Preview/Search, Code Navigation, Tab Shell, and terminal interactions, as well as Code Agent observability.

## 1. Core Decisions

1. Files and Git Changes are primary product paths and must have production-binary E2E coverage rather than relying solely on Rust module tests or Ratatui `TestBackend`.
2. `tests/app_tui_integration.rs` is in-process UI integration; `scripts/e2e_tui.py` launches the real production binary through a real PTY against real Git repositories and filesystems and is true production E2E. Neither substitutes for the other.
3. Code Agent observability is a specialized feature domain whose dedicated test design is governed by this document and never weakens the blocking status of Files and Git Changes.
4. User-visible behavior changes follow "lowest-layer regression test + key user-journey E2E"; pure parser changes or internal refactors do not require duplicate PTY cases.
5. E2E tests assert the current terminal screen and final external state; finding a string somewhere in historical ANSI output never counts as a pass.
6. Every E2E scenario runs in an isolated temporary workspace; read-only invariants are verified before and after Latte Lens runs (explicit opt-in edit-mode `Ctrl+S` saves are recorded by the test oracle for that single target file only, and Git state must never be mutated).
7. Blocking cases never auto-retry, and failures may never be hidden by increasing timeouts, deleting negative assertions, or shrinking fixtures.

## 2. Project-Level Gates

~~~mermaid
flowchart LR
    Q0["Q0 Static / Build"] --> Q1["Q1 Unit / Contract"]
    Q1 --> Q2["Q2 In-process Integration"]
    Q2 --> Q3["Q3 Production Binary E2E"]
    Q3 --> Q4["Q4 Specialized Harness E2E"]
    Q4 --> Q5["Q5 Package / Platform"]
~~~

| Gate | Scope | Typical Command | Blocking Scope |
|---|---|---|---|
| Q0 | Formatting, locked check (`default` and `--no-default-features`), Clippy (`-D warnings`), MSRV, feature matrix | `make fmt-check check lint` | All code changes |
| Q1 | Pure functions, parsers, bounded models, contract UTs | Module/contract tests in `make test` | All production logic |
| Q2 | Filesystem/Git/App/`TestBackend`/LSP-process integration | Integration targets in `make test` and `make test-navigation-real` | Files, Git, Search, Code Navigation, Edit mode, Headless/IPC, Agent state |
| Q3 | Default production binary + real PTY | `make e2e` | Files, Git Changes, Preview/Search, Code Navigation, Tab Shell, terminal lifecycle |
| Q4 | Non-default specialized harnesses | `make agent-e2e`, `make agent-e2e-tui`, `make agent-ci` | Features requiring synthetic services (Code Agent observability) |
| Q5 | Coverage floors, release package, installer, platform checks | `make coverage script-test package-smoke` | Production delivery |

Q3 is the formal gate for Files and Git Changes. Q4 is not a substitute for Q3: passing the specialized Agent harness never waives production-binary Files/Git Changes E2E.

## 3. Current Test Evidence

### 3.1 Existing Layers

| Path | Actual Layer | Primary Responsibility |
|---|---|---|
| `#[test]` modules in `src/*` | Q1 | Pure logic: parsers, layout, generations, bounded workers, preview, config/theme, edit/headless/IPC |
| `tests/tree_integration.rs` | Q2 | Files traversal, hidden/ignored visibility, depth limits, caps, deterministic sorting |
| `tests/git_integration.rs` | Q2 | Status/diff, renames, non-UTF-8 paths, untracked files, safe read-only Git boundary |
| `tests/repo_graph_integration.rs` | Q2 | Nested repositories, linked worktrees, submodules, owner routing, traversal limits |
| `tests/app_tui_integration.rs` | Q2 | App state + Ratatui `TestBackend` + keyboard/mouse interactions |
| `tests/lsp_process_integration.rs` | Q2 | Real framed-LSP process-tree cleanup, crash backoff, quarantine, session reuse |
| `tests/cli_e2e.rs` | Q3-lite | Production binary CLI help, version, invalid paths, Hook CLI, and `--attach`/`ps` flows |
| `crates/latte-term-test/` + `tests/e2e_pty_term_test.rs` | Q1/Q3 | Shared Rust headless-terminal test crate (`vt100`, paired DEC/Kitty mode ledger, Unix `PtySession`, zero-dep failure SVGs, asciicast v2) and production binary Rust PTY E2E smoke |
| `scripts/e2e_tui.py` + `scripts/e2e/` | Q3 | Production binary, real PTY, Files/Git Changes/Search/Code Navigation/Tab Shell user journeys (transition bridge with `schema_version = 2` evidence and automatic failure SVGs) |
| `tests/agent_*` + `scripts/agent_e2e_tui.py` | Q1/Q2/Q4 | Synthetic Code Agent core contract, state, metadata, transport, headless E2E, and PTY harness |

### 3.2 Current Production PTY Coverage

`scripts/e2e_tui.py` and `scripts/e2e/` currently verify across 5 scenario groups (`files`, `git-changes`, `search-preview`, `code-navigation`, `tab-shell`):

- Default binary startup, immediate rendering, mouse mode, terminal cleanup, and continuous PTY draining during exit to prevent child-exit deadlocks;
- Files initial directory collapse, keyboard/mouse expand and collapse, tree/content divider resize with minimum widths, Files refresh preserving selection, symlink preview and `y`/`Y` copy-path, image metadata-only default and `i`/`Esc` TrueColor fallback, unified external system open (stub opener, duplicate suppression, confirmation, and script blocking), edit mode (discard, undo/redo, atomic save), and Markdown source/rendered toggle;
- Entering Git Changes to refresh real Git state and expand changed ancestors, keyboard/mouse collapse of root/nested repository headers, nested repository diff routing by owning repository, owning-selection preservation across Git refresh, representative status matrix (`staged`, `worktree`, `both`, `deleted`, `renamed`, `untracked`), review state (`Space`) and `+/-` line stats, submodule pointer/internal dirt/placeholder/symlink-error relations, and independent scope expansion state across Files and Git Changes;
- Clean file Preview, file and text search (`/` and `Ctrl+T`) with ignored toggle (`F5`), Preview/Diff in-content find (`Ctrl+F`) with folded-ancestor expansion, and keyboard/mouse search controls;
- Code navigation, semantic folding, document symbols, LSP crash/incompatible/descendant/timeout/batch-shutdown/backoff/default-server lifecycles, and product/theme configuration handling;
- Tab shell lifecycle (open/switch/close tabs, same-scope tabs, single-tab edge cases, and `Ctrl+P` palette filtering and file open);
- Mouse selection, OSC 52 / native clipboard copy, `Ctrl+C` recopy, and per-scenario before/after `ReadOnlyOracle` and `ExternalIsolationOracle` verification.

This suite is the production Files, Git Changes, Search/Preview, Code Navigation, and Tab Shell E2E gate rather than a generic startup smoke test.

### 3.3 Remaining Gaps

- Large-workspace `PARTIAL` truncation and FIFO non-blocking UX (`F-E2E-010`) remain covered primarily at Q2 integration rather than a dedicated PTY scenario (symlink preview, image fallback, and script blocking are already covered in PTY);
- Git Changes linked-worktree separation (`G-E2E-007`), copy status (`G-E2E-006`), and large-repository `PARTIAL` discovery truncation (`G-E2E-008`) remain primarily Q2 integration rather than PTY scenarios;
- Windows does not yet have real terminal E2E (ConPTY is not continuously verified), so Windows gates cover Q0–Q2 and Q5 packaging without Q3 PTY;
- Code Agent synthetic Q4 headless/PTY harnesses and single-event manual real-agent canaries are implemented, while the full real-agent G5 compatibility matrix remains outside the merge gate.

## 4. Files Test Gates

### 4.1 Files UT / Integration

| ID | Invariant | Minimum Layer | Required Coverage |
|---|---|---|---|
| F-UT-001 | Bounded workspace scan | Q1/Q2 | `0`, `1`, `limit`, `limit + 1`, deterministic subset, `PARTIAL` marker |
| F-UT-002 | Fixed All Files semantics | Q2 | Dotfiles, ignored files, `.git` exclusion, directory-first sorting |
| F-UT-003 | Shallow startup + lazy expansion | Q2 | Two-level startup, boundary directories, one-level-at-a-time async loading, stale epochs |
| F-UT-004 | Stable selection and expansion | Q2 | Refresh preservation, hidden-selection fallback, default state for newly discovered directories |
| F-UT-005 | Content safety: All Files follow / repo no-follow | Q1/Q2 | All Files follows file symlinks and regular files through directory symlinks while rejecting directory/special/broken targets; repo reads keep final symlinks target-text-only and reject intermediate symlinks, reparse points, FIFOs, sockets, devices, and missing/race paths |
| F-UT-006 | Bounded preview with fallback | Q1/Q2 | Byte/line caps, binary detection, invalid UTF-8, provider decline; PNG/JPEG/GIF/WebP metadata-only default, unified external open, explicit `i` TrueColor fallback after prompt; PDF page/count/scan hints; DOCX paragraphs/lists/tables |
| F-UT-007 | Wrap/copy preserves source text | Q1/Q2 | Tabs, wide/combining graphemes, logical lines, highlight ranges |
| F-UT-008 | Lazy, cancellable search | Q1/Q2 | Ignored toggle, regex, generation cancellation, result cap, no eager inventory at startup |
| F-UT-009 | Stale worker results never pollute UI | Q1/Q2 | Refresh, content, and search generations plus workspace switches |
| F-UT-010 | Binary previews never execute untrusted content | Q1/Q2 | Magic/extension mismatch, scripts/polyglots, macros/`DOCTYPE`, active PDF action ignore, terminal-control sanitization, decompression/dimension/page/object/output budgets, and cache-limit isolation |
| F-UT-011 | Unified system open and headless state-machine safety | Q1/Q2 | PDF/image/Office/text/media/archive classification; active extensions, executable bits, shebang/PE/ELF/Mach-O, macros, mismatches, unknown confirmation; fingerprint re-verification, no-shell argument boundary, Linux headless no-display, opener unavailable/failure, dedupe/stale generation; only images offer `i` after explicit prompt with `Esc` cancel |
| F-UT-012 | Consistent Tree activation semantics | Q2 | Single-clicking anywhere on a directory/container row immediately toggles expand/collapse, while single-clicking a file only selects it; Tree `Enter` and file double-click open the file in Lens Preview (never launching an external app); explicit external system open is triggered only by `o`, `[Open]`, or the context menu (sharing one request path); Content fold `Enter` and popup `Enter` do not regress; unknown formats confirm external open only on a second explicit `o` or `[Open anyway]` |

### 4.2 Files Production E2E

| ID | User Journey | Required Assertions | Current Status |
|---|---|---|---|
| F-E2E-001 | Startup Files | Immediate Files/Tree/loading-to-snapshot render; `.git/` metadata never appears | covered (`files-navigation`) |
| F-E2E-002 | Expand/collapse directories | Both keyboard and mouse paths; current screen matches hitboxes | covered (`files-navigation`, `keyboard-controls`) |
| F-E2E-003 | Scope state retention | Switching Git Changes → Files restores Files expansion and selection | covered (`files-navigation`, `tab-shell`) |
| F-E2E-004 | Clean file Preview | Selecting a file renders content, line numbers, and focus cues accurately | covered (`files-navigation`, `markdown-render`, `edit-mode`) |
| F-E2E-005 | Pane resize | Tree and Content minimum widths enforced; hitboxes do not drift after restore | covered (`files-navigation`) |
| F-E2E-006 | Mouse copy | Visible selection; exact OSC 52 / native clipboard payload; repeatable `Ctrl+C` | covered (`files-navigation`, `symlink-copy-path`) |
| F-E2E-007 | Files refresh | Added/removed files converge on `r`; selection and preview remain stable | covered (`files-refresh`) |
| F-E2E-008 | File/Text search | Open, mode switch, result preview, `Enter` open, `Esc` restore, `F5` ignored toggle | covered (`search-preview`, `search-controls`) |
| F-E2E-009 | Preview find/mode | `Ctrl+F`, next/previous, folded-ancestor reveal, Markdown source/rendered toggle, changed-file Preview↔Diff | covered (`search-preview`, `search-controls`, `keyboard-controls`, `markdown-render`) |
| F-E2E-010 | Unsafe/partial UX | Symlinks and active scripts handled safely without hangs; large-workspace `PARTIAL` and FIFO UX | partial (symlink/image/script covered in PTY; FIFO and large-workspace `PARTIAL` covered at Q2) |
| F-E2E-011 | Graceful exit | Mouse mode and alternate screen restored; PTY fully drained before exit | covered (all scenarios) |
| F-E2E-012 | Unified system open | Isolated stub opener; PDF and parsed passive DOCX open via explicit `o` (with `[Open]` duplicate suppression), while Tree `Enter` and file double-click keep files in internal Lens Preview; image opener failure → `i`/`Esc` (`image-preview-fallback`); unknown format requires explicit second confirmation and does not launch on `Enter`; disguised/active script invocation count is 0 | covered (`unified-system-open`, `image-preview-fallback`) |

Independent fixtures and scenarios in `scripts/e2e/scenarios.py` keep Files journeys isolated so a failure in basic navigation does not mask search, preview, edit-mode, or safety regressions. In addition to `F-E2E-001` through `F-E2E-012`, the `files` group includes:

- `symlink-preview-smoke`: creates out-of-workspace file and directory symlinks inside a disposable sandbox and asserts that All Files follows the file symlink to preview its target content and expands the directory symlink to preview the nested file. Git Changes no-follow behavior is enforced by the `git_changes_preview_does_not_follow_a_changed_symlink` integration test.
- `symlink-copy-path` and `keyboard-controls`: cover `y`/`Y` relative vs. resolved path copy, tab shortcuts, wheel routing, and All Files ↔ Git Changes diff cycling.
- `edit-mode`: verifies entering edit mode (`i`), dirty-exit discard confirmation (`Esc` + `Esc`) with zero disk change, undo/redo (`Ctrl+Z` / `Ctrl+Y`), and explicit `Ctrl+S` atomic save (recorded explicitly in `ReadOnlyOracle` as the sole allowed write while proving Git metadata stays untouched).
- `markdown-render`: verifies default numbered source view and `m` toggling between rendered Markdown and source view.

## 5. Git Changes Test Gates

### 5.1 Git UT / Integration

| ID | Invariant | Minimum Layer | Required Coverage |
|---|---|---|---|
| G-UT-001 | Byte-preserving porcelain status | Q1/Q2 | Spaces, renames/copies, submodules, non-UTF-8 paths, short records |
| G-UT-002 | Unambiguous staged/worktree states | Q1/Q2 | Staged-only, worktree-only, both, untracked, deleted |
| G-UT-003 | Accurate diff routing | Q2 | Root, nested repo, linked worktree, rename source, copy source, untracked |
| G-UT-004 | Stable repository ownership | Q2 | Ordinary nested repo, submodule, linked worktree, uninitialized placeholder |
| G-UT-005 | Bounded, explainable discovery | Q2 | Entry/repo/depth caps, invalid markers, clean repositories |
| G-UT-006 | No parent/child double counting | Q1/Q2 | Nested repo suppression, submodule pointer vs. internal dirt |
| G-UT-007 | Strictly read-only Git invocation | Q2 | Optional locks disabled, stale index stat not refreshed, no stage/reset/config writes |
| G-UT-008 | Stable refresh generations | Q1/Q2 | Stale graph/diff completion rejection, owning selection preservation, error snapshots |

### 5.2 Git Changes Production E2E

| ID | User Journey | Required Assertions | Current Status |
|---|---|---|---|
| G-E2E-001 | Enter Git Changes | Refreshes first; changed ancestors expand; Diff matches selected row | covered (`git-navigation`) |
| G-E2E-002 | Repository group navigation | Root header collapses/expands via both keyboard and mouse | covered (`git-navigation`) |
| G-E2E-003 | Nested repo ownership | Nested file displays child-repo diff and never parent-repo diff | covered (`git-navigation`) |
| G-E2E-004 | Selection survives refresh | New change appears in child repo while original owning diff stays selected | covered (`git-navigation`, `repository-relation-matrix`) |
| G-E2E-005 | Scope independence | Git expansion and Files expansion/selection never overwrite each other | covered (`files-navigation`, `git-navigation`) |
| G-E2E-006 | Status matrix | Representative staged/worktree/both/untracked/deleted/renamed markers and diffs render accurately | covered (`git-status-matrix`; copy status covered in Q1/Q2) |
| G-E2E-007 | Submodule / worktree | Submodule pointer, internal dirt, uninitialized placeholder, and linked worktree separation | partial (`repository-relation-matrix` covers submodule/placeholder/symlink error; linked worktree at Q2) |
| G-E2E-008 | Repo error / limit | Isolated `[error]` row and `PARTIAL` state surface cleanly without becoming fake change rows | partial (`repository-relation-matrix` covers `[error]` row; discovery `PARTIAL` cap at Q2) |
| G-E2E-009 | Diff interaction | In-diff find (`Ctrl+F`), Preview↔Diff (`p`/`d`) preserving owning repo, `n`/`N` cycling, wrap/tabs/copy | covered (`git-status-matrix`, `keyboard-controls`) |
| G-E2E-010 | Read-only invariant | `.git/index`, config, refs, and worktree digests remain unchanged before and after execution | covered (`ReadOnlyOracle` across all scenarios) |
| G-E2E-011 | Review state and line stats | Change rows display `+/-` counts; `Space` marks reviewed; modified content flips to changed (`↻`) on refresh and can be re-reviewed | covered (`git-review-state`) |

PTY assertions in `G-E2E-006` verify user-visible markers and representative diffs; exhaustive porcelain edge-case matrices stay in `G-UT-001`/`G-UT-002` rather than duplicating parser combinations at PTY level.

## 6. Preview/Search and Shared Interactions

| ID | User Journey | Applicable Scope | Target Layer |
|---|---|---|---|
| S-E2E-001 | File search opens clean or changed file | Files + Git Changes | Q3 (`search-preview`, `search-controls`, `keyboard-controls`) |
| S-E2E-002 | Text search streams matches, toggles ignored (`F5`), opens result | Files | Q3 (`search-preview`, `search-controls`) |
| S-E2E-003 | In-content find (`Ctrl+F`) and handoff to workspace search (`Ctrl+T`) | Preview + Diff | Q3 (`search-preview`, `search-controls`, `git-status-matrix`) |
| S-E2E-004 | Refresh preserves query and updates results | Files | Q2 + Q3 |
| S-E2E-005 | Keyboard/mouse focus, resize, scroll, and tab switching | Both scopes | Q3 (`files-navigation`, `keyboard-controls`, `tab-shell`) |
| S-E2E-006 | Clipboard never pollutes terminal or native host state | Preview + Diff | Q3 (`files-navigation`, `symlink-copy-path`) |

Combinatorial search semantics are blocked primarily by `tests/app_tui_integration.rs`; Q3 retains representative user journeys without migrating every regex or ignore-case permutation into PTY tests.

## 7. Relationship to Code Agent Observability Gates

Code Agent observability uses a Q4 specialized harness because C0–C2 prohibit registering fake adapters or providers in the production registry. Its full UT, contract, headless E2E, and PTY gates are defined in [Code Agent Observability Test Gates](./code-agent-observability-test-gates.md).

The following execution discipline is mandatory:

1. Production Files/Git Changes Q3 gates always run;
2. Agent reducer and metadata invariants are proven first at Q1/Q2 and headless E2E;
3. Independent Agent PTY journeys run against the dedicated test harness once UI behavior is verified in-process;
4. Project CI (`make ci`) executes both `make e2e` (all production Q3 scenarios) and the Agent Q4 gates (`make agent-e2e-tui`, `make agent-package-negative`) without weakening either.

Adding Agent E2E cases may never rewrite or delete Files/Git Changes assertions to recover runtime budget.

Agent Hook pipelines must first establish structured headless evidence proving emitter behavior, ACK handling, `EventId` correlation, and reducer/view convergence before running PTY presentation journeys. Terminal text alone proves only what was rendered, never that a Hook fired or IPC received the frame. Real-agent compatibility belongs to the dedicated G5 gate rather than the synthetic core E2E suite.

## 8. Production PTY Harness Architecture

### 8.1 Current Structure

The production PTY harness is organized under `scripts/e2e/` with a unified CLI entry point at `scripts/e2e_tui.py`:

~~~text
scripts/
  e2e_tui.py                 Unified CLI runner (--scenario, --artifact-dir, --self-test)
  e2e/
    terminal.py              TerminalScreen, PTY draining, keyboard/mouse helpers
    fixtures.py              Isolated sandbox, fixture builders, ReadOnlyOracle, ExternalIsolationOracle
    runner.py                Hard-deadline watchdog, bounded JSON evidence, cleanup receipts
    scenarios.py             35 named production-binary journeys across 5 scenario groups
    visual.py                Theme presets, SVG/PNG frame rendering, and asciicast v2 export helpers
~~~

Supported scenario groups and CLI invocations:

~~~text
python3 scripts/e2e_tui.py target/debug/latte-lens --scenario files
python3 scripts/e2e_tui.py target/debug/latte-lens --scenario git-changes
python3 scripts/e2e_tui.py target/debug/latte-lens --scenario search-preview
python3 scripts/e2e_tui.py target/debug/latte-lens --scenario code-navigation
python3 scripts/e2e_tui.py target/debug/latte-lens --scenario tab-shell
python3 scripts/e2e_tui.py target/debug/latte-lens --scenario all
~~~

Implemented scenario cases in `scripts/e2e/scenarios.py`:

- **`files` (`make e2e-files`)**: `files-navigation`, `files-refresh`, `symlink-preview-smoke`, `image-preview-fallback`, `unified-system-open`, `keyboard-controls`, `symlink-copy-path`, `edit-mode`, `markdown-render`.
- **`git-changes` (`make e2e-git`)**: `git-navigation`, `git-status-matrix`, `git-review-state`, `repository-relation-matrix`.
- **`search-preview` (`make e2e-search`)**: `search-preview`, `search-controls`.
- **`code-navigation` (`make e2e-navigation`)**: `code-navigation`, `code-navigation-no-lsp`, `structure-navigation`, `fold-keyboard-mouse-definition`, `lsp-document-symbols`, `crashing-lsp`, `incompatible-lsp`, `descendant-lsp`, `timeout-lsp`, `batch-shutdown-lsp`, `lsp-resilience-backoff-cleanup`, `default-language-server`, `invalid-product-config`, `missing-product-config`, `directory-product-config`, `disabled-product-config`, `theme-product-config`, `invalid-theme-product-config`, `theme-matrix-product-config`.
- **`tab-shell` (`make e2e-tab-shell`)**: `tab-shell`.

Any harness refactor must prove that `--scenario all` preserves all positive markers, absent markers, clipboard payloads, read-only oracles, and terminal cleanup assertions; refactoring never justifies dropping coverage.

### 8.2 Fixture Isolation

Every scenario creates an isolated temporary sandbox (`Sandbox`) and explicitly defines:

- Isolated `HOME`, XDG directories, Lens state root, and runtime root;
- Initial filesystem tree;
- Git repositories, index, refs, and submodule/nested-repository relationships;
- Test-driver worktree mutations (recorded explicitly with `ReadOnlyOracle`);
- Expected visible rows and owning repositories;
- Expected read-only digest (`ReadOnlyOracle`);
- Expected child-process, PTY, and sandbox cleanup receipt;
- Per-scenario and suite timeout budgets.

Scenarios never reuse the developer's global Git config, clipboard, `HOME`, or state root. On macOS, native clipboard runs (`LATTELENS_E2E_CLIPBOARD=native`) snapshot and restore the host clipboard in a `finally` block; CI defaults to `osc52`.

### 8.3 Read-Only Oracle

Before launching Latte Lens and immediately after clean exit, `ReadOnlyOracle` and `ExternalIsolationOracle` verify:

- Regular-file content and metadata snapshots across the workspace;
- Digests of `.git/index`, `config`, and refs for every repository;
- Symlink target text;
- Byte-level Git status snapshot;
- Digests or absent-path status for real user Git/Lens configurations;
- External isolation allowlist snapshots outside the sandbox.

Only mutations explicitly performed by the test driver (or the single file saved by an explicit user `Ctrl+S` in `edit-mode`, explicitly recorded via `oracle.record_driver_write`) may change. Latte Lens itself must never stage, reset, refresh index stat caches, or modify Git config, refs, worktree files, or nested repositories.

## 9. E2E Stability Rules

- Maximum single screen wait: 10 seconds; per-scenario hard deadline: 60 seconds; full suite budget: 4 minutes.
- The runner exposes `--self-test` (`make e2e-self-test`), which verifies the terminal parser, sandbox, PTY drain, deadline watchdog, failure capture, and cleanup oracle before business scenarios execute.
- Always wait on semantic screen markers or state transitions; never use fixed sleeps to signal business completion.
- Failures emit scenario ID, current screen, missing/forbidden markers, and up to 200 KiB of terminal tail.
- Every run emits bounded `summary.json` plus per-scenario evidence and `<scenario>-cleanup.json`, distinguishing readiness, screen convergence, scenario deadline, and child-exit timeouts.
- Continuously drain PTY output while waiting for child exit; never block on process wait before reading output.
- One isolated temporary workspace per scenario; scenarios must be order-independent.
- CI never auto-retries; platform-specific failures remain blocking.
- Terminal assertions combine positive and `absent` markers to prevent stale screen content or wrong-scope renders from passing falsely.
- Discover divider and row cells from the live screen before clicking or dragging so layout evolution never clicks the wrong target.

## 10. CI and Command Matrix

`make e2e` aggregates all required production-binary PTY scenarios across Files, Git Changes, Search/Preview, Code Navigation, and Tab Shell:

| Target | Scope |
|---|---|
| `make e2e-self-test` | Sandbox, PTY parser, watchdog, evidence capture, and cleanup oracle self-test |
| `make e2e-files` | `files` group (`files-navigation`, `files-refresh`, `symlink-preview-smoke`, `image-preview-fallback`, `unified-system-open`, `keyboard-controls`, `symlink-copy-path`, `edit-mode`, `markdown-render`) |
| `make e2e-git` | `git-changes` group (`git-navigation`, `git-status-matrix`, `git-review-state`, `repository-relation-matrix`) |
| `make e2e-search` | `search-preview` group (`search-preview`, `search-controls`) |
| `make e2e-navigation` | `code-navigation` group (folding, structure navigation, LSP navigation/lifecycle, product/theme config) |
| `make e2e-tab-shell` | `tab-shell` group (tab open/switch/close, same-scope tabs, `Ctrl+P` palette) |
| `make e2e` | Builds the production binary and LSP test helper, then runs `--scenario all` (all 5 groups) |
| `make test-term-harness` | Shared `crates/latte-term-test` crate unit tests (all features and `--no-default-features`) plus the Rust production-binary PTY smoke (`tests/e2e_pty_term_test.rs`) |

CI mapping:

- **Linux quality**: Q0–Q2 (`make fmt-check check lint test script-test`).
- **Linux/macOS PTY**: Q3 (`make e2e`: Files, Git Changes, Search/Preview, Code Navigation, Tab Shell) plus required Agent Q4 journeys (`make agent-e2e-tui`, `make agent-package-negative`).
- **Term harness**: `make test-term-harness` runs the shared `crates/latte-term-test` crate unit tests (all features and `--no-default-features`) and the Rust production-binary PTY test on their own. That PTY test also runs inside `make test` (CI's Linux `test` job), which writes readiness failures to `target/e2e-artifacts/term-harness/<case>-failure.svg` and uploads them.
- **Windows**: Q0–Q2 and Q5 package verification (`make package-smoke`); Q3 PTY is not claimed until ConPTY is continuously verified. The Windows test job runs `cargo test --workspace`, which includes the cross-platform `latte-term-test` unit tests; `PtySession` stays POSIX-only.
- **Agent jobs**: Q4 synthetic Agent gates (`make agent-ci`) as defined in [Code Agent Observability Test Gates](./code-agent-observability-test-gates.md), running alongside rather than replacing the main Q3 PTY job.
- **`make coverage-unit` (93% line floor)**: Denominator is governed by `UT_COVERAGE_IGNORE_REGEX` in `Makefile` (`(/agent/|/bin/agent_observability_harness\.rs$|/(app|content_safety|git|main|repo_graph|runtime|tree|ui)\.rs$)`). After filtering, the Q1 direct unit-test surface covers `clipboard.rs`, `config.rs`, `diff.rs`, `edit.rs`, `folding.rs`, `headless.rs`, `ipc.rs`, `lsp.rs`, `lsp_process.rs`, the target-compiled process backend (`lsp_process_unix.rs` or `lsp_process_windows.rs`), `navigation.rs`, `preview.rs` and `preview/*`, `search.rs`, `send_agent.rs`, `system_preview.rs`, `text_layout.rs`, `theme.rs`, and the shared test harness crate `crates/latte-term-test/src/*`.
- **`make coverage-e2e` (85% line floor)**: Executes `scripts/coverage-e2e.sh` (production binary PTY `--scenario all`, all Rust integration test targets via `cargo test --all-features --locked --tests`, and the Agent PTY harness). Denominator is governed by `E2E_COVERAGE_IGNORE_REGEX` in `Makefile` (`(/crates/latte-term-test/|/agent/|/preview/|/bin/agent_observability_harness\.rs$|/(clipboard|content_safety|diff|git|headless|preview|repo_graph|runtime|search|system_preview|text_layout|tree)\.rs$)`). After filtering, the production PTY/E2E interaction surface covers `app.rs`, `config.rs`, `edit.rs`, `folding.rs`, `ipc.rs`, `lsp.rs`, `lsp_process.rs`, the target-compiled process backend, `main.rs`, `navigation.rs`, `send_agent.rs`, `theme.rs`, and `ui.rs`.
- **`make coverage-agent` (80% line floor)**: Governed by `AGENT_COVERAGE_IGNORE_REGEX` in `Makefile` (`/crates/latte-term-test/|/src/(app|clipboard|content_safety|diff|folding|git|headless|lsp|lsp_process|lsp_process_unix|lsp_process_windows|main|navigation|preview|repo_graph|runtime|search|system_preview|text_layout|tree|ui)\.rs$|/src/(bin|preview)/`), measuring the complete synthetic Agent Core (`src/agent/**`) across G1–G3; new Agent modules must never be excluded to hold the floor.
- **Coverage boundary notes**: `config.rs`, `edit.rs`, `headless.rs`, `ipc.rs`, `send_agent.rs`, and `theme.rs` are covered by the Q1/Q2/Q3 surfaces as configured in `Makefile` (`headless.rs` in Q1/Q2 and excluded from Q3 `E2E_COVERAGE_IGNORE_REGEX`; `config.rs`, `edit.rs`, `ipc.rs`, `send_agent.rs`, and `theme.rs` included in both Q1 and Q3 surfaces). Modules excluded from the line-floor denominators (`content_safety.rs`, `git.rs`, `repo_graph.rs`, `runtime.rs`, `tree.rs`, etc.) remain independently blocked by Q2 integration and contract tests. Format parsers in `preview/*` belong to Q1/Q2 rather than production PTY or Agent coverage denominators. `lsp_process_unix.rs` and `lsp_process_windows.rs` compile and report only on their respective targets and do not substitute for native Windows PR CI evidence. `make coverage` executes all three coverage gates sequentially.
- **Package**: Q5 (`make package-smoke`), verifying that release archives contain only the production binary and authorized assets.

## 11. Change-to-Gate Mapping

| Change Surface | Minimum Blocking Set |
|---|---|
| `tree.rs` / Files traversal | `F-UT-001`..`004` + affected `F-E2E` (`make e2e-files`) |
| `git.rs` parser / read-only boundary | `G-UT-001`..`003`, `G-UT-007`; add `G-E2E` (`make e2e-git`) when markers, diffs, or review state/line stats (`G-E2E-011`) change |
| `repo_graph.rs` | `G-UT-004`..`006` + `G-E2E-003`/`004`/`007`/`008` (`make e2e-git`) |
| `preview.rs`, `preview/*`, `content_safety.rs`, `system_preview.rs` | `F-UT-005`..`007`, `F-UT-010`..`012` + `F-E2E-004`/`009`/`010`/`012` (`make e2e-files`) |
| `search.rs` | `F-UT-008` + `S-E2E-001`..`004` (`make e2e-search`) |
| `runtime.rs` generation / backpressure | `F-UT-009`, `G-UT-008` + affected scope refresh E2E |
| `edit.rs` (edit mode, atomic save, conflict detection) | Edit-mode Q1/Q2 unit and `TestBackend` tests + `make e2e-files` (`edit-mode`) + `ReadOnlyOracle` verifying Git immutability |
| `headless.rs` (`HeadlessWorkspace` embedding API) | Q1/Q2 headless contract/integration tests + `make check` (`--no-default-features`) + `make coverage-unit` |
| `ipc.rs` (Unix sockets, `ps`, `--attach` forwarding) | Q1/Q2 IPC unit tests + `tests/cli_e2e.rs` + `make coverage-unit` / `make coverage-e2e` |
| `send_agent.rs` (send-to-agent dispatch) | Q1/Q2 unit and `TestBackend` tests + `make coverage-unit` / `make coverage-e2e` |
| `theme.rs` / `config.rs` (product config and themes) | Q1/Q2 config/theme unit tests + `make e2e-navigation` (`*-product-config`, `*theme*` cases) |
| `navigation.rs` / `folding.rs` / `lsp*.rs` | Q1/Q2 navigation and LSP process tests + `make test-navigation-real` + `make e2e-navigation` |
| `app.rs` / `ui.rs` | Q2 `TestBackend` + affected Files/Git/Search/Navigation/Tab Shell Q3 (`make e2e`) |
| `agent/*` | Project Q0–Q2 + Code Agent dedicated gates (`make agent-ci`) |
| CLI / release / package | `tests/cli_e2e.rs` + Q3 smoke (`make e2e`) + Q5 (`make script-test package-smoke`) |

Pure internal refactors that preserve observable behavior do not require new PTY cases, but must still run all relevant existing Q3 scenarios. Any change to user-visible state, navigation, selection, diff/preview behavior, edit mode, error surfacing, or terminal lifecycle requires updating the corresponding E2E card.

## 12. Test Card Template

~~~text
ID:
Product domain: Files / Git Changes / Preview / Search / Code Navigation / Tab Shell / Agent / CLI
Invariant or user journey:
Layer: Q1 / Q2 / Q3 / Q4 / Q5
Fixture:
Actions:
Expected current screen/state:
Forbidden screen/state:
Read-only oracle:
External isolation oracle:
Platforms:
Timeout budget:
Failure evidence:
Cleanup receipt:
~~~

## 13. Execution Order and Sign-Off Reporting

Rollout milestones and remaining follow-up order:

1. **Completed**: Map baseline PTY assertions to `F-E2E`/`G-E2E` cards while keeping single-command execution green.
2. **Completed**: Extract shared `TerminalScreen`/PTY helpers (`scripts/e2e/terminal.py`), `--self-test`, `ReadOnlyOracle`, `ExternalIsolationOracle`, and cleanup receipts (`scripts/e2e/fixtures.py`, `scripts/e2e/runner.py`).
3. **Completed**: Split scenarios into selectable groups (`files`, `git-changes`, `search-preview`, `code-navigation`, `tab-shell`) without dropping assertions.
4. **Completed**: Add `files-refresh`, `search-preview`, `search-controls`, `git-status-matrix`, `git-review-state`, `repository-relation-matrix`, `unified-system-open`, `image-preview-fallback`, `symlink-preview-smoke`, `edit-mode`, `markdown-render`, code-navigation/LSP/config/theme journeys, and `tab-shell`.
5. **Incremental follow-up**: Add dedicated PTY journeys for FIFO/large-workspace `PARTIAL` UX (`F-E2E-010`), linked-worktree separation (`G-E2E-007`), and large-repository `PARTIAL` discovery truncation (`G-E2E-008`) where Q2 alone is insufficient.
6. **Active parallel track**: Advance Code Agent real-agent G5 compatibility incrementally on top of the implemented Q4 structured headless and PTY harnesses while keeping all Q3 production gates blocking.

Project test sign-off cannot report only an aggregate test count or coverage percentage; it must report pass status separately for the required cards in Files, Git Changes, Search/Preview, Code Navigation, Tab Shell, and Agent observability.
