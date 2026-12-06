# Latte Lens User Guide

This guide covers installation options, CLI workflows, keyboard and mouse controls, configuration, previews, safety boundaries, and library embedding. For architectural deep dives and contributor workflows, see [docs/README.md](README.md) and [AGENTS.md](../AGENTS.md).

## 1. Installation Options & Supported Platforms

| Platform | Architectures | Installer |
| --- | --- | --- |
| Linux | x86_64, ARM64 (static musl) | POSIX shell |
| macOS | x86_64, Apple Silicon | POSIX shell |
| Windows | x86_64 | PowerShell |

### Linux and macOS

```bash
curl -fsSL https://raw.githubusercontent.com/latte-co/latte-lens/main/install.sh | sh
```

The installer detects your OS and architecture, verifies the archive's SHA-256 checksum, installs into `~/.local/bin`, and (in an interactive terminal) asks whether to run `latte-lens hooks setup` for detected user-level Code Agent configs.

For unattended installation or pinned overrides:

```bash
curl -fsSL https://raw.githubusercontent.com/latte-co/latte-lens/main/install.sh | sh -s -- -y
```

Supported environment variables: `LATTE_LENS_VERSION=v0.3.0`, `LATTE_LENS_INSTALL_DIR=...`, `LATTE_LENS_YES=1`.

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/latte-co/latte-lens/main/install.ps1 | iex
latte-lens C:\path\to\repository
```

Verifies the Windows x64 `.zip` archive, installs `latte-lens.exe` into `%LOCALAPPDATA%\Programs\latte-lens\bin`, and adds that directory to the current user's `PATH`. Open a new terminal if `latte-lens` is not yet on `PATH`.

For unattended hook setup or pinned versions:

```powershell
$env:LATTE_LENS_YES = "1"
$env:LATTE_LENS_VERSION = "v0.3.0"
$env:LATTE_LENS_INSTALL_DIR = "C:\Tools\latte-lens"
irm https://raw.githubusercontent.com/latte-co/latte-lens/main/install.ps1 | iex
```

### From Source

Requires Rust `1.88+` (edition 2024):

```bash
cargo run -- /path/to/repository
# or install into ~/.cargo/bin:
make install
```

## 2. CLI Usage & Instance Routing

### Inspect a Repository, Directory, or Single File

```bash
# Open a repository or directory (defaults to .)
latte-lens /path/to/repository

# Open a single regular file directly in preview focus
latte-lens /path/to/repository/AGENTS.md
```

Passing a regular file opens a single-file view anchored at its parent directory with immediate Content focus; edit mode (`i`), Markdown rendering (`m`), folding, and Send to Agent (`Ctrl+E`) work as usual.

### Instance Discovery and `--attach` (Unix)

Every running Unix instance announces itself on a per-user Unix-domain socket:

```bash
latte-lens ps
latte-lens ps --json

latte-lens --attach /path/to/repository/AGENTS.md
latte-lens --attach ~/.bashrc
latte-lens --attach --new-tab /path/to/repository
latte-lens --attach --target 12345 /path/to/repository/AGENTS.md
```

Routing precedence:

1. `--target <pid|root>` overrides automatic selection explicitly.
2. Otherwise, the running instance whose workspace root most deeply covers the requested path receives it.
3. If no instance covers the path, a single running instance accepts it automatically (files outside its workspace open in a detached single-file preview tab without entering Git views); with several instances, an interactive shell shows a picker and a non-interactive shell lists instances and suggests `--target`.
4. If no instance is running, a fresh viewer starts for the path.

On Windows, the TUI works normally while `ps` and `--attach` explicitly report that Unix-domain socket instance routing is unavailable. See [IPC and Single-File Opening](design/ipc-and-single-file.md).

### Code Agent Hooks

Install or restore user-level Code Agent hook configurations (Codex, Claude Code, OpenCode, TraeX) at any time:

```bash
latte-lens hooks setup
latte-lens hooks restore <transaction-id>
```

`hooks setup` only touches agent config directories that already exist, merges semantically without clobbering user entries, and writes atomic transactional backups. See [Code Agent Hook Setup and Restore](integrations/hook-setup.md).

## 3. TUI Controls

The canonical keymap specification is maintained in [Keyboard Shortcuts Design](design/keyboard-shortcuts.md).

### Tabs & Layout

| Key | Action |
| --- | --- |
| `1`–`9` | Switch to the Nth open tab |
| `Tab` / `Shift+Tab` | Cycle through open tabs |
| `Ctrl+N` | Open the new-tab menu (`Files` / `Review` / `Search` / `Chat`) |
| `Ctrl+P` | Open the ⌘P palette (switch tabs or open workspace files) |
| `Ctrl+W` | Close the active tab (the last tab cannot be closed) |
| `Ctrl+B` | Toggle the tree sidebar between visible and collapsed |
| `←` / `→` or `h` / `l` | Move focus between Tree and Content panes |

### Tree, Search & View Actions

| Key | Action |
| --- | --- |
| `↑` / `↓` or `j` / `k` | Move selection in Tree or scroll Content |
| `g` / `G` or `Home` / `End` | Jump to first / last row in Tree or top / bottom of Content |
| `PageUp` / `PageDown` | Scroll Content by one viewport page |
| `Shift+←` / `Shift+→` | Scroll Diff/Info horizontally (Preview wraps automatically) |
| `Enter` | In Tree: expand/collapse a directory or open a file in Lens Preview; in Preview: toggle fold at cursor |
| `Backspace` | In focused Tree: step up to the parent directory when a Files tab is re-rooted |
| `/` | Open the file-search popup (preserves session when hidden; `Ctrl+U` clears) |
| `Ctrl+Shift+F` / `Ctrl+T` | Open workspace text-search popup (`F2` case, `F3` whole word, `F4` regex, `F5` ignored files) |
| `Ctrl+F` | Open in-content find bar in Preview, Diff, or Edit mode (`Enter`/`↓`, `Shift+Enter`/`↑`, `F2` case) |
| `p` / `d` | Switch Content pane between Preview and Diff |
| `m` | Toggle Markdown Preview between raw numbered source (default) and rendered reader view |
| `o` | Safely open the selected/active file with the host OS default application |
| `y` / `Y` | Copy relative path (`y`, link path for symlinks) or real/absolute path (`Y`, resolved target in All Files); directories end with `/` |
| `Space` | In Diff: toggle review mark (`○` ↔ `✓`); in Preview: toggle fold at marker |
| `n` / `N` | Jump to next / previous changed file in Diff |
| `x` | In Review tree: dismiss or restore discovery errors under the selected issue, repo, or directory |
| `r` | Refresh repository and workspace snapshot |
| `Esc` | Close active popup/search, cancel pending navigation/image confirmation, or exit edit mode |
| `q` | Close active popup/search first; otherwise press twice within 1.5s to quit |
| `Ctrl+C` / `Ctrl+Shift+C` | Copy current selection (`Ctrl+C` quits immediately when nothing is selected; `Ctrl+Shift+C` copies without quitting) |

### Code Navigation & Folding (Focused Source Preview)

| Key | Action |
| --- | --- |
| `Ctrl+D` | Go to definition (jumps directly on 1 result; opens grouped popup on multiple) |
| `Ctrl+R` | Find references (opens grouped results popup) |
| `Ctrl+O` | Find implementations (opens grouped results popup) |
| `Ctrl+S` | Open bounded document symbols popup (Tree-sitter / Markdown first, LSP fallback) |
| `Alt+←` / `Alt+→` | Navigate backward / forward through committed navigation history |
| `Alt` + hover / click | Underline navigable token under pointer / request definition |
| `[` / `]` | Jump to previous / next visible fold marker |
| `Enter` / `Space` | Toggle fold at current marker |
| `{` / `}` | Collapse / expand all folds |

### Opt-In Edit Mode (Focused Text Source Preview)

| Key | Action |
| --- | --- |
| `i` | Enter edit mode on a text source preview (or confirm bounded TrueColor fallback on an image prompt) |
| `Ctrl+S` | Save file atomically after disk-conflict check (overrides Document Symbols while editing) |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo (2-second single-character coalescing) |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+A` | Copy selection / cut selection / select all |
| `Ctrl+F` | Find within the edit buffer |
| `Tab` / `Shift+Tab` | Indent / outdent |
| `Ctrl+←` / `Ctrl+→`, `Ctrl+Home` / `Ctrl+End` | Move by word or to document start/end (hold `Shift` to extend selection) |
| `Esc` | Exit edit mode (with unsaved changes: press `Esc` again to discard, `Ctrl+S` to save, or any other key to keep editing) |

### Send Selection to Agent (Herdr)

| Key / Gesture | Action |
| --- | --- |
| `Ctrl+E` (or tap `Ctrl` mid-drag, then release) | With a Preview or Git Diff selection inside Herdr, open the send-to-agent picker, type an optional one-line note (`▎`), press `Tab` to switch between anchored fenced code/diff and plain text, and press `Enter` to stage the draft via bracketed paste without submitting |

### Mouse, Type-Ahead & Layout Highlights

- **Tabs & Header**: Click tabs to switch, `+` to open the new-tab menu, `Refresh` to re-scan, `[Open]` / `[Open anyway]` for external open, or breadcrumb segments (`src / main.rs`) to select/re-root parent directories.
- **Tree**: Single-click a directory/container row to expand or collapse; `Alt+click` a directory to re-root the active Files tab; single-click a file to select & preview; double-click a file to focus Lens Preview; right-click for a context menu. Typing in a focused Tree performs case-insensitive type-ahead prefix jump (`Backspace` edits; bound shortcuts and `j`/`k`/`g`/`G` are excluded).
- **Selection & Clipboard**: Drag in Content to select and copy on release (excluding line-number gutters and preserving logical lines/tabs). Latte Lens writes to both the native clipboard and OSC 52.
- **Edit Mode Mouse**: Click to move caret, drag to select, double-click to select UAX#29 words, scroll wheel to pan, and bracketed paste for multi-line inserts.
- **Resizable Split**: Drag the vertical divider (Tree minimum 16 columns, Content minimum 24 columns). The tree docks on the right by default and persists `tree_side` and `tree_hidden` in `~/.latte/lens/state/layout.json`.

## 4. Configuration & Themes

User-level configuration lives at `~/.latte/latte-lens.jsonc` on Linux, macOS, and Windows (override with an absolute path in `LATTELENS_CONFIG`). JSONC comments and trailing commas are supported:

```jsonc
{
  "code_navigation": {
    "languages": {
      "rust": {
        "engine": {
          "type": "language_server",
          "command": ["/absolute/path/to/rust-analyzer"]
        }
      },
      "python": { "enabled": false }
    }
  },
  "appearance": {
    "prefer": "dark",
    "dark": "themes/my-dark.jsonc",
    "light": "latte-light"
  }
}
```

- **Code navigation defaults**: Enabled by default using `rust-analyzer`, `typescript-language-server --stdio`, `pyright-langserver --stdio`, and `gopls serve` discovered on `PATH` and started lazily on first request. Latte Lens never installs servers, rejects workspace-local configs/executables and Windows shell wrappers, and enforces a 32 MiB/session and 192 MiB global logical navigation payload budget.
- **Foreground-only theming**: Built-in presets are `latte-dark` and `latte-light`. External JSONC themes support `extends`, `palette`, `semantic`, `files.categories`, and `files.extensions` overrides. Latte Lens never paints a global canvas background and respects `NO_COLOR`, `COLORTERM`, `TERM`, `COLORFGBG`, and `LATTE_LENS_THEME`.
- **Persisted state**: Runtime state (`layout.json`, `ignored-error-paths.json`, `session-index/`, `hook-backups/`) is stored under `~/.latte/lens/state/` (overridable via `LATTE_LENS_STATE_DIR` or `LATTE_HOME`).

See [Configuration and Themes](design/configuration-and-themes.md) and [Code Navigation Design](design/code-navigation.md).

## 5. Previews, Safety & Read-Only Boundary

- **Read-only by default**: Latte Lens inspects files and invokes the system `git` CLI with optional locks disabled. It never stages, resets, checks out, cleans, or rewrites Git state. The sole write path is explicit opt-in edit mode (`i` → `Ctrl+S` in `src/edit.rs`), which atomically writes only the single edited file after content-based conflict detection.
- **Symlink policy**: Interactive **All Files** treats the workspace as a filesystem view—directory symlinks expand lazily on demand (never eagerly recursed at startup) and file symlinks preview their resolved regular target (`⇢ target` in the tree, `↗` real path in the header). **Git Changes**, **Dependency Source**, and **Headless** reads remain strict no-follow, rendering tracked symlinks as bounded target-path text. FIFOs, sockets, devices, and Windows reparse points are always declined.
- **Markdown**: Opens in raw numbered source by default so selection, folding, navigation, and `i` editing map to exact line numbers. Press `m` for a bounded, offline typeset reader view (`pulldown-cmark`) with no network fetches and sanitized HTML.
- **Built-in rich-media previews** (`rich-media` feature, 32 MiB input cap, magic-first verification):
  - **PNG / JPEG / GIF / WebP**: Shows verified header metadata first. Press `o` / `[Open]` for the host viewer; if headless or an opener fails, Lens asks before pressing `i` to render a bounded TrueColor half-block preview (first frame for animations; disabled on `TERM=dumb`).
  - **PDF**: Reports metadata and exact page count, extracting every page's text within safety/output budgets (marks textless pages and possible scans; no OCR).
  - **DOCX**: Extracts core properties, headings, paragraphs, lists, and tables; rejects macro-enabled files and external relationships.
- **Unified external open (`o` / `[Open]`)**: Verified passive formats open via shell-free platform adapters (`open`, `xdg-open`/`gio open`, `ShellExecuteW`) after file-fingerprint revalidation. Unknown regular non-executable files require an explicit second `o` or `[Open anyway]`. Executables, scripts, launchers, macro-capable Office documents, special files, and extension/content mismatches are permanently blocked.
- **Custom preview providers**: Implement `latte_lens::preview::PreviewProvider` and register it via `App::with_preview_registry` or `App::register_preview_provider` (later registrations take priority). See [Preview Providers](design/preview-providers.md).

## 6. Embedding as a Library (`headless`)

Sibling Rust applications can embed Latte Lens's workspace tree, content-safe preview, and read-only Git diff engine without TUI or binary-media dependencies by disabling default features:

```toml
latte-lens = { version = "0.3", default-features = false }
```

Drive `latte_lens::headless::HeadlessWorkspace` on a background worker thread for `list_tree()`, `expand_directory(rel)`, `load_preview(rel)`, `load_git_changes()` / `load_git_changes_with_stats(bool)`, and `load_file_diff(rel)`. See [Headless Workspace API](design/headless-api.md).

## 7. Platform Validation Matrix

| Validation Surface | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Locked build, unit & integration tests (stable + MSRV 1.88) | CI | CI | CI |
| Real framed LSP & descendant process-tree cleanup | Process group in CI | Process group in CI | Job Object (`CreateProcessW`) in CI |
| Release archive & SHA-256 verification | CI (`.tar.gz`, musl) | CI (`.tar.gz`) | CI (`.zip`) |
| Interactive PTY E2E (`make e2e`, `make agent-e2e-tui`) | CI (POSIX PTY) | CI (POSIX PTY) | Native process tests (no PTY harness) |
| Instance routing (`latte-lens ps`, `--attach`) | Supported | Supported | Unavailable (requires Unix sockets) |
