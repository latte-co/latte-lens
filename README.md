# Latte Lens

> See what your agents are changing.

Latte Lens is a repository viewer designed for multi-agent terminals. It keeps
the working tree, source preview, and Git diff visible in one fast,
keyboard-driven TUI.

![Latte Lens showing a bounded workspace tree and README preview](docs/assets/latte-lens-workspace-preview.png)

## Current prototype

- Collapsible, bounded workspace tree with lazy directory loading
- Staged, unstaged, deleted, renamed, and untracked file status
- Colorized staged and working-tree diffs with old/new line numbers and emphasized additions/deletions
- Per-file added/deleted line counts and review markers that become stale when the diff changes
- Numbered, syntax-highlighted previews for recognized source files, with plain-text fallback
- Built-in bounded previews for PNG, JPEG, GIF, WebP, PDF, and DOCX, plus custom providers
- Side-by-side tree and content panes, so context stays visible while reading
- A bounded file sidebar, single divider, and quiet focus/selection accents instead of boxed panels
- Left-pane tabs for the complete workspace tree or repository-grouped Git changes
- IDEA-style file and workspace search popups that preserve each query, result list, and selection while hidden
- Keyboard and mouse navigation across scope tabs, tree, and content, with clickable controls and wheel scrolling
- Terminal-native background and default text colors
- Automatic refresh when entering Git Changes, plus keyboard and clickable manual refresh
- Graceful directory-tree mode outside Git repositories

## Install

| Platform | Architectures | Installer |
| --- | --- | --- |
| Linux | x64, ARM64 | POSIX shell |
| macOS | x64, Apple Silicon | POSIX shell |
| Windows | x64 | PowerShell |

### Linux and macOS

Install the latest GitHub release:

```bash
curl -fsSL https://raw.githubusercontent.com/latte-co/latte-lens/main/install.sh | sh
```

The installer detects the operating system and architecture, downloads the
matching release archive, verifies its SHA-256 checksum, and installs the
binary to `~/.local/bin`. Until the first stable release exists, it falls back
to the newest preview and prints a warning. After the binary is installed, an
interactive terminal asks whether to configure user-level Code Agent hooks.
For unattended installation, accept that step explicitly:

```bash
curl -fsSL https://raw.githubusercontent.com/latte-co/latte-lens/main/install.sh | sh -s -- -y
```

### Windows

Run this from PowerShell:

```powershell
irm https://raw.githubusercontent.com/latte-co/latte-lens/main/install.ps1 | iex
latte-lens C:\path\to\repository
```

The PowerShell installer downloads and verifies the Windows x64 package,
installs it to `%LOCALAPPDATA%\Programs\latte-lens\bin`, and adds that directory
to the current user's `PATH`. Open a new terminal if `latte-lens` is not yet
available in the current session.

The installer prompts before configuring user-level Code Agent hooks. A saved
installer also accepts `-y`/`-Yes`; piped automation can use the equivalent
environment opt-in:

```powershell
$env:LATTE_LENS_YES = "1"
irm https://raw.githubusercontent.com/latte-co/latte-lens/main/install.ps1 | iex
```

Pin a release or change the destination before running the installer:

```powershell
$env:LATTE_LENS_VERSION = "v0.1.0-beta.5"
$env:LATTE_LENS_INSTALL_DIR = "C:\Tools\latte-lens"
irm https://raw.githubusercontent.com/latte-co/latte-lens/main/install.ps1 | iex
```

## Run it

Build and run directly from a checkout:

```bash
cargo run -- /path/to/repository
```

Install the command from this checkout, then run it from anywhere:

```bash
make install
latte-lens /path/to/repository
```

Passing a regular file opens a single-file view containing exactly that
file — like an editor opening a document. The workspace root becomes the
containing directory, the file's preview loads immediately with focus on
the content pane, and edit mode (`i`) and Send to Agent (`Ctrl+E`) work
as usual:

```bash
latte-lens /path/to/repository/AGENTS.md
```

Every running instance announces itself on a private per-user socket, so you
can list the instances you currently have open:

```bash
latte-lens ps
latte-lens ps --json
```

The same socket lets a second command deliver a path into a viewer that is
already open. `--attach` hands the path to the running instance whose
workspace covers it (the deepest root wins) and reveals it on the active
Files tab; `--new-tab` opens it in a fresh Files tab instead. Routing needs
no extra flags in the common cases: if only one instance is running, any
path — even a file outside its workspace such as `~/.bashrc` — goes straight
to it, and if several instances are running and none of them covers the
path, you choose one from a short interactive menu (a non-interactive shell
instead lists the instances and suggests `--target`). A file delivered to an
instance whose workspace does not contain it opens in its own new tab as a
detached preview: that tab lists just the one file (the workspace tree never
opens), its content pane resolves through the same boundary-gated machinery
used for dependency sources, and it never enters the Git views. `--target <pid|root>` overrides
the automatic choice outright. Missing paths and out-of-workspace
directories are still rejected. Without any running instance, a fresh
viewer starts for the same path:

```bash
latte-lens --attach /path/to/repository/AGENTS.md
latte-lens --attach ~/.bashrc
latte-lens --attach --new-tab /path/to/repository
latte-lens --attach --target 12345 /path/to/repository/AGENTS.md
```

Instance delivery and `latte-lens ps` are **Unix-only** for now: they use
Unix-domain sockets, which stable Rust on Windows does not yet expose. On
Windows the TUI works as usual, but `ps` and `--attach` report that the
commands are unavailable rather than failing silently.

By default, Cargo installs `latte-lens` into `~/.cargo/bin`.

Install hooks later, or restore the exact pre-setup configuration printed by a
successful setup:

```bash
latte-lens hooks setup
latte-lens hooks restore <transaction-id>
```

Inside the TUI:

| Key | Action |
| --- | --- |
| `↑` / `↓` | Move the focused tree or scroll focused content |
| `←` / `→` | Focus Tree or Content |
| `shift-←` / `shift-→` | Scroll Diff/Info horizontally; Preview wraps automatically |
| `j` / `k` | Move in the focused tree, or scroll the focused content pane |
| `1`-`9` | Switch to the Nth open tab |
| `tab` / `shift-tab` | Cycle through open tabs |
| `ctrl-n` | Open the new-tab menu (Files / Review / Search / Chat) |
| `ctrl-w` | Close the current tab (the last tab cannot be closed) |
| `ctrl-b` | Toggle the tree pane between docked and collapsed |
| `ctrl-p` | Open the ⌘P palette (tab switching + file opening) |
| `h` / `l` | Focus the tree or content pane |
| `enter` | With Tree focused, expand/collapse a directory or open the selected file in Lens Preview; with Preview focused, retain the fold action below |
| `/` | Open the file search popup |
| `ctrl-f` | Find in the current Preview or Diff |
| `ctrl-d` | In focused Preview content, go to the definition; one result jumps directly and multiple results open the navigation popup |
| `ctrl-r` | Find references in the navigation popup, including when there is only one result |
| `ctrl-o` | Find implementations in the navigation popup, including when there is only one result |
| `ctrl-s` | In edit mode, save the file (atomic write with conflict detection); otherwise, open bounded document symbols for the current Preview |
| `alt-←` / `alt-→` | Move backward or forward through successful navigation locations |
| `alt` + mouse move / left click | Underline the complete navigable token under the pointer, or request its definition |
| `[` / `]` | In focused Preview content, jump to the previous or next visible fold marker |
| `enter` / `space` | In focused Preview content, toggle the fold at the current marker |
| `{` / `}` | In focused Preview content, collapse or expand all folds |
| `ctrl-shift-f` / `ctrl-t` | Open the workspace text-search popup; `ctrl-t` works in terminals that cannot distinguish `ctrl-shift-f` from `ctrl-f` |
| `p` / `d` | Show Preview or Diff in the right pane |
| `m` | In a Markdown Preview, switch between the raw numbered source and the rendered (typeset) view; opening another Markdown file resets to source |
| `o` | Safely open the current Tree/Content file with the system default app; confirm an unknown non-executable file only after Lens explicitly asks |
| `i` | In a text source Preview, enter edit mode (Markdown opens in source by default); for a verified image with no system app, confirm a bounded TrueColor terminal preview |
| `ctrl-z` / `ctrl-y` | In edit mode, undo / redo |
| `y` / `Y` | Copy the selected path: `y` copies the relative path (the link path for symlinks), `Y` copies the real/absolute path (resolved target for symlinks in All Files scope); directories get a trailing `/` |
| `space` | Mark the displayed file diff reviewed; press again to clear the mark |
| `x` | In the Review tree, dismiss (or restore) discovery errors under the selected issue, repository, or directory group |
| `n` / `N` | Next or previous changed file in Diff |
| `r` | Refresh repository state |
| `q` / `esc` | Press twice within 1.5 seconds to quit; `esc` closes an active search first |
| `ctrl-c` | Quit immediately when no content is selected; copy the current selection otherwise |
| `ctrl-e` | With a selection in the Preview or Git Diff pane, open the send-to-agent picker; type a one-line note, `Tab` between an anchored fenced block and plain text, then stage the message in a running agent session's input without submitting (Preview anchors to `path:line`; Diff anchors to the hunk's file with a `diff` fence, falling back to plain text when the selection spans multiple files; terminal workspace manager such as Herdr required) |

Mouse controls:

- Click a tab in the tab bar to switch to it; click `+` to open the new-tab menu (Files / Review / Search / Chat). Each tab owns its own projection (left pane) and content (right pane).
- Click `Refresh` in the header (or press `r`) to re-scan the repository without leaving the current view.
- Click a tree row to select it. Click the `▸`/`▾` disclosure triangle (or double-click a directory row) to expand or collapse it; double-click a file row to preview it. Moving the pointer over a row highlights it.
- When the Tree is focused, type a letter to jump to the first visible entry whose name starts with it (case-insensitive). Continue typing to narrow the prefix; `Backspace` deletes the last character. The prefix shows in the Tree heading and resets after a short idle gap or any navigation key. Characters already bound to global shortcuts (`r`, `d`, `p`, `m`, `o`, `y`, `q`, `/`, `h`, `l`, digits) or vim navigation (`j`, `k`, `g`, `G`) are not captured by type-ahead.
- The Content heading shows the selected file's path as clickable breadcrumbs (`src / main.rs`). Click a parent segment to select that directory in the Tree.
- Right-click a tree row to open a context menu with row-appropriate actions: expand/collapse or preview, copy relative/absolute path, and open externally. Navigate with `↑`/`↓` or `j`/`k`, `Enter` to execute, `Esc` to dismiss.
- A scrollbar appears on the right edge of the Content area when the content overflows, with the thumb position tracking the scroll offset.
- Click `[Open]` in the Content heading to use the same system-open action. Unknown non-executable files change it to `[Open anyway]`; only that explicit button or a second `o` confirms, never `Enter`, double-click, or key repeat.
- Click `Open` or `Text` in the Files heading to open file or workspace text search. Search uses a centered popup whose width is independent of the Files pane; text matches show their path and source line separately.
- In the popup, type directly, use `↑`/`↓` to preview results, and press `Enter` to open one. `Esc`, the close button, and opening a result hide the popup without clearing its query, results, selection, or scroll position. Reopening File or Text search restores that mode's previous session.
- Press `Ctrl+U` or click `Clear` to explicitly clear the current search. `/` reopens the saved file-search session and `Ctrl+Shift+F` or `Ctrl+T` reopens the saved workspace-text session. Text search keeps `F2` for case sensitivity, `F3` for whole words, `F4` for regular expressions, and `F5` for ignored content.
- In a Preview or Diff, `Ctrl+F` opens an in-content find bar. `Enter`/`↓` and `Shift+Enter`/`↑` move between matches, `F2` toggles case sensitivity, and `Esc` closes it. The same controls are clickable. Use `Ctrl+Shift+F` or the terminal-safe `Ctrl+T` for workspace text search.
- Built-in source previews show `▾`/`▸` fold markers in the line-number gutter. Click a marker, or focus Content and use `[`/`]`, `Enter`/`Space`, and `{`/`}`. Markdown headings and fenced blocks fold structurally; Rust, TypeScript/JavaScript, Python, and Go fold semantic declarations. Finding a hidden body match expands its ancestors, while copied selections always use the original source rather than the visual summary.
- In a supported built-in source Preview, hold `Alt` while moving the mouse to underline a complete navigable token, then `Alt`-click to request its definition. Keyboard navigation uses the same `Ctrl` + mnemonic style as search: `Ctrl+D` definition, `Ctrl+R` references, `Ctrl+O` implementations, and `Ctrl+S` document symbols. References and implementations always open a file-grouped results popup; on wide terminals it previews the selected location without replacing the main Content pane. Press `Enter` or click a location to commit its jump; file-group headers only expand or collapse their locations. A safe external result inside a recognized dependency package (`go.mod`, `Cargo.toml`, `package.json`, `pyproject.toml`, or `setup.py`) opens a read-only `Dependency Source` view without adding it to the workspace Tree or Git scopes; use `Alt`+`←` to return. Other external results are rejected. Semantic navigation never falls back to a same-name AST/workspace guess: when no supported language server is available it reports the unavailable state and leaves the current view unchanged.
- In Git Changes, selecting a file keeps its owning-repository diff in Content. Click a container's disclosure triangle or double-click it to expand/collapse, use `Enter` or file double-click to open the working-tree file in Lens Preview, and use `o` or `[Open]` when you explicitly want the system default app.
- Click a pane to focus it, or use the wheel over either pane to navigate it.
- In edit mode (`i` in a text Preview), click to position the caret, drag to select text, or double-click to select a word (UAX#29 word boundaries). `Esc` exits edit mode (press twice to discard unsaved changes, or `s` to save and exit).
- Drag the vertical divider to resize Tree and Preview/Diff. Tree keeps a 28-column minimum and the content pane keeps 24 columns.

All Files remains bounded by the selected workspace, includes dotfiles and
ignored paths, excludes only Git's internal `.git` metadata, and begins with
directories collapsed. Every workspace starts with only the first two path
components loaded. Directories at that boundary are enumerated asynchronously,
one level at a time, when expanded, so a drive root and an ordinary directory
with a very large subtree follow the same bounded startup path. Git Changes discovers repositories below that boundary,
groups each visible repository under a selectable header, and shows only its
changed files and required directories. Repository and Git-change directories default
expanded; clean irrelevant leaves are hidden, while relationship, submodule,
placeholder and isolated repository-error states remain visible. Repository
headers use the repository directory name when only one repository is visible;
multi-repository workspaces keep `.` for the workspace root and relative paths
for descendants. Repository discovery limits stay in the surrounding status UI instead of becoming
selectable tree rows. Expansion and repo+row selection identities persist
across successful refreshes. Dirty repository headers use a quiet warm dot and label, while clean
repositories stay muted for fast scanning. In both scopes `p` and `d`
explicitly switch the right-side content.
Git Changes shows `+added -deleted` totals for each file. Reviewable files use
`○` for unreviewed, `✓` for the currently displayed version reviewed, and `↻`
when a later refresh finds that the staged or working-tree version changed.
Review marks live only for the current Latte Lens process and never modify the
viewed repository.
The focused panel uses a
lavender dot and title, the selected tree row uses a slim accent rail, and the
footer begins with `Tabs`, `Tree`, or `Content`. These cues use terminal text
styles without painting a background or enclosing each pane in a box.
Latte Lens does not paint its own canvas background, so it follows the host
terminal theme, including embedded terminals.

Each filesystem traversal is capped at 50,000 entries to keep refreshes and
on-demand directory loads bounded.
When that cap omits additional paths, both tree scopes show an entry count with
`+` and `PARTIAL`; empty partial results are described as partial rather than
as a complete or clean repository view.
The intentional shallow repository scan used during startup is provisional, so
it does not flash a partial warning while Git Changes loads the full bounded
repository graph. Actual directory, repository, or full-depth limits still
surface as partial status.

## Stack

- **Rust** for a small, fast, single-binary terminal tool
- **Ratatui + Crossterm** for rendering and terminal input
- **System Git CLI** as the compatibility boundary for worktrees, user config,
  diff drivers, and future Git features
- **ignore** for fast bounded filesystem walking with filters disabled in All Files
- **regex** for bounded, cancellable workspace text search

Repository discovery, Git status, tree scans, lazy directory loads, diffs, and
previews run on a dedicated background worker. Startup repository discovery
uses the same two-level boundary; opening Git Changes explicitly requests the
full bounded repository graph. Text searches use a separate cancellable worker,
and build their full candidate inventory only after the first text query, so a
large query cannot block refresh or preview or turn startup into a second eager
walk. The event loop only applies
the latest requested generation, so stale refreshes, selections, or searches
cannot replace newer state. Diff and Git-change preview requests carry their
owning repository identity, including rename/copy source paths.
The terminal UI renders immediately at startup while the first file-tree and
repository snapshot loads in the background; its loading state remains
interactive, and the completed snapshot replaces it without restarting the UI.
File watching is not implemented; entering Git Changes or pressing `r`
requests a fresh graph-aware snapshot.

## Code navigation

Definition, references, and implementations are enabled by default on Linux,
macOS, and Windows. Latte Lens looks for the standard language-server command
for each supported language on `PATH` and starts it only when navigation for a
file of that language is requested. It never installs a server. When the
matching command is unavailable, semantic navigation reports the unavailable
state and leaves the current file, tree, viewport, and history unchanged.
Tree-sitter and Markdown parsing still provide bounded folding and local
document symbols; they are not semantic fallbacks.

Latte Lens uses the same cross-platform Latte configuration directory as the
other Latte applications: `~/.latte`. Its user configuration is
`~/.latte/latte-lens.jsonc` on Linux, macOS, and Windows. Set
`LATTELENS_CONFIG` to an absolute path only when an alternate product
configuration file is required.

`code_navigation` is the user-facing feature. A language server is its current
engine, rather than a separate configuration domain. The built-in defaults are
`rust-analyzer`, `typescript-language-server --stdio`, `pyright-langserver
--stdio`, and `gopls serve`. The file is an optional field-by-field override:
omit a field to inherit its built-in value, use `enabled: false` to disable the
feature or one language, and provide `engine.command` only to replace a default
command. The command is a shell-free argv array whose first item may be an
absolute native executable or a basename:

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
      "python": { "enabled": false },
    }
  }
}
```

`appearance` chooses the built-in foreground-only theme or an external JSONC
theme file. The built-in identifiers are `latte-dark` and
`latte-light`; both are tuned for terminal contrast while keeping the
Latte roles. Relative theme paths resolve from the directory that
contains `latte-lens.jsonc`, and theme files may inherit a preset or another
theme with `extends`:

```jsonc
{
  "appearance": {
    "prefer": "dark",
    "dark": "themes/my-dark.jsonc",
    "light": "latte-light"
  }
}
```

Theme files can override palette names, semantic tokens, coarse file
categories, and exact file extensions. File-extension colors take precedence
over the coarse category color; directories and symlinks keep their own cues.

```jsonc
{
  "extends": "latte-dark",
  "palette": {
    "blue": "#61afef"
  },
  "semantic": {
    "dir": "$blue",
    "tree_accent": "$blue"
  },
  "files": {
    "categories": {
      "config": "#00ffff",
      "doc": "$subtext0",
      "media": "$mauve",
      "binary": "$peach",
      "executable": "$green",
      "plain": "$text"
    },
    "extensions": {
      "rs": "#ff8800",
      ".jsonc": "$teal"
    }
  }
}
```

The file accepts JSONC line/block comments and trailing commas. Configuration is
user-level only. Workspace commands, Windows shell wrappers, broken or cyclic
links, and executables whose canonical target is inside the opened workspace
are rejected. A user-level package-manager symlink may be used as the command:
Latte Lens resolves it once, stores only the canonical executable and its file
identity, and never follows a later retargeting of that entry link. Canonical
target identity and workspace exclusion are checked again immediately before
every spawn. The external language server remains trusted host tooling and may
have capabilities outside Latte Lens's read-only protocol behavior.

Navigation uses logical payload admission limits of 32 MiB per session and
192 MiB globally, including framed bodies, parse scratch reservations,
normalized results, document indexes, and revalidation buffers. These are
application accounting limits, not RSS or allocator hard caps.

## Platform support

| Validation surface | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Locked compile and unit/integration tests | CI | CI | CI |
| Real framed LSP and descendant process-tree cleanup | Process group in CI | Process group in CI | Job Object in CI |
| Native release build, package, and SHA-256 checksum | CI (`.tar.gz`) | CI (`.tar.gz`) | CI (`.zip` containing `latte-lens.exe`) |
| Interactive PTY E2E | CI (POSIX PTY) | CI (POSIX PTY) | Not currently covered |

Windows CI runs the framed definition journey through the production direct
`CreateProcessW` spawner and a separate descendant-held-pipe Job Object cleanup
journey before the full locked suite and package checks. The interactive
harness uses POSIX PTY APIs, so Windows process integration—not a fake PTY—is
its native lifecycle evidence.

## Architecture

```text
src/main.rs   CLI entry point and terminal lifecycle
src/app.rs    application state, focus, and keyboard interaction
src/runtime.rs bounded background I/O worker and generation state
src/folding.rs bounded Markdown and Tree-sitter fold extraction
src/tree.rs   ignore-aware working-tree scan
src/git.rs    Git status and diff boundary
src/repo_graph.rs bounded repository discovery, relationships, and owning-repo routing
src/preview.rs extensible preview registry and built-in text provider
src/clipboard.rs native clipboard commands with an OSC 52 terminal fallback
src/ui.rs     Latte-styled Ratatui rendering
```

Test-only terminal tooling lives outside `src/`: `crates/latte-term-test/` is a
shared headless terminal test-harness crate (VT100/TrueColor screen model, paired
terminal-mode ledger, evidence receipts, SVG/asciicast/PNG exporters, and the Unix
`PtySession` driver) consumed as a dev-dependency and never shipped.

## Preview providers

Clean text and code files open in preview mode automatically. Changed files
open in diff mode; press `p` to inspect their current source or `d` to return to
the diff. Preview reads are capped by both bytes and lines. The All Files view
is a filesystem view: it follows symbolic links, so a directory symlink expands
like a directory and a file symlink previews its target's content. A symlink row
is marked in the tree with `⇢ target` (the raw link text), and previewing a link
shows its resolved real path in the content header (`↗`). Git Changes and other
repository reads keep the strict policy, rendering a tracked symlink as its
bounded target-path text without opening the target. Every read still declines
FIFOs, sockets, devices, and Windows reparse points, and applies the same
non-blocking, byte-and-line-bounded I/O to a link's target.

Markdown files (`.md`/`.markdown`, case-insensitive extension) open in the
**raw numbered source view** by default, so mouse selection, copy, folds, code
navigation, and `i` editing work against the exact text and line numbers of the
file. Press `m` to switch to the rendered reader view, where heading `#`,
emphasis `*`/`**`/`~~`, code, and link markup is hidden, while headings,
paragraphs, lists (`•`, numbered, `☐`/`☑` tasks), block quotes (`┃`), fenced
code blocks, tables, and rules (`─`) are typeset and colored with dedicated
foreground styles. Link URLs are not shown and nothing is fetched; images
render as an `[image]` marker with their alt text, and raw HTML is displayed as
sanitized text. The rendered view has no line numbers, folds, code navigation,
or edit mode. Press `m` again to return to source; opening another Markdown
file always resets to the source view. Rendering is bounded by the same
byte/line caps and a parser event/time budget — a document that exceeds them,
contains NUL bytes, or is not valid UTF-8 stays in the source view. Mouse
selection and copy in the rendered view capture the typeset text (no markup or
URLs), not the original source.

PNG, JPEG, GIF, and WebP files initially show verified metadata only. Press `o`
or click `[Open]` to explicitly open the image in the host system's default
viewer. When a Linux
session has no graphical display, or an opener is unavailable or fails, Lens
does not silently substitute a lossy rendering: it asks whether to press `i`
for a bounded TrueColor half-block preview sized to the current Content pane,
or `Esc` to cancel. `TERM=dumb` keeps metadata only. Animated images use the
first frame for the confirmed terminal fallback.

PDF previews report metadata and the exact page count, then extract every
page's text unless an output or safety budget is reached. Pages without a text
layer are marked individually, and an all-textless document is identified as a
possible scan; OCR is not performed. DOCX previews extract core properties,
headings, paragraphs, lists, and tables. These binary previews are limited to
32 MiB of input, validate the actual file signature/container instead of
trusting the extension, sanitize terminal control characters, and never run
macros, PDF actions, attachments, external relationships, scripts, or network
requests during Lens' internal preview.

System opening is a separate, format-independent user action. Verified passive
images, PDF, non-macro OOXML documents, bounded text/source, common media, and
archives can use the host default app even when their Lens preview is textual or
unsupported. Unknown regular non-executable files require a second `o` or
`[Open anyway]`; scripts, executable/installer signatures or permission bits,
launchers, shortcuts, macro-capable Office files, special filesystem objects,
and recognizable extension/content mismatches are blocked without an override.
The worker reopens and compares the file fingerprint immediately before using a
shell-free platform adapter. Linux without `DISPLAY`/`WAYLAND_DISPLAY` reports
that no desktop app is available and preserves the internal preview; only a
verified image additionally offers the explicit `i` TrueColor fallback.

Preview and diff text wrap to the current pane width. A logical source or diff
line keeps one line-number entry; wrapped continuation rows leave the number
gutter blank. Tabs render at four-column stops. Scrolling and mouse selection
follow the visual rows, while copied text preserves the original tabs and
logical lines without inserting display-only spaces or newlines.

The built-in text provider extracts folds in the background before the
truncation footer is added. Markdown headings and fenced code blocks, plus
semantic declarations in Rust, TypeScript/JavaScript, Python, and Go, are
supported without an LSP. Folding is a display projection: source lines,
syntax ranges, line numbers, selection, and copied bytes stay unchanged.
Unsupported languages and custom preview providers remain unfolded.

Recognized source files highlight comments, strings, keywords, functions,
types, numbers, constants, and attributes. The bundled grammar set includes
TypeScript and TSX alongside common systems, scripting, web, configuration,
and documentation formats. Language detection uses the file name or extension
and falls back to a shebang when available. Highlighting is best-effort
decoration: unknown languages, parser failures, and unusually long lines remain
readable as plain text. Styles change foregrounds and modifiers only, so the
terminal continues to own the canvas background.

Drag across text in the right-hand content pane to create a visible selection
and copy it when the mouse is released. With a selection, `Ctrl+C` (or `Cmd+C`
when the terminal forwards it) copies the selection again; `Ctrl+Shift+C` is
also accepted. Without a selection, `Ctrl+C` exits immediately as a conventional
terminal interrupt. `q` and `Esc` require a second matching press within 1.5
seconds, so a stray navigation key cannot close the application.

When Lens runs inside a terminal workspace manager that exposes agent sessions
(Herdr), a content selection can be handed to another pane without round-tripping
the clipboard: press `Ctrl+E` (or tap `Ctrl` mid-drag, then release) to open the
send-to-agent picker. The input line is focused on open, so you can immediately
type a one-line note; the default message anchors the snippet as
`path:start-end` plus a fenced code block (and the `▎`-prefixed note above it),
and `Tab` switches to plain selected text. Selections over 4 KiB keep their head
and tail with a line-number gutter and an "omitted" marker, while the anchor
still records the full range. The chosen session receives the assembled message
as a bracketed-paste draft in its composer; Lens never presses Enter, so you
stay in control of the actual submission.
Preview, Diff, and informational content all
support selection. Line-number gutters are excluded from copied previews,
multi-line selections preserve newlines, and Unicode grapheme clusters remain
intact. By default Latte Lens writes both the native platform clipboard and an
OSC 52 terminal clipboard sequence, which keeps copying reliable inside nested
terminals and isolated sessions. A native clipboard success is
reported as copied; when only OSC 52 is available, Latte Lens instead reports
that the text was sent to the terminal clipboard because terminals do not
acknowledge whether they accepted the sequence.

Custom formats and alternative renderers implement the public `PreviewProvider`
trait and register it with `App::register_preview_provider`, or inject a
`PreviewRegistry` through `App::with_preview_registry`. Providers registered
later have higher priority, so a custom PDF, DOCX, or image renderer can
override the built-in common-file provider without changing the application or
UI.

See [docs/design/preview-providers.md](docs/design/preview-providers.md) for the provider
contract and an integration example.

## Embedding as a library (`headless`)

Sibling Rust tools can embed Latte Lens's workspace inspection engine directly
without pulling in binary-media parsers by disabling default features (which
turns off the optional `rich-media` feature for PNG/JPEG/GIF/WebP, PDF, and
DOCX decoding):

```toml
latte-lens = { version = "0.3", default-features = false }
```

Use `latte_lens::headless::HeadlessWorkspace` on a background worker thread for:

- `list_tree()` and `expand_directory(rel)` — bounded directory scanning with
  cached workspace-relative Git statuses;
- `load_preview(rel)` — content-safe, syntax-highlighted previews routed
  through `PreviewRequest::open_regular`;
- `load_git_changes()` / `load_git_changes_with_stats(bool)` and
  `load_file_diff(rel)` — workspace-scoped read-only Git status, batched
  `--numstat` counts, and annotated unified diffs via `latte_lens::diff`.

## Engineering commands

Run `make help` to see the complete command list. The common quality loop is:

```bash
make ci
```

It runs formatting, type checks, strict Clippy, unit and integration tests, then
launches the real TUI in a pseudo-terminal for an end-to-end acceptance check.
The project-wide test ownership and blocking Files, Git Changes, Search/Preview,
and future Agent journey cards are defined in
[docs/testing/test-gates.md](docs/testing/test-gates.md).
The Chinese design, testing, and engineering documentation is indexed at
[docs/README.md](docs/README.md).

Additional commands:

```bash
make coverage       # enforce all three independent coverage floors
make coverage-unit  # enforce 93% on the direct unit-test responsibility surface
make coverage-e2e   # enforce 85% on the production PTY interaction surface
make coverage-agent # enforce 80% across the complete synthetic Agent Core
make coverage-html  # generate an inspectable all-target HTML report
make test-navigation-real # real framed LSP plus process-tree lifecycle
make test-term-harness # shared latte-term-test crate tests plus the Rust PTY smoke
make bench          # run performance benchmarks
make package        # create a release archive and SHA-256 checksum
make package-smoke  # build and verify the archive payload and checksum
make codex-hooks-canary  # validate installed Codex SessionStart with isolated config
make claude-hooks-canary # validate installed Claude SessionStart with isolated config
make opencode-plugin-canary # validate installed OpenCode session.create with isolated plugin
make traex-hooks-canary TRAEX_BIN=/absolute/path/to/traex # validate TraeX SessionStart
```

`make setup` installs the optional local coverage command. The UT floor covers
the Q1 support modules `clipboard.rs`, `diff.rs`, `preview.rs`, `search.rs`, and
`text_layout.rs`; the E2E floor covers `app.rs`, `main.rs`, and `ui.rs` through
the production PTY journeys, final-binary CLI E2E, and the feature-gated Agent
PTY journey. Integration and contract tests remain independent Q2 gates instead
of being blended into those percentages. The UT denominator also counts the
test-only `crates/latte-term-test` crate, while the E2E and Agent floors exclude it.
CI runs the quality gate on Linux, the POSIX PTY E2E test on Linux and macOS,
checks Rust 1.88 compatibility, enforces all three coverage floors, and validates
release packages on Linux, macOS, and Windows.

## Publishing a release

Pushing a version tag creates a GitHub Release automatically. The release
workflow runs the Linux quality gate, verifies the native Linux, macOS, and
Windows packages, uploads every package and its SHA-256 sidecar, then generates
text release notes from the commits since the previous published release and
lists the contributors to those commits. It also adds a `SHA256SUMS.txt`
manifest covering every downloadable archive.

The tag must exactly match the version in `Cargo.toml`, with a `v` prefix:

```bash
# First update Cargo.toml to version = "0.1.1" and merge that change.
git tag v0.1.1
git push origin v0.1.1
```

Tags with a pre-release suffix, such as `v0.2.0-beta.1`, are published as
GitHub pre-releases rather than as the latest stable release.

## Next milestones

1. Background filesystem watching and diff cache
2. Syntax-aware diffs and word-level change highlights
3. Agent attribution: show which agent changed each file or hunk
4. Worktree and session switching for multi-agent workflows

## License

Apache-2.0
