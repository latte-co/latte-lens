# Headless Workspace API

Status: Implemented (`src/headless.rs`, `src/lib.rs`, `tests/e2e_headless.rs`).

`latte_lens::headless::HeadlessWorkspace` exposes Latte Lens's bounded workspace tree scanner, content-safe preview pipeline, syntax highlighter, and read-only Git diff engine as a UI-agnostic Rust library API. Sibling tools (such as Latte Code or desktop hosts) can embed these capabilities directly without pulling in Ratatui rendering or binary media parsers.

## 1. Cargo Dependency and Feature Flags

To embed the text/code inspection and Git diff engine with a minimal dependency footprint, disable default features:

```toml
[dependencies]
latte-lens = { version = "0.3", default-features = false }
```

| Feature | Default | What It Controls |
| --- | --- | --- |
| `rich-media` | Enabled | Built-in PNG/JPEG/GIF/WebP, PDF, and DOCX preview providers (`image`, `lopdf`, `quick-xml`, `zip`). |
| `agent-observability` | Enabled | `latte_lens::agent` module, hook CLI subcommands, and Herdr snapshot observer. |
| `tree-sitter-go`, `tree-sitter-javascript`, `tree-sitter-python`, `tree-sitter-rust`, `tree-sitter-typescript` | Enabled | Tree-sitter syntax grammars used for code folding, local document symbols, and navigable token indexing. |

`make check` verifies the full workspace (`--workspace --all-targets --all-features --locked`), `latte-lens` with `--all-targets --no-default-features --locked`, and `latte-term-test` with `--all-targets --no-default-features --locked`.

## 2. Public API Surface

Construct one `HeadlessWorkspace` per workspace root and invoke its blocking filesystem/Git methods on a background worker thread so UI threads stay non-blocking:

```rust
use std::path::Path;
use latte_lens::headless::HeadlessWorkspace;

let workspace = HeadlessWorkspace::new("/path/to/workspace");

// Bounded initial two-level directory listing with cached Git statuses
let tree = workspace.list_tree()?;

// Lazy single-level expansion for any directory listed in `tree.unloaded_directories`
let expanded = workspace.expand_directory(Path::new("src"))?;

// Content-safe, syntax-highlighted file preview
let preview = workspace.load_preview(Path::new("src/main.rs"))?;

// Workspace-scoped read-only Git changes and annotated unified diff
let changes = workspace.load_git_changes()?; // equivalent to load_git_changes_with_stats(true); pass false to omit stats
let diff = workspace.load_file_diff(Path::new("src/main.rs"))?;
```

### Methods

| Method | Return Type | Behavior |
| --- | --- | --- |
| `HeadlessWorkspace::new(root)` | `Self` | Canonicalizes `root` (falling back to the raw path if canonicalization fails) and initializes `PreviewRegistry::with_builtins()`. |
| `root(&self)` | `&Path` | Returns the configured workspace root. |
| `invalidate_git_cache(&self)` | `()` | Clears the cached workspace-relative Git `StatusMap` so the next `expand_directory` queries Git freshly. |
| `list_tree(&self)` | `Result<WorkspaceTreeSnapshot>` | Runs a bounded initial scan (`DEFAULT_INITIAL_SCAN_DEPTH`, `DEFAULT_MAX_ENTRIES = 50,000`) and refreshes the cached Git status map. |
| `expand_directory(&self, relative_dir)` | `Result<WorkspaceTreeSnapshot>` | Expands one directory level lazily using the cached Git status map (follows directory symlinks like the TUI All Files view). |
| `load_preview(&self, relative_path)` | `Result<FilePreviewSnapshot>` | Produces a bounded, syntax-highlighted preview through `PreviewRequest::open_regular` (`DEFAULT_MAX_BYTES`, `DEFAULT_MAX_LINES`). |
| `load_git_changes(&self)` | `Result<GitChangesSnapshot>` | Loads uncommitted Git changes scoped to `root` including batched `DiffStat` line counts (shorthand for `load_git_changes_with_stats(true)`). |
| `load_git_changes_with_stats(&self, include_stats)` | `Result<GitChangesSnapshot>` | Same as above; pass `false` to skip batched `git diff --numstat` and bounded untracked-file line counts (`DiffStat`). |
| `load_file_diff(&self, relative_path)` | `Result<FileDiffSnapshot>` | Produces unified diff lines, 1:1 semantic `DiffLineAnnotation` entries (`latte_lens::diff`), and added/deleted totals. |

### Snapshot Types

- `WorkspaceTreeSnapshot`: `entries: Vec<FileEntry>`, `truncated: bool`, `unloaded_directories: HashSet<PathBuf>`.
- `FilePreviewSnapshot`: `path`, `lines`, `highlights` (1:1 aligned with `lines`), `truncated`, `show_line_numbers`, `kind: PreviewKind`, `unsupported_reason`.
- `GitChangesSnapshot`: `is_git_repo`, `branch: Option<String>` (including `detached@<short-sha>`), `changes: Vec<GitChangeSummary>` (`path`, `original_path`, `status`, `diff_stat`).
- `FileDiffSnapshot`: `path`, `status`, `lines`, `annotations: Vec<DiffLineAnnotation>`, `added`, `deleted`.

## 3. Path and Safety Contract

1. **Workspace-relative paths everywhere**: Every input and returned path (except `HeadlessWorkspace::root()`) is relative to `root`, even when `root` is a subdirectory inside a larger Git repository. Empty paths, absolute paths, and parent-directory traversal (`..`) are rejected.
2. **Strict no-follow previews**: `load_preview` routes through `PreviewRequest::open_regular` in non-following mode, declining symlinks, FIFOs, sockets, devices, directories, and Windows reparse points.
3. **Bounded lazy directory expansion**: `expand_directory` follows directory symlinks (matching the TUI All Files view) while remaining bounded by `DEFAULT_MAX_ENTRIES` and rejecting traversal escapes.
4. **Read-only Git boundary**: Every Git operation executes via `GitRepo` (`src/git.rs`) with optional Git locks disabled (`--no-optional-locks`), never staging, resetting, or modifying the repository.

## 4. Verification

- Integration suite: `tests/e2e_headless.rs` (covers subdirectory workspaces, lazy expansion, Git status caching/invalidation, rename/copy diffs, symlink/traversal rejection, and previews).
- Feature matrix: `make check` confirms `--no-default-features` builds cleanly without `rich-media`, `agent-observability`, or `tree-sitter-*`.
