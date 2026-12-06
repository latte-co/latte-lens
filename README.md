# Latte Lens

> See what your agents are changing.

Latte Lens is a fast, keyboard-driven terminal repository viewer built in Rust for multi-agent workflows. Keep your workspace tree, syntax-highlighted source and media previews, multi-repo Git diffs, LSP code navigation, and live Code Agent observations visible side by side in a foreground-only TUI that inherits your host terminal theme.

![Latte Lens product showcase](docs/assets/latte-lens-demo.gif)

## Why Latte Lens

- **Read-Only Multi-Repo Git Review** — Discovers root, nested, worktree, and submodule repositories; displays staged, unstaged, deleted, renamed, copied, and untracked diffs with `+added -deleted` counts, zero Git locks (`--no-optional-locks`), and in-memory review marks (`○` / `✓` / `↻`).
- **Bounded Workspace & Safe Previews** — Two-level shallow startup with lazy expansion (`50,000`-entry cap), syntax highlighting, Tree-sitter/Markdown folding, source ↔ typeset Markdown toggle (`m`), built-in bounded PDF, DOCX, and image previews, and risk-classified external open (`o`).
- **LSP Code Navigation & Opt-In Edit** — Lazy on-demand `rust-analyzer`, `gopls`, `pyright`, and `typescript-language-server` (`Ctrl+D/R/O/S`, `Alt+click`, `Alt+←/→`), plus explicit single-file atomic edit mode (`i` → `Ctrl+S`) that never touches Git state.
- **Built for Multi-Agent Terminals** — Vendor-neutral hooks and plugins for **Codex**, **Claude Code**, **OpenCode**, and **TraeX** (`latte-lens hooks setup`), read-only **Herdr** snapshot observation, and `Ctrl+E` anchored draft handoff into running agent composers without auto-submitting.
- **Tabbed Shell, `--attach` & Embeddable Crate** — Parallel `Files`, `Review`, `Search`, and `Chat` tabs (`Ctrl+P` palette, `Ctrl+N`, `Ctrl+B`), per-user Unix socket routing (`latte-lens ps` / `--attach`), and an embeddable UI-agnostic Rust API (`latte_lens::headless::HeadlessWorkspace`, `default-features = false`).

## Quick Start

### Install

**Linux & macOS** (verifies archive SHA-256 and installs into `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/latte-co/latte-lens/main/install.sh | sh
```

**Windows** (PowerShell, installs into `%LOCALAPPDATA%\Programs\latte-lens\bin`):

```powershell
irm https://raw.githubusercontent.com/latte-co/latte-lens/main/install.ps1 | iex
```

**From source** (Rust `1.88+`, edition 2024):

```bash
cargo run -- /path/to/repository
# or install to ~/.cargo/bin:
make install
```

### Usage

```bash
latte-lens                                  # browse current directory
latte-lens /path/to/repository/AGENTS.md    # open a single file directly in preview
latte-lens --attach src/main.rs             # open in an existing Unix instance
latte-lens ps                               # list running instances
latte-lens hooks setup                      # install user-level Code Agent hooks
```

See the [User Guide](docs/usage.md) for installer flags, `--attach` routing rules, complete keyboard & mouse controls, `~/.latte/latte-lens.jsonc` configuration, and safety guarantees.

## Architecture

![Latte Lens System Architecture](docs/assets/latte-lens-architecture.png)

The UI thread renders pure state and never touches disk, Git, or subprocesses; every scan, diff, preview, LSP request, and agent update runs across generation-gated async workers that drop stale completions. Sibling Rust applications embed the bounded workspace, read-only Git, and content-safe preview engines directly via `HeadlessWorkspace` (`default-features = false`), while user config and state stay strictly under `~/.latte/` rather than inside untrusted repositories.

For the module-by-module source map and local verification gates (`make ci`), see [AGENTS.md](AGENTS.md).

## Documentation

- **Usage & Configuration** — [User Guide & Controls](docs/usage.md) · [Keyboard Shortcuts Spec](docs/design/keyboard-shortcuts.md) · [Configuration & Themes](docs/design/configuration-and-themes.md) · [Headless Workspace API](docs/design/headless-api.md)
- **Integrations & Design** — [Documentation Index](docs/README.md) · [Hook Setup & Restore](docs/integrations/hook-setup.md) · [Send to Agent](docs/design/send-to-agent.md) · [External File Open](docs/design/external-file-open.md)
- **Contributing & Testing** — [Contributor Guide](AGENTS.md) · [Project Test Gates](docs/testing/test-gates.md) · [Headless Terminal Harness](docs/testing/headless-terminal-harness.md)

Licensed under the [Apache License 2.0](LICENSE).
