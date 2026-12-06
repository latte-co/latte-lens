# Latte Lens Contributor Guide

## 1. Project Overview

Latte Lens is a read-only terminal repository viewer built for multi-agent terminals. It inspects files and runs read-only system Git commands, and must never stage, reset, discard, checkout, clean, or rewrite the user's repository. The sole write exception is opt-in **edit mode** (`i` in a text source preview, implemented in `src/edit.rs`): it atomically overwrites only the single file the user explicitly edited, after content-based conflict detection and an explicit `Ctrl+S` save, and never mutates Git state.

- **Workspace & Packages**: Cargo workspace with root package `latte-lens` `0.3.0` (strictly scoped `unsafe` only at OS FFI boundaries per §6) and shared dev-only member crate `crates/latte-term-test` (`#![forbid(unsafe_code)]`; `Cargo.toml` is the version, dependency, and feature source of truth).
- **Language & Toolchain**: Rust 2024 edition on stable Rust, MSRV `1.88`.
- **UI & Content Stack**: Ratatui `0.30` (Crossterm backend), Clap `4.5`, system Git CLI, `ignore` + `regex`, Syntect + Two-Face, `pulldown-cmark`, `tree-sitter` (Rust, Go, JavaScript, TypeScript, Python), and `lsp-types`.
- **Feature Flags**:
  - `default` enables `rich-media`, `agent-observability`, and all five `tree-sitter-*` language grammars (`go`, `javascript`, `python`, `rust`, `typescript`).
  - `rich-media` gates built-in PNG/JPEG/GIF/WebP, PDF, and DOCX previews (`image`, `lopdf`, `quick-xml`, `zip`). Library embedders using `HeadlessWorkspace` can disable defaults (`default-features = false`). `make check` verifies `--workspace --all-targets --all-features --locked`, `latte-lens` with `--no-default-features`, and `latte-term-test` with `--no-default-features`.
  - `agent-observability-harness` builds the test-only `latte-lens-agent-harness` binary; `navigation-test-support` builds the test-only `latte-lens-lsp-test-helper` binary. Neither may enter release packages.
- **Release Targets**: Linux x86_64/ARM64 (musl), macOS x86_64/Apple Silicon, and Windows x86_64 (Windows ARM64 is not packaged).
- **Large Workspaces**: Treat large workspaces as normal operating conditions, not drive-root special cases. Startup scans at most two path components, deeper directories load one level at a time lazily, each traversal is capped at 50,000 entries, and text-search inventory builds lazily on the first text query.

## 2. Project Structure Map

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | CLI parsing (`latte-lens [path]`, `--attach`, `ps`, `hook`, `hooks`), config load, and terminal lifecycle. |
| `src/lib.rs` | Public library exports (`agent`, `app`, `config`, `diff`, `git`, `headless`, `ipc`, `navigation`, `preview`, `repo_graph`, `send_agent`, `theme`, `tree`, `ui`) and test env isolation helpers. |
| `src/app.rs` | Tabbed shell (`Files`/`Review`/`Search`/`Chat`), focus, keyboard/mouse input routing, modal popups, and background completion reducers. |
| `src/runtime.rs` | Dedicated background I/O worker for scans, Git diffs, previews, external-open dispatch, send-to-agent tasks, and generation-gated stale rejection. |
| `src/tree.rs` | Bounded two-level workspace scans and on-demand single-level directory expansion. |
| `src/search.rs` | Lazy, cancellable search inventory and streaming file/text search. |
| `src/git.rs` | Read-only system-Git boundary (optional locks disabled), batched `--numstat`, and byte-preserving porcelain v2 parsing. |
| `src/diff.rs` | Unified diff semantic classification (`DiffLineKind`), old/new line-number annotation (`annotate_diff`), and gutter width calculation. |
| `src/repo_graph.rs` | Bounded nested-repository, submodule, and linked-worktree discovery and owning-repo routing. |
| `src/content_safety.rs` | Non-following path inspection, safe regular-file opening (`SafeFile`), and `FileFingerprint` checks. |
| `src/preview.rs` | `PreviewProvider` contract, `PreviewRegistry`, symlink-following vs no-follow dispatch, and built-in text/syntax provider. |
| `src/preview/` | Built-in Markdown renderer (`markdown_render.rs`) and `rich-media` providers (`common.rs`, `common_files.rs`, `image_preview.rs`, `pdf_preview.rs`, `docx_preview.rs`). |
| `src/folding.rs` | Bounded Tree-sitter and Markdown fold extraction, local document symbols, and navigable token index (`RecognizableTokenIndex`). |
| `src/edit.rs` | Pure edit-session logic: line buffer, 2s coalescing undo/redo (`MAX_UNDO_STACK`), conflict detection, atomic write, and UAX#29 word boundaries. |
| `src/navigation.rs` | User config (`~/.latte/latte-lens.jsonc`) & executable trust validation, UTF-16 `LineIndex`, language mapping, and navigation history. |
| `src/lsp.rs` | Bounded JSON-RPC/stdio framing, JSON preflight, 32 MiB/session + 192 MiB global logical payload permits, document sync/revalidation, and LSP session actor. |
| `src/lsp_process*.rs` | Cross-platform `OwnedProcessTree` containment (`lsp_process.rs`, Unix process groups in `lsp_process_unix.rs`, Win32 `CreateProcessW` + Job Objects in `lsp_process_windows.rs`). |
| `src/system_preview.rs` | Unified external-open risk classifier, active-type blocklist, and shell-free platform opener adapters. |
| `src/send_agent.rs` | Outbound send-to-agent channel (`AgentTargetProvider`, `HerdrProvider`), payload anchoring/truncation, and picker reducer. |
| `src/ipc.rs` | Per-user Unix-domain socket instance discovery (`latte-lens ps`) and `--attach` protocol v1 (wire types cross-platform; transport `cfg(unix)`). |
| `src/headless.rs` | UI-agnostic `HeadlessWorkspace` embedding API with cached Git status and content-safe previews/diffs. |
| `src/config.rs` | Persisted user state under `~/.latte/lens/state/` (`layout.json` with `TreeSide`/`tree_hidden`, `ignored-error-paths.json`). |
| `src/theme.rs` | Foreground-only theme engine (`latte-dark`/`latte-light`, JSONC theme loading/inheritance, `ColorMode`, `NO_COLOR`). |
| `src/text_layout.rs` | Visual line wrapping, four-column tab stops, and grapheme-safe screen-to-source coordinate mapping. |
| `src/clipboard.rs` | Native clipboard adapters and OSC 52 terminal fallback. |
| `src/ui.rs` | Pure Ratatui layout/rendering and mouse hit-region calculation (zero filesystem/process I/O). |
| `src/agent/` | Vendor-neutral Code Agent observability core, five approved observers (`codex`, `claude`, `opencode`, `traex`, `herdr`), transactional `hook_setup.rs`, metadata store, and local IPC. |
| `src/bin/agent_observability_harness.rs` | Feature-gated synthetic PTY harness binary (`agent-observability-harness`). |
| `crates/latte-term-test/` | Shared headless-terminal testing crate (`vt100` screen, paired DEC/Kitty mode ledger, Unix `local-pty`, SVG/asciicast v2) consumed in `[dev-dependencies]` by `latte-lens`, `latte-code`, and `latte-work-server` (zero production deps). |
| `integrations/` | Bundled integration assets (`opencode/latte-lens.js`, `traex/hooks.json`). |
| `tests/` | Unit/contract/integration/CLI/LSP/Herdr/send-to-agent/headless test suites and `support/lsp_test_helper.rs`. |
| `benches/tree_scan.rs` | Criterion benchmark for workspace tree scanning. |
| `scripts/` | POSIX PTY E2E harness (`e2e_tui.py`, `agent_e2e_tui.py`, `e2e/`), installer/package tests, and release builders. |
| `.github/workflows/` | `ci-pr.yml` quality/coverage/MSRV/Windows gates and `release.yml` tag-driven cross-platform releases. |
| `docs/` | English-only design, integration, testing, and engineering documentation (indexed in `docs/README.md`). |

Generated or local-only paths (`target/`, `dist/`, `log/`, `.oh-my-code/`, `__pycache__/`, `*.profraw`) are never project source.

## 3. Build, Test & Quality Commands

Run commands from the repository root (inside an explicit feature worktree). Clean build caches with `make clean` immediately after builds or tests in temporary worktrees.

| Command | Purpose |
| --- | --- |
| `make setup` | Install `rustfmt`, `clippy`, `llvm-tools-preview`, and `cargo-llvm-cov`. |
| `cargo run -- /path/to/workspace` | Launch Latte Lens against a directory or regular file (defaults to `.`). |
| `make build` / `make release` | Build debug or optimized release binary (`--locked`). |
| `make ci` | Full local handoff gate: `fmt-check`, `check`, `lint`, `test`, `script-test`, `e2e`, `agent-e2e-tui`, `agent-package-negative`. |
| `make coverage` | Run all three independent coverage gates (`coverage-unit` ≥ 93%, `coverage-e2e` ≥ 85%, `coverage-agent` ≥ 80%). |
| `make test-term-harness` | Run shared `latte-term-test` crate unit tests (all-features & `--no-default-features`) and Rust PTY E2E smoke (`tests/e2e_pty_term_test.rs`). |
| `make test-navigation-real` | Run real framed-LSP and process-tree cleanup integration journeys (`navigation-test-support`). |
| `make e2e` | Run all production POSIX PTY E2E groups (`e2e-files`, `e2e-git`, `e2e-search`, `e2e-navigation`, `e2e-tab-shell`). |
| `make agent-ci` | Run all synthetic Agent observability gates (`agent-ut`, `agent-contract`, `agent-harness-self-test`, `agent-e2e-hook`, `agent-e2e`, `agent-e2e-tui`, `agent-package-negative`). |
| `make bench` | Run Criterion benchmarks (`--locked`). |
| `make package-smoke` | Build and verify the current platform's release archive and SHA-256 checksum. |
| `make clean` | Remove `target/` and `dist/` artifacts. |

Narrow iteration targets: `make fmt`, `make fmt-check`, `make check`, `make lint`, `make test`, `make script-test`, `make e2e-self-test`, `make e2e-files`, `make e2e-git`, `make e2e-search`, `make e2e-navigation`, `make e2e-tab-shell`, `make coverage-unit`, `make coverage-e2e`, `make coverage-agent`, `make coverage-html`.

Optional manual real-agent canaries (not run in CI): `make codex-hooks-canary`, `make claude-hooks-canary`, `make opencode-plugin-canary`, `make traex-hooks-canary TRAEX_BIN=/path/to/traex`, `make herdr-snapshot-canary` (requires `HERDR_ENV=1` and `HERDR_SOCKET_PATH`).

## 4. Testing Instructions

Before handing off code changes, run `make ci`; whenever testable production logic changes, also run `make coverage` (and `make test-navigation-real` when touching LSP/process-tree code). Start narrow, then widen:

```sh
# Focused integration test
cargo test --locked --test app_tui_integration \
  every_workspace_starts_with_two_levels_and_loads_deeper_directories_on_expand \
  -- --nocapture

# Focused unit test
cargo test --locked --lib parses_porcelain_v2_statuses_spaces_renames_and_submodules \
  -- --nocapture

# Focused script/installer test
python3 -m unittest scripts/test_verify_release_package.py
```

Cover invariants at the boundary being changed:

- **Tree, startup & search**: Large arbitrary workspaces, 50,000-entry caps, `PARTIAL` reporting, two-level startup, lazy expansion, cancellation, stale generations, All Files including dotfiles/ignored paths while excluding `.git`, and text search honoring ignore rules by default.
- **Git & repo graph**: Spaces in paths, renames/copies, submodules, linked worktrees, staged/worktree combinations, non-UTF-8 paths, and read-only Git execution (optional locks disabled).
- **UI, tabs & layout**: Ratatui `TestBackend` tests verifying visual rows, mouse hitboxes, clipping, focus, selection, copied bytes, tab isolation, `layout.json` persistence, and `docs/design/keyboard-shortcuts.md` parity.
- **Content safety, previews & external open**: All Files symlink-following vs Git/dependency/headless no-follow, special files, path races, byte/line/container budgets, binary mismatch blocking, unknown-file confirmation, and Markdown raw/rendered toggle.
- **Edit mode**: Conflict detection against changed files, atomic write + permission preservation, undo/redo coalescing, dirty `Esc` confirmation, and zero Git mutation.
- **Code navigation & LSP**: UTF-16 `LineIndex`, URI/dependency-root safety, JSON preflight + payload permits, executable trust checks, and process-tree cleanup (`make test-navigation-real`).
- **PTY harness & terminal evidence**: Follow `docs/testing/headless-terminal-harness.md`. `tests/e2e_pty_term_test.rs` is POSIX-only and runs inside `make test` (CI's Linux `test` job); run `make test-term-harness` for the crate tests plus that test alone.
- **IPC & headless**: Unix socket handshake, routing precedence, detached single-file tabs, `HeadlessWorkspace` workspace-relative path enforcement, and `--no-default-features` compilation.
- **Code Agent & Send to Agent**: Follow `docs/testing/code-agent-observability-test-gates.md`—keep C0–C2 tests synthetic, keep fake/default decoders out of the production registry, lock `herdr` argv allowlists, and test reducers below PTY level.
- **Installer & release**: Run `make script-test`; run `make package-smoke` when archive layout, checksums, or packaging scripts change.

Follow `docs/testing/test-gates.md`. Never weaken, skip, or delete timing, safety, or coverage gates to make a build pass.

## 5. Git & Release Workflow

- The default branch is `main`; CI runs on pushes and pull requests (`ci-pr`).
- Deliver changes through a topic branch and pull request targeting `main`; never push directly to `main`.
- Use Conventional Commit subjects recognized by `scripts/generate-release-notes.sh`: `feat:`, `fix:`, `perf:`, `docs:`, `build:`, `ci:`, and `test:` (optional scope and `!`).
- Keep commits scoped, preserve unrelated user work, and inspect `git status` and `git diff` before staging.
- Do not invent branch naming, merge, squash, reviewer, or approval policies beyond repository/workspace rules.
- **(CRITICAL)** Distinguish contributor Git actions from the Latte Lens runtime: agents may commit, push, tag, or publish only when explicitly authorized by the user; Latte Lens itself must execute only read-only Git commands.
- **(CRITICAL)** Never use destructive Git commands (`git reset --hard`, `git clean`, or checkout/restore discarding work).
- For releases, update both `Cargo.toml` and `Cargo.lock`, merge to `main`, then create an exact `v<version>` tag (versions containing `-` publish as pre-releases). Never push release tags without explicit authorization.

## 6. Code Style Guidelines

- Enforce `rustfmt` and Clippy (`make fmt-check` and `make lint` deny drift and warnings).
- Prefer small typed state transitions, checked/saturating arithmetic, explicit bounds, actionable `anyhow::Context` errors, and deterministic ordering.
- Keep `unsafe` strictly confined to minimal, justified OS-FFI boundaries (Unix process groups / `geteuid`, Win32 `CreateProcessW` / Job Objects / `ShellExecuteW` / ACLs) and `#[cfg(test)]` environment guards, each with a `// SAFETY:` comment; never introduce `unsafe` in parsers, reducers, or UI code.
- Never require Nerd Fonts; use plain Unicode/ASCII with graceful width handling. Document safety, ordering, ownership, truncation, and fallback contracts in rustdoc for public APIs.

Open preview files through the safety gate:

```rust
// ✅ Preserves path inspection and regular-file checks.
let Some(file) = request.open_regular()? else {
    return Ok(None);
};

// ❌ Reopens an unchecked pathname and bypasses the safety contract.
let file = std::fs::File::open(request.absolute_path)?;
```

Decline unsupported preview formats and honor output limits:

```rust
// ✅ Lets the next provider try and reports truncation honestly.
if bytes.contains(&0) {
    return Ok(None);
}
let content = PreviewContent::new(lines).with_truncated(was_capped);

// ❌ Reads an arbitrary file to exhaustion or hides truncation.
let bytes = std::fs::read(request.absolute_path)?;
```

Keep styling foreground-only—never paint a global canvas or panel backdrop (localized backgrounds are limited strictly to `ImagePixel` half-block cells after explicit `i` confirmation, active `NavigationTarget` tokens, tree hover rows, and selected modal picker rows):

```rust
// ✅ Foreground-only styling inherits the host terminal theme.
Style::default().fg(theme.accent)

// ❌ Global or panel backgrounds violate the UI contract.
Style::default().fg(theme.accent).bg(Color::Black)
```

## 7. Boundaries & Guardrails

### ✅ Always Do

- Preserve the read-only product boundary and route all product Git commands through `src/git.rs` with optional locks disabled. Keep `src/edit.rs` as the sole write path (single file, conflict check, atomic rename, zero Git mutations).
- Keep filesystem, Git, search, preview, LSP, IPC, and external-open work off the UI thread; reject stale completions via generation/epoch checks.
- Enforce explicit traversal, preview, search, and LSP payload bounds (50,000 entries, 1,024 repos, depth 128; 50,000 search candidates / 1,000 results; 32 MiB/session & 192 MiB global LSP logical payload permits; `PreviewRequest::open_regular()`, `max_bytes`, `max_lines`, and `highlights.len() == lines.len()`).
- Keep interactive All Files symlink-following restricted to verified regular-file targets and lazy directory expansion, while keeping Git Changes, Dependency Source, and `HeadlessWorkspace::load_preview` strict no-follow.
- Update tests and English documentation (including `docs/design/keyboard-shortcuts.md`, `README.md`, and `src/ui.rs` footer text for shortcut changes) when behavior or public contracts change.

### ⚠️ Ask First

- Adding or upgrading dependencies, raising MSRV (`1.88`), changing supported platforms, or altering CLI/public library APIs (`HeadlessWorkspace`, `PreviewProvider`, `AppOptions`).
- Changing the two-level startup policy, traversal/search/preview/LSP caps, cancellation semantics, coverage floors (`93%` / `85%` / `80%`), or executable/external-open security boundaries.
- Introducing a preview provider or external integration that bypasses `open_regular()` or spawns unbounded subprocesses.
- Changing package contents, installer verification, release workflows, or version/tag state.
- Committing, pushing, opening PRs, publishing releases, or deleting non-cache local artifacts unless explicitly requested.

### 🚫 Never Do

- Mutate Git state (stage, reset, checkout, clean, discard, rewrite) from Latte Lens runtime code, or write files outside explicit `src/edit.rs` `Ctrl+S` saves.
- Follow symlinks in Git Changes, Dependency Source, or `HeadlessWorkspace::load_preview`, or open FIFOs, sockets, devices, or Windows reparse points for content reads.
- Perform filesystem I/O, PATH lookup, or subprocess spawning in `src/ui.rs` rendering.
- Add unbounded recursive traversal, eager startup text-search indexing, shell-interpolated subprocess calls, or global/panel background colors.
- Register fake, synthetic, or default decoders in the production Code Agent adapter registry, or ship test harnesses (`latte-lens-agent-harness`, `latte-lens-lsp-test-helper`) in default/release builds.
- Hand-edit or commit generated artifacts (`target/`, `dist/`, `log/`, `.oh-my-code/`, `__pycache__/`, `*.profraw`) or weaken safety/coverage tests.

## 8. Related Documentation

- [README.md](README.md) — product overview, installation, CLI/IPC, controls, configuration, library embedding, engineering commands, and release flow.
- [docs/README.md](docs/README.md) — complete English index of design, integration, testing, and engineering documentation.
- [docs/design/code-navigation.md](docs/design/code-navigation.md) — LSP architecture, executable trust boundary, UTF-16/URI safety, and Win32/Unix process-tree cleanup.
- [docs/design/code-agent-observability.md](docs/design/code-agent-observability.md) — vendor-neutral Code Agent observability architecture and phased design.
- [docs/design/herdr-observation-provider.md](docs/design/herdr-observation-provider.md) — Herdr read-only snapshot provider and Hook evidence arbitration.
- [docs/design/keyboard-shortcuts.md](docs/design/keyboard-shortcuts.md) — canonical keymap, scope conventions, and footer priority rules.
- [docs/design/preview-providers.md](docs/design/preview-providers.md) — `PreviewProvider` contract, symlink policies, and Markdown/rich-media providers.
- [docs/testing/test-gates.md](docs/testing/test-gates.md) — project-wide Q0–Q5 UT, integration, and production PTY E2E gates.
- [docs/testing/headless-terminal-harness.md](docs/testing/headless-terminal-harness.md) — shared `crates/latte-term-test` crate contract, `scripts/e2e/` transition bridge, and visual/asciicast exports.
- [docs/testing/code-agent-observability-test-gates.md](docs/testing/code-agent-observability-test-gates.md) — synthetic UT, contract, headless E2E, and PTY E2E gates for Code Agent observability.
- [LICENSE](LICENSE) — Apache License 2.0 terms.
