# Latte Lens Documentation

All Latte Lens documentation is maintained in English and organized by responsibility. Product overview and quick start live in [README.md](../README.md); complete CLI usage, controls, configuration, and safety details live in [User Guide](usage.md); contributor workflows and engineering guardrails live in [AGENTS.md](../AGENTS.md). Implementation behavior always defers to the current Rust source, `Cargo.toml`, `Makefile`, and executed test suites; unimplemented phases in design docs are marked explicitly.

## Guides

- [User Guide](usage.md) — Installation options, CLI & `--attach` routing, full TUI keyboard/mouse controls, `~/.latte/latte-lens.jsonc`, preview safety boundaries, headless embedding, and platform matrix.

## Design

- [Code Navigation](design/code-navigation.md) — Cross-platform LSP architecture, executable trust validation, UTF-16/URI safety, bounded payload budgets, process-tree cleanup, and atomic navigation (`Implemented`).
- [Code Agent Observability](design/code-agent-observability.md) — Vendor-neutral Code Agent observation model, protocol boundaries, session metadata index, live IPC, reducer arbitration, and phased implementation (`C0–C2 + 5 observers implemented`).
- [Herdr Read-Only Observation Provider](design/herdr-observation-provider.md) — Read-only snapshot integration for Herdr, provable identity merge with direct hooks, Observational fallback arbitration, and polling runtime (`S1 implemented; S2–S3 planned`).
- [Send Selection to Agent](design/send-to-agent.md) — Outbound `Ctrl+E` / mid-drag `Ctrl` selection handoff to running agent panes via Herdr without auto-submission (`Implemented`).
- [Tab Shell](design/tab-shell.md) — Multi-tab shell (`Files`, `Review`, `Search`, `Chat`), `+` menu, ⌘P palette, per-tab `Files` and content state isolation, and shared runtimes (`Phase 1–2 implemented; Search tab bridges to text search popup`).
- [Edit Mode](design/edit-mode.md) — Opt-in single-file text editing (`i`), undo/redo coalescing, disk-conflict detection, atomic write semantics, and read-only Git boundary preservation (`Implemented`).
- [Preview Providers](design/preview-providers.md) — `PreviewProvider` extension contract, content-safety and symlink policies, built-in Markdown renderer, and Code Agent boundary (`Implemented`).
- [Common File Previews](design/common-file-previews.md) — Built-in bounded previews for PNG/JPEG/GIF/WebP, full-page PDF, and DOCX under `rich-media`, threat model, budgets, and LRU caching (`Implemented`).
- [External File Open](design/external-file-open.md) — Unified external system-open workflow (`o` / `[Open]` / context menu), risk classification, unknown-file confirmation, TOCTOU fingerprinting, and cross-platform openers (`Implemented`).
- [IPC and Single-File Opening](design/ipc-and-single-file.md) — Per-user Unix-domain socket discovery (`latte-lens ps`), `--attach` routing, detached single-file preview tabs, and wire protocol v1 (`Implemented on Unix`).
- [Headless Workspace API](design/headless-api.md) — UI-agnostic `HeadlessWorkspace` embedding API, Cargo feature flags (`default-features = false`), and workspace-relative safety contract (`Implemented`).
- [Configuration and Themes](design/configuration-and-themes.md) — User-level `~/.latte/latte-lens.jsonc`, foreground-only theme system, terminal color degradation, and persisted state under `~/.latte/lens/state/` (`Implemented`).
- [Keyboard Shortcuts](design/keyboard-shortcuts.md) — Canonical scope-grouped keymap, terminal compatibility rules, footer priority, and shortcut addition checklist (`Implemented`).

## Integrations

- [Code Agent Hook Setup and Restore](integrations/hook-setup.md) — User-level `latte-lens hooks setup`, installer integration, semantic merging, atomic transactional backups, rollback, and `hooks restore`.
- [Codex Hooks](integrations/codex-hooks.md) — Codex command hooks (`openai/codex-hook`), exact-workspace `--workspace .`, event mapping, privacy boundary, and local canary verification.
- [Claude Code Hooks](integrations/claude-code-hooks.md) — Claude Code command hooks (`anthropic/claude-code-hook`), user/project `settings.json`, `${CLAUDE_PROJECT_DIR}` semantics, and capability bounds.
- [OpenCode Plugins](integrations/opencode-plugins.md) — Local JavaScript bridge plugin (`opencode/plugin`), native event mapping, exact-workspace semantics, and data boundaries.
- [TraeX Hooks](integrations/traex-hooks.md) — TraeX command hooks (`bytedance/traex-hook`), user/project configuration, event mapping, privacy bounds, and `TRAEX_BIN` canary verification.

## Testing

- [Project Test Gates](testing/test-gates.md) — Project-wide Q0–Q5 UT, integration, and production POSIX PTY E2E gates across Files, Git Changes, Search/Preview, Code Navigation, Edit Mode, and Tab Shell.
- [Headless Terminal Harness](testing/headless-terminal-harness.md) — Shared `crates/latte-term-test` Rust crate (`vt100`, paired DEC/Kitty mode ledger, `local-pty`, SVG/asciicast v2), `scripts/e2e/` transition bridge, and visual export options.
- [Code Agent Observability Test Gates](testing/code-agent-observability-test-gates.md) — G0–G5 synthetic UT, contract, headless E2E, PTY E2E, production negative checks, and real-agent canary gates.

## Engineering

- [Search Performance](engineering/search-performance.md) — Lazy search inventory lifecycle, Refresh snapshot semantics, session persistence, and local timing benchmark instructions.
