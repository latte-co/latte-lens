# Tab Shell Architecture Design

Status: Implemented (Phase 1–2 landed; `Search` tabs currently bridge to the centered workspace text search popup, and the default tree docks on the right with `Ctrl+B` collapse)

This document defines the architecture for migrating Latte Lens from its
original single-projection/single-content shell to a tab-based workspace shell:
target data model, state ownership, rendering and input routing, shortcut
evolution, phased delivery, and test gates. Terminal PTY tabs, outbound agent
sending (separately implemented in [send-to-agent.md](./send-to-agent.md)), and
browser/reader views remain outside the scope of this document.

## 1. Overview

The legacy shell used a single tree / content layout: `TreeScope`
(`AllFiles` / `GitChanges` / `Agents`) switched the tree-pane projection while
the content pane held only one content state. The tab shell turns each context
into an independent tab container (with the tree sidebar defaulting to the right
side via `TreeSide::Right`, collapsible via `Ctrl+B`, and dockable left or
right in `~/.latte/lens/state/layout.json`):

- One tab encapsulates a `[content pane | tree projection]` (or `[tree | content]`
  when left-docked) context with its own `ListState`, `FilesProjection`, optional
  per-tab `panel_width`, and `ContentState`.
- A persistent tab bar sits at the top, the `+` menu (`Ctrl+N`) serves as the
  tab factory, and the `⌘P` palette (`Ctrl+P`) provides fast tab switching and
  file opening.
- Projection kinds map to tab kinds: `Files` (workspace tree, including
  re-rooted, single-file, and detached preview views), `Review` (Git changes),
  `Search` (currently opens the workspace text search popup bridge), and `Chat`
  (feature-gated read-only Agent session observation). Terminal and Browser tabs
  are out of scope here.
- Shared workspace datasets and background runtimes remain global singletons;
  tabs own only per-context view and content state.

Design principle: tabs are the primary unit of context organization—any view a
user wants to switch between can remain open side by side as its own tab.

## 2. Non-Negotiable Product Boundaries

1. **Read-only product boundary**: tabbing introduces no repository write paths.
   Interactive terminals and outbound write surfaces require separate designs
   and safety reviews.
2. **Background runtime model unchanged**: `WorkerRuntime`, `SearchRuntime`,
   `NavigationRuntime`, and `AgentRuntime` remain global singletons; tabs route
   requests and reject stale completions via generation/epoch counters rather
   than spawning per-tab threads.
3. **Bounded, non-blocking traversal unchanged**: the 50,000-entry cap,
   two-level startup scan, lazy directory expansion, cancellable search, and
   stale-generation guards all remain intact.
4. **Pure rendering**: rendering functions perform no file I/O, PATH lookups,
   process spawns, or blocking locks, and preserve foreground-only styling.
5. **Coverage and E2E floors never regress**: UT >= 93% (Q1 direct surface),
   production PTY E2E >= 85%, Agent Core >= 80%; Files and Git Changes user
   journeys remain blocking production-binary E2E gates.
6. **Canonical keymap discipline**: `docs/design/keyboard-shortcuts.md` remains
   the single source of truth; shortcut changes update that document,
   `docs/usage.md` controls, and footer help text in lockstep.
7. **No Nerd Font requirement**: tab titles and icons use standard
   Unicode/ASCII glyphs with safe width truncation.

## 3. Pre-Refactor Baseline Seams

The refactor anchored directly onto existing seams in `src/app.rs` and
`src/ui.rs` rather than inventing a parallel state machine:

### 3.1 Content and Projection Field Clusters in `App`

- **Content cluster**: `content_lines`, `content_highlights`, `content_scroll`,
  `content_horizontal_scroll`, `content_selection`, `content_mode`,
  `content_provider`, `content_preview_kind`, `content_source_target`,
  `content_show_line_numbers`, `content_diff_lines`, `content_identity`,
  `content_fold_source`, `content_fold_regions`, `content_structure`,
  `content_collapsed_folds`, `content_cursor_line`, `content_successful`, and
  `content_projection_width` were already cleared as a unit by `reset_content`
  and populated as a unit by `apply_content_completion`—forming a natural
  `ContentState` struct boundary.
- **`fold_cache`**: `VecDeque<(ContentIdentity, HashSet<FoldAnchor>)>` was
  already keyed by document identity and stays globally shared across tabs.
- **Per-projection fields**: `all_files_selection` / `git_changes_selection`,
  `all_files_expansion` / `git_changes_expansion`, and rendered row vectors
  (`visible_rows`, `git_rows`) were generalized from named field pairs into
  per-tab projection state.
- **Snapshot/restore pattern**: `SearchState.restore` and suspend-resume
  snapshots already demonstrated clean tree + content + navigation state
  isolation.
- **Layered popups**: `Option` fields checked in precedence order
  (`navigation_picker` > `preview_find` > `search`); the `+` new-tab menu and
  `⌘P` palette extend the same pattern as global popups.
- **Global shared datasets**: `all_entries`, `changed_entries`, `repo_graph`,
  repo/branch/count metadata, `tree_epoch`, the four background runtimes, and
  `ui_regions` remain global.

### 3.2 Projection Switching Mechanics

Legacy `TreeScope` switching saved outgoing projection selection, reset
`tree_state`, rebuilt visible rows, restored incoming selection, and triggered
a refresh when entering Git Changes. Tab switching absorbed this lifecycle.

### 3.3 Input and Render Routing

- **Key dispatch (`handle_key`)**: global popups -> copy keys -> per-tab popups
  (`navigation_picker`, `preview_find`) -> search popup -> global `q`/`Esc` and
  global tab/view commands -> focused-pane handlers.
- **Rendering (`ui::draw`)**: top bar / header / body / footer; `regions()`
  rebuilds mouse hitboxes every frame into `UiRegions`.
- **Mouse dispatch (`handle_mouse`)**: isomorphic to keyboard precedence—active
  popups first, then base-layer hitboxes.

### 3.4 Read-Only Agent Observation Projection

`AgentViewState` holds `BoundedVec<AgentViewSession, MAX_VIEW_SESSIONS=256>`,
where each `AgentViewSession` carries session key, subject, lifecycle, activity,
freshness, and change/artifact/turn counters—serving directly as projection
rows for `Chat` tabs. `ObservationProvider` intentionally exposes only
read-only `discover`/`probe`/`snapshot`/`next_event` methods.

## 4. Implemented Data Model

### 4.1 Tab Identity and Kind

```rust
pub struct TabId(u64);

pub enum TabKind {
    Files,
    Review,
    Search,
    #[cfg(feature = "agent-observability")]
    Chat,
}
```

`TabId` is monotonically allocated by `App` and never reused. Tab titles are
derived automatically from kind and context: `Files` tabs display the workspace
root directory name (or re-rooted directory / single-file / detached-file name),
while `Review`, `Search`, and `Chat` tabs use their kind labels (`"Review"`,
`"Search"`, `"Chat"`). Manual renaming is not part of this design.

### 4.2 Tab Structure

```rust
pub struct Tab {
    pub id: TabId,
    pub kind: TabKind,
    pub title: String,
    pub tree_state: ListState,
    pub panel_width: Option<u16>,
    pub projection: ProjectionState,
    pub content: ContentState,
}

pub enum ProjectionState {
    Files(FilesProjection),
}

pub struct FilesProjection {
    pub selection: Option<PathBuf>,
    pub expansion: HashMap<PathBuf, bool>,
    pub visible_rows: Vec<FileEntry>,
    pub visible_changed_entries: Vec<FileEntry>,
    pub truncated: bool,
    pub view_root: Option<PathBuf>,
    pub single_file: Option<PathBuf>,
    pub detached_file: Option<PathBuf>,
    pub view_root_is_project: bool,
}
```

`ContentState` encapsulates the content field cluster from §3.1 together with
`edit: Option<EditSession>`, `navigation_caret`, `navigation_hover_highlight`,
and `navigation_target_highlight` so `ContentState::default()` replaces ad-hoc
field resets. `Review`, `Search`, and `Chat` tabs share `Tab` and `ContentState`
while continuing to project global `git_changes_*` / `visible_git_rows`,
`search`, and `agent_selection` / `agent_view` state on `App` (with
`open_tab(TabKind::Search)` bridging directly to the global text-search popup
until dedicated per-tab search projections are split out).

### 4.3 State Ownership Matrix

| State | Owner | Rationale |
| --- | --- | --- |
| Content field cluster, `edit: Option<EditSession>`, per-tab nav highlights | `Tab.content` | Content pane belongs to the tab |
| `FilesProjection` (`selection`, `expansion`, `visible_rows`, `view_root`, `single_file`, `detached_file`), `tree_state`, `panel_width: Option<u16>` | `Tab` | Per-tab file-tree projection and divider override |
| `git_changes_selection`, `git_changes_expansion`, `git_rows`, `visible_git_rows`, `agent_selection` | Global (`App`) | Shared across `Review` / `Chat` views synced through `tree_scope` |
| `preview_find`, `navigation_picker`, `search`, `send_to_agent`, `tree_context_menu` | Global (`App`) | Active modal overlays bound to the active tab and cleared/invalidated on switch |
| `fold_cache` | Global | Keyed by `ContentIdentity`; shared across tabs |
| `all_entries`, `changed_entries`, `repo_graph`, repo status, `tree_epoch` | Global | Canonical scan data shared by all tabs |
| Four runtimes and generation slots | Global | Preserves singleton worker model (Boundary 2) |
| Navigation history (back/forward) | Global | Keyed by content identity for continuous cross-tab history |
| LSP sources and document versions | Global | LSP sessions are workspace-scoped |
| Agent runtime/state/view | Global | `Chat` tab projects the global observation state |
| `ui_regions`, `tree_side`, `tree_hidden`, theme, config, clipboard status, quit confirmation | Global | Shell-level UI and persisted layout state |
| `+` new-tab menu / `⌘P` palette | Global popup | Operates across the workspace and tab collection |

### 4.4 App Shell Fields

```rust
tabs: Vec<Tab>,
active_tab: TabId,
next_tab_id: u64,
new_tab_menu: Option<NewTabMenuState>, // "+" dropdown
tab_palette: Option<TabPaletteState>,  // ⌘P palette
```

A soft limit (`MAX_OPEN_TABS = 16`) guards resource growth: when reached, the
`+` menu still opens, but creating another tab is declined with a message
prompting the user to close a tab or switch via `⌘P` rather than silently
evicting tabs.

## 5. Rendering and Input Routing

### 5.1 Layout

```text
tab_bar(1)   <- tab titles + "+" button
header(1)    <- compact repo/branch/refresh bar
body         <- [content pane | 1-col divider | tree pane] (default right-docked; collapsible via Ctrl+B)
footer(1)    <- status and context-aware help bar
```

Total chrome stays at 3 lines. The tab bar uses inline spans plus per-tab
`Rect` hitboxes rather than `ratatui::widgets::Tabs`. Projection and content
drawing functions accept the active `&Tab` without altering their core rendering
logic.

### 5.2 Modal Precedence

1. `new_tab_menu` (global, anchored below `+`, listing tab templates and hints)
2. `tab_palette` (global, centered Clear + bordered list layout)
3. Copy keys
4. Active tab's `navigation_picker`
5. Active tab's `preview_find` (and active search popup when open)
6. Base layer (tab bar / projection / content)

Render order mirrors precedence—base layer, then per-tab modals, then global
modals—each dimming the underlay via `dim_underlay`. `UiRegions` tracks
`tab_bar: Vec<Rect>`, `new_tab_button: Rect`, `new_tab_menu`, and
`tab_palette`.

### 5.3 Key Dispatch Order

1. `new_tab_menu`: arrow selection, mnemonic letter, `Esc` close, `Enter` create
2. `tab_palette`: live filter input, `↑`/`↓`, `Enter` (switch tab or open file),
   `Esc`
3. Copy keys
4. Active tab's `navigation_picker` / `preview_find` and retained search popups
5. Global tab commands (`Ctrl+P`, `Ctrl+N`, `Ctrl+W`, `Tab`/`Shift+Tab`,
   `1`–`9`)
6. Active tab's focused pane (`handle_tree_key` / `handle_content_key`)

### 5.4 `⌘P` Palette Data Sources

Palette entries combine open tabs (switch on accept) and workspace files (open
in the active `Files` tab, or create one if none exists). File candidates reuse
`recent_files` and the workspace file-search index, while the palette UI reuses
the grouped list and preview patterns from `NavigationPickerState`.

## 6. Shortcut Migration (Landed vs. Original Draft)

Canonical keymap changes (synchronized in `docs/design/keyboard-shortcuts.md`):

| Key | Pre-Tab Behavior | Landed Tab Shell Behavior |
| --- | --- | --- |
| `Ctrl+P` | File search popup | `⌘P` palette (tab switching + file opening) |
| `Ctrl+N` | *(none)* | `+` new-tab menu (`Files` / `Review` / `Search` / `Chat`) |
| `Ctrl+W` | *(none)* | Close active tab (last tab cannot be closed) |
| `Tab` / `Shift+Tab` | Cycle scope | Cycle open tabs |
| `1`–`9` | `1`/`2`/`3` selected scope | Switch directly to the Nth open tab |
| `Ctrl+F` | Preview find | Unchanged (per-tab) |
| `/` | File search popup | Retained as the centered File search popup alongside `⌘P` and `Search` tabs |
| `Ctrl+Shift+F` / `Ctrl+T` | Workspace text search popup | Retained as the centered Workspace Text search popup alongside `Search` tabs |

**Deviation from original draft**: the initial draft proposed replacing the
centered File (`/`) and Workspace Text (`Ctrl+Shift+F` / `Ctrl+T`) search
popups with standalone per-tab search projections. During implementation, both
centered search popups were intentionally retained, and opening a `Search` tab
via `Ctrl+N` / `+` currently bridges directly to the workspace text search popup
while moving dedicated search projections into `ProjectionState` remains future
follow-up work. `Alt+1..9` was not added to the canonical keymap (`1`–`9`
handles direct tab switching).

## 7. Phased Delivery Status

### Phase 1 — Content State Extraction and Single-Tab Shell (Landed)

1. Extracted the §3.1 content fields into `ContentState` and updated content
   reset/apply/request methods to operate on `&mut ContentState`.
2. Introduced `Tab`, `TabId`, and `TabKind` with `App` managing `tabs: Vec<Tab>`
   and `active_tab`, starting with a `Files` tab.
3. Added top tab-bar rendering (`+` button and tab strip) while keeping legacy
   visual and integration tests green.

### Phase 2 — Multi-Tab Shell, Projections, and E2E Gate (Landed)

1. Implemented the `+` new-tab menu (`Ctrl+N`) supporting `Files`, `Review`,
   `Search`, and feature-gated `Chat` tabs with `MAX_OPEN_TABS` enforcement.
2. Migrated Git Changes into `Review` tabs (preserving forced refresh on entry)
   and Agent sessions into read-only `Chat` tabs.
3. Implemented the `⌘P` palette (`Ctrl+P`), `Ctrl+W` tab closing, `1`–`9`
   direct tab switching, and `Tab`/`Shift+Tab` tab cycling.
4. Added `TabKind::Search` bridging into the centered Workspace Text search
   popup while retaining both File (`/`) and Workspace Text (`Ctrl+Shift+F` /
   `Ctrl+T`) popups for quick overlay queries.
5. Synchronized `docs/design/keyboard-shortcuts.md`, `README.md`, footer help
   text, suspend-resume snapshots, and added the dedicated `make e2e-tab-shell`
   production PTY target alongside the blocking `files` and `git-changes`
   journeys.

### Phase 3 — Separate Future Designs (Out of Scope Here)

- **Terminal tab (PTY)**: write/execution surface requiring its own design and
  read-only boundary review.
- **Outbound agent sending**: landed separately as a standalone feature in
  [send-to-agent.md](./send-to-agent.md) rather than mutating
  `ObservationProvider`.
- **Browser / Reader tab**: future independent design.

## 8. Test Gates

- **Phase 1**: existing unit and integration tests passed with `ContentState`
  extraction verified for reset/apply equivalence.
- **Phase 2**: `TestBackend` integration tests cover tab-bar rendering and
  hitboxes, `+` menu opening and template creation, multi-tab open/switch/close,
  **per-tab state isolation** (switching away and back preserves `Files`
  selection, expansion, scroll, content, and folds), `MAX_OPEN_TABS` rejection,
  `⌘P` filtering/switching/file opening, and `Search` tab bridging into the
  workspace text search popup.
- **Production PTY E2E**: `make e2e-tab-shell` exercises tab open, switch,
  close, and the `⌘P` palette on the production binary, complementing the
  blocking `files` and `git-changes` journeys.
- **Coverage floors**: 93% UT / 85% E2E / 80% Agent Core maintained without
  weakening or deleting timing or safety tests.

## 9. Open Questions and Design Notes

1. **Navigation history ownership**: implemented as global (keyed by content
   identity across tabs). Converting to per-tab `VecDeque` history remains a
   straightforward future option if users prefer tab-scoped back/forward.
2. **`Ctrl+W` terminal compatibility**: implemented as the canonical tab-close
   shortcut and verified in `make e2e-tab-shell`; terminals unable to report
   `Ctrl+W` can still close tabs via mouse controls.
3. **Tab title overflow**: narrow terminals prioritize keeping the active tab
   and `+` button visible while truncating or compacting inactive tab titles.
4. **Per-tab search projections**: `TabKind::Search` currently bridges to the
   singleton centered workspace text search popup (`App.search`); migrating
   search queries and results into a dedicated `ProjectionState::Search` variant
   with per-tab generations remains follow-up work.
