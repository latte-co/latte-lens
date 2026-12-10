use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::OsString,
    io,
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use ratatui::{
    DefaultTerminal,
    crossterm::event::{
        self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    layout::Rect,
    widgets::ListState,
};
use regex::RegexBuilder;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[cfg(feature = "agent-observability")]
use crate::agent::{
    ActivityState, AgentRuntime, AgentRuntimeCompletion, AgentRuntimeRequest, AgentState,
    AgentViewSession, AgentViewState, ApplyResult, EvidenceExpiry, ObservationFreshness,
    ObservationMode, ObserverId, RuntimeBackpressure, SessionLifecycle, WorkspaceSelector,
};

use crate::{
    clipboard,
    content_safety::{FileFingerprint, path_exists_without_following},
    diff::{
        DiffLineAnnotation, DiffLineKind, annotate_diff, diff_header_target_path,
        line_number_width, parse_hunk_starts,
    },
    folding::{FoldAnchor, FoldRegion, FoldSource, StructureSnapshot, SymbolId},
    git::{ChangeVersion, DiffStat, FileStatus, GitRepo},
    lsp::{
        NavigationDocumentSymbolCompletion, NavigationProtocolResult, NavigationRuntime,
        NavigationRuntimeCompletion, NavigationRuntimeRequest, ProtocolDocumentSymbol,
        ProtocolLocation,
    },
    navigation::{
        AppOptions, DEPENDENCY_MANIFESTS, DocumentVersion, NavigationFileTarget,
        NavigationOperation, NavigationSettings, NavigationSource, NavigationTargetRange,
        SourcePosition, SourceRange, lsp_uri_to_navigation_target,
    },
    preview::{
        HighlightKind, HighlightSpan, MarkdownPresentation, PreviewKind, PreviewProvider,
        PreviewRegistry, TerminalImageSize,
    },
    repo_graph::{
        DiscoveryError, DiscoveryTruncation, RepoChange, RepoGraph, RepoId, RepoKind, RepoPath,
        RepoRelationState, RepoSnapshot,
    },
    runtime::{
        ContentCompletion, ContentIdentity, ContentKind, ContentPurpose, ContentRequest,
        ContentSnapshot, ContentTarget, DirectoryCompletion, DirectoryRequest,
        ExternalOpenCompletion, ExternalOpenRequest, RefreshCompletion, RefreshRequest,
        RefreshSnapshot, RequestGeneration, WorkerRuntime, rebind_navigation_source,
    },
    search::{SearchEvent, SearchMatch, SearchOptions, SearchRequest, SearchRuntime},
    system_preview::{ExternalOpenOutcome, SystemOpenAdapter},
    text_layout::{expand_tabs, grapheme_width_at},
    tree::{self, FileEntry},
    ui,
};

#[cfg(feature = "navigation-test-support")]
#[derive(Clone)]
#[doc(hidden)]
pub struct NavigationTestProbe {
    stats: Arc<std::sync::Mutex<crate::lsp::NavigationCleanupStats>>,
}

#[cfg(feature = "navigation-test-support")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[doc(hidden)]
pub struct NavigationCleanupReport {
    pub sessions_cleaned: usize,
    pub clean_exits: usize,
    pub forced_tree_cleanups: usize,
    pub direct_children_reaped: usize,
    pub io_threads_joined: usize,
    pub process_owners_dropped: usize,
    pub quarantined_process_owners: usize,
}

#[cfg(feature = "navigation-test-support")]
impl NavigationTestProbe {
    pub fn snapshot(&self) -> NavigationCleanupReport {
        let snapshot = self
            .stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot;
        NavigationCleanupReport {
            sessions_cleaned: snapshot.sessions_cleaned,
            clean_exits: snapshot.clean_exits,
            forced_tree_cleanups: snapshot.forced_tree_cleanups,
            direct_children_reaped: snapshot.direct_children_reaped,
            io_threads_joined: snapshot.io_threads_joined,
            process_owners_dropped: snapshot.process_owners_dropped,
            quarantined_process_owners: snapshot.quarantined_process_owners,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TreeScope {
    #[default]
    AllFiles,
    GitChanges,
    #[cfg(feature = "agent-observability")]
    Agents,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum GitRowIdentity {
    Repository(RepoId),
    Directory(RepoPath),
    /// Synthetic grouping node for root repositories that share a
    /// workspace-relative path prefix when the workspace itself is not a
    /// repository. Holds the workspace-relative directory path.
    VirtualDirectory(PathBuf),
    Change(RepoPath),
    Pointer(RepoPath),
    Issue(PathBuf),
}

#[derive(Clone, Debug)]
pub enum GitRowKind {
    Repository {
        repo_id: RepoId,
        kind: RepoKind,
        change_count: usize,
        status_error: Option<String>,
    },
    Directory,
    Change(RepoChange),
    Pointer(RepoChange),
    Issue(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DiffReviewState {
    Unreviewed,
    Reviewed,
    ChangedAfterReview,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReviewProgress {
    pub total: usize,
    pub reviewed: usize,
    pub changed_after_review: usize,
}

#[derive(Clone, Debug)]
pub struct GitTreeRow {
    pub identity: GitRowIdentity,
    pub kind: GitRowKind,
    pub depth: usize,
    pub label: String,
    pub detail: String,
    pub status: Option<FileStatus>,
    pub exists: bool,
    /// Soft, skippable issue (a stale/invalid Git marker) rendered without the
    /// hard-error treatment. `false` for real changes, repositories, and hard
    /// discovery errors.
    pub warning: bool,
    ancestors: Vec<GitRowIdentity>,
    file_entry: Option<FileEntry>,
}

impl GitTreeRow {
    pub const fn is_container(&self) -> bool {
        matches!(
            self.kind,
            GitRowKind::Repository { .. } | GitRowKind::Directory
        )
    }

    pub const fn is_change(&self) -> bool {
        matches!(self.kind, GitRowKind::Change(_) | GitRowKind::Pointer(_))
    }

    pub fn file_entry(&self) -> Option<&FileEntry> {
        self.file_entry.as_ref()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FocusPane {
    #[default]
    Tree,
    Content,
}

/// 编辑模式 caret 移动方向。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaretDirection {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    WordLeft,
    WordRight,
    DocStart,
    DocEnd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchMode {
    Files,
    Text,
}

impl SearchMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Files => "Open File",
            Self::Text => "Search Workspace",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Files => 0,
            Self::Text => 1,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchResult {
    pub path: PathBuf,
    pub is_dir: bool,
    pub line_number: Option<usize>,
    pub line: Option<String>,
    pub match_range: Option<Range<usize>>,
    source_match_range: Option<Range<usize>>,
}

#[derive(Clone)]
struct SearchRestore {
    focused_pane: FocusPane,
    tree_scope: TreeScope,
    tree_state: ListState,
    all_files_selection: Option<PathBuf>,
    git_changes_selection: Option<GitRowIdentity>,
    pending_all_scope_path: Option<PathBuf>,
    pending_all_scope_navigation: bool,
    pending_git_scope_path: Option<PathBuf>,
    pending_git_scope_fallback: Option<GitRowIdentity>,
    content_lines: Vec<String>,
    content_highlights: Vec<Vec<HighlightSpan>>,
    content_viewport: ContentViewportRestore,
    content_horizontal_scroll: usize,
    content_selection: Option<ContentSelection>,
    clipboard_status: Option<String>,
    content_mode: ContentMode,
    content_provider: Option<String>,
    content_preview_kind: PreviewKind,
    content_source_target: Option<ContentTarget>,
    content_show_line_numbers: bool,
    content_diff_lines: Vec<DiffLineAnnotation>,
    content_identity: Option<ContentIdentity>,
    content_markdown_presentation: MarkdownPresentation,
    content_markdown_presentation_identity: Option<ContentIdentity>,
    content_fold_source: FoldSource,
    content_fold_regions: Vec<FoldRegion>,
    content_structure: StructureSnapshot,
    content_collapsed_folds: HashSet<FoldAnchor>,
    content_cursor_line: usize,
    content_successful: bool,
    content_was_loading: bool,
    last_error: Option<String>,
    navigation_source: Option<Arc<NavigationSource>>,
    navigation_document_version: DocumentVersion,
    navigation_caret: NavigationCaret,
    navigation_target_highlight: Option<SourceRange>,
    navigation_status: Option<NavigationStatus>,
    navigation_back: VecDeque<NavigationHistoryEntry>,
    navigation_forward: VecDeque<NavigationHistoryEntry>,
}

#[derive(Clone, Copy, Debug)]
struct ContentViewportRestore {
    line: Option<usize>,
    byte_start: usize,
    synthetic: bool,
    effective_scroll: usize,
}

pub(crate) struct SearchState {
    pub mode: SearchMode,
    pub query: String,
    pub cursor: usize,
    pub results: Vec<SearchResult>,
    pub options: SearchOptions,
    pub searching: bool,
    pub indexing: bool,
    pub truncated: bool,
    pub scanned_files: usize,
    pub error: Option<String>,
    generation: u64,
    due: Option<Instant>,
    selection_hint: Option<SearchSelectionHint>,
    restore: SearchRestore,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SearchResultIdentity {
    path: PathBuf,
    line_number: Option<usize>,
    source_match_range: Option<Range<usize>>,
}

impl From<&SearchResult> for SearchResultIdentity {
    fn from(result: &SearchResult) -> Self {
        Self {
            path: result.path.clone(),
            line_number: result.line_number,
            source_match_range: result.source_match_range.clone(),
        }
    }
}

#[derive(Clone, Debug)]
struct SearchSelectionHint {
    identity: SearchResultIdentity,
    index: usize,
    offset: usize,
}

#[derive(Clone, Debug)]
struct SearchSession {
    query: String,
    cursor: usize,
    results: Vec<SearchResult>,
    options: SearchOptions,
    truncated: bool,
    scanned_files: usize,
    error: Option<String>,
    list_state: ListState,
    selected_identity: Option<SearchResultIdentity>,
    tree_epoch: u64,
    needs_refresh: bool,
}

#[derive(Clone, Debug)]
struct SearchPreviewTarget {
    generation: u64,
    line_number: usize,
    byte_range: Range<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PreviewFindMatch {
    line: usize,
    range: Range<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QuitKey {
    Q,
    Escape,
}

#[derive(Clone, Copy, Debug)]
struct QuitConfirmation {
    key: QuitKey,
    deadline: Instant,
}

const QUIT_CONFIRM_WINDOW: Duration = Duration::from_millis(1_500);
const NAVIGATION_HISTORY_LIMIT: usize = 128;
const NAVIGATION_STATUS_INFO: Duration = Duration::from_secs(4);
const NAVIGATION_STATUS_ERROR: Duration = Duration::from_secs(8);
const TREE_DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);
/// Type-ahead prefix resets after this idle gap.
const TREE_TYPE_AHEAD_TIMEOUT: Duration = Duration::from_millis(800);
const EXTERNAL_OPEN_CONFIRM_WINDOW: Duration = Duration::from_secs(15);
const EXTERNAL_OPEN_DEDUP_WINDOW: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NavigationStatusLevel {
    Info,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct NavigationStatus {
    pub(crate) level: NavigationStatusLevel,
    pub(crate) message: String,
    expires_at: Instant,
}

#[derive(Clone, Debug)]
struct PendingTerminalImagePreview {
    target: ContentTarget,
    label: String,
}

#[derive(Clone, Debug)]
struct PendingExternalOpenConfirmation {
    target: ContentTarget,
    label: String,
    fingerprint: FileFingerprint,
    expires_at: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExternalOpenTrigger {
    Activate,
    ExplicitConfirm,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TreeClickIdentity {
    AllFiles(PathBuf),
    GitChanges(GitRowIdentity),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NavigationTarget {
    document: ContentIdentity,
    range: NavigationTargetRange,
}

#[derive(Clone, Debug)]
struct NavigationHistoryEntry {
    target: NavigationTarget,
    viewport: ContentViewportRestore,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NavigationHistoryIntent {
    Jump,
    Back,
    Forward,
}

#[derive(Clone, Debug)]
struct NavigationInvocation {
    generation: u64,
    operation: NavigationOperation,
    source_identity: ContentIdentity,
    source_version: DocumentVersion,
    origin: NavigationHistoryEntry,
    history_intent: NavigationHistoryIntent,
    destination_viewport: Option<ContentViewportRestore>,
    return_focus: FocusPane,
    /// The tab that initiated this navigation.  The LSP completion is
    /// routed back to this tab so that switching tabs mid-flight does
    /// not land navigation results on the wrong tab.
    tab_id: TabId,
}

#[derive(Clone, Debug)]
pub(crate) struct NavigationPickerItem {
    target: NavigationTarget,
    pub(crate) label: String,
    pub(crate) detail: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NavigationPickerGroup {
    pub(crate) path: PathBuf,
    pub(crate) results: Range<usize>,
    pub(crate) expanded: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NavigationPickerRow {
    Group(usize),
    Result(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct NavigationPickerPreview {
    pub(crate) path: PathBuf,
    pub(crate) lines: Vec<String>,
    pub(crate) highlights: Vec<Vec<HighlightSpan>>,
    pub(crate) target: SourceRange,
}

#[derive(Clone, Debug)]
pub(crate) struct NavigationPickerState {
    pub(crate) title: String,
    invocation: NavigationInvocation,
    pub(crate) results: Vec<NavigationPickerItem>,
    pub(crate) groups: Vec<NavigationPickerGroup>,
    pub(crate) visible_rows: Vec<NavigationPickerRow>,
    pub(crate) list_state: ListState,
    pub(crate) preview: Option<NavigationPickerPreview>,
    pub(crate) preview_loading: bool,
    pub(crate) preview_error: Option<String>,
    return_focus: FocusPane,
}

#[derive(Clone, Debug)]
struct PendingNavigationStage {
    invocation: NavigationInvocation,
    content_generation: u64,
    target: NavigationTarget,
    tab_id: TabId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NavigationCaret {
    pub(crate) point: SourcePosition,
    pub(crate) preferred_display_column: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PreviewFindState {
    pub query: String,
    pub cursor: usize,
    matches: Vec<PreviewFindMatch>,
    selected: usize,
    pub case_sensitive: bool,
}

/// The 「+」new-tab menu: a small popup listing the tab kinds that can be
/// opened. Selection is a row index into [`NewTabMenuState::items`].
#[derive(Clone, Debug)]
pub struct NewTabMenuState {
    pub selected: usize,
}

impl Default for NewTabMenuState {
    fn default() -> Self {
        Self::new()
    }
}

impl NewTabMenuState {
    pub fn new() -> Self {
        Self { selected: 0 }
    }

    /// The tab kinds offered by the menu, in display order.
    pub fn items() -> &'static [TabKind] {
        &[
            TabKind::Files,
            TabKind::Review,
            TabKind::Search,
            #[cfg(feature = "agent-observability")]
            TabKind::Chat,
        ]
    }
}

/// Actions offered by the tree right-click context menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TreeContextAction {
    /// Preview the file (same as Enter on a file row).
    Preview,
    /// Expand or collapse the directory (same as Enter on a directory row).
    ToggleExpand,
    /// Set the directory as the active tab's view root.
    SetTabRoot,
    /// Reset the active tab's view root to the workspace root.
    ResetTabRoot,
    /// Copy the path relative to the workspace root.
    CopyRelative,
    /// Copy the absolute filesystem path.
    CopyAbsolute,
    /// Open in the system default application.
    OpenExternal,
}

impl TreeContextAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Preview => "Preview",
            Self::ToggleExpand => "Expand / Collapse",
            Self::SetTabRoot => "Set tab root",
            Self::ResetTabRoot => "Reset tab root to workspace",
            Self::CopyRelative => "Copy relative path",
            Self::CopyAbsolute => "Copy absolute path",
            Self::OpenExternal => "Open externally",
        }
    }
}

/// Right-click context menu for a tree row. The menu is anchored at the
/// clicked row and offers row-appropriate actions.
#[derive(Clone, Debug)]
pub struct TreeContextMenu {
    /// Tree row index this menu is anchored to.
    pub row: usize,
    /// Selected menu item index.
    pub selected: usize,
}

impl TreeContextMenu {
    /// The actions available for the given tree row, in display order.
    pub fn actions_for(app: &App, row: usize) -> Vec<TreeContextAction> {
        let is_container = app.tree_row_is_container(row);
        let is_file = app.tree_row_is_file(row);
        let mut actions = Vec::new();
        if is_container {
            actions.push(TreeContextAction::ToggleExpand);
            // Re-rooting is only offered in the All Files scope, and only for
            // real directories: a symlink directory's subtree is not scanned
            // (no-follow), so it would show an empty tree.
            if app.tree_scope == TreeScope::AllFiles {
                let is_symlink = app
                    .visible_entries()
                    .get(row)
                    .is_some_and(|entry| entry.symlink_target.is_some());
                if !is_symlink {
                    actions.push(TreeContextAction::SetTabRoot);
                }
            }
        } else if is_file {
            actions.push(TreeContextAction::Preview);
        }
        if app.tree_scope == TreeScope::AllFiles && app.tab().files().view_root.is_some() {
            actions.push(TreeContextAction::ResetTabRoot);
        }
        actions.push(TreeContextAction::CopyRelative);
        actions.push(TreeContextAction::CopyAbsolute);
        if is_file {
            actions.push(TreeContextAction::OpenExternal);
        }
        actions
    }
}

/// One row in the ⌘P palette: either an open tab to switch to, or a workspace
/// file to open in the Files tab.
#[derive(Clone, Debug)]
pub enum PaletteItem {
    Tab {
        id: TabId,
        title: String,
        kind: TabKind,
    },
    File(PathBuf),
}

/// The ⌘P command palette: fuzzy-switches between open tabs and opens
/// workspace files. The item list is rebuilt from the query on each keystroke.
#[derive(Clone, Debug)]
pub struct TabPaletteState {
    pub query: String,
    pub items: Vec<PaletteItem>,
    pub selected: usize,
}

impl TabPaletteState {
    pub fn new(tabs: &[Tab], files: &[FileEntry]) -> Self {
        let mut state = Self {
            query: String::new(),
            items: Vec::new(),
            selected: 0,
        };
        state.rebuild(tabs, files);
        state
    }

    pub fn rebuild(&mut self, tabs: &[Tab], files: &[FileEntry]) {
        self.items.clear();
        let query = self.query.to_lowercase();
        // Open tabs first, filtered by title.
        for tab in tabs {
            if query.is_empty() || tab.title.to_lowercase().contains(&query) {
                self.items.push(PaletteItem::Tab {
                    id: tab.id,
                    title: tab.title.clone(),
                    kind: tab.kind(),
                });
            }
        }
        // Then workspace files, filtered by relative path.
        if !query.is_empty() {
            for entry in files {
                if entry.is_dir {
                    continue;
                }
                let path = entry.relative.to_string_lossy().to_lowercase();
                if path.contains(&query) {
                    self.items.push(PaletteItem::File(entry.relative.clone()));
                }
            }
        }
        if self.selected >= self.items.len() {
            self.selected = self.items.len().saturating_sub(1);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentMode {
    Info,
    Diff,
    Preview,
}

impl ContentMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Diff => "DIFF",
            Self::Preview => "PREVIEW",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::Diff => "Diff",
            Self::Preview => "Preview",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct ContentPoint {
    pub(crate) line: usize,
    pub(crate) byte: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ContentSelection {
    pub(crate) anchor_before: ContentPoint,
    pub(crate) anchor_after: ContentPoint,
    pub(crate) head: ContentPoint,
    pub(crate) dragging: bool,
    pub(crate) dragged: bool,
    /// Sticky "send to agent" arming toggled by tapping Ctrl mid-drag. Read
    /// only on a plain mouse-up (Ctrl-modified ups are swallowed by some
    /// terminals, e.g. iTerm2); see `docs/design/send-to-agent.md`.
    pub(crate) send_armed: bool,
    /// Previous drag motion event's Ctrl state, for rising-edge detection.
    pub(crate) ctrl_was_down: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ContentVisualRow {
    pub line_index: usize,
    pub byte_range: Range<usize>,
    pub continuation: bool,
    pub tab_origin: usize,
    pub summary: Option<String>,
    pub synthetic: bool,
    pub fold_marker: FoldVisualMarker,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FoldVisualMarker {
    #[default]
    None,
    Expanded,
    Collapsed,
}

impl ContentSelection {
    pub(crate) fn normalized(self) -> (ContentPoint, ContentPoint) {
        if self.head >= self.anchor_before {
            (self.anchor_before, self.head)
        } else {
            (self.head, self.anchor_after)
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UiRegions {
    pub tab_bar: Rect,
    pub new_tab_button: Rect,
    pub new_tab_menu: Rect,
    /// Per-tab close button (×) hit areas, in tab order.
    pub tab_close_buttons: Vec<(TabId, Rect)>,
    pub refresh_button: Rect,
    pub file_search_button: Rect,
    pub text_search_button: Rect,
    pub search_popup: Rect,
    pub search_input: Rect,
    pub search_clear: Rect,
    pub search_close: Rect,
    pub search_files_mode: Rect,
    pub search_text_mode: Rect,
    pub search_options: [Rect; 4],
    pub search_results: Rect,
    pub navigation_popup: Rect,
    pub navigation_preview: Rect,
    pub navigation_results: Rect,
    pub preview_find_input: Rect,
    pub preview_find_case: Rect,
    pub preview_find_position: Rect,
    pub preview_find_previous: Rect,
    pub preview_find_next: Rect,
    pub preview_find_close: Rect,
    pub external_open_button: Rect,
    pub tree_body: Rect,
    pub tree_inner: Rect,
    pub divider: Rect,
    /// Button in the tree header that hides the tree panel.
    pub tree_hide_button: Rect,
    /// Slim edge button shown when the tree is hidden; click to reveal.
    pub tree_show_button: Rect,
    /// Clickable breadcrumb segments in the tree header when the active tab
    /// is re-rooted: `(workspace-relative path, rect)`. An empty path stands
    /// for the workspace root (the `⌂` segment).
    pub tree_breadcrumbs: Vec<(PathBuf, Rect)>,
    /// Hit region of the `…` ellipsis in the tree header breadcrumb. When the
    /// re-rooted path is too deep for the panel, leading segments are squeezed
    /// into this ellipsis, which doubles as the "up one level" button (mirrors
    /// the Backspace shortcut). Zero-width when no segments were dropped.
    pub tree_root_up_button: Rect,
    /// Content scrollbar track (1-column right edge of content rows).
    pub content_scrollbar_track: Rect,
    /// Thumb offset within the track (rows from track top).
    pub content_scrollbar_thumb_start: usize,
    /// Thumb height in rows.
    pub content_scrollbar_thumb_size: usize,
    pub content_body: Rect,
    pub content_inner: Rect,
    /// Send-to-agent picker popup rect.
    pub send_agent_popup: Rect,
    /// Per-row hit regions inside the send-to-agent picker, in list order.
    pub send_agent_rows: Vec<Rect>,
    /// Index of the first target represented by `send_agent_rows` (the list
    /// scrolls when there are more targets than visible rows).
    pub send_agent_row_offset: usize,
}

impl UiRegions {
    fn refresh_at(&self, column: u16, row: u16) -> bool {
        contains(self.refresh_button, column, row)
    }

    fn file_search_at(&self, column: u16, row: u16) -> bool {
        contains(self.file_search_button, column, row)
    }

    fn text_search_at(&self, column: u16, row: u16) -> bool {
        contains(self.text_search_button, column, row)
    }
}

/// Per-tab content (right pane) state.
///
/// All fields that describe what the right content pane shows — the loaded
/// lines, their mode, scroll, folds, and content-bound navigation highlights —
/// live here so each open tab owns an independent content view. Global
/// navigation state (LSP source, history, status) stays on [`App`].
pub struct ContentState {
    pub lines: Vec<String>,
    pub highlights: Vec<Vec<HighlightSpan>>,
    pub scroll: usize,
    pub horizontal_scroll: usize,
    selection: Option<ContentSelection>,
    pub mode: ContentMode,
    pub provider: Option<String>,
    preview_kind: PreviewKind,
    source_target: Option<ContentTarget>,
    /// Requested presentation for Markdown documents (raw numbered source by
    /// default; the rendered typeset view after `m`). Persists across
    /// `reset_content` and d/p toggles for the same file; a different file
    /// resets to source.
    markdown_presentation: MarkdownPresentation,
    /// Identity of the Markdown document that `markdown_presentation` belongs
    /// to. Held independently of the loaded snapshot because a Diff view
    /// clears `identity`; the anchor lets a later Preview/Diff request for the
    /// same document reuse the current presentation choice, while a different
    /// document falls back to the source default. Only populated after a
    /// successful Markdown preview.
    markdown_presentation_identity: Option<ContentIdentity>,
    pub show_line_numbers: bool,
    pub(crate) diff_lines: Vec<DiffLineAnnotation>,
    identity: Option<ContentIdentity>,
    fold_source: FoldSource,
    fold_regions: Vec<FoldRegion>,
    pub(crate) structure: StructureSnapshot,
    collapsed_folds: HashSet<FoldAnchor>,
    cursor_line: usize,
    successful: bool,
    projection_width: u16,
    navigation_caret: NavigationCaret,
    navigation_hover_highlight: Option<SourceRange>,
    navigation_target_highlight: Option<SourceRange>,
    navigation_source: Option<Arc<NavigationSource>>,
    navigation_document_version: DocumentVersion,
    /// Per-tab diff identity.  When a diff is loaded for a tab, this records
    /// which file the diff belongs to so that review toggles and diff
    /// navigation stay scoped to the tab that loaded them.
    current_diff_path: Option<RepoPath>,
    /// Per-tab pending diff path paired with the content request generation.
    /// When a diff request is in flight, this carries the review identity so
    /// the completion can bind it to the tab that initiated the request,
    /// even if another tab starts a diff request in the meantime.
    pending_diff_path: Option<(u64, RepoPath)>,
    /// Per-tab pending navigation stage.  When a semantic navigation is
    /// loading a document into this tab's content pane, the stage is held
    /// here so that another tab's navigation does not take it away.
    pending_navigation_stage: Option<PendingNavigationStage>,
    /// Per-tab content request generation.  Each tab owns its own
    /// generation counter so that concurrent preview/diff requests across
    /// tabs do not discard each other's completions (a global gate would
    /// let tab B's request invalidate tab A's in-flight completion).
    content_requests: RequestGeneration,
    /// 编辑会话（per-tab），进入编辑模式时创建，退出时丢弃。
    pub(crate) edit: Option<crate::edit::EditSession>,
}

impl Default for ContentState {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            highlights: Vec::new(),
            scroll: 0,
            horizontal_scroll: 0,
            selection: None,
            mode: ContentMode::Info,
            provider: None,
            preview_kind: PreviewKind::Text,
            source_target: None,
            markdown_presentation: MarkdownPresentation::Source,
            markdown_presentation_identity: None,
            show_line_numbers: false,
            diff_lines: Vec::new(),
            identity: None,
            fold_source: FoldSource::None,
            fold_regions: Vec::new(),
            structure: StructureSnapshot::unavailable(),
            collapsed_folds: HashSet::new(),
            cursor_line: 0,
            successful: false,
            projection_width: 0,
            navigation_caret: NavigationCaret {
                point: SourcePosition { line: 0, byte: 0 },
                preferred_display_column: 0,
            },
            navigation_hover_highlight: None,
            navigation_target_highlight: None,
            navigation_source: None,
            navigation_document_version: DocumentVersion(0),
            current_diff_path: None,
            pending_diff_path: None,
            pending_navigation_stage: None,
            content_requests: RequestGeneration::default(),
            edit: None,
        }
    }
}

/// Stable identity for an open tab. Assigned monotonically by [`App`] and
/// never reused within a process.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct TabId(u64);

impl TabId {
    pub(crate) const fn value(self) -> u64 {
        self.0
    }
}

/// What a tab shows. Determines the projection (left pane) kind and the
/// default content (right pane) behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabKind {
    Files,
    Review,
    Search,
    #[cfg(feature = "agent-observability")]
    Chat,
}

impl TabKind {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Review => "Review",
            Self::Search => "Search",
            #[cfg(feature = "agent-observability")]
            Self::Chat => "Chat",
        }
    }

    /// The `TreeScope` this tab kind projects into.
    pub(crate) const fn scope(self) -> TreeScope {
        match self {
            Self::Files | Self::Search => TreeScope::AllFiles,
            Self::Review => TreeScope::GitChanges,
            #[cfg(feature = "agent-observability")]
            Self::Chat => TreeScope::Agents,
        }
    }
}

fn tab_kind_scope(kind: TabKind) -> TreeScope {
    kind.scope()
}

/// Per-tab left-pane projection state. Each variant owns the selectable
/// dataset and the selection/expansion memory that produces it.
pub enum ProjectionState {
    Files(FilesProjection),
}

/// [`TabKind::Files`] projection: the bounded workspace tree.
pub struct FilesProjection {
    pub selection: Option<PathBuf>,
    pub expansion: HashMap<PathBuf, bool>,
    pub visible_rows: Vec<FileEntry>,
    pub visible_changed_entries: Vec<FileEntry>,
    pub truncated: bool,
    /// When set, the tree shows only entries below this workspace-relative
    /// directory. The tab treats it as the display root; the global scan,
    /// runtimes, and repository graph stay rooted at the workspace root.
    pub view_root: Option<PathBuf>,
    /// When set, the tree shows exactly this one workspace-relative file (the
    /// `latte-lens path/to/file` startup mode). Like [`Self::view_root`],
    /// this is a display filter only: the global scan, runtimes, and
    /// repository graph stay rooted at the workspace root.
    pub single_file: Option<PathBuf>,
    /// When set, the tree shows exactly this one file stored as an absolute
    /// path outside the workspace (the `--attach` detached preview mode).
    /// The single row is synthesized rather than filtered from the workspace
    /// scan, and nothing else about the tab's workspace scope changes.
    pub detached_file: Option<PathBuf>,
    /// Whether [`Self::view_root`] looks like a project boundary (contains
    /// `.git` or a recognized language manifest), which lets it act as the
    /// preferred LSP server root for documents opened in this tab.
    pub view_root_is_project: bool,
}

impl FilesProjection {
    fn new() -> Self {
        Self {
            selection: None,
            expansion: HashMap::new(),
            visible_rows: Vec::new(),
            visible_changed_entries: Vec::new(),
            truncated: false,
            view_root: None,
            single_file: None,
            detached_file: None,
            view_root_is_project: false,
        }
    }
}

/// One open tab: a projection (left pane) paired with an independent content
/// view (right pane). Global scan data, runtimes, and navigation history stay
/// on [`App`]; a tab owns only what differs between parallel contexts.
pub struct Tab {
    pub id: TabId,
    pub kind: TabKind,
    pub title: String,
    pub tree_state: ListState,
    pub panel_width: Option<u16>,
    pub projection: ProjectionState,
    pub content: ContentState,
}

impl Tab {
    fn new(id: TabId, kind: TabKind) -> Self {
        Self {
            id,
            kind,
            title: kind.label().to_owned(),
            tree_state: ListState::default(),
            panel_width: None,
            projection: ProjectionState::Files(FilesProjection::new()),
            content: ContentState::default(),
        }
    }

    pub fn kind(&self) -> TabKind {
        self.kind
    }

    pub fn files(&self) -> &FilesProjection {
        match &self.projection {
            ProjectionState::Files(files) => files,
        }
    }

    pub fn files_mut(&mut self) -> &mut FilesProjection {
        match &mut self.projection {
            ProjectionState::Files(files) => files,
        }
    }
}

/// Soft cap on simultaneously open tabs. The "+" menu stays usable at the
/// cap, but submitting a template is rejected with guidance to close a tab
/// or use the ⌘P palette.
pub const MAX_OPEN_TABS: usize = 16;

pub struct App {
    pub root: PathBuf,
    pub repo: Option<GitRepo>,
    pub all_entries: Vec<FileEntry>,
    pub changed_entries: Vec<FileEntry>,
    pub git_changes_truncated: bool,
    tabs: Vec<Tab>,
    active_tab: TabId,
    next_tab_id: u64,
    pub tree_scope: TreeScope,
    pub focused_pane: FocusPane,
    pending_clipboard_text: Option<String>,
    pub clipboard_status: Option<String>,
    fold_cache: VecDeque<(ContentIdentity, HashSet<FoldAnchor>)>,
    pub branch: Option<String>,
    pub changed_count: usize,
    pub total_repository_count: usize,
    pub dirty_repository_count: usize,
    pub repository_error_count: usize,
    pub repository_graph_truncated: bool,
    pub last_error: Option<String>,
    pub ui_regions: UiRegions,
    tree_resize_dragging: bool,
    content_scrollbar_dragging: bool,
    preview_registry: PreviewRegistry,
    repo_graph: Option<RepoGraph>,
    git_changes_selection: Option<GitRowIdentity>,
    pending_all_scope_path: Option<PathBuf>,
    pending_all_scope_navigation: bool,
    /// Startup single-file target (`latte-lens path/to/file`), as a
    /// workspace-relative path. Consumed by the first All Files snapshot:
    /// the file is revealed, selected, and its preview loaded.
    pending_initial_file: Option<PathBuf>,
    pending_git_scope_path: Option<PathBuf>,
    pending_git_scope_fallback: Option<GitRowIdentity>,
    unloaded_directories: HashSet<PathBuf>,
    loading_directories: HashSet<PathBuf>,
    tree_epoch: u64,
    git_changes_expansion: HashMap<GitRowIdentity, bool>,
    reviewed_change_versions: HashMap<RepoPath, ChangeVersion>,
    git_rows: Vec<GitTreeRow>,
    visible_git_rows: Vec<GitTreeRow>,
    /// Last set of existing changed paths, kept so the Git tree can be
    /// rebuilt without a full refresh (e.g. after toggling an ignore).
    existing_changes: HashSet<RepoPath>,
    /// Discovery error paths the user has dismissed; persisted via config.
    ignored_error_paths: crate::config::IgnoredErrorPaths,
    /// Which side the tree pane docks to; persisted via config.
    tree_side: crate::config::TreeSide,
    /// Whether the tree pane is collapsed; persisted via config.
    tree_hidden: bool,
    scan_entry_limit: usize,
    runtime: WorkerRuntime,
    /// Inbox served by the instance IPC server (see
    /// [`App::attach_instance_inbox`]); the main loop drains it each frame.
    instance_inbox: Option<crate::ipc::RequestInbox>,
    refresh_requests: RequestGeneration,
    external_open_requests: RequestGeneration,
    navigation_preview_requests: RequestGeneration,
    search_runtime: SearchRuntime,
    pub(crate) search: Option<SearchState>,
    pub(crate) search_list_state: ListState,
    search_sessions: [Option<SearchSession>; 2],
    pub(crate) preview_find: Option<PreviewFindState>,
    search_generation: u64,
    search_preview_target: Option<SearchPreviewTarget>,
    recent_files: Vec<PathBuf>,
    last_search_click: Option<(usize, Instant)>,
    last_tree_click: Option<(TreeClickIdentity, Instant)>,
    /// Last pointer position while hovering the tree area (screen column,
    /// row). The hovered row is resolved at render time against the current
    /// scroll offset, so it stays correct after scrolling.
    tree_hover_pos: Option<(u16, u16)>,
    /// Type-ahead filter buffer for the tree: the typed prefix and when the
    /// last character was entered. Characters arriving after the timeout
    /// start a fresh prefix.
    tree_type_ahead: Option<(String, Instant)>,
    /// Clickable breadcrumb segments in the content header (path, rect),
    /// recomputed each frame. A click on a segment selects that directory
    /// in the tree.
    pub(crate) content_breadcrumbs: Vec<(PathBuf, Rect)>,
    /// Right-click context menu for a tree row, when open.
    pub tree_context_menu: Option<TreeContextMenu>,
    last_external_opened: Option<(ContentTarget, Instant)>,
    last_refresh_error: Option<String>,
    has_refresh_snapshot: bool,
    quit_confirmation: Option<QuitConfirmation>,
    /// 编辑模式 Esc 二次确认（dirty 时第一次 Esc 进入 pending，第二次 Esc 退出）
    edit_escape_pending: bool,
    /// 编辑模式双击检测：(点击位置, 时间)
    last_edit_click: Option<(ContentPoint, Instant)>,
    pending_terminal_image_preview: Option<PendingTerminalImagePreview>,
    pending_external_open_confirmation: Option<PendingExternalOpenConfirmation>,
    terminal_truecolor_supported: bool,
    should_quit: bool,
    #[cfg(feature = "agent-observability")]
    agent_runtime: Option<AgentRuntime>,
    #[cfg(feature = "agent-observability")]
    agent_state: AgentState,
    #[cfg(feature = "agent-observability")]
    agent_view: AgentViewState,
    #[cfg(feature = "agent-observability")]
    agent_generation: u64,
    #[cfg(feature = "agent-observability")]
    agent_selection: Option<crate::agent::SessionKey>,
    #[allow(dead_code)] // Consumed by the following App/navigation integration node.
    pub(crate) navigation_settings: NavigationSettings,
    pub(crate) navigation_config_warning: Option<String>,
    navigation_runtime: NavigationRuntime,
    navigation_generation: u64,
    navigation_invocation: Option<NavigationInvocation>,
    pub(crate) navigation_picker: Option<NavigationPickerState>,
    pub new_tab_menu: Option<NewTabMenuState>,
    pub tab_palette: Option<TabPaletteState>,
    pub(crate) navigation_status: Option<NavigationStatus>,
    navigation_back: VecDeque<NavigationHistoryEntry>,
    navigation_forward: VecDeque<NavigationHistoryEntry>,
    /// Outbound send-selection-to-agent backend (terminal workspace manager).
    agent_provider: std::sync::Arc<dyn crate::send_agent::AgentTargetProvider>,
    /// Picker/delivery view model for send-to-agent.
    pub send_to_agent: crate::send_agent::SendToAgentState,
    send_to_agent_requests: RequestGeneration,
}

impl App {
    /// The active tab. Panics only if the tab set is internally inconsistent
    /// (every `active_tab` is kept valid by construction).
    pub fn tab(&self) -> &Tab {
        self.tabs
            .iter()
            .find(|tab| tab.id == self.active_tab)
            .expect("active tab exists")
    }

    /// Mutable access to the active tab. See [`App::tab`].
    pub fn tab_mut(&mut self) -> &mut Tab {
        let id = self.active_tab;
        self.tabs
            .iter_mut()
            .find(|tab| tab.id == id)
            .expect("active tab exists")
    }

    /// All open tabs, in display order.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// The active tab id.
    pub fn active_tab_id(&self) -> TabId {
        self.active_tab
    }

    /// Open a new tab of the given kind and activate it. The tab's projection
    /// kind is synced with the legacy `tree_scope` so the existing scope
    /// machinery (selection restore, refresh-on-review) keeps working.
    /// Returns `None` when the soft cap is reached; the caller should show
    /// guidance to close a tab or use the ⌘P palette.
    pub fn open_tab(&mut self, kind: TabKind) -> Option<TabId> {
        if self.tabs.len() >= MAX_OPEN_TABS {
            self.last_error = Some(format!(
                "Tab limit reached ({MAX_OPEN_TABS}). Close a tab with Ctrl+W or switch with Ctrl+P."
            ));
            return None;
        }
        let id = TabId(self.next_tab_id);
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        let mut tab = Tab::new(id, kind);
        if kind == TabKind::Files {
            tab.title = self
                .root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| kind.label().to_owned());
        }
        self.tabs.push(tab);
        self.activate_tab(id);
        // Bridge: Search tab opens the text search popup. Phase 2 follow-up
        // moves search results into the tab projection.
        if kind == TabKind::Search {
            self.open_search(SearchMode::Text);
        }
        Some(id)
    }

    /// Activate the tab with the given id, syncing `tree_scope`.
    pub fn activate_tab(&mut self, id: TabId) {
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return;
        }
        if self.active_tab == id {
            return;
        }
        let kind = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .expect("tab exists")
            .kind();
        let scope = tab_kind_scope(kind);
        if self.tree_scope != scope {
            // Capture the old tab's selection and scope-sync data BEFORE
            // switching.  set_tree_scope_for_activation then enters the new
            // scope on the new tab without re-reading (and corrupting) the
            // old tab's selection.
            let synchronized_file = self.selected_file_path_for_scope_sync();
            self.remember_current_selection();
            self.active_tab = id;
            self.set_tree_scope_for_activation(scope, synchronized_file);
        } else {
            self.active_tab = id;
            self.populate_tab_projection(scope);
        }
    }

    /// Rebuild the active tab's projection from global data and restore its
    /// selection. Called when activating a tab whose scope matches the current
    /// `tree_scope` (e.g. opening a second Files tab), so the new tab is not
    /// left with an empty projection.
    fn populate_tab_projection(&mut self, scope: TreeScope) {
        self.tab_mut().tree_state = ListState::default();
        self.rebuild_visible_rows();
        match scope {
            TreeScope::AllFiles => {
                let selection = self.tab().files().selection.clone();
                self.restore_visible_selection(selection);
            }
            TreeScope::GitChanges => {
                self.restore_git_selection(self.git_changes_selection.clone());
            }
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.restore_agent_selection(),
        }
    }

    /// Close the tab with the given id. The last tab cannot be closed.
    /// Returns true if the tab was closed.
    pub fn close_tab(&mut self, id: TabId) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        // dirty 防护：有未保存编辑时拒绝关闭
        if self.tabs[index]
            .content
            .edit
            .as_ref()
            .is_some_and(|e| e.dirty())
        {
            self.last_error = Some("Exit edit mode (Esc) before closing this tab".to_string());
            return false;
        }
        self.tabs.remove(index);
        if self.active_tab == id {
            let new_index = index.min(self.tabs.len() - 1);
            let new_id = self.tabs[new_index].id;
            // active_tab still points at the removed tab; set it directly
            // before syncing the scope (activate_tab would panic reading
            // the stale active tab).
            self.active_tab = new_id;
            let scope = tab_kind_scope(self.tab().kind());
            if self.tree_scope != scope {
                // The closed tab is gone, so there is no selection to sync
                // from it; enter the new scope on the new tab directly.
                self.set_tree_scope_for_activation(scope, None);
            } else {
                self.populate_tab_projection(scope);
            }
        }
        true
    }

    /// Cycle to the next (forward) or previous tab.
    pub fn cycle_tab(&mut self, forward: bool) {
        if self.tabs.len() < 2 {
            return;
        }
        let current = self
            .tabs
            .iter()
            .position(|tab| tab.id == self.active_tab)
            .unwrap_or(0);
        let len = self.tabs.len();
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        let id = self.tabs[next].id;
        self.activate_tab(id);
    }

    pub fn new(path: PathBuf) -> Result<Self> {
        Self::with_preview_registry(path, PreviewRegistry::with_builtins())
    }

    pub fn with_preview_registry(path: PathBuf, preview_registry: PreviewRegistry) -> Result<Self> {
        Self::with_options(path, preview_registry, AppOptions::default())
    }

    fn default_agent_provider() -> std::sync::Arc<dyn crate::send_agent::AgentTargetProvider> {
        std::sync::Arc::new(crate::send_agent::HerdrProvider::from_environment())
    }

    pub fn with_options(
        path: PathBuf,
        preview_registry: PreviewRegistry,
        options: AppOptions,
    ) -> Result<Self> {
        Self::with_preview_registry_scan_limit_and_options(
            path,
            preview_registry,
            tree::DEFAULT_MAX_ENTRIES,
            options,
            if cfg!(test) {
                SystemOpenAdapter::Disabled("desktop launch disabled by test harness".to_owned())
            } else {
                SystemOpenAdapter::Host
            },
            Self::default_agent_provider(),
        )
    }

    /// Test-only construction surface that prevents a TUI test from starting
    /// a real desktop application when it exercises Enter, double-click, or o.
    #[doc(hidden)]
    pub fn with_system_open_disabled(path: PathBuf) -> Result<Self> {
        Self::with_preview_registry_and_system_open_disabled(path, PreviewRegistry::with_builtins())
    }

    /// Test-only variant for suites that install a custom preview registry.
    #[doc(hidden)]
    pub fn with_preview_registry_and_system_open_disabled(
        path: PathBuf,
        preview_registry: PreviewRegistry,
    ) -> Result<Self> {
        Self::with_preview_registry_scan_limit_and_options(
            path,
            preview_registry,
            tree::DEFAULT_MAX_ENTRIES,
            AppOptions::default(),
            SystemOpenAdapter::Disabled("desktop launch disabled by test harness".to_owned()),
            Self::default_agent_provider(),
        )
    }

    /// Test-only: install a fake send-to-agent backend.
    #[doc(hidden)]
    pub fn with_agent_provider(
        path: PathBuf,
        provider: std::sync::Arc<dyn crate::send_agent::AgentTargetProvider>,
    ) -> Result<Self> {
        Self::with_preview_registry_scan_limit_and_options(
            path,
            PreviewRegistry::with_builtins(),
            tree::DEFAULT_MAX_ENTRIES,
            AppOptions::default(),
            SystemOpenAdapter::Disabled("desktop launch disabled by test harness".to_owned()),
            provider,
        )
    }

    #[cfg(test)]
    fn with_preview_registry_and_scan_limit(
        path: PathBuf,
        preview_registry: PreviewRegistry,
        scan_entry_limit: usize,
    ) -> Result<Self> {
        Self::with_preview_registry_scan_limit_and_options(
            path,
            preview_registry,
            scan_entry_limit,
            AppOptions::default(),
            SystemOpenAdapter::Disabled("desktop launch disabled by test harness".to_owned()),
            Self::default_agent_provider(),
        )
    }

    fn with_preview_registry_scan_limit_and_options(
        path: PathBuf,
        preview_registry: PreviewRegistry,
        scan_entry_limit: usize,
        mut options: AppOptions,
        system_open_adapter: SystemOpenAdapter,
        agent_provider: std::sync::Arc<dyn crate::send_agent::AgentTargetProvider>,
    ) -> Result<Self> {
        let requested_root = path
            .canonicalize()
            .with_context(|| format!("cannot open {}", path.display()))?;
        if !requested_root.is_dir() {
            anyhow::bail!("{} is not a directory", requested_root.display());
        }

        // Keep the user-selected directory as the All Files boundary. Git may
        // still belong to a containing repository; the worker rebases that
        // repository's status and diff paths into this workspace.
        let root = requested_root;

        // `latte-lens path/to/file` opens a Files view holding exactly that
        // one file. The workspace root stays the containing directory (all
        // runtimes require a directory), so the file travels as a
        // workspace-relative display filter until the first snapshot lands.
        let initial_file: Option<PathBuf> = options
            .initial_file
            .take()
            .and_then(|file| file.strip_prefix(&root).ok().map(Path::to_path_buf))
            .filter(|relative| !relative.as_os_str().is_empty());

        if let Err(error) = options.navigation.revalidate(&root) {
            options.navigation = NavigationSettings::disabled();
            options.navigation_config_warning = Some(format!("{error:#}"));
        }

        let runtime = WorkerRuntime::start(
            root.clone(),
            preview_registry.clone(),
            system_open_adapter,
            std::sync::Arc::clone(&agent_provider),
        )?;
        let search_runtime = SearchRuntime::start(root.clone())?;
        let navigation_runtime =
            NavigationRuntime::start(root.clone(), options.navigation.clone())?;
        let mut initial_tab = Tab::new(TabId(0), TabKind::Files);
        initial_tab.title = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| TabKind::Files.label().to_owned());
        if let Some(relative) = &initial_file {
            initial_tab.files_mut().single_file = Some(relative.clone());
            if let Some(name) = relative.file_name() {
                initial_tab.title = name.to_string_lossy().into_owned();
            }
        }
        initial_tab.content.lines = vec![
            "Loading workspace…".to_owned(),
            String::new(),
            "The file tree and repository state are being scanned in the background.".to_owned(),
        ];
        let layout = crate::config::load_layout_state();
        let mut app = Self {
            root,
            repo: None,
            all_entries: Vec::new(),
            changed_entries: Vec::new(),
            git_changes_truncated: false,
            tabs: vec![initial_tab],
            active_tab: TabId(0),
            next_tab_id: 1,
            tree_scope: TreeScope::AllFiles,
            focused_pane: if layout.tree_hidden {
                FocusPane::Content
            } else {
                FocusPane::Tree
            },
            pending_clipboard_text: None,
            clipboard_status: None,
            fold_cache: VecDeque::new(),
            branch: None,
            changed_count: 0,
            total_repository_count: 0,
            dirty_repository_count: 0,
            repository_error_count: 0,
            repository_graph_truncated: false,
            last_error: None,
            ui_regions: UiRegions::default(),
            tree_resize_dragging: false,
            content_scrollbar_dragging: false,
            preview_registry,
            repo_graph: None,
            git_changes_selection: None,
            pending_all_scope_path: None,
            pending_all_scope_navigation: false,
            pending_initial_file: initial_file,
            pending_git_scope_path: None,
            pending_git_scope_fallback: None,
            unloaded_directories: HashSet::new(),
            loading_directories: HashSet::new(),
            tree_epoch: 0,
            git_changes_expansion: HashMap::new(),
            reviewed_change_versions: HashMap::new(),
            git_rows: Vec::new(),
            visible_git_rows: Vec::new(),
            existing_changes: HashSet::new(),
            ignored_error_paths: crate::config::load_ignored_error_paths(),
            tree_side: layout.tree_side,
            tree_hidden: layout.tree_hidden,
            scan_entry_limit,
            runtime,
            instance_inbox: None,
            refresh_requests: RequestGeneration::default(),
            external_open_requests: RequestGeneration::default(),
            navigation_preview_requests: RequestGeneration::default(),
            search_runtime,
            search: None,
            search_list_state: ListState::default(),
            search_sessions: [None, None],
            preview_find: None,
            search_generation: 0,
            search_preview_target: None,
            recent_files: Vec::new(),
            last_search_click: None,
            last_tree_click: None,
            tree_hover_pos: None,
            tree_type_ahead: None,
            content_breadcrumbs: Vec::new(),
            tree_context_menu: None,
            last_external_opened: None,
            last_refresh_error: None,
            has_refresh_snapshot: false,
            quit_confirmation: None,
            edit_escape_pending: false,
            last_edit_click: None,
            pending_terminal_image_preview: None,
            pending_external_open_confirmation: None,
            terminal_truecolor_supported: crate::system_preview::terminal_truecolor_supported(),
            should_quit: false,
            #[cfg(feature = "agent-observability")]
            agent_runtime: None,
            #[cfg(feature = "agent-observability")]
            agent_state: AgentState::new(0),
            #[cfg(feature = "agent-observability")]
            agent_view: AgentViewState::default(),
            #[cfg(feature = "agent-observability")]
            agent_generation: 0,
            #[cfg(feature = "agent-observability")]
            agent_selection: None,
            navigation_settings: options.navigation,
            navigation_config_warning: options.navigation_config_warning,
            navigation_runtime,
            navigation_generation: 0,
            navigation_invocation: None,
            navigation_picker: None,
            new_tab_menu: None,
            tab_palette: None,
            navigation_status: None,
            navigation_back: VecDeque::new(),
            navigation_forward: VecDeque::new(),
            agent_provider,
            send_to_agent: crate::send_agent::SendToAgentState::default(),
            send_to_agent_requests: RequestGeneration::default(),
        };
        app.request_refresh(false);
        Ok(app)
    }

    /// Attach an explicitly constructed Agent runtime. Production construction
    /// keeps the registry empty; synthetic harnesses inject services here
    /// without adding hidden CLI flags or test-only environment behavior.
    #[cfg(feature = "agent-observability")]
    pub fn attach_agent_runtime(
        &mut self,
        runtime: AgentRuntime,
        selector: WorkspaceSelector,
    ) -> Result<(), RuntimeBackpressure> {
        self.agent_generation = self.agent_generation.saturating_add(1);
        self.agent_state.select_generation(self.agent_generation);
        self.agent_view = self.agent_state.view();
        runtime.submit(AgentRuntimeRequest::SelectWorkspace {
            generation: self.agent_generation,
            selector,
        })?;
        runtime.submit(AgentRuntimeRequest::RefreshProviders {
            generation: self.agent_generation,
        })?;
        self.agent_runtime = Some(runtime);
        Ok(())
    }

    #[cfg(feature = "agent-observability")]
    pub fn agent_view(&self) -> &AgentViewState {
        &self.agent_view
    }

    #[cfg(feature = "agent-observability")]
    pub fn selected_agent_session(&self) -> Option<&AgentViewSession> {
        self.tab()
            .tree_state
            .selected()
            .and_then(|index| self.agent_view.sessions.get(index))
    }

    /// Attach the inbox served by this instance's IPC server. Connection
    /// threads push `open` requests into it; [`App::run`] drains it every
    /// frame and answers each request over its one-shot reply channel, so an
    /// external `--attach` client can open paths in the running viewer.
    pub fn attach_instance_inbox(&mut self, inbox: crate::ipc::RequestInbox) {
        self.instance_inbox = Some(inbox);
    }

    /// Answer every forwarded `open` request currently sitting in the
    /// instance inbox. Called once per frame from [`App::run`].
    fn poll_instance_requests(&mut self) {
        let Some(inbox) = self.instance_inbox.as_ref() else {
            return;
        };
        let requests: Vec<crate::ipc::InstanceRequest> = {
            let mut guard = inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.drain(..).collect()
        };
        for request in requests {
            let body = self.perform_instance_open(request.paths, request.focus);
            // The connection thread may already have timed out and hung up;
            // a failed reply is fine, the work above is still done.
            let _ = request.reply.send(body);
        }
    }

    /// Resolve absolute `open` paths against this instance's workspace.
    /// Paths under the workspace root are revealed on a Files tab; files
    /// outside it open in their own fresh tab as detached previews through
    /// the same boundary-gated machinery that renders dependency sources
    /// (the file's parent becomes the safety root, nothing enters the tree
    /// or repository graph). Missing paths and out-of-workspace directories
    /// are reported back as rejected while the valid paths are still opened.
    fn perform_instance_open(
        &mut self,
        paths: Vec<String>,
        focus: crate::ipc::Focus,
    ) -> crate::ipc::ResponseBody {
        let mut opened: Vec<String> = Vec::new();
        let mut rejected: Vec<String> = Vec::new();
        let mut outside_directories = false;
        for raw in &paths {
            let candidate = PathBuf::from(raw);
            let absolute = match candidate.canonicalize() {
                Ok(absolute) => absolute,
                Err(_) => {
                    rejected.push(raw.clone());
                    continue;
                }
            };
            // `strip_prefix` succeeding means the path is inside the
            // workspace; the workspace root itself yields an empty relative.
            let inside_root = absolute.strip_prefix(&self.root).ok();
            match inside_root {
                Some(relative) => {
                    self.reveal_instance_path(relative.to_path_buf(), focus);
                    opened.push(absolute.display().to_string());
                }
                None if absolute.is_dir() => {
                    outside_directories = true;
                    rejected.push(raw.clone());
                }
                None => {
                    self.open_detached_instance_file(&absolute);
                    opened.push(absolute.display().to_string());
                }
            }
        }
        if rejected.is_empty() {
            crate::ipc::ResponseBody::Opened { opened }
        } else {
            let mut message = format!("cannot open: {}", rejected.join(", "));
            if outside_directories {
                message.push_str("; directories outside the workspace cannot be previewed");
            }
            if !opened.is_empty() {
                message.push_str(&format!(" (opened: {})", opened.join(", ")));
            }
            crate::ipc::ResponseBody::Error { message }
        }
    }

    /// Preview one file that lives outside the workspace in its own fresh
    /// tab: the tab's tree shows exactly the detached file (a synthesized
    /// row, never the workspace root), and the preview reuses the
    /// dependency-source path. Detached files always get their own tab
    /// regardless of the requested focus, so an in-flight workspace preview
    /// is never replaced by an out-of-workspace one.
    fn open_detached_instance_file(&mut self, absolute: &Path) {
        self.open_tab(TabKind::Files);
        {
            let files = self.tab_mut().files_mut();
            files.detached_file = Some(absolute.to_path_buf());
            files.selection = Some(absolute.to_path_buf());
        }
        self.sync_tab_title();
        self.rebuild_visible_rows();
        self.tab_mut().tree_state.select(Some(0));
        self.request_detached_file_preview(absolute);
    }

    /// Request the read-only preview for one out-of-workspace file: the
    /// file's parent directory becomes the safety boundary, the file never
    /// joins the tree or repository graph, and reads stay no-follow.
    fn request_detached_file_preview(&mut self, absolute: &Path) {
        let parent = absolute
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| absolute.to_path_buf());
        let relative = absolute
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_else(|| absolute.to_path_buf());
        self.request_content(
            ContentKind::Preview,
            absolute.display().to_string(),
            ContentTarget::Dependency {
                root: parent.clone(),
                relative,
                server_root: parent,
            },
        );
    }

    /// Bring the reveal target into view on a Files tab. `Focus::NewTab`
    /// always opens a fresh tab; `Focus::Active` keeps the current tab when
    /// it already shows Files and otherwise moves to the (single) existing
    /// Files tab or opens one.
    fn reveal_instance_path(&mut self, relative: PathBuf, focus: crate::ipc::Focus) {
        match focus {
            crate::ipc::Focus::NewTab => {
                self.open_tab(TabKind::Files);
            }
            crate::ipc::Focus::Active => {
                if self.tab().kind() != TabKind::Files {
                    match self
                        .tabs
                        .iter()
                        .find(|tab| tab.kind() == TabKind::Files)
                        .map(|tab| tab.id)
                    {
                        Some(existing) => self.activate_tab(existing),
                        None => {
                            self.open_tab(TabKind::Files);
                        }
                    }
                }
            }
        }
        // An empty relative means the delivered path is the workspace root
        // itself: the tree already shows the root as its implicit top, so
        // just present the Files tab and leave the current selection where
        // it is rather than forcing the first row.
        if relative.as_os_str().is_empty() {
            return;
        }
        self.reveal_all_files_selection(relative);
    }

    pub fn register_preview_provider<P>(&mut self, provider: P)
    where
        P: PreviewProvider + 'static,
    {
        self.preview_registry.register(provider);
        self.runtime
            .update_preview_registry(self.preview_registry.clone());
        if self.tab_mut().content.mode == ContentMode::Preview {
            self.load_selected_preview();
        }
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        while !self.should_quit {
            self.poll_background();
            self.poll_instance_requests();
            terminal.draw(|frame| ui::draw(frame, self))?;

            let poll_interval = if self.search.is_some() || self.tab().content.edit.is_some() {
                Duration::from_millis(50)
            } else {
                Duration::from_millis(250)
            };
            if event::poll(poll_interval)? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        self.handle_key(key);
                        self.flush_clipboard_request();
                    }
                    Event::Mouse(mouse) => {
                        self.handle_mouse(mouse);
                        self.flush_clipboard_request();
                    }
                    Event::Paste(text) => {
                        self.handle_edit_paste(text);
                    }
                    _ => {}
                }
            }
        }
        #[cfg(feature = "agent-observability")]
        if let Some(runtime) = &self.agent_runtime {
            runtime.begin_shutdown();
        }
        Ok(())
    }

    pub fn visible_entries(&self) -> &[FileEntry] {
        match self.tree_scope {
            TreeScope::AllFiles => &self.tab().files().visible_rows,
            TreeScope::GitChanges => &self.tab().files().visible_changed_entries,
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => &[],
        }
    }

    pub fn visible_git_rows(&self) -> &[GitTreeRow] {
        &self.visible_git_rows
    }

    pub fn tree_row_count(&self) -> usize {
        match self.tree_scope {
            TreeScope::AllFiles => self.tab().files().visible_rows.len(),
            TreeScope::GitChanges => self.visible_git_rows.len(),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.agent_view.sessions.len(),
        }
    }

    pub(crate) fn tree_panel_width(&self, total_width: u16) -> u16 {
        if self.tree_hidden {
            return 0;
        }
        ui::tree_panel_width(total_width, self.tab().panel_width)
    }

    pub(crate) const fn tree_resize_dragging(&self) -> bool {
        self.tree_resize_dragging
    }

    pub(crate) const fn tree_side(&self) -> crate::config::TreeSide {
        self.tree_side
    }

    /// Dock the tree pane to the given side. Layout preference used by tests
    /// and embedders that need a deterministic split.
    pub fn set_tree_side(&mut self, side: crate::config::TreeSide) {
        self.tree_side = side;
    }

    /// Override the collapsed state of the tree pane. Used by tests and
    /// embedders that need a deterministic layout regardless of persisted
    /// user state.
    pub fn set_tree_hidden(&mut self, hidden: bool) {
        self.tree_hidden = hidden;
    }

    /// Toggle the tree pane between docked and collapsed, persisting the
    /// choice. Hiding the tree moves focus to the content pane so key
    /// routing never targets the invisible tree; showing keeps the current
    /// focus.
    pub(crate) fn toggle_tree_visibility(&mut self) {
        self.tree_hidden = !self.tree_hidden;
        if self.tree_hidden && self.focused_pane == FocusPane::Tree {
            self.focused_pane = FocusPane::Content;
        }
        self.persist_layout();
    }

    fn persist_layout(&mut self) {
        let state = crate::config::LayoutState {
            tree_side: self.tree_side,
            tree_hidden: self.tree_hidden,
        };
        if let Err(error) = crate::config::save_layout_state(&state) {
            self.last_error = Some(format!("cannot save layout state: {error:#}"));
        }
    }

    pub fn scope_entry_count(&self) -> usize {
        match self.tree_scope {
            TreeScope::AllFiles => self.all_entries.len(),
            TreeScope::GitChanges => self.changed_count,
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.agent_view.known_count,
        }
    }

    pub fn scope_is_truncated(&self) -> bool {
        match self.tree_scope {
            TreeScope::AllFiles => self.tab().files().truncated,
            TreeScope::GitChanges => self.git_changes_truncated,
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.agent_view.truncated,
        }
    }

    pub fn scope_has_unloaded_directories(&self) -> bool {
        self.tree_scope == TreeScope::AllFiles && !self.unloaded_directories.is_empty()
    }

    pub fn selected_entry(&self) -> Option<&FileEntry> {
        let index = self.tab().tree_state.selected()?;
        match self.tree_scope {
            TreeScope::AllFiles => self.tab().files().visible_rows.get(index),
            TreeScope::GitChanges => self.visible_git_rows.get(index)?.file_entry(),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => None,
        }
    }

    pub fn selected_git_row(&self) -> Option<&GitTreeRow> {
        (self.tree_scope == TreeScope::GitChanges)
            .then(|| self.tab().tree_state.selected())
            .flatten()
            .and_then(|index| self.visible_git_rows.get(index))
    }

    pub(crate) fn directory_is_expanded(&self, entry: &FileEntry) -> bool {
        if !entry.is_dir {
            return false;
        }
        match self.tree_scope {
            TreeScope::AllFiles => self
                .tab()
                .files()
                .expansion
                .get(&entry.relative)
                .copied()
                .unwrap_or_else(|| !self.unloaded_directories.contains(&entry.relative)),
            TreeScope::GitChanges => self
                .selected_git_row()
                .map(|row| self.git_row_is_expanded(row))
                .unwrap_or(true),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => false,
        }
    }

    pub(crate) fn directory_is_loading(&self, entry: &FileEntry) -> bool {
        entry.is_dir && self.loading_directories.contains(&entry.relative)
    }

    pub fn selected_relative_path(&self) -> Option<PathBuf> {
        match self.tree_scope {
            TreeScope::AllFiles => self.selected_entry().map(|entry| entry.relative.clone()),
            TreeScope::GitChanges => self.selected_git_row().and_then(|row| match &row.kind {
                GitRowKind::Change(_) => row.file_entry().map(|entry| entry.relative.clone()),
                GitRowKind::Pointer(change) => Some(change.path.relative.clone()),
                GitRowKind::Directory => row.file_entry().map(|entry| entry.relative.clone()),
                GitRowKind::Repository { .. } | GitRowKind::Issue(_) => None,
            }),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => None,
        }
    }

    /// Breadcrumb segments (display name, relative path) for the selected
    /// entry, from the workspace root to the entry itself. The last segment
    /// is the selected entry; earlier segments are clickable parent
    /// directories.
    pub fn selected_breadcrumbs(&self) -> Vec<(String, PathBuf)> {
        let Some(relative) = self.selected_relative_path() else {
            return Vec::new();
        };
        let mut segments = Vec::new();
        let mut current = PathBuf::new();
        for component in relative.components() {
            current.push(component);
            let name = component.as_os_str().to_string_lossy().into_owned();
            segments.push((name, current.clone()));
        }
        segments
    }

    /// Select the tree entry at `path` (relative to the workspace root),
    /// expanding parent directories so the entry becomes visible. Used by
    /// breadcrumb navigation. Returns true when the entry was found.
    pub fn select_relative_path(&mut self, path: &Path) -> bool {
        if self.tree_scope == TreeScope::AllFiles {
            // Expand every ancestor so the target row is visible.
            let mut ancestor = path.parent();
            while let Some(dir) = ancestor {
                if !dir.as_os_str().is_empty() {
                    self.tab_mut()
                        .files_mut()
                        .expansion
                        .entry(dir.to_path_buf())
                        .or_insert(true);
                }
                ancestor = dir.parent();
            }
            self.rebuild_visible_rows();
            if let Some(index) = self
                .visible_entries()
                .iter()
                .position(|entry| entry.relative == path)
            {
                self.select(index);
                return true;
            }
        }
        false
    }

    pub(crate) fn git_row_is_expanded(&self, row: &GitTreeRow) -> bool {
        row.is_container()
            && self
                .git_changes_expansion
                .get(&row.identity)
                .copied()
                .unwrap_or(true)
    }

    pub(crate) fn git_row_review_state(&self, row: &GitTreeRow) -> Option<DiffReviewState> {
        let GitRowKind::Change(change) = &row.kind else {
            return None;
        };
        let version = &self
            .repo_graph
            .as_ref()?
            .change_details(&change.path)?
            .version;
        Some(match self.reviewed_change_versions.get(&change.path) {
            None => DiffReviewState::Unreviewed,
            Some(reviewed) if reviewed == version => DiffReviewState::Reviewed,
            Some(_) => DiffReviewState::ChangedAfterReview,
        })
    }

    pub(crate) fn git_row_diff_stat(&self, row: &GitTreeRow) -> Option<DiffStat> {
        let change = match &row.kind {
            GitRowKind::Change(change) | GitRowKind::Pointer(change) => change,
            GitRowKind::Repository { .. } | GitRowKind::Directory | GitRowKind::Issue(_) => {
                return None;
            }
        };
        self.repo_graph
            .as_ref()?
            .change_details(&change.path)?
            .diff_stat
    }

    pub(crate) fn review_progress(&self) -> ReviewProgress {
        self.git_rows
            .iter()
            .fold(ReviewProgress::default(), |mut progress, row| {
                let Some(state) = self.git_row_review_state(row) else {
                    return progress;
                };
                progress.total = progress.total.saturating_add(1);
                match state {
                    DiffReviewState::Reviewed => {
                        progress.reviewed = progress.reviewed.saturating_add(1);
                    }
                    DiffReviewState::ChangedAfterReview => {
                        progress.changed_after_review =
                            progress.changed_after_review.saturating_add(1);
                    }
                    DiffReviewState::Unreviewed => {}
                }
                progress
            })
    }

    pub fn selected_content_label(&self) -> String {
        if let Some(identity) = self
            .tab()
            .content
            .identity
            .as_ref()
            .filter(|identity| identity.workspace_path().is_none())
        {
            return identity.display_label();
        }
        if let Some(result) = self.selected_search_result() {
            return result.line_number.map_or_else(
                || display_workspace_path(&result.path),
                |line| format!("{}:{line}", display_workspace_path(&result.path)),
            );
        }
        match self.tree_scope {
            TreeScope::AllFiles => self
                .selected_entry()
                .map(|entry| entry.relative.display().to_string())
                .unwrap_or_default(),
            TreeScope::GitChanges => self
                .selected_git_row()
                .map(|row| row.label.clone())
                .unwrap_or_default(),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self
                .selected_agent_session()
                .map(AgentViewSession::short_key)
                .unwrap_or_default(),
        }
    }

    /// Canonical real path of the selected All Files symbolic link, if any.
    ///
    /// Returned for the content header so a followed link shows exactly where
    /// it points on disk. Only the interactive All Files view resolves links,
    /// so Git Changes and dependency previews never surface a resolved path.
    pub fn selected_symlink_real_path(&self) -> Option<PathBuf> {
        if self.tree_scope != TreeScope::AllFiles {
            return None;
        }
        let entry = self.selected_entry()?;
        entry.symlink_target.as_ref()?;
        let absolute = self.root.join(&entry.relative);
        Some(absolute.canonicalize().unwrap_or(absolute))
    }

    /// Compute the path to copy for the selected entry.
    ///
    /// - `resolve=false`: relative path (the link path for symlinks), suitable
    ///   for pasting relative to the workspace root. When the active tab is
    ///   re-rooted, the path is relative to the tab's view root instead.
    /// - `resolve=true`: the real/absolute path. All Files symlinks resolve to
    ///   their target on disk (canonicalize follows the link); everything else
    ///   — including Git Changes entries, which never carry a symlink target —
    ///   resolves to the absolute path under the workspace root.
    ///
    /// The returned `PathBuf` does **not** include a trailing slash for
    /// directories; callers add one when formatting the copy string.
    fn selected_copy_path(&self, resolve: bool) -> Option<PathBuf> {
        let entry = self.selected_entry()?;
        let relative = &entry.relative;
        if !resolve {
            // In a re-rooted tab, "relative" means relative to the view root.
            if let Some(view_root) = self.tab().files().view_root.as_ref()
                && let Ok(stripped) = relative.strip_prefix(view_root)
            {
                return Some(stripped.to_path_buf());
            }
            return Some(relative.clone());
        }
        let absolute = self.root.join(relative);
        if entry.symlink_target.is_some() && self.tree_scope == TreeScope::AllFiles {
            // Real path for All Files symlinks (canonicalize follows the link).
            Some(absolute.canonicalize().unwrap_or(absolute))
        } else {
            // Absolute path; Git Changes entries never resolve a symlink target,
            // and ordinary files/directories already have a truthful absolute
            // path, so there is nothing to canonicalize.
            Some(absolute)
        }
    }

    pub fn selected_content_title(&self) -> &'static str {
        if self
            .tab()
            .content
            .identity
            .as_ref()
            .is_some_and(|identity| identity.workspace_path().is_none())
        {
            return "Dependency Source";
        }
        if let Some(result) = self.selected_search_result() {
            return if result.is_dir {
                "Directory"
            } else {
                "Preview"
            };
        }
        #[cfg(feature = "agent-observability")]
        if self.tree_scope == TreeScope::Agents {
            return "Agent session";
        }
        let Some(row) = self.selected_git_row() else {
            return if self.selected_entry().is_some_and(|entry| entry.is_dir) {
                "Directory"
            } else {
                self.tab().content.mode.title()
            };
        };
        match row.kind {
            GitRowKind::Repository { .. } => "Repository",
            GitRowKind::Directory => "Directory",
            GitRowKind::Pointer(_) => "Submodule pointer",
            GitRowKind::Issue(_) if row.warning => "Skipped invalid Git marker",
            GitRowKind::Issue(_) => "Repository error",
            GitRowKind::Change(_) => self.tab().content.mode.title(),
        }
    }

    pub(crate) fn content_is_focused(&self) -> bool {
        self.search.is_none() && self.focused_pane == FocusPane::Content
    }

    pub fn content_selection_range(&self, line: usize) -> Option<Range<usize>> {
        let selection = self.tab().content.selection?;
        let (start, end) = selection.normalized();
        if start == end || line < start.line || line > end.line {
            return None;
        }
        let content = self.tab().content.lines.get(line)?;
        let start_byte = if line == start.line { start.byte } else { 0 };
        let end_byte = if line == end.line {
            end.byte
        } else {
            content.len()
        };
        Some(start_byte.min(content.len())..end_byte.min(content.len()))
    }

    /// 编辑态选区范围（镜像 content_selection_range，但读 edit.selection）。
    pub fn edit_selection_range(&self, line: usize) -> Option<Range<usize>> {
        let edit = self.tab().content.edit.as_ref()?;
        let selection = edit.selection?;
        let (start, end) = selection.normalized();
        if start == end || line < start.line || line > end.line {
            return None;
        }
        let content = self.tab().content.lines.get(line)?;
        let start_byte = if line == start.line { start.byte } else { 0 };
        let end_byte = if line == end.line {
            end.byte
        } else {
            content.len()
        };
        Some(start_byte.min(content.len())..end_byte.min(content.len()))
    }

    /// 编辑态是否活跃。
    pub fn edit_is_active(&self) -> bool {
        self.tab().content.edit.is_some()
    }

    /// 编辑态 caret 位置（`(line, byte)`），供集成测试断言。
    pub fn edit_caret_position(&self) -> Option<(usize, usize)> {
        self.tab()
            .content
            .edit
            .as_ref()
            .map(|e| (e.caret.line, e.caret.byte))
    }

    /// 编辑态是否有未保存修改。
    pub fn edit_is_dirty(&self) -> bool {
        self.tab().content.edit.as_ref().is_some_and(|e| e.dirty)
    }

    /// 编辑态 caret 位置。
    pub(crate) fn edit_caret(&self) -> Option<ContentPoint> {
        self.tab().content.edit.as_ref().map(|e| e.caret)
    }

    pub(crate) fn content_visual_rows(&self, width: u16) -> Vec<ContentVisualRow> {
        let wrap_content = self.content_wraps_lines();
        let gutter_width = self.content_gutter_width();
        let text_width = usize::from(width).saturating_sub(gutter_width).max(1);
        let mut rows = Vec::new();
        let mut line_index = 0usize;
        let mut region_index = 0usize;
        while line_index < self.tab().content.lines.len() {
            while self
                .tab()
                .content
                .fold_regions
                .get(region_index)
                .is_some_and(|region| region.start_line < line_index)
            {
                region_index += 1;
            }
            let region = self
                .tab()
                .content
                .fold_regions
                .get(region_index)
                .filter(|region| region.start_line == line_index);
            let collapsed = region
                .is_some_and(|region| self.tab().content.collapsed_folds.contains(&region.anchor));
            let marker = match (region.is_some(), collapsed) {
                (true, true) => FoldVisualMarker::Collapsed,
                (true, false) => FoldVisualMarker::Expanded,
                (false, _) => FoldVisualMarker::None,
            };
            let line = &self.tab().content.lines[line_index];
            let tab_origin = self.content_tab_origin(line_index);
            let ranges = if wrap_content {
                wrap_line_ranges(line, text_width, tab_origin)
            } else {
                std::iter::once(0..line.len()).collect()
            };
            for (index, byte_range) in ranges.into_iter().enumerate() {
                rows.push(ContentVisualRow {
                    line_index,
                    byte_range,
                    continuation: index > 0,
                    tab_origin: if index == 0 { tab_origin } else { 0 },
                    summary: None,
                    synthetic: false,
                    fold_marker: if index == 0 {
                        marker
                    } else {
                        FoldVisualMarker::None
                    },
                });
            }
            if collapsed {
                let hidden_lines = region
                    .map(|region| region.end_line.saturating_sub(region.start_line))
                    .unwrap_or_default();
                let summary = fold_summary(hidden_lines, text_width);
                let can_append = rows.last().is_some_and(|row| {
                    let segment_width = line
                        .get(row.byte_range.clone())
                        .map_or(0, |segment| expand_tabs(segment, 0, row.tab_origin).1);
                    segment_width.saturating_add(UnicodeWidthStr::width(summary.as_str()))
                        <= text_width
                });
                if can_append {
                    if let Some(row) = rows.last_mut() {
                        row.summary = Some(summary);
                    }
                } else {
                    rows.push(ContentVisualRow {
                        line_index,
                        byte_range: line.len()..line.len(),
                        continuation: true,
                        tab_origin: 0,
                        summary: Some(summary),
                        synthetic: true,
                        fold_marker: FoldVisualMarker::None,
                    });
                }
                line_index =
                    region.map_or(line_index + 1, |region| region.end_line.saturating_add(1));
                continue;
            }
            line_index += 1;
        }
        rows
    }

    pub(crate) fn effective_content_scroll(&self, row_count: usize) -> usize {
        self.tab().content.scroll.min(row_count.saturating_sub(1))
    }

    pub(crate) fn content_page_up(&mut self) {
        self.scroll_content(-12, 0);
    }

    pub(crate) fn content_page_down(&mut self) {
        self.scroll_content(12, 0);
    }

    fn drag_content_scrollbar(&mut self, mouse_row: u16) {
        let track = self.ui_regions.content_scrollbar_track;
        let thumb_size = self.ui_regions.content_scrollbar_thumb_size;
        let visible = usize::from(track.height);
        if visible == 0 || thumb_size == 0 || thumb_size >= visible {
            return;
        }
        // Mouse row relative to track top; center the thumb on the cursor.
        let click_row = usize::from(mouse_row.saturating_sub(track.y));
        let new_thumb_start = click_row.saturating_sub(thumb_size / 2);
        let new_thumb_start = new_thumb_start.min(visible - thumb_size);
        // Map thumb position back to scroll offset. Use the same reduced
        // width as rendering (scrollbar reserves 1 column when visible).
        let row_count = self.content_visual_rows(self.content_render_width()).len();
        let max_scroll = row_count.saturating_sub(visible);
        let scrollable = visible - thumb_size;
        let new_scroll = (new_thumb_start * max_scroll)
            .checked_div(scrollable)
            .unwrap_or(0);
        self.tab_mut().content.scroll = new_scroll.min(max_scroll);
    }

    /// The content width used for rendering and row-count calculations:
    /// `content_inner.width` minus 1 column when the scrollbar is visible.
    pub(crate) fn content_render_width(&self) -> u16 {
        let base = self.ui_regions.content_inner.width;
        if self.ui_regions.content_scrollbar_track.width > 0 {
            base.saturating_sub(1)
        } else {
            base
        }
    }

    pub(crate) fn prepare_content_width(&mut self, width: u16) {
        let width = width.max(1);
        let current = self.tab().content.projection_width;
        if current == 0 {
            self.tab_mut().content.projection_width = width;
            return;
        }
        if current == width {
            return;
        }
        let old_rows = self.content_visual_rows(current);
        let effective_scroll = self.effective_content_scroll(old_rows.len());
        let top = old_rows
            .get(effective_scroll)
            .map(|row| (row.line_index, row.byte_range.start, row.synthetic));
        self.tab_mut().content.projection_width = width;
        if let Some((line, byte, synthetic)) = top {
            let rows = self.content_visual_rows(width);
            let line_len = self.tab().content.lines.get(line).map_or(0, String::len);
            let new_scroll = rows
                .iter()
                .position(|row| viewport_row_matches(row, line, byte, synthetic, line_len))
                .or_else(|| {
                    if synthetic {
                        rows.iter()
                            .rposition(|row| row.line_index == line && !row.synthetic)
                    } else {
                        None
                    }
                })
                .or_else(|| rows.iter().position(|row| row.line_index == line))
                .unwrap_or(effective_scroll.min(rows.len().saturating_sub(1)));
            self.tab_mut().content.scroll = new_scroll;
        }
        let row_count = self.content_visual_rows(width).len();
        self.tab_mut().content.scroll = self.effective_content_scroll(row_count);
    }

    pub(crate) fn content_wraps_lines(&self) -> bool {
        matches!(
            self.tab().content.mode,
            ContentMode::Diff | ContentMode::Preview
        )
    }

    pub(crate) fn effective_content_horizontal_scroll(&self) -> usize {
        if self.content_wraps_lines() {
            0
        } else {
            self.tab().content.horizontal_scroll.min(u16::MAX as usize)
        }
    }

    pub(crate) fn content_line_number_width(&self) -> usize {
        if self.tab().content.mode == ContentMode::Diff {
            line_number_width(&self.tab().content.diff_lines)
        } else {
            self.tab().content.lines.len().max(1).to_string().len()
        }
    }

    /// 内容区行号槽宽度（显示度量，公开供集成测试换算鼠标坐标）。
    pub fn content_gutter_width(&self) -> usize {
        if !self.tab().content.show_line_numbers {
            return 0;
        }
        let number_width = self.content_line_number_width();
        if self.tab().content.mode == ContentMode::Diff {
            number_width.saturating_mul(2).saturating_add(4)
        } else {
            number_width.saturating_add(3)
        }
    }

    fn content_tab_origin(&self, line_index: usize) -> usize {
        usize::from(
            self.tab().content.mode == ContentMode::Diff
                && self
                    .tab()
                    .content
                    .diff_lines
                    .get(line_index)
                    .is_some_and(|line| {
                        matches!(
                            line.kind,
                            DiffLineKind::Addition | DiffLineKind::Deletion | DiffLineKind::Context
                        )
                    }),
        )
    }

    pub fn selected_preview_text(&self) -> Option<String> {
        (self.tab().content.mode == ContentMode::Preview)
            .then(|| self.selected_content_text())
            .flatten()
    }

    pub fn selected_content_text(&self) -> Option<String> {
        let selection = self.tab().content.selection?;
        let (start, end) = selection.normalized();
        if start == end {
            return None;
        }

        let mut selected = String::new();
        for line_index in start.line..=end.line {
            let line = self.tab().content.lines.get(line_index)?;
            let start_byte = if line_index == start.line {
                start.byte.min(line.len())
            } else {
                0
            };
            let end_byte = if line_index == end.line {
                end.byte.min(line.len())
            } else {
                line.len()
            };
            selected.push_str(line.get(start_byte..end_byte)?);
            if line_index < end.line {
                selected.push('\n');
            }
        }
        (!selected.is_empty()).then_some(selected)
    }

    /// Apply one terminal key event to the same path used by the interactive loop.
    pub fn handle_key(&mut self, key: KeyEvent) {
        self.tab_mut().content.navigation_hover_highlight = None;
        if self.new_tab_menu.is_some() {
            self.quit_confirmation = None;
            self.handle_new_tab_menu_key(key);
            return;
        }
        if self.tab_palette.is_some() {
            self.quit_confirmation = None;
            self.handle_tab_palette_key(key);
            return;
        }
        if self.send_to_agent.is_open() {
            self.quit_confirmation = None;
            self.handle_send_to_agent_picker_key(key);
            return;
        }
        if self.navigation_picker.is_some() {
            self.quit_confirmation = None;
            self.handle_navigation_picker_key(key);
            return;
        }
        if self.tree_context_menu.is_some() {
            self.quit_confirmation = None;
            self.handle_tree_context_menu_key(key);
            return;
        }
        if self.preview_find.is_some() {
            self.quit_confirmation = None;
            self.handle_preview_find_key(key);
            return;
        }
        // 编辑模态：拦截所有键（包括 Ctrl+C/X），不泄漏到全局 match
        if self.tab().content.edit.is_some() {
            self.quit_confirmation = None;
            self.handle_edit_key(key);
            return;
        }
        let copy_key = matches!(key.code, KeyCode::Char('c' | 'C'));
        if copy_key && key.modifiers.contains(KeyModifiers::SUPER) {
            self.quit_confirmation = None;
            self.queue_selected_preview_copy();
            return;
        }
        if copy_key && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit_confirmation = None;
            if key.modifiers.contains(KeyModifiers::SHIFT) || self.selected_content_text().is_some()
            {
                self.queue_selected_preview_copy();
            } else {
                self.should_quit = true;
            }
            return;
        }
        // Send selection to agent. Ctrl is the canonical binding on every
        // platform; Cmd/SUPER is accepted too when the terminal forwards it
        // (mirrors the copy/save bindings).
        if matches!(key.code, KeyCode::Char('e' | 'E'))
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
            && self.send_to_agent_entry_active()
        {
            self.quit_confirmation = None;
            self.open_send_to_agent_picker();
            return;
        }
        if self.search.is_some() {
            self.quit_confirmation = None;
            self.handle_search_key(key);
            return;
        }
        if key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::NONE {
            self.request_quit(QuitKey::Q);
            return;
        }
        if key.code == KeyCode::Esc {
            if self.pending_terminal_image_preview.take().is_some() {
                self.load_selected_preview();
                return;
            }
            if self.navigation_invocation.is_some()
                || self.tab().content.pending_navigation_stage.is_some()
            {
                self.cancel_pending_navigation();
                return;
            }
            self.request_quit(QuitKey::Escape);
            return;
        }
        self.quit_confirmation = None;

        match (key.code, key.modifiers) {
            (KeyCode::Char('d' | 'D'), KeyModifiers::CONTROL) => {
                self.request_semantic_navigation(NavigationOperation::Definition);
            }
            (KeyCode::Char('r' | 'R'), KeyModifiers::CONTROL) => {
                self.request_semantic_navigation(NavigationOperation::References);
            }
            (KeyCode::Char('o' | 'O'), KeyModifiers::CONTROL) => {
                self.request_semantic_navigation(NavigationOperation::Implementations);
            }
            (KeyCode::Char('s' | 'S'), KeyModifiers::CONTROL) => self.open_document_symbols(),
            (KeyCode::Char('b' | 'B'), KeyModifiers::CONTROL) => {
                self.toggle_tree_visibility();
            }
            (KeyCode::Left, KeyModifiers::ALT) => {
                self.navigate_history(NavigationHistoryIntent::Back);
            }
            (KeyCode::Right, KeyModifiers::ALT) => {
                self.navigate_history(NavigationHistoryIntent::Forward);
            }
            (KeyCode::Char('/'), KeyModifiers::NONE) => self.open_search(SearchMode::Files),
            (KeyCode::Char('p' | 'P'), KeyModifiers::CONTROL) => {
                self.open_tab_palette();
            }
            (KeyCode::Char('f' | 'F'), modifiers)
                if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT =>
            {
                self.open_search(SearchMode::Text);
            }
            (KeyCode::Char('t' | 'T'), KeyModifiers::CONTROL) => {
                self.open_search(SearchMode::Text);
            }
            (KeyCode::Char('f' | 'F'), KeyModifiers::CONTROL) => {
                self.open_preview_find();
            }
            (KeyCode::Char('o'), KeyModifiers::NONE) => {
                self.request_external_open(ExternalOpenTrigger::ExplicitConfirm);
            }
            (KeyCode::Char('i'), KeyModifiers::NONE) => {
                // 图片预览：i 确认/提示终端渲染；文本预览：i 进入编辑模式
                // pending 优先（Esc 重载后 preview_kind 可能已变），preview_kind 兜底
                if self.pending_terminal_image_preview.is_some()
                    || matches!(self.tab().content.preview_kind, PreviewKind::Image(_))
                {
                    self.confirm_terminal_image_preview();
                } else if self.tab().content.provider.as_deref() == Some("markdown") {
                    // Rendered Markdown is not editable; guide the user to the
                    // source view where edit mode is available.
                    self.last_error =
                        Some("Press m for the Markdown source view before editing.".to_owned());
                } else {
                    self.try_enter_edit_mode();
                }
            }
            (KeyCode::Tab, _) => self.cycle_tab(true),
            (KeyCode::BackTab, _) => self.cycle_tab(false),
            (KeyCode::Char(c @ '1'..='9'), KeyModifiers::NONE) => {
                let index = (c as u8 - b'1') as usize;
                if index < self.tabs.len() {
                    let id = self.tabs[index].id;
                    self.activate_tab(id);
                }
            }
            (KeyCode::Char('w' | 'W'), KeyModifiers::CONTROL) => {
                let id = self.active_tab;
                self.close_tab(id);
            }
            (KeyCode::Char('n' | 'N'), KeyModifiers::CONTROL) => {
                self.new_tab_menu = Some(NewTabMenuState::new());
            }
            (KeyCode::Char('h'), KeyModifiers::NONE) if !self.tree_hidden => {
                self.focused_pane = FocusPane::Tree;
            }
            (KeyCode::Char('l'), KeyModifiers::NONE) => self.focused_pane = FocusPane::Content,
            (KeyCode::Char('r'), _) => {
                #[cfg(feature = "agent-observability")]
                if self.tree_scope == TreeScope::Agents {
                    self.request_agent_refresh();
                } else {
                    self.request_refresh(self.tree_scope == TreeScope::GitChanges);
                }
                #[cfg(not(feature = "agent-observability"))]
                self.request_refresh(self.tree_scope == TreeScope::GitChanges);
            }
            (KeyCode::Char('p'), KeyModifiers::NONE) => self.load_selected_preview(),
            (KeyCode::Char('m'), KeyModifiers::NONE) => self.toggle_markdown_presentation(),
            (KeyCode::Char('d'), KeyModifiers::NONE) => self.load_selected_diff(),
            (KeyCode::Char(' '), KeyModifiers::NONE)
                if self.tab_mut().content.mode == ContentMode::Diff =>
            {
                self.toggle_current_diff_review();
            }
            (KeyCode::Char('n'), KeyModifiers::NONE)
                if self.tab_mut().content.mode == ContentMode::Diff =>
            {
                self.select_changed(1);
            }
            (KeyCode::Char('N'), _) if self.tab_mut().content.mode == ContentMode::Diff => {
                self.select_changed(-1);
            }
            (KeyCode::Char('y'), KeyModifiers::NONE) => {
                self.queue_selected_path_copy(false);
            }
            (KeyCode::Char('Y'), _) => {
                self.queue_selected_path_copy(true);
            }
            _ => match self.focused_pane {
                FocusPane::Tree => self.handle_tree_key(key),
                FocusPane::Content => self.handle_content_key(key),
            },
        }
    }

    fn request_quit(&mut self, key: QuitKey) {
        // dirty 防护：有未保存编辑时走二次确认
        if self.has_dirty_edit() {
            let now = Instant::now();
            if self
                .quit_confirmation
                .is_some_and(|confirmation| confirmation.key == key && now <= confirmation.deadline)
            {
                self.should_quit = true;
                self.quit_confirmation = None;
                return;
            }
            self.quit_confirmation = Some(QuitConfirmation {
                key,
                deadline: now + QUIT_CONFIRM_WINDOW,
            });
            self.last_error =
                Some("Unsaved changes in edit mode · Press again to quit".to_string());
            return;
        }
        let now = Instant::now();
        if self
            .quit_confirmation
            .is_some_and(|confirmation| confirmation.key == key && now <= confirmation.deadline)
        {
            self.should_quit = true;
            self.quit_confirmation = None;
            return;
        }
        self.quit_confirmation = Some(QuitConfirmation {
            key,
            deadline: now + QUIT_CONFIRM_WINDOW,
        });
    }

    pub(crate) fn quit_confirmation_message(&self) -> Option<&'static str> {
        let confirmation = self
            .quit_confirmation
            .filter(|confirmation| Instant::now() <= confirmation.deadline)?;
        Some(match confirmation.key {
            QuitKey::Q => "Press q again to quit · Ctrl+C quits immediately",
            QuitKey::Escape => "Press Esc again to quit · Ctrl+C quits immediately",
        })
    }

    pub fn open_search(&mut self, mode: SearchMode) {
        if self.search.is_some() {
            self.set_search_mode(mode);
            return;
        }
        self.pending_terminal_image_preview = None;
        let restore = self.capture_search_restore();
        // Search previews temporarily replace ContentSnapshot state. Retire
        // any semantic request before that identity can change, while keeping
        // its visible pre-search state in the restore value above.
        self.cancel_pending_navigation();
        self.activate_search(mode, restore);
    }

    fn capture_search_restore(&self) -> SearchRestore {
        let width = self.ui_regions.content_inner.width.max(1);
        let rows = self.content_visual_rows(width);
        let effective_scroll = self.effective_content_scroll(rows.len());
        let top = rows.get(effective_scroll);
        SearchRestore {
            focused_pane: self.focused_pane,
            tree_scope: self.tree_scope,
            tree_state: self.tab().tree_state,
            all_files_selection: self.tab().files().selection.clone(),
            git_changes_selection: self.git_changes_selection.clone(),
            pending_all_scope_path: self.pending_all_scope_path.clone(),
            pending_all_scope_navigation: self.pending_all_scope_navigation,
            pending_git_scope_path: self.pending_git_scope_path.clone(),
            pending_git_scope_fallback: self.pending_git_scope_fallback.clone(),
            content_lines: self.tab().content.lines.clone(),
            content_highlights: self.tab().content.highlights.clone(),
            content_viewport: ContentViewportRestore {
                line: top.map(|row| row.line_index),
                byte_start: top.map_or(0, |row| row.byte_range.start),
                synthetic: top.is_some_and(|row| row.synthetic),
                effective_scroll,
            },
            content_horizontal_scroll: self.tab().content.horizontal_scroll,
            content_selection: self.tab().content.selection,
            clipboard_status: self.clipboard_status.clone(),
            content_mode: self.tab().content.mode,
            content_provider: self.tab().content.provider.clone(),
            content_preview_kind: self.tab().content.preview_kind,
            content_source_target: self.tab().content.source_target.clone(),
            content_show_line_numbers: self.tab().content.show_line_numbers,
            content_diff_lines: self.tab().content.diff_lines.clone(),
            content_identity: self.tab().content.identity.clone(),
            content_markdown_presentation: self.tab().content.markdown_presentation,
            content_markdown_presentation_identity: self
                .tab()
                .content
                .markdown_presentation_identity
                .clone(),
            content_fold_source: self.tab().content.fold_source,
            content_fold_regions: self.tab().content.fold_regions.clone(),
            content_structure: self.tab().content.structure.clone(),
            content_collapsed_folds: self.tab().content.collapsed_folds.clone(),
            content_cursor_line: self.tab().content.cursor_line,
            content_successful: self.tab().content.successful,
            content_was_loading: self.is_content_loading(),
            last_error: self.last_error.clone(),
            navigation_source: self.tab().content.navigation_source.clone(),
            navigation_document_version: self.tab().content.navigation_document_version,
            navigation_caret: self.tab().content.navigation_caret,
            navigation_target_highlight: self.tab().content.navigation_target_highlight,
            navigation_status: self.navigation_status.clone(),
            navigation_back: self.navigation_back.clone(),
            navigation_forward: self.navigation_forward.clone(),
        }
    }

    fn activate_search(&mut self, mode: SearchMode, restore: SearchRestore) {
        self.preview_find = None;
        self.clear_content_selection();
        let saved = self.search_sessions[mode.index()].take();
        let is_new = saved.is_none();
        let saved = saved.unwrap_or(SearchSession {
            query: String::new(),
            cursor: 0,
            results: Vec::new(),
            options: SearchOptions::default(),
            truncated: false,
            scanned_files: 0,
            error: None,
            list_state: ListState::default(),
            selected_identity: None,
            tree_epoch: self.tree_epoch,
            needs_refresh: false,
        });
        let should_refresh = saved.needs_refresh || saved.tree_epoch != self.tree_epoch;
        let selection_hint = saved.selected_identity.map(|identity| SearchSelectionHint {
            identity,
            index: saved.list_state.selected().unwrap_or(0),
            offset: saved.list_state.offset(),
        });
        self.search_list_state = saved.list_state;
        self.search = Some(SearchState {
            mode,
            query: saved.query,
            cursor: saved.cursor,
            results: saved.results,
            options: saved.options,
            searching: false,
            indexing: false,
            truncated: saved.truncated,
            scanned_files: saved.scanned_files,
            error: saved.error,
            generation: 0,
            due: None,
            selection_hint: should_refresh.then_some(selection_hint).flatten(),
            restore,
        });
        self.last_search_click = None;
        if is_new || should_refresh {
            self.rebuild_search_results();
        } else {
            self.preview_search_selection();
        }
    }

    fn store_search_session(&mut self, search: &SearchState) {
        let selected_identity = self
            .search_list_state
            .selected()
            .and_then(|index| search.results.get(index))
            .map(SearchResultIdentity::from)
            .or_else(|| {
                search
                    .selection_hint
                    .as_ref()
                    .map(|hint| hint.identity.clone())
            });
        self.search_sessions[search.mode.index()] = Some(SearchSession {
            query: search.query.clone(),
            cursor: search.cursor,
            results: search.results.clone(),
            options: search.options,
            truncated: search.truncated,
            scanned_files: search.scanned_files,
            error: search.error.clone(),
            list_state: self.search_list_state,
            selected_identity,
            tree_epoch: self.tree_epoch,
            needs_refresh: search.searching || search.indexing || search.due.is_some(),
        });
    }

    pub const fn search_is_active(&self) -> bool {
        self.search.is_some()
    }

    pub fn selected_search_result(&self) -> Option<&SearchResult> {
        let index = self.search_list_state.selected()?;
        self.search.as_ref()?.results.get(index)
    }

    pub fn search_mode(&self) -> Option<SearchMode> {
        self.search.as_ref().map(|search| search.mode)
    }

    pub fn search_query(&self) -> Option<&str> {
        self.search.as_ref().map(|search| search.query.as_str())
    }

    pub fn search_results(&self) -> &[SearchResult] {
        self.search
            .as_ref()
            .map_or(&[], |search| search.results.as_slice())
    }

    pub fn search_error(&self) -> Option<&str> {
        self.search
            .as_ref()
            .and_then(|search| search.error.as_deref())
    }

    pub fn open_preview_find(&mut self) {
        if !matches!(
            self.tab_mut().content.mode,
            ContentMode::Preview | ContentMode::Diff
        ) {
            self.clipboard_status =
                Some("Open a file preview or diff before using Ctrl+F".to_owned());
            return;
        }
        self.search = None;
        self.search_runtime
            .cancel(self.search_generation.saturating_add(1));
        self.preview_find = Some(PreviewFindState::default());
        self.focused_pane = FocusPane::Content;
        self.clear_content_selection();
    }

    pub const fn preview_find_is_active(&self) -> bool {
        self.preview_find.is_some()
    }

    pub fn preview_find_query(&self) -> Option<&str> {
        self.preview_find.as_ref().map(|find| find.query.as_str())
    }

    pub fn preview_find_position(&self) -> Option<(usize, usize)> {
        let find = self.preview_find.as_ref()?;
        let count = find.matches.len();
        Some((
            usize::from(count > 0) + find.selected.min(count.saturating_sub(1)),
            count,
        ))
    }

    pub fn preview_find_highlights(&self, line: usize) -> Vec<HighlightSpan> {
        let Some(find) = self.preview_find.as_ref() else {
            return Vec::new();
        };
        find.matches
            .iter()
            .enumerate()
            .filter(|(_, found)| found.line == line)
            .map(|(index, found)| HighlightSpan {
                range: found.range.clone(),
                kind: if index == find.selected {
                    HighlightKind::Search
                } else {
                    HighlightKind::SearchMatch
                },
            })
            .collect()
    }

    pub(crate) fn navigation_highlights(&self, line: usize) -> Vec<HighlightSpan> {
        let mut highlights = Vec::with_capacity(2);
        if let Some(range) = self.tab().content.navigation_target_highlight
            && range.start.line <= line
            && line <= range.end.line
            && let Some(text) = self.tab().content.lines.get(line)
        {
            let start = if line == range.start.line {
                range.start.byte
            } else {
                0
            };
            let end = if line == range.end.line {
                range.end.byte
            } else {
                text.len()
            };
            if start < end && end <= text.len() {
                highlights.push(HighlightSpan {
                    range: start..end,
                    kind: HighlightKind::NavigationTarget,
                });
            }
        }
        if let Some(range) = self.tab().content.navigation_hover_highlight
            && range.start.line <= line
            && line <= range.end.line
            && let Some(text) = self.tab().content.lines.get(line)
        {
            let start = if line == range.start.line {
                range.start.byte
            } else {
                0
            };
            let end = if line == range.end.line {
                range.end.byte
            } else {
                text.len()
            };
            if start < end && end <= text.len() {
                highlights.push(HighlightSpan {
                    range: start..end,
                    kind: HighlightKind::NavigationHover,
                });
            }
        }
        highlights
    }

    fn handle_preview_find_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => self.preview_find = None,
            (KeyCode::Char('f' | 'F'), modifiers)
                if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT =>
            {
                self.preview_find = None;
                self.open_search(SearchMode::Text);
            }
            (KeyCode::Char('t' | 'T'), KeyModifiers::CONTROL) => {
                self.preview_find = None;
                self.open_search(SearchMode::Text);
            }
            (KeyCode::Char('p' | 'P'), KeyModifiers::CONTROL) => {
                self.preview_find = None;
                self.open_search(SearchMode::Files);
            }
            (KeyCode::Enter | KeyCode::F(3), modifiers)
                if modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.move_preview_find(-1);
            }
            (KeyCode::Enter | KeyCode::F(3) | KeyCode::Down, _) => {
                self.move_preview_find(1);
            }
            (KeyCode::Up, _) => self.move_preview_find(-1),
            (KeyCode::F(2), _) => {
                if let Some(find) = &mut self.preview_find {
                    find.case_sensitive = !find.case_sensitive;
                }
                self.rebuild_preview_find();
            }
            (KeyCode::Left, KeyModifiers::NONE) => self.move_preview_find_cursor(false),
            (KeyCode::Right, KeyModifiers::NONE) => self.move_preview_find_cursor(true),
            (KeyCode::Home, _) => {
                if let Some(find) = &mut self.preview_find {
                    find.cursor = 0;
                }
            }
            (KeyCode::End, _) => {
                if let Some(find) = &mut self.preview_find {
                    find.cursor = find.query.len();
                }
            }
            (KeyCode::Backspace, _) => self.delete_preview_find_character(false),
            (KeyCode::Delete, _) => self.delete_preview_find_character(true),
            (KeyCode::Char('u' | 'U'), KeyModifiers::CONTROL) => {
                if let Some(find) = &mut self.preview_find {
                    find.query.clear();
                    find.cursor = 0;
                }
                self.rebuild_preview_find();
            }
            (KeyCode::Char('w' | 'W'), KeyModifiers::CONTROL) => {
                self.delete_preview_find_word();
            }
            (KeyCode::Char(character), modifiers)
                if !modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
            {
                if let Some(find) = &mut self.preview_find {
                    find.query.insert(find.cursor, character);
                    find.cursor += character.len_utf8();
                }
                self.rebuild_preview_find();
            }
            _ => {}
        }
    }

    // -- 编辑模式 ---------------------------------------------------------------

    /// 尝试进入编辑模式（i 键）。检查所有准入条件，失败时设置状态栏提示。
    fn try_enter_edit_mode(&mut self) {
        use crate::edit::EditSession;

        // 门控条件
        if self.focused_pane != FocusPane::Content {
            return;
        }
        let tab = self.tab();
        if tab.content.mode != ContentMode::Preview {
            return;
        }
        if tab.content.preview_kind != PreviewKind::Text {
            return;
        }
        if tab.content.provider.as_deref() != Some("text") {
            return;
        }
        if tab.content.edit.is_some() {
            return;
        }
        let Some(identity) = tab.content.identity.as_ref() else {
            return;
        };
        let Some(workspace_path) = identity.workspace_path() else {
            return;
        };
        let absolute = self.root.join(workspace_path);

        // 非符号链接 + regular file
        let metadata = match std::fs::symlink_metadata(&absolute) {
            Ok(m) => m,
            Err(_) => return,
        };
        if metadata.file_type().is_symlink() {
            self.last_error = Some("Cannot edit symlinks".to_string());
            return;
        }
        if !metadata.is_file() {
            return;
        }

        // 捕获预览快照（lines 是截断的预览，begin 会替换为完整文件）
        let snapshot = crate::edit::PreviewSnapshot {
            lines: tab.content.lines.clone(),
            highlights: tab.content.highlights.clone(),
            scroll: tab.content.scroll,
            horizontal_scroll: tab.content.horizontal_scroll,
            collapsed_folds: tab.content.collapsed_folds.clone(),
            cursor_line: tab.content.cursor_line,
            selection: tab.content.selection,
            navigation_caret: tab.content.navigation_caret,
        };

        // 创建 EditSession（begin 内部完整读入 + UTF-8 校验 + newline 探测）
        let mut session = match EditSession::begin(&absolute, snapshot) {
            Ok(s) => s,
            Err(e) => {
                self.last_error = Some(format!("Cannot edit file: {e}"));
                return;
            }
        };

        // 作废在飞 content 请求
        self.invalidate_active_tab_content_request();

        // swap 完整文件进 content.lines，截断预览进 session.preview_snapshot.lines
        let tab = self.tab_mut();
        std::mem::swap(&mut tab.content.lines, &mut session.preview_snapshot.lines);
        tab.content.edit = Some(session);

        // 展开所有折叠
        self.expand_all_folds();

        // caret 定位到当前可视区首行
        let rows = self.content_visual_rows(self.content_render_width());
        let effective_scroll = self.effective_content_scroll(rows.len());
        let caret_line = rows
            .get(effective_scroll)
            .map(|row| row.line_index)
            .unwrap_or(0);
        if let Some(edit) = self.tab_mut().content.edit.as_mut() {
            edit.caret = ContentPoint {
                line: caret_line,
                byte: 0,
            };
            edit.preferred_column = 0;
        }

        self.edit_escape_pending = false;
        self.ensure_cursor_visible();
        self.ensure_caret_visible_horizontal();
    }

    /// 编辑模式键盘处理。拦截所有键，不泄漏到全局 match。
    fn handle_edit_key(&mut self, key: KeyEvent) {
        // 先重置 escape pending（除非按的是 Esc）
        if key.code != KeyCode::Esc {
            self.edit_escape_pending = false;
        }

        let mut edit = match self.tab_mut().content.edit.take() {
            Some(e) => e,
            None => return,
        };

        // 分类处理：编辑操作需要 &mut lines，caret 移动只需要 &[String]
        // 注意 Ctrl+S 不能落入此类（否则被吞掉，到不了保存分支）
        let is_edit_op = match (key.code, key.modifiers) {
            (KeyCode::Char(_), m)
                if !m.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
            {
                true
            }
            (KeyCode::Enter, _) | (KeyCode::Backspace, _) | (KeyCode::Delete, _) => true,
            (KeyCode::Char('z' | 'Z' | 'y' | 'Y'), KeyModifiers::CONTROL) => true,
            _ => false,
        };

        if is_edit_op {
            let lines = &mut self.tab_mut().content.lines;
            match (key.code, key.modifiers) {
                (KeyCode::Char(ch), modifiers)
                    if !modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                    ) =>
                {
                    edit.insert_char(lines, ch);
                }
                (KeyCode::Enter, _) => edit.insert_newline(lines),
                (KeyCode::Backspace, _) => edit.backspace(lines),
                (KeyCode::Delete, _) => edit.delete(lines),
                (KeyCode::Char('z' | 'Z'), KeyModifiers::CONTROL) => edit.undo(lines),
                (KeyCode::Char('y' | 'Y'), KeyModifiers::CONTROL) => edit.redo(lines),
                _ => {}
            }
            self.tab_mut().content.edit = Some(edit);
            self.ensure_cursor_visible();
            self.ensure_caret_visible_horizontal();
            return;
        }

        // Ctrl+S / Cmd+S save（Mac 上 Cmd 是 SUPER，部分终端会透传）
        if matches!(key.code, KeyCode::Char('s' | 'S'))
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            self.tab_mut().content.edit = Some(edit);
            self.save_edit_session();
            return;
        }

        // Ctrl+C / Cmd+C 复制选区
        if matches!(key.code, KeyCode::Char('c' | 'C'))
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            let text = {
                let lines = &self.tab().content.lines;
                edit.selected_text(lines)
            };
            if let Some(text) = text {
                let count = text.chars().count();
                self.pending_clipboard_text = Some(text);
                self.clipboard_status = Some(format!(
                    "Copied {count} character{}",
                    if count == 1 { "" } else { "s" }
                ));
            }
            self.tab_mut().content.edit = Some(edit);
            return;
        }

        // Ctrl+X 剪切选区
        if matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('x' | 'X'), KeyModifiers::CONTROL)
        ) {
            let text = {
                let lines = &mut self.tab_mut().content.lines;
                edit.cut_selection(lines)
            };
            if let Some(text) = text {
                let count = text.chars().count();
                self.pending_clipboard_text = Some(text);
                self.clipboard_status = Some(format!(
                    "Cut {count} character{}",
                    if count == 1 { "" } else { "s" }
                ));
                self.ensure_cursor_visible();
                self.ensure_caret_visible_horizontal();
            }
            self.tab_mut().content.edit = Some(edit);
            return;
        }

        // Ctrl+F 编辑态查找（复用 preview find，操作同一份 content.lines）
        if matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('f' | 'F'), KeyModifiers::CONTROL)
        ) {
            self.tab_mut().content.edit = Some(edit);
            self.open_preview_find();
            return;
        }

        // Esc 退出
        if key.code == KeyCode::Esc {
            if edit.dirty {
                if self.edit_escape_pending {
                    self.tab_mut().content.edit = Some(edit);
                    self.exit_edit_mode_without_save();
                } else {
                    self.edit_escape_pending = true;
                    self.tab_mut().content.edit = Some(edit);
                }
            } else if edit.saved {
                // 已保存：快照是旧的，退出后重载预览
                self.tab_mut().content.edit = Some(edit);
                self.exit_edit_mode_after_save();
            } else {
                // 未修改：恢复快照即可
                self.tab_mut().content.edit = Some(edit);
                self.exit_edit_mode_without_save();
            }
            return;
        }

        // caret 移动（只读 lines，不持有可变借用）
        let direction = match (key.code, key.modifiers) {
            (KeyCode::Left, m) if m.contains(KeyModifiers::CONTROL) => {
                Some(CaretDirection::WordLeft)
            }
            (KeyCode::Right, m) if m.contains(KeyModifiers::CONTROL) => {
                Some(CaretDirection::WordRight)
            }
            (KeyCode::Left, _) => Some(CaretDirection::Left),
            (KeyCode::Right, _) => Some(CaretDirection::Right),
            (KeyCode::Up, _) => Some(CaretDirection::Up),
            (KeyCode::Down, _) => Some(CaretDirection::Down),
            (KeyCode::Home, m) if m.contains(KeyModifiers::CONTROL) => {
                Some(CaretDirection::DocStart)
            }
            (KeyCode::End, m) if m.contains(KeyModifiers::CONTROL) => Some(CaretDirection::DocEnd),
            (KeyCode::Home, _) => Some(CaretDirection::Home),
            (KeyCode::End, _) => Some(CaretDirection::End),
            _ => None,
        };
        if let Some(direction) = direction {
            let extend = key.modifiers.contains(KeyModifiers::SHIFT);
            let lines = &self.tab().content.lines;
            self.move_edit_caret(&mut edit, lines, direction, extend);
            self.tab_mut().content.edit = Some(edit);
            self.ensure_cursor_visible();
            self.ensure_caret_visible_horizontal();
            return;
        }

        // Ctrl+A 全选
        if matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('a' | 'A'), KeyModifiers::CONTROL)
        ) {
            let lines = &self.tab().content.lines;
            let last_line = lines.len() - 1;
            let last_byte = lines[last_line].len();
            edit.selection = Some(ContentSelection {
                anchor_before: ContentPoint { line: 0, byte: 0 },
                anchor_after: ContentPoint { line: 0, byte: 0 },
                head: ContentPoint {
                    line: last_line,
                    byte: last_byte,
                },
                dragging: false,
                dragged: false,
                send_armed: false,
                ctrl_was_down: false,
            });
            edit.caret = ContentPoint {
                line: last_line,
                byte: last_byte,
            };
            self.tab_mut().content.edit = Some(edit);
            self.ensure_cursor_visible();
            self.ensure_caret_visible_horizontal();
            return;
        }

        // Tab / Shift+Tab 缩进/反缩进
        if key.code == KeyCode::Tab {
            let outdent = key.modifiers.contains(KeyModifiers::SHIFT);
            let lines = &mut self.tab_mut().content.lines;
            edit.indent_or_outdent(lines, outdent);
            self.tab_mut().content.edit = Some(edit);
            self.ensure_cursor_visible();
            self.ensure_caret_visible_horizontal();
            return;
        }

        // 其他键忽略
        self.tab_mut().content.edit = Some(edit);
    }

    /// 不保存退出编辑模式，恢复预览快照。
    fn exit_edit_mode_without_save(&mut self) {
        {
            let tab = self.tab_mut();
            if let Some(edit) = tab.content.edit.take() {
                // 恢复预览快照
                tab.content.lines = edit.preview_snapshot.lines.clone();
                tab.content.highlights = edit.preview_snapshot.highlights.clone();
                tab.content.scroll = edit.preview_snapshot.scroll;
                tab.content.horizontal_scroll = edit.preview_snapshot.horizontal_scroll;
                tab.content.collapsed_folds = edit.preview_snapshot.collapsed_folds.clone();
                tab.content.cursor_line = edit.preview_snapshot.cursor_line;
                tab.content.selection = edit.preview_snapshot.selection;
                tab.content.navigation_caret = edit.preview_snapshot.navigation_caret;
            }
        }
        self.edit_escape_pending = false;
    }

    /// 已保存后退出编辑模式：丢弃快照，重载预览以反映磁盘内容。
    fn exit_edit_mode_after_save(&mut self) {
        let (target, label, review_path) = {
            let tab = self.tab();
            (
                tab.content.source_target.clone(),
                tab.content
                    .identity
                    .as_ref()
                    .map(|id| id.display_label().to_string()),
                tab.content.current_diff_path.clone(),
            )
        };
        self.tab_mut().content.edit = None;
        self.edit_escape_pending = false;
        self.cache_current_folds();
        if let (Some(target), Some(label)) = (target, label) {
            self.request_content_with_review_path(ContentKind::Preview, label, target, review_path);
        }
    }

    /// 保存编辑会话（不退出编辑模式）。
    fn save_edit_session(&mut self) {
        // 收集保存所需信息（不可变借用）
        let (absolute, lines) = {
            let tab = self.tab();
            if tab.content.edit.is_none() {
                return;
            }
            let Some(identity) = tab.content.identity.as_ref() else {
                return;
            };
            let Some(workspace_path) = identity.workspace_path() else {
                return;
            };
            let absolute = self.root.join(workspace_path);
            (absolute, tab.content.lines.clone())
        };

        // 执行保存（可变借用，save 需要 &mut self 清 dirty + 更新 original_bytes）
        let save_result = {
            let tab = self.tab_mut();
            let edit = tab.content.edit.as_mut().unwrap();
            edit.save(&absolute, &lines)
        };

        match save_result {
            Ok(()) => {
                // 保存成功：留在编辑模式，清 escape pending，显示状态
                self.edit_escape_pending = false;
                self.last_error = Some("Saved".to_string());
            }
            Err(e) => {
                self.last_error = Some(format!("Save failed: {e}"));
            }
        }
    }

    /// 水平滚动跟随：确保 caret 在可视区内。
    fn ensure_caret_visible_horizontal(&mut self) {
        let tab = self.tab();
        let Some(edit) = tab.content.edit.as_ref() else {
            return;
        };
        let caret_line = edit.caret.line;
        let caret_byte = edit.caret.byte;
        let line = &tab.content.lines[caret_line.min(tab.content.lines.len() - 1)];

        // 计算 caret 的显示列
        let display_col =
            crate::text_layout::expand_tabs(&line[..caret_byte.min(line.len())], 0, 0).1;

        let text_width = self.content_render_width() as usize;
        let gutter = self.content_gutter_width();
        let available = text_width.saturating_sub(gutter);
        // 尚未渲染（ui_regions 为零宽）时无可视区概念，跳过跟随。
        if available == 0 {
            return;
        }

        let tab = self.tab_mut();
        if display_col < tab.content.horizontal_scroll {
            tab.content.horizontal_scroll = display_col;
        } else if display_col >= tab.content.horizontal_scroll + available {
            tab.content.horizontal_scroll = display_col.saturating_sub(available - 1);
        }
    }

    /// caret 移动（编辑模式）。
    fn move_edit_caret(
        &self,
        edit: &mut crate::edit::EditSession,
        lines: &[String],
        direction: CaretDirection,
        extend_selection: bool,
    ) {
        use unicode_segmentation::UnicodeSegmentation;

        let caret = edit.caret;
        let line = caret.line;
        let byte = caret.byte;
        let line_len = lines[line].len();

        let new_caret = match direction {
            CaretDirection::Left => {
                if byte > 0 {
                    let prev = lines[line][..byte]
                        .grapheme_indices(true)
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    ContentPoint { line, byte: prev }
                } else if line > 0 {
                    ContentPoint {
                        line: line - 1,
                        byte: lines[line - 1].len(),
                    }
                } else {
                    caret
                }
            }
            CaretDirection::Right => {
                if byte < line_len {
                    let next = lines[line][byte..]
                        .grapheme_indices(true)
                        .nth(1)
                        .map(|(i, _)| byte + i)
                        .unwrap_or(line_len);
                    ContentPoint { line, byte: next }
                } else if line + 1 < lines.len() {
                    ContentPoint {
                        line: line + 1,
                        byte: 0,
                    }
                } else {
                    caret
                }
            }
            CaretDirection::Up => {
                if line > 0 {
                    let target_line = line - 1;
                    let target_byte =
                        self.byte_at_display_column(&lines[target_line], edit.preferred_column);
                    ContentPoint {
                        line: target_line,
                        byte: target_byte,
                    }
                } else {
                    caret
                }
            }
            CaretDirection::Down => {
                if line + 1 < lines.len() {
                    let target_line = line + 1;
                    let target_byte =
                        self.byte_at_display_column(&lines[target_line], edit.preferred_column);
                    ContentPoint {
                        line: target_line,
                        byte: target_byte,
                    }
                } else {
                    caret
                }
            }
            CaretDirection::Home => {
                edit.preferred_column = 0;
                ContentPoint { line, byte: 0 }
            }
            CaretDirection::End => {
                let col = crate::text_layout::expand_tabs(&lines[line], 0, 0).1;
                edit.preferred_column = col;
                ContentPoint {
                    line,
                    byte: line_len,
                }
            }
            CaretDirection::WordRight => {
                use unicode_segmentation::UnicodeSegmentation;
                if byte < line_len {
                    let rest = &lines[line][byte..];
                    let mut next = line_len;
                    for (i, seg) in rest.split_word_bound_indices().skip(1) {
                        if seg.chars().any(|c| c.is_alphanumeric() || c == '_') {
                            next = byte + i;
                            break;
                        }
                    }
                    ContentPoint { line, byte: next }
                } else if line + 1 < lines.len() {
                    ContentPoint {
                        line: line + 1,
                        byte: 0,
                    }
                } else {
                    caret
                }
            }
            CaretDirection::WordLeft => {
                use unicode_segmentation::UnicodeSegmentation;
                if byte > 0 {
                    let before = &lines[line][..byte];
                    let mut prev = 0;
                    for (i, seg) in before.split_word_bound_indices() {
                        if seg.chars().any(|c| c.is_alphanumeric() || c == '_') {
                            prev = i;
                        }
                    }
                    ContentPoint { line, byte: prev }
                } else if line > 0 {
                    ContentPoint {
                        line: line - 1,
                        byte: lines[line - 1].len(),
                    }
                } else {
                    caret
                }
            }
            CaretDirection::DocStart => {
                edit.preferred_column = 0;
                ContentPoint { line: 0, byte: 0 }
            }
            CaretDirection::DocEnd => {
                let last = lines.len() - 1;
                let col = crate::text_layout::expand_tabs(&lines[last], 0, 0).1;
                edit.preferred_column = col;
                ContentPoint {
                    line: last,
                    byte: lines[last].len(),
                }
            }
        };

        // 更新 preferred_column（用于 Up/Down）
        if direction != CaretDirection::Up && direction != CaretDirection::Down {
            edit.preferred_column =
                crate::text_layout::expand_tabs(&lines[new_caret.line][..new_caret.byte], 0, 0).1;
        }

        // 选区扩展
        // 结构语义：anchor_before/anchor_after 是固定锚点（编辑态锚点是点，
        // 二者相等），head 是活动端。normalized() 反向分支返回
        // (head, anchor_after)，所以 anchor_after 绝不能跟随 head 更新，
        // 否则反向选区会塌缩成一个点。
        if extend_selection {
            let sel = edit.selection.get_or_insert(ContentSelection {
                anchor_before: caret,
                anchor_after: caret,
                head: caret,
                dragging: false,
                dragged: false,
                send_armed: false,
                ctrl_was_down: false,
            });
            sel.head = new_caret;
        } else {
            edit.selection = None;
        }

        edit.caret = new_caret;
    }

    /// 计算显示列对应的字节偏移。
    fn byte_at_display_column(&self, line: &str, display_col: usize) -> usize {
        use unicode_segmentation::UnicodeSegmentation;
        let mut col = 0;
        for (i, g) in line.grapheme_indices(true) {
            if col >= display_col {
                return i;
            }
            col += g.chars().count().max(1);
        }
        line.len()
    }

    /// 编辑模式粘贴。
    fn handle_edit_paste(&mut self, text: String) {
        let mut edit = match self.tab_mut().content.edit.take() {
            Some(e) => e,
            None => return,
        };
        let lines = &mut self.tab_mut().content.lines;
        edit.insert_text(lines, &text);
        self.tab_mut().content.edit = Some(edit);
        self.ensure_cursor_visible();
        self.ensure_caret_visible_horizontal();
    }

    /// 编辑模式鼠标处理。
    fn handle_edit_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((before, _)) = self.content_point_bounds(mouse) {
                    // Shift+click：从当前选区锚点（固定端）扩展到点击点
                    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                        let tab = self.tab_mut();
                        if let Some(edit) = tab.content.edit.as_mut() {
                            // anchor_before 始终是固定锚点；head 是活动端
                            let anchor = edit
                                .selection
                                .as_ref()
                                .map_or(edit.caret, |s| s.anchor_before);
                            edit.selection = Some(ContentSelection {
                                anchor_before: anchor,
                                anchor_after: anchor,
                                head: before,
                                dragging: false,
                                dragged: false,
                                send_armed: false,
                                ctrl_was_down: false,
                            });
                            edit.caret = before;
                            edit.preferred_column = crate::text_layout::expand_tabs(
                                &tab.content.lines[before.line][..before.byte],
                                0,
                                0,
                            )
                            .1;
                        }
                        self.edit_escape_pending = false;
                        return;
                    }

                    // 双击检测：同一位置 400ms 内第二次点击
                    let is_double_click = self.last_edit_click.take().is_some_and(|(pos, time)| {
                        pos == before && time.elapsed().as_millis() <= 400
                    });

                    let tab = self.tab_mut();
                    if let Some(edit) = tab.content.edit.as_mut() {
                        if is_double_click {
                            // 双击：选中词
                            let line = &tab.content.lines[before.line];
                            let word = crate::edit::EditSession::word_bounds_at(line, before.byte);
                            if word.start < word.end {
                                edit.selection = Some(ContentSelection {
                                    anchor_before: ContentPoint {
                                        line: before.line,
                                        byte: word.start,
                                    },
                                    anchor_after: ContentPoint {
                                        line: before.line,
                                        byte: word.end,
                                    },
                                    head: ContentPoint {
                                        line: before.line,
                                        byte: word.end,
                                    },
                                    dragging: false,
                                    dragged: false,
                                    send_armed: false,
                                    ctrl_was_down: false,
                                });
                            }
                            edit.caret = before;
                        } else {
                            // 单击：定位 caret，清除选区
                            edit.caret = before;
                            edit.selection = None;
                        }
                        edit.preferred_column = crate::text_layout::expand_tabs(
                            &tab.content.lines[before.line][..before.byte],
                            0,
                            0,
                        )
                        .1;
                    }
                    self.edit_escape_pending = false;
                    if !is_double_click {
                        self.last_edit_click = Some((before, Instant::now()));
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                // 拖拽：扩展选区（anchor_after 保持锚点，不跟随 head）
                if let Some((before, _)) = self.content_point_bounds(mouse) {
                    let tab = self.tab_mut();
                    if let Some(edit) = tab.content.edit.as_mut() {
                        let caret = edit.caret;
                        let sel = edit.selection.get_or_insert(ContentSelection {
                            anchor_before: caret,
                            anchor_after: caret,
                            head: caret,
                            dragging: true,
                            dragged: true,
                            send_armed: false,
                            ctrl_was_down: false,
                        });
                        sel.head = before;
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                // 结束拖拽
                let tab = self.tab_mut();
                if let Some(edit) = tab.content.edit.as_mut()
                    && let Some(sel) = edit.selection.as_mut()
                {
                    sel.dragging = false;
                }
            }
            _ => {}
        }
    }

    /// 编辑模式 debounce 重高亮。
    fn dispatch_edit_highlight_if_due(&mut self) {
        let tab = self.tab();
        let Some(edit) = tab.content.edit.as_ref() else {
            return;
        };
        if edit.large_file {
            return;
        }
        let Some(due) = edit.highlight_due else {
            return;
        };
        if Instant::now() < due {
            return;
        }

        // 同步重高亮
        let tab = self.tab();
        let Some(identity) = tab.content.identity.as_ref() else {
            return;
        };
        let Some(workspace_path) = identity.workspace_path() else {
            return;
        };
        let absolute = self.root.join(workspace_path);
        let highlights = crate::preview::highlight_preview_lines(&absolute, &tab.content.lines);

        let tab = self.tab_mut();
        tab.content.highlights = highlights.unwrap_or_default();
        if let Some(edit) = tab.content.edit.as_mut() {
            edit.highlight_due = None;
        }
    }

    /// 检查是否有任何 tab 的编辑会话有未保存修改。
    fn has_dirty_edit(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.content.edit.as_ref().is_some_and(|e| e.dirty))
    }

    /// 编辑模式 footer 提示。
    pub(crate) fn edit_footer_hint(&self) -> Option<&'static str> {
        let tab = self.tab();
        tab.content.edit.as_ref()?;
        if self.edit_escape_pending {
            Some("Unsaved changes · Esc again to discard · ^S save · any key to continue")
        } else if tab.content.edit.as_ref().is_some_and(|e| e.dirty) {
            Some("EDIT (unsaved) · Esc exit · ^S save · ^Z undo · ^Y redo · click/drag select")
        } else {
            Some("EDIT · Esc exit · ^S save · ^Z undo · ^Y redo · click/drag select")
        }
    }

    fn rebuild_preview_find(&mut self) {
        let Some(find) = self.preview_find.as_ref() else {
            return;
        };
        let query = find.query.clone();
        let case_sensitive = find.case_sensitive;
        let matches = if query.is_empty() {
            Vec::new()
        } else {
            let pattern = RegexBuilder::new(&regex::escape(&query))
                .case_insensitive(!case_sensitive)
                .build()
                .expect("an escaped literal is always a valid regex");
            self.tab_mut()
                .content
                .lines
                .iter()
                .enumerate()
                .flat_map(|(line, content)| {
                    pattern
                        .find_iter(content)
                        .map(move |found| PreviewFindMatch {
                            line,
                            range: found.range(),
                        })
                })
                .take(10_000)
                .collect()
        };
        if let Some(find) = &mut self.preview_find {
            find.matches = matches;
            find.selected = 0;
        }
        self.scroll_to_preview_find_match();
    }

    fn move_preview_find(&mut self, delta: isize) {
        let Some(find) = &mut self.preview_find else {
            return;
        };
        let count = find.matches.len();
        if count == 0 {
            return;
        }
        find.selected = if delta >= 0 {
            (find.selected + delta as usize) % count
        } else {
            (find.selected + count - delta.unsigned_abs() % count) % count
        };
        self.scroll_to_preview_find_match();
        // 编辑模式下把 caret 移到匹配位置并选中匹配文本
        let found_match = self
            .preview_find
            .as_ref()
            .and_then(|find| find.matches.get(find.selected))
            .map(|found| (found.line, found.range.start, found.range.end));
        if let Some((line, start_byte, end_byte)) = found_match {
            let tab = self.tab_mut();
            if let Some(edit) = tab.content.edit.as_mut() {
                let start = ContentPoint {
                    line,
                    byte: start_byte,
                };
                let end = ContentPoint {
                    line,
                    byte: end_byte,
                };
                edit.caret = end;
                edit.selection = Some(ContentSelection {
                    anchor_before: start,
                    anchor_after: end,
                    head: end,
                    dragging: false,
                    dragged: false,
                    send_armed: false,
                    ctrl_was_down: false,
                });
                edit.preferred_column =
                    crate::text_layout::expand_tabs(&tab.content.lines[line][..end_byte], 0, 0).1;
            }
            self.ensure_cursor_visible();
            self.ensure_caret_visible_horizontal();
        }
    }

    fn scroll_to_preview_find_match(&mut self) {
        let Some((line, byte)) = self
            .preview_find
            .as_ref()
            .and_then(|find| find.matches.get(find.selected))
            .map(|found| (found.line, found.range.start))
        else {
            return;
        };
        self.reveal_folded_line(line);
        self.scroll_to_logical_line(line, byte);
    }

    fn move_preview_find_cursor(&mut self, forward: bool) {
        let Some(find) = &mut self.preview_find else {
            return;
        };
        find.cursor = if forward {
            find.query[find.cursor..]
                .grapheme_indices(true)
                .nth(1)
                .map_or(find.query.len(), |(offset, _)| find.cursor + offset)
        } else {
            find.query[..find.cursor]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(offset, _)| offset)
        };
    }

    fn delete_preview_find_character(&mut self, forward: bool) {
        let Some(find) = &mut self.preview_find else {
            return;
        };
        let boundary = if forward {
            find.query[find.cursor..]
                .grapheme_indices(true)
                .nth(1)
                .map_or(find.query.len(), |(offset, _)| find.cursor + offset)
        } else {
            find.query[..find.cursor]
                .grapheme_indices(true)
                .next_back()
                .map_or(find.cursor, |(offset, _)| offset)
        };
        if forward {
            find.query.drain(find.cursor..boundary);
        } else {
            find.query.drain(boundary..find.cursor);
            find.cursor = boundary;
        }
        self.rebuild_preview_find();
    }

    fn delete_preview_find_word(&mut self) {
        let Some(find) = &mut self.preview_find else {
            return;
        };
        let before = &find.query[..find.cursor];
        let trimmed = before.trim_end_matches(char::is_whitespace);
        let start = trimmed
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_whitespace())
            .map_or(0, |(index, character)| index + character.len_utf8());
        find.query.drain(start..find.cursor);
        find.cursor = start;
        self.rebuild_preview_find();
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => self.close_search(true),
            (KeyCode::Char('f' | 'F'), modifiers)
                if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT =>
            {
                self.set_search_mode(SearchMode::Text);
            }
            (KeyCode::Char('t' | 'T'), KeyModifiers::CONTROL) => {
                self.set_search_mode(SearchMode::Text);
            }
            (KeyCode::Char('p' | 'P'), KeyModifiers::CONTROL) => {
                self.set_search_mode(SearchMode::Files);
            }
            (KeyCode::Char('f' | 'F'), KeyModifiers::CONTROL) => {
                self.close_search(true);
                self.open_preview_find();
            }
            (KeyCode::F(2), _) => self.toggle_search_option(|options| {
                options.case_sensitive = !options.case_sensitive;
            }),
            (KeyCode::F(3), _) => self.toggle_search_option(|options| {
                options.whole_word = !options.whole_word;
            }),
            (KeyCode::F(4), _) => self.toggle_search_option(|options| {
                options.regex = !options.regex;
            }),
            (KeyCode::F(5), _) => self.toggle_search_option(|options| {
                options.include_ignored = !options.include_ignored;
            }),
            (KeyCode::Enter, _) => self.accept_search_selection(),
            (KeyCode::Down, _) => self.move_search_selection(1),
            (KeyCode::Up, _) => self.move_search_selection(-1),
            (KeyCode::PageDown, _) => self.move_search_selection(10),
            (KeyCode::PageUp, _) => self.move_search_selection(-10),
            (KeyCode::Left, KeyModifiers::NONE) => self.move_search_cursor(false),
            (KeyCode::Right, KeyModifiers::NONE) => self.move_search_cursor(true),
            (KeyCode::Home, _) => {
                if let Some(search) = &mut self.search {
                    search.cursor = 0;
                }
            }
            (KeyCode::End, _) => {
                if let Some(search) = &mut self.search {
                    search.cursor = search.query.len();
                }
            }
            (KeyCode::Backspace, _) => self.delete_search_character(false),
            (KeyCode::Delete, _) => self.delete_search_character(true),
            (KeyCode::Char('u' | 'U'), KeyModifiers::CONTROL) => {
                self.clear_search();
            }
            (KeyCode::Char('w' | 'W'), KeyModifiers::CONTROL) => {
                self.delete_search_word();
            }
            (KeyCode::Char(character), modifiers)
                if !modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
            {
                if let Some(search) = &mut self.search {
                    search.query.insert(search.cursor, character);
                    search.cursor += character.len_utf8();
                    search.selection_hint = None;
                }
                self.rebuild_search_results();
            }
            _ => {}
        }
    }

    fn set_search_mode(&mut self, mode: SearchMode) {
        let Some(search) = self.search.take() else {
            self.open_search(mode);
            return;
        };
        if search.mode == mode {
            self.search = Some(search);
            return;
        }
        let restore = search.restore.clone();
        self.store_search_session(&search);
        self.search_generation = self.search_generation.saturating_add(1);
        self.search_runtime.cancel(self.search_generation);
        self.search_preview_target = None;
        self.last_search_click = None;
        self.activate_search(mode, restore);
    }

    fn clear_search(&mut self) {
        if let Some(search) = &mut self.search {
            search.query.clear();
            search.cursor = 0;
            search.results.clear();
            search.searching = false;
            search.indexing = false;
            search.truncated = false;
            search.scanned_files = 0;
            search.error = None;
            search.due = None;
            search.selection_hint = None;
        }
        self.search_generation = self.search_generation.saturating_add(1);
        self.search_runtime.cancel(self.search_generation);
        self.search_list_state = ListState::default();
        self.search_preview_target = None;
        self.rebuild_search_results();
    }

    fn toggle_search_option(&mut self, update: impl FnOnce(&mut SearchOptions)) {
        let Some(search) = &mut self.search else {
            return;
        };
        if search.mode != SearchMode::Text {
            return;
        }
        update(&mut search.options);
        search.selection_hint = None;
        self.rebuild_search_results();
    }

    fn rebuild_search_results(&mut self) {
        let Some(mode) = self.search.as_ref().map(|search| search.mode) else {
            return;
        };
        match mode {
            SearchMode::Files => self.rebuild_file_search_results(),
            SearchMode::Text => self.schedule_text_search(),
        }
    }

    fn rebuild_file_search_results(&mut self) {
        let Some(search) = &self.search else {
            return;
        };
        let query = search.query.clone();
        let case_sensitive = search.options.case_sensitive;
        let mut scored: Vec<(usize, SearchResult)> = if query.is_empty() {
            self.recent_files
                .iter()
                .filter_map(|path| {
                    self.all_entries
                        .iter()
                        .find(|entry| &entry.relative == path && !entry.is_dir)
                        .map(|entry| {
                            (
                                0,
                                SearchResult {
                                    path: entry.relative.clone(),
                                    is_dir: false,
                                    line_number: None,
                                    line: None,
                                    match_range: None,
                                    source_match_range: None,
                                },
                            )
                        })
                })
                .collect()
        } else {
            self.all_entries
                .iter()
                .filter_map(|entry| {
                    file_search_score(&entry.relative, &query, case_sensitive).map(|score| {
                        (
                            score,
                            SearchResult {
                                path: entry.relative.clone(),
                                is_dir: entry.is_dir,
                                line_number: None,
                                line: None,
                                match_range: None,
                                source_match_range: None,
                            },
                        )
                    })
                })
                .collect()
        };
        scored.sort_by(|(left_score, left), (right_score, right)| {
            left_score
                .cmp(right_score)
                .then_with(|| left.is_dir.cmp(&right.is_dir))
                .then_with(|| left.path.cmp(&right.path))
        });
        let truncated = scored.len() > crate::search::MAX_SEARCH_RESULTS;
        let results: Vec<_> = scored
            .into_iter()
            .take(crate::search::MAX_SEARCH_RESULTS)
            .map(|(_, result)| result)
            .collect();
        if let Some(search) = &mut self.search {
            search.results = results;
            search.searching = false;
            search.indexing = false;
            search.truncated = truncated;
            search.scanned_files = 0;
            search.error = None;
            search.due = None;
        }
        let hint = self
            .search
            .as_mut()
            .and_then(|search| search.selection_hint.take());
        self.restore_search_selection(hint);
    }

    fn schedule_text_search(&mut self) {
        self.search_generation = self.search_generation.saturating_add(1);
        let generation = self.search_generation;
        self.search_runtime.cancel(generation);
        let has_query = {
            let Some(search) = &mut self.search else {
                return;
            };
            search.results.clear();
            search.generation = generation;
            search.scanned_files = 0;
            search.truncated = false;
            search.error = None;
            let has_query = !search.query.is_empty();
            if !has_query {
                search.selection_hint = None;
            }
            search.searching = has_query;
            search.indexing = false;
            search.due = has_query.then(|| {
                Instant::now()
                    .checked_add(Duration::from_millis(150))
                    .unwrap()
            });
            has_query
        };
        self.search_list_state = ListState::default();
        self.search_preview_target = None;
        if has_query {
            self.set_info(vec!["Searching workspace content…".to_owned()]);
        }
    }

    fn dispatch_search_if_due(&mut self) {
        let request = self.search.as_mut().and_then(|search| {
            let due = search.due?;
            if Instant::now() < due {
                return None;
            }
            search.due = None;
            Some(SearchRequest {
                generation: search.generation,
                query: search.query.clone(),
                options: search.options,
            })
        });
        if let Some(request) = request {
            self.search_runtime.search(request);
        }
    }

    fn apply_search_events(&mut self) {
        for event in self.search_runtime.take_events() {
            match event {
                SearchEvent::Indexing { generation } => {
                    let Some(search) = &mut self.search else {
                        continue;
                    };
                    if search.mode != SearchMode::Text || search.generation != generation {
                        continue;
                    }
                    search.indexing = true;
                }
                SearchEvent::Batch {
                    generation,
                    matches,
                    scanned_files,
                } => {
                    let Some(search) = &mut self.search else {
                        continue;
                    };
                    if search.mode != SearchMode::Text || search.generation != generation {
                        continue;
                    }
                    search.scanned_files = scanned_files;
                    search.indexing = false;
                    search
                        .results
                        .extend(matches.into_iter().map(search_result));
                    self.apply_streaming_search_selection();
                }
                SearchEvent::Finished {
                    generation,
                    scanned_files,
                    truncated,
                    error,
                } => {
                    let Some(search) = &mut self.search else {
                        continue;
                    };
                    if search.mode != SearchMode::Text || search.generation != generation {
                        continue;
                    }
                    search.searching = false;
                    search.indexing = false;
                    search.scanned_files = scanned_files;
                    search.truncated = truncated;
                    search.error = error;
                    let hint = search.selection_hint.take();
                    if hint.is_some() {
                        self.restore_search_selection(hint);
                    }
                }
            }
        }
    }

    fn current_search_selection_hint(&self) -> Option<SearchSelectionHint> {
        let index = self.search_list_state.selected()?;
        let result = self.search.as_ref()?.results.get(index)?;
        Some(SearchSelectionHint {
            identity: SearchResultIdentity::from(result),
            index,
            offset: self.search_list_state.offset(),
        })
    }

    fn restore_search_selection(&mut self, hint: Option<SearchSelectionHint>) {
        let count = self
            .search
            .as_ref()
            .map_or(0, |search| search.results.len());
        self.search_list_state = ListState::default();
        if count == 0 {
            return;
        }
        let (selected, offset) = hint.map_or((0, 0), |hint| {
            let selected = self
                .search
                .as_ref()
                .and_then(|search| {
                    search
                        .results
                        .iter()
                        .position(|result| SearchResultIdentity::from(result) == hint.identity)
                })
                .unwrap_or_else(|| hint.index.min(count - 1));
            (selected, hint.offset.min(selected))
        });
        self.search_list_state = ListState::default()
            .with_selected(Some(selected))
            .with_offset(offset);
        self.preview_search_selection();
    }

    fn apply_streaming_search_selection(&mut self) {
        let Some(search) = self.search.as_ref() else {
            return;
        };
        if search.results.is_empty() || self.search_list_state.selected().is_some() {
            return;
        }
        if let Some(hint) = search.selection_hint.as_ref() {
            let selected = search
                .results
                .iter()
                .position(|result| SearchResultIdentity::from(result) == hint.identity);
            if let Some(selected) = selected {
                let offset = hint.offset.min(selected);
                self.search_list_state = ListState::default()
                    .with_selected(Some(selected))
                    .with_offset(offset);
                if let Some(search) = &mut self.search {
                    search.selection_hint = None;
                }
                self.preview_search_selection();
            }
        } else {
            self.search_list_state.select(Some(0));
            self.preview_search_selection();
        }
    }

    /// Presentation for a search result preview/open. Source is the default
    /// for every Markdown document; content (text) hits additionally carry
    /// source line/byte coordinates so the match highlight lands correctly.
    fn presentation_for_search_result(&self, result: &SearchResult) -> MarkdownPresentation {
        let has_source_coordinates =
            result.line_number.is_some() && result.source_match_range.is_some();
        if has_source_coordinates && is_markdown_relative(&result.path) {
            MarkdownPresentation::Source
        } else {
            self.presentation_for_new_request(&ContentTarget::Workspace(result.path.clone()))
        }
    }

    fn move_search_selection(&mut self, delta: isize) {
        let count = self
            .search
            .as_ref()
            .map_or(0, |search| search.results.len());
        if count == 0 {
            return;
        }
        let current = self.search_list_state.selected().unwrap_or(0);
        let next = current.saturating_add_signed(delta).min(count - 1);
        self.search_list_state.select(Some(next));
        if let Some(search) = &mut self.search {
            search.selection_hint = None;
        }
        self.preview_search_selection();
    }

    fn preview_search_selection(&mut self) {
        let Some(result) = self.selected_search_result().cloned() else {
            return;
        };
        if result.is_dir {
            self.set_info(vec![format!("{} is a directory.", result.path.display())]);
            return;
        }
        self.remember_recent_file(&result.path);
        // Content hits carry source coordinates and force source view;
        // file-name results follow the normal open policy.
        let presentation = self.presentation_for_search_result(&result);
        let generation = self.dispatch_content_request(
            ContentKind::Preview,
            display_workspace_path(&result.path),
            ContentTarget::Workspace(result.path.clone()),
            None,
            presentation,
        );
        self.search_preview_target =
            result
                .line_number
                .zip(result.source_match_range)
                .map(|(line_number, byte_range)| SearchPreviewTarget {
                    generation,
                    line_number,
                    byte_range,
                });
    }

    fn accept_search_selection(&mut self) {
        let Some(result) = self.selected_search_result().cloned() else {
            return;
        };
        let Some(search) = self.search.take() else {
            return;
        };
        self.store_search_session(&search);
        self.search_generation = self.search_generation.saturating_add(1);
        self.search_runtime.cancel(self.search_generation);
        self.last_search_click = None;
        self.search_preview_target = None;
        let changed_identity = (!result.is_dir && self.tree_scope == TreeScope::GitChanges)
            .then(|| self.git_change_identity_for_workspace_path(&result.path))
            .flatten();
        if let Some(identity) = changed_identity {
            self.apply_tree_scope(TreeScope::GitChanges);
            self.expand_git_ancestors(&identity);
            self.rebuild_visible_rows();
            self.restore_git_selection(Some(identity));
        } else {
            self.apply_tree_scope(TreeScope::AllFiles);
            self.reveal_all_files_selection(result.path.clone());
        }
        if result.is_dir {
            self.focused_pane = if self.tree_hidden {
                FocusPane::Content
            } else {
                FocusPane::Tree
            };
            self.load_selected_info();
        } else {
            self.focused_pane = FocusPane::Content;
            self.remember_recent_file(&result.path);
            // Source coordinates from a content hit require the source view
            // for Markdown; file-name results use the normal open policy (see
            // presentation_for_search_result).
            let presentation = self.presentation_for_search_result(&result);
            let generation = self.dispatch_content_request(
                ContentKind::Preview,
                display_workspace_path(&result.path),
                ContentTarget::Workspace(result.path.clone()),
                None,
                presentation,
            );
            self.search_preview_target = result.line_number.zip(result.source_match_range).map(
                |(line_number, byte_range)| SearchPreviewTarget {
                    generation,
                    line_number,
                    byte_range,
                },
            );
        }
    }

    fn close_search(&mut self, restore_content: bool) {
        let Some(search) = self.search.take() else {
            return;
        };
        let restore = search.restore.clone();
        self.store_search_session(&search);
        self.search_generation = self.search_generation.saturating_add(1);
        self.search_runtime.cancel(self.search_generation);
        self.search_preview_target = None;
        self.last_search_click = None;
        if restore_content {
            self.invalidate_all_content_requests();
            self.runtime.cancel_pending_content();
            let restored_tree_state = restore.tree_state;
            self.focused_pane = restore.focused_pane;
            self.tree_scope = restore.tree_scope;
            self.tab_mut().files_mut().selection = restore.all_files_selection;
            self.git_changes_selection = restore.git_changes_selection;
            self.pending_all_scope_path = restore.pending_all_scope_path;
            self.pending_all_scope_navigation = restore.pending_all_scope_navigation;
            self.pending_git_scope_path = restore.pending_git_scope_path;
            self.pending_git_scope_fallback = restore.pending_git_scope_fallback;
            self.rebuild_visible_rows();
            self.tab_mut().tree_state = restored_tree_state;
            self.normalize_tree_state();
            self.tab_mut().content.lines = restore.content_lines;
            self.tab_mut().content.highlights = restore.content_highlights;
            self.tab_mut().content.horizontal_scroll = restore.content_horizontal_scroll;
            self.tab_mut().content.selection = restore.content_selection;
            self.clipboard_status = restore.clipboard_status;
            self.tab_mut().content.mode = restore.content_mode;
            self.tab_mut().content.provider = restore.content_provider;
            self.tab_mut().content.preview_kind = restore.content_preview_kind;
            self.tab_mut().content.source_target = restore.content_source_target;
            self.tab_mut().content.show_line_numbers = restore.content_show_line_numbers;
            self.tab_mut().content.diff_lines = restore.content_diff_lines;
            self.tab_mut().content.identity = restore.content_identity;
            // Restore the presentation preference and its independent anchor so
            // the restored rendered/source content agrees with the footer hint
            // and the first `m` press.
            self.tab_mut().content.markdown_presentation = restore.content_markdown_presentation;
            self.tab_mut().content.markdown_presentation_identity =
                restore.content_markdown_presentation_identity;
            self.tab_mut().content.fold_source = restore.content_fold_source;
            self.tab_mut().content.fold_regions = restore.content_fold_regions;
            self.tab_mut().content.structure = restore.content_structure;
            self.tab_mut().content.collapsed_folds = restore.content_collapsed_folds;
            self.tab_mut().content.cursor_line = restore.content_cursor_line;
            self.tab_mut().content.successful = restore.content_successful;
            self.last_error = restore.last_error;
            self.tab_mut().content.navigation_source = restore.navigation_source;
            self.tab_mut().content.navigation_document_version =
                restore.navigation_document_version;
            self.tab_mut().content.navigation_caret = restore.navigation_caret;
            self.tab_mut().content.navigation_target_highlight =
                restore.navigation_target_highlight;
            self.navigation_status = restore.navigation_status;
            self.navigation_back = restore.navigation_back;
            self.navigation_forward = restore.navigation_forward;
            self.restore_content_viewport(restore.content_viewport);
            if restore.content_was_loading {
                self.load_scope_default_content();
            }
        }
    }

    fn move_search_cursor(&mut self, forward: bool) {
        let Some(search) = &mut self.search else {
            return;
        };
        search.cursor = if forward {
            search.query[search.cursor..]
                .grapheme_indices(true)
                .nth(1)
                .map_or(search.query.len(), |(offset, _)| search.cursor + offset)
        } else {
            search.query[..search.cursor]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(offset, _)| offset)
        };
    }

    fn delete_search_character(&mut self, forward: bool) {
        let Some(search) = &mut self.search else {
            return;
        };
        let boundary = if forward {
            search.query[search.cursor..]
                .grapheme_indices(true)
                .nth(1)
                .map_or(search.query.len(), |(offset, _)| search.cursor + offset)
        } else {
            search.query[..search.cursor]
                .grapheme_indices(true)
                .next_back()
                .map_or(search.cursor, |(offset, _)| offset)
        };
        if forward {
            search.query.drain(search.cursor..boundary);
        } else {
            search.query.drain(boundary..search.cursor);
            search.cursor = boundary;
        }
        search.selection_hint = None;
        self.rebuild_search_results();
    }

    fn delete_search_word(&mut self) {
        let Some(search) = &mut self.search else {
            return;
        };
        let before = &search.query[..search.cursor];
        let trimmed = before.trim_end_matches(char::is_whitespace);
        let start = trimmed
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_whitespace())
            .map_or(0, |(index, character)| index + character.len_utf8());
        search.query.drain(start..search.cursor);
        search.cursor = start;
        search.selection_hint = None;
        self.rebuild_search_results();
    }

    fn remember_recent_file(&mut self, path: &Path) {
        self.recent_files.retain(|candidate| candidate != path);
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(20);
    }

    /// Apply a mouse event using hit boxes captured during the latest draw.
    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        self.quit_confirmation = None;
        self.tab_mut().content.navigation_hover_highlight = None;

        // 编辑模式鼠标分支：优先于 Moved/Alt+hover 导航
        if self.tab().content.edit.is_some() {
            // 滚轮保持滚动
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.handle_mouse_scroll(mouse, -3);
                    return;
                }
                MouseEventKind::ScrollDown => {
                    self.handle_mouse_scroll(mouse, 3);
                    return;
                }
                _ => {}
            }
            // 其他鼠标事件走编辑处理
            self.handle_edit_mouse(mouse);
            return;
        }

        if mouse.kind == MouseEventKind::Moved {
            if mouse.modifiers == KeyModifiers::ALT
                && self.navigation_picker.is_none()
                && self.search.is_none()
                && self.preview_find.is_none()
                && self.tab_mut().content.mode == ContentMode::Preview
                && let Some((_, token)) = self.navigation_token_at_mouse(mouse)
            {
                self.tab_mut().content.navigation_hover_highlight = Some(token);
            }
            // Track the pointer over the tree for row hover highlight.
            self.tree_hover_pos = if self.navigation_picker.is_none()
                && self.search.is_none()
                && self.new_tab_menu.is_none()
                && !self.tree_hidden
                && contains(self.ui_regions.tree_inner, mouse.column, mouse.row)
            {
                Some((mouse.column, mouse.row))
            } else {
                None
            };
            return;
        }
        if self.send_to_agent.is_open() {
            if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                let hit = self
                    .ui_regions
                    .send_agent_rows
                    .iter()
                    .position(|rect| contains(*rect, mouse.column, mouse.row))
                    .map(|position| self.ui_regions.send_agent_row_offset + position);
                if let Some(index) = hit {
                    if self.send_to_agent.select_index(index) {
                        self.accept_send_to_agent_selection();
                    }
                } else if !contains(self.ui_regions.send_agent_popup, mouse.column, mouse.row) {
                    self.close_send_to_agent_picker();
                }
            }
            return;
        }
        if self.navigation_picker.is_some() {
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    self.handle_navigation_picker_mouse_down(mouse);
                }
                MouseEventKind::ScrollUp => self.move_navigation_picker(-3),
                MouseEventKind::ScrollDown => self.move_navigation_picker(3),
                _ => {}
            }
            return;
        }
        if self.search.is_some() {
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    self.clipboard_status = None;
                    self.handle_search_mouse_down(mouse);
                }
                MouseEventKind::ScrollUp => self.handle_mouse_scroll(mouse, -3),
                MouseEventKind::ScrollDown => self.handle_mouse_scroll(mouse, 3),
                _ => {}
            }
            return;
        }
        if self.new_tab_menu.is_some() {
            if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                if contains(self.ui_regions.new_tab_menu, mouse.column, mouse.row) {
                    let row = usize::from(mouse.row - self.ui_regions.new_tab_menu.y - 1);
                    let items = NewTabMenuState::items();
                    if row < items.len() {
                        let kind = items[row];
                        self.new_tab_menu = None;
                        self.open_tab(kind);
                    }
                } else {
                    self.new_tab_menu = None;
                }
            }
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Right) => {
                self.clipboard_status = None;
                // Right-click on a tree row selects it and opens the context menu.
                if contains(self.ui_regions.tree_inner, mouse.column, mouse.row) {
                    let visible_row = usize::from(mouse.row - self.ui_regions.tree_inner.y);
                    let index = self
                        .tab_mut()
                        .tree_state
                        .offset()
                        .saturating_add(visible_row);
                    if index < self.tree_row_count() {
                        self.select(index);
                        self.tree_context_menu = Some(TreeContextMenu {
                            row: index,
                            selected: 0,
                        });
                    }
                    return;
                }
                // Right-click elsewhere closes the menu.
                self.tree_context_menu = None;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.clipboard_status = None;
                self.tree_resize_dragging = false;
                // If the context menu is open, left-click either activates an
                // item or dismisses the menu.
                if self.tree_context_menu.is_some() {
                    if let Some(action_index) = self.tree_context_menu_hit(mouse.column, mouse.row)
                    {
                        self.execute_tree_context_action(action_index);
                    }
                    self.tree_context_menu = None;
                    return;
                }
                if contains(self.ui_regions.new_tab_button, mouse.column, mouse.row) {
                    self.new_tab_menu = Some(NewTabMenuState::new());
                    return;
                }
                if self.handle_tab_bar_mouse_down(mouse) {
                    return;
                }
                if self.handle_preview_find_mouse_down(mouse) {
                    return;
                }
                if self.handle_search_mouse_down(mouse) {
                    return;
                }
                // Tree panel hide/show buttons (checked before external-open
                // because they overlap when the tree is hidden).
                if !self.tree_hidden
                    && contains(self.ui_regions.tree_hide_button, mouse.column, mouse.row)
                {
                    self.clear_content_selection();
                    self.toggle_tree_visibility();
                    return;
                }
                if self.tree_hidden
                    && contains(self.ui_regions.tree_show_button, mouse.column, mouse.row)
                {
                    self.clear_content_selection();
                    self.toggle_tree_visibility();
                    return;
                }
                // Tree header ellipsis: when the re-rooted path is too deep,
                // the `…` that replaces the squeezed-out parent segments acts
                // as the "up one level" button (same as Backspace).
                if !self.tree_hidden
                    && self.ui_regions.tree_root_up_button.width > 0
                    && contains(self.ui_regions.tree_root_up_button, mouse.column, mouse.row)
                {
                    self.clear_content_selection();
                    self.last_tree_click = None;
                    self.tab_root_up();
                    self.focused_pane = FocusPane::Tree;
                    return;
                }
                // Tree header breadcrumb: click `⌂` to reset the tab view
                // root, or an intermediate segment to jump to that level.
                if !self.tree_hidden
                    && let Some((path, _)) = self
                        .ui_regions
                        .tree_breadcrumbs
                        .iter()
                        .find(|(_, rect)| contains(*rect, mouse.column, mouse.row))
                        .cloned()
                {
                    self.clear_content_selection();
                    self.last_tree_click = None;
                    if path.as_os_str().is_empty() {
                        self.reset_tab_root();
                    } else {
                        self.set_tab_root(path);
                    }
                    self.focused_pane = FocusPane::Tree;
                    return;
                }
                if self.preview_find.is_none()
                    && contains(
                        self.ui_regions.external_open_button,
                        mouse.column,
                        mouse.row,
                    )
                    && self.can_open_content_externally()
                {
                    self.clear_content_selection();
                    self.focused_pane = FocusPane::Content;
                    self.last_tree_click = None;
                    self.request_external_open(ExternalOpenTrigger::ExplicitConfirm);
                    return;
                }
                if self.ui_regions.refresh_at(mouse.column, mouse.row) {
                    self.clear_content_selection();
                    self.focused_pane = if self.tree_hidden {
                        FocusPane::Content
                    } else {
                        FocusPane::Tree
                    };
                    self.last_tree_click = None;
                    self.request_refresh(self.tree_scope == TreeScope::GitChanges);
                    return;
                }
                if contains(self.ui_regions.divider, mouse.column, mouse.row) {
                    self.clear_content_selection();
                    self.tree_resize_dragging = true;
                    return;
                }
                // Content scrollbar: click thumb to drag, click above/below
                // thumb to page up/down.
                if contains(
                    self.ui_regions.content_scrollbar_track,
                    mouse.column,
                    mouse.row,
                ) {
                    self.clear_content_selection();
                    let track = self.ui_regions.content_scrollbar_track;
                    let thumb_start = self.ui_regions.content_scrollbar_thumb_start;
                    let thumb_size = self.ui_regions.content_scrollbar_thumb_size;
                    let click_row = usize::from(mouse.row - track.y);
                    if click_row >= thumb_start && click_row < thumb_start + thumb_size {
                        // Clicked on thumb: start dragging.
                        self.content_scrollbar_dragging = true;
                    } else if click_row < thumb_start {
                        // Clicked above thumb: page up.
                        self.content_page_up();
                    } else {
                        // Clicked below thumb: page down.
                        self.content_page_down();
                    }
                    return;
                }
                if contains(self.ui_regions.tree_inner, mouse.column, mouse.row) {
                    self.clear_content_selection();
                    self.focused_pane = FocusPane::Tree;
                    let visible_row = usize::from(mouse.row - self.ui_regions.tree_inner.y);
                    let index = self
                        .tab_mut()
                        .tree_state
                        .offset()
                        .saturating_add(visible_row);
                    if index < self.tree_row_count() {
                        let identity = self.tree_click_identity(index);
                        let container = self.tree_row_is_container(index);
                        let double_click = identity.as_ref().is_some_and(|identity| {
                            self.last_tree_click.as_ref().is_some_and(|(previous, at)| {
                                previous == identity
                                    && Instant::now().saturating_duration_since(*at)
                                        <= TREE_DOUBLE_CLICK_WINDOW
                            })
                        });
                        self.select(index);
                        if mouse.modifiers == KeyModifiers::ALT && container {
                            // Alt+click on a directory re-roots the active
                            // tab at it (the mouse equivalent of the context
                            // menu action, for terminals where right-click is
                            // hijacked by the terminal).
                            self.last_tree_click = None;
                            if let Some(entry) = self.selected_entry() {
                                let relative = entry.relative.clone();
                                self.set_tab_root(relative);
                            }
                        } else if container {
                            // VS Code-style: a single click on a directory row
                            // expands or collapses it.
                            self.last_tree_click = None;
                            self.toggle_selected_directory();
                        } else if !container && double_click {
                            self.last_tree_click = None;
                            self.activate_selected_tree_entry();
                        } else if let Some(identity) = identity {
                            self.last_tree_click = Some((identity, Instant::now()));
                        }
                    }
                } else if let Some((path, _)) = self
                    .content_breadcrumbs
                    .iter()
                    .find(|(_, rect)| contains(*rect, mouse.column, mouse.row))
                    .cloned()
                {
                    // Breadcrumb click: select the parent directory in the
                    // tree. When the segment sits above the tab's view root,
                    // re-root to it so its contents become visible.
                    self.clear_content_selection();
                    self.last_tree_click = None;
                    let outside_view_root =
                        self.tab()
                            .files()
                            .view_root
                            .as_ref()
                            .is_some_and(|view_root| {
                                path != *view_root && !path.starts_with(view_root)
                            });
                    if outside_view_root && !path.as_os_str().is_empty() {
                        self.set_tab_root(path.clone());
                    }
                    if self.select_relative_path(&path) {
                        self.focused_pane = FocusPane::Tree;
                    }
                } else if contains(self.ui_regions.content_inner, mouse.column, mouse.row) {
                    self.last_tree_click = None;
                    self.focused_pane = FocusPane::Content;
                    if self.handle_fold_mouse_down(mouse) {
                        return;
                    }
                    if self.tab_mut().content.mode == ContentMode::Preview
                        && mouse.modifiers == KeyModifiers::ALT
                        && let Some((point, token)) = self.navigation_token_at_mouse(mouse)
                    {
                        self.clear_content_selection();
                        self.tab_mut().content.navigation_caret = NavigationCaret {
                            point,
                            preferred_display_column: 0,
                        };
                        self.tab_mut().content.navigation_hover_highlight = Some(token);
                        self.tab_mut().content.navigation_target_highlight = None;
                        self.request_semantic_navigation(NavigationOperation::Definition);
                        return;
                    }
                    self.begin_content_selection(mouse);
                } else if contains(self.ui_regions.content_body, mouse.column, mouse.row) {
                    self.clear_content_selection();
                    self.last_tree_click = None;
                    self.focused_pane = FocusPane::Content;
                } else {
                    self.last_tree_click = None;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.tree_resize_dragging {
                    self.resize_tree_panel(mouse.column);
                } else if self.content_scrollbar_dragging {
                    self.drag_content_scrollbar(mouse.row);
                } else {
                    self.drag_content_selection(mouse);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.tree_resize_dragging {
                    self.resize_tree_panel(mouse.column);
                    self.tree_resize_dragging = false;
                } else if self.content_scrollbar_dragging {
                    self.drag_content_scrollbar(mouse.row);
                    self.content_scrollbar_dragging = false;
                } else {
                    self.finish_content_selection(mouse);
                }
            }
            MouseEventKind::ScrollUp => self.handle_mouse_scroll(mouse, -3),
            MouseEventKind::ScrollDown => self.handle_mouse_scroll(mouse, 3),
            _ => {}
        }
    }

    fn handle_tab_bar_mouse_down(&mut self, mouse: MouseEvent) -> bool {
        if !contains(self.ui_regions.tab_bar, mouse.column, mouse.row) {
            return false;
        }
        // Check per-tab close buttons first.
        let close_hit = self
            .ui_regions
            .tab_close_buttons
            .iter()
            .find(|(_, rect)| contains(*rect, mouse.column, mouse.row))
            .map(|(id, _)| *id);
        if let Some(tab_id) = close_hit {
            self.close_tab(tab_id);
            return true;
        }
        let mut x = self.ui_regions.tab_bar.x;
        for tab in self.tabs() {
            // Tab renders as " title × " (space + title + space + × + space).
            let width = 1 + unicode_width::UnicodeWidthStr::width(tab.title.as_str()) as u16 + 3;
            let rect = Rect::new(x, self.ui_regions.tab_bar.y, width, 1);
            if contains(rect, mouse.column, mouse.row) && tab.id != self.active_tab {
                self.activate_tab(tab.id);
                return true;
            }
            x = x.saturating_add(width);
        }
        false
    }

    fn handle_preview_find_mouse_down(&mut self, mouse: MouseEvent) -> bool {
        if self.preview_find.is_none() {
            return false;
        }
        if contains(self.ui_regions.preview_find_close, mouse.column, mouse.row) {
            self.preview_find = None;
            return true;
        }
        if contains(
            self.ui_regions.preview_find_previous,
            mouse.column,
            mouse.row,
        ) {
            self.move_preview_find(-1);
            return true;
        }
        if contains(self.ui_regions.preview_find_next, mouse.column, mouse.row) {
            self.move_preview_find(1);
            return true;
        }
        if contains(self.ui_regions.preview_find_case, mouse.column, mouse.row) {
            if let Some(find) = &mut self.preview_find {
                find.case_sensitive = !find.case_sensitive;
            }
            self.rebuild_preview_find();
            return true;
        }
        if contains(self.ui_regions.preview_find_input, mouse.column, mouse.row) {
            if let Some(find) = &mut self.preview_find {
                let query_column = usize::from(
                    mouse
                        .column
                        .saturating_sub(self.ui_regions.preview_find_input.x),
                )
                .saturating_sub(6);
                find.cursor = byte_index_at_display_column(&find.query, query_column);
            }
            return true;
        }
        false
    }

    fn tree_click_identity(&self, index: usize) -> Option<TreeClickIdentity> {
        match self.tree_scope {
            TreeScope::AllFiles => self
                .visible_entries()
                .get(index)
                .map(|entry| TreeClickIdentity::AllFiles(entry.relative.clone())),
            TreeScope::GitChanges => self
                .visible_git_rows()
                .get(index)
                .map(|row| TreeClickIdentity::GitChanges(row.identity.clone())),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => None,
        }
    }

    fn tree_row_is_container(&self, index: usize) -> bool {
        match self.tree_scope {
            TreeScope::AllFiles => self
                .visible_entries()
                .get(index)
                .is_some_and(|entry| entry.is_dir),
            TreeScope::GitChanges => self
                .visible_git_rows()
                .get(index)
                .is_some_and(GitTreeRow::is_container),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => false,
        }
    }

    /// Whether the row at `index` is a file (not a directory/container).
    fn tree_row_is_file(&self, index: usize) -> bool {
        match self.tree_scope {
            TreeScope::AllFiles => self
                .visible_entries()
                .get(index)
                .is_some_and(|entry| !entry.is_dir),
            TreeScope::GitChanges => self
                .visible_git_rows()
                .get(index)
                .is_some_and(|row| row.is_change()),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => false,
        }
    }

    /// Resolve the currently hovered tree row index against the live scroll
    /// offset and region geometry. Returns `None` when the pointer is outside
    /// the tree, a modal overlay is active, or the tree is hidden.
    pub fn tree_hover_row(&self) -> Option<usize> {
        if self.navigation_picker.is_some()
            || self.search.is_some()
            || self.new_tab_menu.is_some()
            || self.tree_hidden
        {
            return None;
        }
        let (column, row) = self.tree_hover_pos?;
        if !contains(self.ui_regions.tree_inner, column, row) {
            return None;
        }
        let visible_row = usize::from(row - self.ui_regions.tree_inner.y);
        let index = self.tab().tree_state.offset().saturating_add(visible_row);
        (index < self.tree_row_count()).then_some(index)
    }

    /// Compute the on-screen rect for the open tree context menu, if any.
    /// The menu is anchored at the clicked tree row, right-aligned to the
    /// tree panel so it never clips off the right edge.
    pub fn tree_context_menu_rect(&self) -> Option<Rect> {
        let menu = self.tree_context_menu.as_ref()?;
        let actions = TreeContextMenu::actions_for(self, menu.row);
        if actions.is_empty() {
            return None;
        }
        let tree = self.ui_regions.tree_inner;
        let menu_width = 24u16.min(tree.width);
        let menu_height = (actions.len() as u16) + 2; // border + items
        let row_y = tree.y.saturating_add(
            u16::try_from(menu.row.saturating_sub(self.tab().tree_state.offset())).unwrap_or(0),
        );
        let menu_y = (row_y + 1).min(
            tree.y
                .saturating_add(tree.height.saturating_sub(menu_height)),
        );
        let menu_x = tree.x.saturating_add(tree.width.saturating_sub(menu_width));
        Some(Rect::new(menu_x, menu_y, menu_width, menu_height))
    }

    /// Hit-test a click against the open context menu items. Returns the
    /// action index if the click lands on a menu item.
    fn tree_context_menu_hit(&self, column: u16, row: u16) -> Option<usize> {
        let menu = self.tree_context_menu.as_ref()?;
        let rect = self.tree_context_menu_rect()?;
        // Only hit-test the inner item area, not the border. Clicking the
        // border dismisses the menu without executing an action.
        let inner = Rect::new(
            rect.x + 1,
            rect.y + 1,
            rect.width.saturating_sub(2),
            rect.height.saturating_sub(2),
        );
        if !contains(inner, column, row) {
            return None;
        }
        let index = usize::from(row - inner.y);
        let actions = TreeContextMenu::actions_for(self, menu.row);
        (index < actions.len()).then_some(index)
    }

    /// Execute the context menu action at `action_index` for the menu's row.
    fn execute_tree_context_action(&mut self, action_index: usize) {
        let Some(menu) = self.tree_context_menu.clone() else {
            return;
        };
        let actions = TreeContextMenu::actions_for(self, menu.row);
        let Some(&action) = actions.get(action_index) else {
            return;
        };
        // Select the row and focus the Tree so actions target the right
        // entry — OpenExternal reads the focused pane's target first.
        self.select(menu.row);
        self.focused_pane = FocusPane::Tree;
        match action {
            TreeContextAction::Preview => {
                self.activate_selected_tree_entry();
            }
            TreeContextAction::ToggleExpand => {
                self.activate_selected_tree_entry();
            }
            TreeContextAction::SetTabRoot => {
                if let Some(entry) = self.selected_entry() {
                    let relative = entry.relative.clone();
                    self.set_tab_root(relative);
                }
            }
            TreeContextAction::ResetTabRoot => {
                self.reset_tab_root();
            }
            TreeContextAction::CopyRelative => {
                self.queue_selected_path_copy(false);
            }
            TreeContextAction::CopyAbsolute => {
                self.queue_selected_path_copy(true);
            }
            TreeContextAction::OpenExternal => {
                self.request_external_open(ExternalOpenTrigger::ExplicitConfirm);
            }
        }
    }

    /// Handle a key event while the tree context menu is open. Returns true
    /// if the key was consumed.
    fn handle_tree_context_menu_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut menu) = self.tree_context_menu.clone() else {
            return false;
        };
        let action_count = TreeContextMenu::actions_for(self, menu.row).len();
        match key.code {
            KeyCode::Esc => {
                self.tree_context_menu = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if action_count > 0 {
                    menu.selected = (menu.selected + 1) % action_count;
                    self.tree_context_menu = Some(menu);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if action_count > 0 {
                    menu.selected = if menu.selected == 0 {
                        action_count - 1
                    } else {
                        menu.selected - 1
                    };
                    self.tree_context_menu = Some(menu);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let selected = menu.selected;
                self.execute_tree_context_action(selected);
                self.tree_context_menu = None;
            }
            _ => {}
        }
        true
    }

    fn handle_search_mouse_down(&mut self, mouse: MouseEvent) -> bool {
        if self.search.is_none() {
            if self.ui_regions.file_search_at(mouse.column, mouse.row) {
                self.open_search(SearchMode::Files);
                return true;
            }
            if self.ui_regions.text_search_at(mouse.column, mouse.row) {
                self.open_search(SearchMode::Text);
                return true;
            }
            return false;
        }
        if contains(self.ui_regions.search_close, mouse.column, mouse.row) {
            self.close_search(true);
            return true;
        }
        if contains(self.ui_regions.search_clear, mouse.column, mouse.row) {
            self.clear_search();
            return true;
        }
        if contains(self.ui_regions.search_files_mode, mouse.column, mouse.row) {
            self.set_search_mode(SearchMode::Files);
            return true;
        }
        if contains(self.ui_regions.search_text_mode, mouse.column, mouse.row) {
            self.set_search_mode(SearchMode::Text);
            return true;
        }
        for (index, region) in self.ui_regions.search_options.into_iter().enumerate() {
            if !contains(region, mouse.column, mouse.row) {
                continue;
            }
            match index {
                0 => self.toggle_search_option(|options| {
                    options.case_sensitive = !options.case_sensitive;
                }),
                1 => self.toggle_search_option(|options| {
                    options.whole_word = !options.whole_word;
                }),
                2 => self.toggle_search_option(|options| {
                    options.regex = !options.regex;
                }),
                3 => self.toggle_search_option(|options| {
                    options.include_ignored = !options.include_ignored;
                }),
                _ => unreachable!(),
            }
            return true;
        }
        if contains(self.ui_regions.search_input, mouse.column, mouse.row) {
            if let Some(search) = &mut self.search {
                let query_column =
                    usize::from(mouse.column.saturating_sub(self.ui_regions.search_input.x))
                        .saturating_sub(2);
                search.cursor = byte_index_at_display_column(&search.query, query_column);
            }
            return true;
        }
        if contains(self.ui_regions.search_results, mouse.column, mouse.row) {
            let visible_row = usize::from(mouse.row - self.ui_regions.search_results.y);
            let result_height = if self.search_mode() == Some(SearchMode::Text) {
                2
            } else {
                1
            };
            let index = self
                .search_list_state
                .offset()
                .saturating_add(visible_row / result_height);
            let count = self
                .search
                .as_ref()
                .map_or(0, |search| search.results.len());
            if index < count {
                let double_click = self.last_search_click.is_some_and(|(previous, instant)| {
                    previous == index && instant.elapsed() <= Duration::from_millis(400)
                });
                self.search_list_state.select(Some(index));
                if let Some(search) = &mut self.search {
                    search.selection_hint = None;
                }
                self.preview_search_selection();
                self.last_search_click = Some((index, Instant::now()));
                if double_click {
                    self.accept_search_selection();
                }
            }
            return true;
        }
        true
    }

    fn resize_tree_panel(&mut self, column: u16) {
        let total_width = self
            .ui_regions
            .tree_body
            .width
            .saturating_add(self.ui_regions.divider.width)
            .saturating_add(self.ui_regions.content_body.width);
        // The divider sits on the tree's inner edge: for a left-docked tree
        // the width grows with `column - tree_left`, for a right-docked tree
        // it grows with `tree_right - column`.
        let requested = if self.tree_side == crate::config::TreeSide::Right {
            self.ui_regions
                .tree_body
                .right()
                .saturating_sub(column.saturating_add(1))
        } else {
            column.saturating_sub(self.ui_regions.tree_body.x)
        };
        self.tab_mut().panel_width = Some(ui::tree_panel_width(total_width, Some(requested)));
    }

    fn begin_content_selection(&mut self, mouse: MouseEvent) {
        if !contains(self.content_text_rows(), mouse.column, mouse.row) {
            self.clear_content_selection();
            return;
        }
        let Some((before, after)) = self.content_point_bounds(mouse) else {
            self.clear_content_selection();
            return;
        };
        self.pending_clipboard_text = None;
        self.tab_mut().content.navigation_caret = NavigationCaret {
            point: SourcePosition {
                line: before.line,
                byte: before.byte,
            },
            preferred_display_column: 0,
        };
        self.tab_mut().content.navigation_target_highlight = None;
        self.tab_mut().content.selection = Some(ContentSelection {
            anchor_before: before,
            anchor_after: after,
            head: before,
            dragging: true,
            dragged: false,
            send_armed: false,
            // Ctrl already held at mouse-down must not arm on the first move.
            ctrl_was_down: mouse.modifiers.contains(KeyModifiers::CONTROL),
        });
    }

    fn handle_fold_mouse_down(&mut self, mouse: MouseEvent) -> bool {
        if self.tab_mut().content.mode != ContentMode::Preview
            || !self.tab_mut().content.show_line_numbers
        {
            return false;
        }
        let rows_area = self.content_text_rows();
        if !contains(rows_area, mouse.column, mouse.row) {
            return false;
        }
        let marker_column = rows_area
            .x
            .saturating_add(self.content_line_number_width() as u16)
            .saturating_add(1);
        if mouse.column != marker_column {
            return false;
        }
        let visible = usize::from(mouse.row.saturating_sub(rows_area.y));
        let rows = self.content_visual_rows(rows_area.width);
        let effective_scroll = self.effective_content_scroll(rows.len());
        let Some(row) = rows.get(effective_scroll.saturating_add(visible)) else {
            return false;
        };
        if row.fold_marker == FoldVisualMarker::None {
            return false;
        }
        self.tab_mut().content.cursor_line = row.line_index;
        self.toggle_cursor_fold();
        let new_rows = self.content_visual_rows(rows_area.width);
        if let Some(index) = new_rows.iter().position(|row| {
            row.line_index == self.tab_mut().content.cursor_line
                && row.fold_marker != FoldVisualMarker::None
        }) {
            self.tab_mut().content.scroll = index.saturating_sub(visible);
            self.tab_mut().content.scroll = self.effective_content_scroll(new_rows.len());
        }
        true
    }

    fn drag_content_selection(&mut self, mouse: MouseEvent) {
        let Some(selection) = self
            .tab_mut()
            .content
            .selection
            .filter(|selection| selection.dragging)
        else {
            return;
        };
        let Some((before, after)) = self.content_point_bounds(mouse) else {
            return;
        };
        let head = if before >= selection.anchor_before {
            after
        } else {
            before
        };
        let ctrl_down = mouse.modifiers.contains(KeyModifiers::CONTROL);
        // Toggle arming on the Ctrl rising edge of a drag motion. The state
        // is sticky and is consumed by the plain mouse-up, so terminals that
        // swallow Ctrl-modified release events still work.
        let send_armed = if ctrl_down && !selection.ctrl_was_down {
            !selection.send_armed
        } else {
            selection.send_armed
        };
        self.tab_mut().content.selection = Some(ContentSelection {
            head,
            dragged: true,
            send_armed,
            ctrl_was_down: ctrl_down,
            ..selection
        });
    }

    fn finish_content_selection(&mut self, mouse: MouseEvent) {
        let Some(selection) = self
            .tab_mut()
            .content
            .selection
            .filter(|selection| selection.dragging)
        else {
            return;
        };
        if selection.dragged {
            self.drag_content_selection(mouse);
        }
        if let Some(selection) = &mut self.tab_mut().content.selection {
            selection.dragging = false;
        }
        if selection.dragged {
            // Re-read after the final drag update: the rising-edge toggle
            // runs inside `drag_content_selection`.
            let armed = self
                .tab()
                .content
                .selection
                .is_some_and(|selection| selection.send_armed);
            if let Some(selection) = self.tab_mut().content.selection.as_mut() {
                selection.send_armed = false;
                selection.ctrl_was_down = false;
            }
            if armed && self.send_to_agent_available() && self.selected_content_text().is_some() {
                // Sticky-armed release: skip the copy-on-release default and
                // open the agent picker instead.
                self.open_send_to_agent_picker();
            } else {
                // Terminal workspace managers may reserve Ctrl+C while still
                // forwarding mouse input to the pane. Copying on release
                // matches native terminal selection and keeps Ctrl+C as an
                // explicit repeat-copy shortcut.
                self.queue_selected_preview_copy();
            }
        }
    }

    fn content_point_bounds(&self, mouse: MouseEvent) -> Option<(ContentPoint, ContentPoint)> {
        if self.tab().content.lines.is_empty() {
            return None;
        }

        let rows = self.content_text_rows();
        let visible_row = if mouse.row < rows.y {
            0
        } else {
            usize::from(mouse.row - rows.y).min(usize::from(rows.height.saturating_sub(1)))
        };
        let visual_rows = self.content_visual_rows(rows.width);
        let effective_scroll = self.effective_content_scroll(visual_rows.len());
        let visual_row = visual_rows.get(effective_scroll.saturating_add(visible_row))?;
        let visible_column = usize::from(mouse.column.saturating_sub(rows.x));
        let rendered_column = self
            .effective_content_horizontal_scroll()
            .saturating_add(visible_column);
        let gutter_width = self.content_gutter_width();
        let text_column = rendered_column.saturating_sub(gutter_width);
        let line = self.tab().content.lines.get(visual_row.line_index)?;
        let segment = line.get(visual_row.byte_range.clone())?;
        let (before, after) =
            grapheme_bounds_at_column(segment, text_column, visual_row.tab_origin);
        Some((
            ContentPoint {
                line: visual_row.line_index,
                byte: visual_row.byte_range.start + before,
            },
            ContentPoint {
                line: visual_row.line_index,
                byte: visual_row.byte_range.start + after,
            },
        ))
    }

    fn navigation_point_at_mouse(&self, mouse: MouseEvent) -> Option<SourcePosition> {
        let rows = self.content_text_rows();
        if !contains(rows, mouse.column, mouse.row) {
            return None;
        }
        let visible_row = usize::from(mouse.row.saturating_sub(rows.y));
        let visual_rows = self.content_visual_rows(rows.width);
        let effective_scroll = self.effective_content_scroll(visual_rows.len());
        if visual_rows
            .get(effective_scroll.saturating_add(visible_row))?
            .synthetic
        {
            return None;
        }
        let (point, _) = self.content_point_bounds(mouse)?;
        Some(SourcePosition {
            line: point.line,
            byte: point.byte,
        })
    }

    fn navigation_token_at_mouse(
        &self,
        mouse: MouseEvent,
    ) -> Option<(SourcePosition, SourceRange)> {
        let point = self.navigation_point_at_mouse(mouse)?;
        let source = self.tab().content.navigation_source.as_ref()?;
        let token = source.structure.recognizable_tokens.containing(point)?;
        Some((point, token))
    }

    fn content_text_rows(&self) -> Rect {
        let rows = self.ui_regions.content_inner;
        if self.tab().content.mode == ContentMode::Info {
            Rect::new(
                rows.x,
                rows.y.saturating_add(1),
                rows.width,
                rows.height.saturating_sub(1),
            )
        } else {
            rows
        }
    }

    fn clear_content_selection(&mut self) {
        self.tab_mut().content.selection = None;
        self.pending_clipboard_text = None;
    }

    fn queue_selected_preview_copy(&mut self) {
        let Some(text) = self.selected_content_text() else {
            self.pending_clipboard_text = None;
            self.clipboard_status =
                Some("Drag to select content, then press Ctrl+C or Cmd+C".to_owned());
            return;
        };
        let character_count = text.chars().count();
        self.pending_clipboard_text = Some(text);
        self.clipboard_status = Some(format!(
            "Copying {character_count} character{}…",
            if character_count == 1 { "" } else { "s" }
        ));
    }

    /// Copy the selected entry's path to the clipboard.
    ///
    /// - `resolve=false`: relative path (link path for symlinks), with a
    ///   trailing slash for directories.
    /// - `resolve=true`: real/absolute path, with a trailing slash for
    ///   directories.
    ///
    /// Sets `clipboard_status` to a descriptive message showing exactly what
    /// was copied. Clears any pending content-selection copy so the deferred
    /// `flush_clipboard_request` does not overwrite this status.
    fn queue_selected_path_copy(&mut self, resolve: bool) {
        // Clear any pending content-selection copy so the deferred flush does
        // not overwrite the path status set below.
        self.pending_clipboard_text = None;
        let Some(path) = self.selected_copy_path(resolve) else {
            self.clipboard_status = Some("Select a file or directory to copy its path".to_owned());
            return;
        };
        let entry = self.selected_entry();
        let is_dir = entry.is_some_and(|entry| entry.is_dir);
        let is_symlink = entry.is_some_and(|entry| entry.symlink_target.is_some());
        let mut text = path.display().to_string();
        if is_dir && !text.ends_with('/') {
            text.push('/');
        }
        let label = match (resolve, is_symlink, self.tree_scope == TreeScope::AllFiles) {
            (false, true, _) => "Copied link path",
            (false, false, _) => "Copied path",
            (true, true, true) => "Copied real path",
            (true, true, false) => "Copied link path",
            (true, false, _) => "Copied absolute path",
        };
        match clipboard::copy_text(&text) {
            Ok(_delivery) => {
                if self
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("copy failed:"))
                {
                    self.last_error = None;
                }
                self.clipboard_status = Some(format!("{label}: {text}"));
            }
            Err(error) => {
                self.clipboard_status = None;
                self.last_error = Some(format!("copy failed: {error}"));
            }
        }
    }

    fn flush_clipboard_request(&mut self) {
        let Some(text) = self.pending_clipboard_text.take() else {
            return;
        };
        let character_count = text.chars().count();
        match clipboard::copy_text(&text) {
            Ok(delivery) => {
                if self
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("copy failed:"))
                {
                    self.last_error = None;
                }
                self.clipboard_status = Some(clipboard_success_status(character_count, delivery));
            }
            Err(error) => {
                self.clipboard_status = None;
                self.last_error = Some(format!("copy failed: {error}"));
            }
        }
    }

    pub fn set_tree_scope(&mut self, scope: TreeScope) {
        self.last_tree_click = None;
        self.pending_external_open_confirmation = None;
        // Git state is intentionally refreshed on every entry to this scope,
        // including a second click on its tab. A long-running TUI should not
        // show a stale changed-files tree after an agent updates the worktree.
        let entering_git_changes =
            scope == TreeScope::GitChanges && self.tree_scope != TreeScope::GitChanges;
        if entering_git_changes {
            self.pending_all_scope_path = None;
            self.pending_all_scope_navigation = false;
            self.pending_git_scope_path = self.selected_file_path_for_scope_sync();
            self.pending_git_scope_fallback = self
                .pending_git_scope_path
                .is_some()
                .then(|| self.git_changes_selection.clone())
                .flatten();
        } else if scope != TreeScope::GitChanges {
            self.pending_git_scope_path = None;
            self.pending_git_scope_fallback = None;
        }
        let pending_path_is_changed = self
            .pending_git_scope_path
            .as_deref()
            .and_then(|path| self.git_change_identity_for_workspace_path(path))
            .is_some();
        let first_git_entry_without_sync = entering_git_changes
            && self.git_changes_selection.is_none()
            && !pending_path_is_changed;
        if scope == TreeScope::GitChanges {
            self.request_refresh(true);
        }
        #[cfg(feature = "agent-observability")]
        if scope == TreeScope::Agents {
            self.request_agent_refresh();
        }

        self.apply_tree_scope(scope);
        // A clean repository row is a valid fallback, but on the first entry
        // it must not become a saved preference while the requested refresh
        // is in flight. Leaving the selection open lets the refreshed view
        // keep the established changed-file-first default. Explicit and
        // previously saved Git selections remain stable across refreshes.
        if first_git_entry_without_sync {
            self.tab_mut().tree_state.select(None);
        }
    }

    /// Scope transition for tab activation.  Identical to
    /// [`App::set_tree_scope`] except that the scope-sync file is captured
    /// from the *previously active* tab (before `active_tab` was switched)
    /// and the current tab's selection is not re-saved (the caller already
    /// called `remember_current_selection` on the old tab).
    fn set_tree_scope_for_activation(
        &mut self,
        scope: TreeScope,
        synchronized_file: Option<PathBuf>,
    ) {
        self.last_tree_click = None;
        self.pending_external_open_confirmation = None;
        let entering_git_changes =
            scope == TreeScope::GitChanges && self.tree_scope != TreeScope::GitChanges;
        if entering_git_changes {
            self.pending_all_scope_path = None;
            self.pending_all_scope_navigation = false;
            self.pending_git_scope_path = synchronized_file.clone();
            self.pending_git_scope_fallback = self
                .pending_git_scope_path
                .is_some()
                .then(|| self.git_changes_selection.clone())
                .flatten();
        } else if scope != TreeScope::GitChanges {
            self.pending_git_scope_path = None;
            self.pending_git_scope_fallback = None;
        }
        let pending_path_is_changed = self
            .pending_git_scope_path
            .as_deref()
            .and_then(|path| self.git_change_identity_for_workspace_path(path))
            .is_some();
        let first_git_entry_without_sync = entering_git_changes
            && self.git_changes_selection.is_none()
            && !pending_path_is_changed;
        if scope == TreeScope::GitChanges {
            self.request_refresh(true);
        }
        #[cfg(feature = "agent-observability")]
        if scope == TreeScope::Agents {
            self.request_agent_refresh();
        }

        self.enter_tree_scope(scope, synchronized_file, true);
        if first_git_entry_without_sync {
            self.tab_mut().tree_state.select(None);
        }
    }

    fn apply_tree_scope(&mut self, scope: TreeScope) {
        if self.tree_scope == scope {
            return;
        }
        let synchronized_file = self.selected_file_path_for_scope_sync();
        self.remember_current_selection();
        self.enter_tree_scope(scope, synchronized_file, false);
    }

    /// Enter a new tree scope on the *active* tab using a pre-captured
    /// synchronized file (from the previously active tab).  Unlike
    /// [`apply_tree_scope`], this does not re-read or re-save the current
    /// tab's selection — the caller ([`App::activate_tab`]) already saved
    /// the old tab's selection before switching.  When `prefer_saved` is
    /// true, the tab's own saved selection takes precedence over the
    /// synchronized file (which comes from the previously active tab).
    fn enter_tree_scope(
        &mut self,
        scope: TreeScope,
        synchronized_file: Option<PathBuf>,
        prefer_saved: bool,
    ) {
        self.tree_scope = scope;
        self.tab_mut().tree_state = ListState::default();
        self.rebuild_visible_rows();
        match scope {
            TreeScope::AllFiles => {
                let saved = self.tab().files().selection.clone();
                if prefer_saved && saved.is_some() {
                    self.restore_visible_selection(saved);
                } else if let Some(path) = synchronized_file {
                    self.reveal_all_files_selection(path);
                } else {
                    self.restore_visible_selection(saved);
                }
            }
            TreeScope::GitChanges => {
                let synchronized = synchronized_file
                    .as_deref()
                    .and_then(|path| self.git_change_identity_for_workspace_path(path));
                if let Some(identity) = &synchronized {
                    self.expand_git_ancestors(identity);
                }
                self.restore_git_selection(synchronized.or(self.git_changes_selection.clone()));
            }
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.restore_agent_selection(),
        }
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub const fn is_refreshing(&self) -> bool {
        self.refresh_requests.is_loading()
    }

    pub const fn is_initial_loading(&self) -> bool {
        self.is_refreshing() && !self.has_refresh_snapshot
    }

    pub fn is_content_loading(&self) -> bool {
        // Only the active tab's loading state drives the footer indicator.
        // Background tabs may have in-flight requests, but they must not
        // keep the active tab's "Loading content" indicator alive.
        self.tabs
            .iter()
            .find(|tab| tab.id == self.active_tab)
            .is_some_and(|tab| tab.content.content_requests.is_loading())
    }

    /// Whether any tab (active or background) has a content request in
    /// flight.  Used by `wait_for_background` in tests.
    pub fn is_any_content_loading(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.content.content_requests.is_loading())
    }

    /// Begin a content request on the active tab's per-tab generation
    /// counter. The tab identity travels with the [`ContentRequest`] so the
    /// completion is routed back without a global slot.
    fn begin_active_tab_content_request(&mut self) -> u64 {
        let tab_id = self.active_tab;
        self.begin_content_request(tab_id)
    }

    /// Begin a content request on the specified tab's per-tab counter.
    fn begin_content_request(&mut self, tab_id: TabId) -> u64 {
        self.tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id)
            .map_or(0, |tab| tab.content.content_requests.begin())
    }

    /// Accept a content completion on the specified tab's per-tab counter.
    fn accept_content_completion(&mut self, tab_id: TabId, generation: u64) -> bool {
        self.tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id)
            .is_some_and(|tab| tab.content.content_requests.accept(generation))
    }

    /// Invalidate all pending content requests across every tab.
    fn invalidate_all_content_requests(&mut self) {
        for tab in &mut self.tabs {
            tab.content.content_requests.invalidate();
        }
    }

    /// Invalidate the active tab's pending content request only.
    /// Used when the active tab's content is replaced by an info message,
    /// without disturbing in-flight requests on other tabs.
    fn invalidate_active_tab_content_request(&mut self) {
        let tab_id = self.active_tab;
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.content.content_requests.invalidate();
        }
    }

    pub const fn is_external_open_loading(&self) -> bool {
        self.external_open_requests.is_loading()
    }

    #[doc(hidden)]
    pub fn external_open_status_message(&self) -> Option<&str> {
        self.navigation_status
            .as_ref()
            .map(|status| status.message.as_str())
    }

    const fn is_navigation_preview_loading(&self) -> bool {
        self.navigation_preview_requests.is_loading()
    }

    pub fn is_directory_loading(&self) -> bool {
        !self.loading_directories.is_empty()
    }

    pub fn is_searching(&self) -> bool {
        self.search.as_ref().is_some_and(|search| search.searching)
    }

    fn handle_tree_key(&mut self, key: KeyEvent) {
        // Any non-type-ahead key (including vim navigation j/k/g/G) resets
        // the type-ahead buffer.
        let is_pure_type_ahead = matches!(
            (key.code, key.modifiers),
            (KeyCode::Char(c), KeyModifiers::NONE)
                if (c.is_alphanumeric() || c == '-' || c == '_' || c == '.')
                && !matches!(c, 'j' | 'k' | 'g' | 'G')
        );
        if !is_pure_type_ahead && key.code != KeyCode::Backspace {
            self.tree_type_ahead = None;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Down | KeyCode::Char('j'), _) => self.move_selection(1),
            (KeyCode::Up | KeyCode::Char('k'), _) => self.move_selection(-1),
            (KeyCode::Home | KeyCode::Char('g'), _) => self.select(0),
            (KeyCode::End | KeyCode::Char('G'), _) => {
                self.select(self.tree_row_count().saturating_sub(1));
            }
            (KeyCode::Left, KeyModifiers::NONE) => self.focused_pane = FocusPane::Tree,
            (KeyCode::Enter, _) => self.activate_selected_tree_entry(),
            (KeyCode::Char('x'), KeyModifiers::NONE)
                if self.tree_scope == TreeScope::GitChanges =>
            {
                self.toggle_selected_issue_ignore();
            }
            (KeyCode::Right, KeyModifiers::NONE) => {
                self.focused_pane = FocusPane::Content;
            }
            (KeyCode::Backspace, KeyModifiers::NONE) => {
                // Backspace edits the type-ahead prefix while it is fresh;
                // otherwise it walks the tab view root up one level.
                if self.tree_type_ahead_prefix().is_some() {
                    self.type_tree_ahead_backspace();
                } else {
                    self.tree_type_ahead = None;
                    self.tab_root_up();
                }
            }
            (KeyCode::Char(c), KeyModifiers::NONE)
                if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' =>
            {
                self.type_tree_ahead(c);
            }
            _ => {}
        }
    }

    /// Append a character to the tree type-ahead buffer and jump to the
    /// first visible entry whose name starts with the resulting prefix
    /// (case-insensitive). Characters arriving after
    /// [`TREE_TYPE_AHEAD_TIMEOUT`] start a fresh prefix.
    fn type_tree_ahead(&mut self, c: char) {
        let now = Instant::now();
        let prefix = match self.tree_type_ahead.take() {
            Some((mut buffer, at))
                if now.saturating_duration_since(at) <= TREE_TYPE_AHEAD_TIMEOUT =>
            {
                buffer.push(c);
                buffer
            }
            _ => c.to_string(),
        };
        self.apply_tree_type_ahead(&prefix, now);
    }

    /// Drop the last character from the type-ahead buffer and re-apply the
    /// remaining prefix.
    fn type_tree_ahead_backspace(&mut self) {
        let Some((mut buffer, at)) = self.tree_type_ahead.take() else {
            return;
        };
        if Instant::now().saturating_duration_since(at) > TREE_TYPE_AHEAD_TIMEOUT {
            return;
        }
        buffer.pop();
        if buffer.is_empty() {
            return;
        }
        self.apply_tree_type_ahead(&buffer, Instant::now());
    }

    fn apply_tree_type_ahead(&mut self, prefix: &str, now: Instant) {
        let needle = prefix.to_lowercase();
        let row_count = self.tree_row_count();
        let mut found: Option<usize> = None;
        for index in 0..row_count {
            let name = match self.tree_scope {
                TreeScope::AllFiles => self.visible_entries().get(index).map(|entry| {
                    entry
                        .relative
                        .file_name()
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
                }),
                TreeScope::GitChanges => self
                    .visible_git_rows()
                    .get(index)
                    .map(|row| row.label.clone()),
                #[cfg(feature = "agent-observability")]
                TreeScope::Agents => None,
            };
            if name.is_some_and(|name| name.to_lowercase().starts_with(&needle)) {
                found = Some(index);
                break;
            }
        }
        if let Some(index) = found {
            self.select(index);
        }
        self.tree_type_ahead = Some((prefix.to_owned(), now));
    }

    /// The active type-ahead prefix, if the user typed within the timeout.
    pub fn tree_type_ahead_prefix(&self) -> Option<&str> {
        self.tree_type_ahead
            .as_ref()
            .filter(|(_, at)| {
                Instant::now().saturating_duration_since(*at) <= TREE_TYPE_AHEAD_TIMEOUT
            })
            .map(|(prefix, _)| prefix.as_str())
    }

    /// Clickable breadcrumb segment rects from the last rendered frame.
    pub fn content_breadcrumb_rects(&self) -> &[(PathBuf, Rect)] {
        &self.content_breadcrumbs
    }

    fn handle_content_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Char('['), KeyModifiers::NONE)
                if self.tab_mut().content.mode == ContentMode::Preview =>
            {
                self.jump_visible_fold(-1);
            }
            (KeyCode::Char(']'), KeyModifiers::NONE)
                if self.tab_mut().content.mode == ContentMode::Preview =>
            {
                self.jump_visible_fold(1);
            }
            (KeyCode::Enter | KeyCode::Char(' '), KeyModifiers::NONE)
                if self.tab_mut().content.mode == ContentMode::Preview =>
            {
                self.toggle_cursor_fold();
            }
            (KeyCode::Char('{'), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if self.tab_mut().content.mode == ContentMode::Preview =>
            {
                self.collapse_all_folds();
            }
            (KeyCode::Char('}'), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if self.tab_mut().content.mode == ContentMode::Preview =>
            {
                self.expand_all_folds();
            }
            (KeyCode::Down | KeyCode::Char('j'), _) => self.scroll_content(1, 0),
            (KeyCode::Up | KeyCode::Char('k'), _) => self.scroll_content(-1, 0),
            (KeyCode::PageDown, _) => self.scroll_content(12, 0),
            (KeyCode::PageUp, _) => self.scroll_content(-12, 0),
            (KeyCode::Left, KeyModifiers::SHIFT) => self.scroll_content(0, -4),
            (KeyCode::Right, KeyModifiers::SHIFT) => self.scroll_content(0, 4),
            (KeyCode::Left, KeyModifiers::NONE) if !self.tree_hidden => {
                self.focused_pane = FocusPane::Tree;
            }
            (KeyCode::Right, KeyModifiers::NONE) => self.focused_pane = FocusPane::Content,
            (KeyCode::Home | KeyCode::Char('g'), _) => {
                self.tab_mut().content.scroll = 0;
                self.sync_content_cursor_to_scroll();
            }
            (KeyCode::End | KeyCode::Char('G'), _) => {
                self.tab_mut().content.scroll = self
                    .content_visual_rows(self.content_render_width())
                    .len()
                    .saturating_sub(1);
                self.sync_content_cursor_to_scroll();
            }
            _ => {}
        }
    }

    fn handle_mouse_scroll(&mut self, mouse: MouseEvent, delta: isize) {
        if self.search.is_some() {
            if contains(self.ui_regions.search_popup, mouse.column, mouse.row) {
                self.move_search_selection(delta);
            }
            return;
        }
        if contains(self.ui_regions.tree_body, mouse.column, mouse.row) {
            self.focused_pane = FocusPane::Tree;
            self.move_selection(delta);
        } else if contains(self.ui_regions.content_body, mouse.column, mouse.row) {
            self.focused_pane = FocusPane::Content;
            self.scroll_content(delta, 0);
        } else {
            match self.focused_pane {
                FocusPane::Tree => self.move_selection(delta),
                FocusPane::Content => self.scroll_content(delta, 0),
            }
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.tree_row_count() == 0 {
            return;
        }

        let current = self.tab_mut().tree_state.selected().unwrap_or(0);
        let next = current
            .saturating_add_signed(delta)
            .min(self.tree_row_count().saturating_sub(1));
        self.select(next);
    }

    fn select(&mut self, index: usize) {
        self.pending_all_scope_path = None;
        self.pending_all_scope_navigation = false;
        self.pending_git_scope_path = None;
        self.pending_git_scope_fallback = None;
        if self.tree_row_count() == 0 {
            self.select_optional(None);
            return;
        }
        self.select_optional(Some(index.min(self.tree_row_count() - 1)));
    }

    fn select_optional(&mut self, index: Option<usize>) {
        self.tab_mut().tree_state.select(index);
        self.normalize_tree_state();
        self.remember_current_selection();
        self.load_scope_default_content();
    }

    fn activate_selected_tree_entry(&mut self) {
        #[cfg(feature = "agent-observability")]
        if self.tree_scope == TreeScope::Agents {
            if self.selected_agent_session().is_some() {
                self.focused_pane = FocusPane::Content;
                self.load_selected_agent_detail();
            }
            return;
        }
        if self.tree_scope == TreeScope::GitChanges {
            match self.selected_git_row() {
                Some(row) if row.is_container() => self.toggle_selected_directory(),
                Some(row) if row.is_change() => {
                    self.load_selected_preview();
                }
                _ => {}
            }
        } else {
            match self.selected_entry().map(|entry| entry.is_dir) {
                Some(true) => self.toggle_selected_directory(),
                Some(false) => {
                    self.load_selected_preview();
                }
                None => {}
            }
        }
    }

    fn toggle_selected_directory(&mut self) {
        self.pending_all_scope_path = None;
        self.pending_all_scope_navigation = false;
        self.pending_git_scope_path = None;
        self.pending_git_scope_fallback = None;
        if self.tree_scope == TreeScope::GitChanges {
            let Some(identity) = self
                .selected_git_row()
                .filter(|row| row.is_container())
                .map(|row| row.identity.clone())
            else {
                return;
            };
            let expanded = self
                .git_changes_expansion
                .get(&identity)
                .copied()
                .unwrap_or(true);
            self.git_changes_expansion
                .insert(identity.clone(), !expanded);
            self.rebuild_visible_rows();
            self.restore_git_selection(Some(identity));
            return;
        }
        let Some(relative) = self
            .selected_entry()
            .filter(|entry| entry.is_dir)
            .map(|entry| entry.relative.clone())
        else {
            return;
        };

        let expanded = self
            .tab()
            .files()
            .expansion
            .get(&relative)
            .copied()
            .unwrap_or_else(|| !self.unloaded_directories.contains(&relative));
        self.tab_mut()
            .files_mut()
            .expansion
            .insert(relative.clone(), !expanded);
        if !expanded {
            self.request_directory_load(relative.clone());
        }
        self.rebuild_visible_rows();
        self.restore_visible_selection(Some(relative));
    }

    /// Re-root the active Files tab at `relative` (a workspace-relative
    /// directory). The tab's tree then shows only entries below that
    /// directory, which becomes the implicit top row. Global scan data,
    /// runtimes, and the repository graph are untouched.
    fn set_tab_root(&mut self, relative: PathBuf) {
        if self.tree_scope != TreeScope::AllFiles {
            return;
        }
        let Some(entry) = self
            .all_entries
            .iter()
            .find(|entry| entry.relative == relative)
        else {
            return;
        };
        if !entry.is_dir || entry.symlink_target.is_some() {
            return;
        }
        let absolute = self.root.join(&relative);
        let is_project = Self::view_root_is_project_like(&absolute);
        {
            let files = self.tab_mut().files_mut();
            // Re-rooting browses a directory, which leaves single-file mode.
            files.single_file = None;
            files.view_root = Some(relative.clone());
            files.view_root_is_project = is_project;
        }
        // A deep view root may not have been scanned yet; load its children
        // on demand, mirroring directory expansion.
        if self.unloaded_directories.contains(&relative) {
            self.request_directory_load(relative.clone());
        }
        self.sync_tab_title();
        self.rebuild_visible_rows();
        self.restore_visible_selection(None);
        self.clipboard_status = Some(format!("Tab root: {}", relative.display()));
    }

    /// Clear the active Files tab's view root (and single-file filter),
    /// returning its tree to the workspace root.
    fn reset_tab_root(&mut self) {
        if self.tree_scope != TreeScope::AllFiles {
            return;
        }
        let files = self.tab().files();
        let changed = files.view_root.is_some() || files.single_file.is_some();
        if !changed {
            return;
        }
        {
            let files = self.tab_mut().files_mut();
            files.view_root = None;
            files.single_file = None;
            files.view_root_is_project = false;
        }
        self.sync_tab_title();
        self.rebuild_visible_rows();
        self.restore_visible_selection(None);
        self.clipboard_status = Some("Tab root reset to workspace".to_owned());
    }

    /// Move the active Files tab's view root up one level. In single-file
    /// mode this leaves single-file view and browses the containing
    /// directory; at the workspace root this is a no-op.
    fn tab_root_up(&mut self) {
        if self.tree_scope != TreeScope::AllFiles {
            return;
        }
        let files = self.tab().files();
        if files.view_root.is_none() {
            let Some(single) = files.single_file.clone() else {
                return;
            };
            let containing = single
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf);
            match containing {
                // Browse the directory that held the file.
                Some(parent) => self.set_tab_root(parent),
                // The file sat at the workspace root; just drop the filter.
                None => self.reset_tab_root(),
            }
            return;
        }
        let Some(current) = self.tab().files().view_root.clone() else {
            return;
        };
        let Some(parent) = current.parent() else {
            return;
        };
        if parent.as_os_str().is_empty() {
            self.reset_tab_root();
            return;
        }
        let parent = parent.to_path_buf();
        let absolute = self.root.join(&parent);
        let is_project = Self::view_root_is_project_like(&absolute);
        {
            let files = self.tab_mut().files_mut();
            files.view_root = Some(parent.clone());
            files.view_root_is_project = is_project;
        }
        if self.unloaded_directories.contains(&parent) {
            self.request_directory_load(parent.clone());
        }
        self.sync_tab_title();
        self.rebuild_visible_rows();
        self.restore_visible_selection(None);
        self.clipboard_status = Some(format!("Tab root: {}", parent.display()));
    }

    /// Recompute the active tab's title: a single-file tab shows the file
    /// name, a re-rooted tab shows its workspace-relative path, otherwise
    /// the workspace name.
    fn sync_tab_title(&mut self) {
        if self.tab().kind != TabKind::Files {
            return;
        }
        if let Some(detached) = self.tab().files().detached_file.clone() {
            self.tab_mut().title = detached
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| detached.display().to_string());
            return;
        }
        let files = self.tab().files();
        let title = match (&files.single_file, &files.view_root) {
            (Some(single_file), _) => single_file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| single_file.display().to_string()),
            (None, Some(view_root)) => view_root.display().to_string(),
            (None, None) => self
                .root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| TabKind::Files.label().to_owned()),
        };
        self.tab_mut().title = title;
    }

    /// Whether a directory looks like a project boundary (contains `.git` or
    /// a recognized language manifest), used to gate LSP server-root
    /// preference. Checks are no-follow and bounded to direct children.
    fn view_root_is_project_like(absolute: &Path) -> bool {
        if path_exists_without_following(&absolute.join(".git")) {
            return true;
        }
        DEPENDENCY_MANIFESTS
            .iter()
            .any(|manifest| path_exists_without_following(&absolute.join(manifest)))
    }

    /// After a refresh, validate the active tab's view root: reset it if the
    /// directory was deleted, and re-request its children when the bounded
    /// scan left them unloaded. Also drops the single-file filter once its
    /// file no longer exists on disk (checked without following symlinks, so
    /// a bounded scan that never enumerated the file cannot produce a false
    /// "deleted" verdict). Returns a status message when the view root was
    /// reset (so the caller can surface it after content state settles).
    fn reconcile_view_root_after_refresh(&mut self) -> Option<String> {
        if self.tree_scope != TreeScope::AllFiles {
            return None;
        }
        if let Some(detached) = self.tab().files().detached_file.clone() {
            // The detached file lives outside the workspace; validate it by
            // its own absolute path.
            if !path_exists_without_following(&detached) {
                self.tab_mut().files_mut().detached_file = None;
                self.sync_tab_title();
                self.rebuild_visible_rows();
                return Some(format!(
                    "File {} no longer exists; showing the workspace",
                    detached.display()
                ));
            }
            return None;
        }
        if let Some(single_file) = self.tab().files().single_file.clone() {
            let absolute = self.root.join(&single_file);
            if !path_exists_without_following(&absolute) {
                self.tab_mut().files_mut().single_file = None;
                self.sync_tab_title();
                return Some(format!(
                    "File {} no longer exists; showing the workspace",
                    single_file.display()
                ));
            }
            return None;
        }
        let view_root = self.tab().files().view_root.clone()?;
        let absolute = self.root.join(&view_root);
        if !path_exists_without_following(&absolute) {
            // The view root was deleted (or is otherwise unreachable); fall
            // back to the workspace root so the tree stays usable.
            self.tab_mut().files_mut().view_root = None;
            self.tab_mut().files_mut().view_root_is_project = false;
            self.sync_tab_title();
            return Some(format!(
                "Tab root {} no longer exists; reset to workspace",
                view_root.display()
            ));
        }
        if self.unloaded_directories.contains(&view_root) {
            self.request_directory_load(view_root);
        }
        None
    }

    /// Test-only: set the active Files tab's view root.
    #[doc(hidden)]
    pub fn set_tab_root_for_test(&mut self, path: PathBuf) {
        self.set_tab_root(path);
    }

    /// Test-only: reset the active Files tab's view root.
    #[doc(hidden)]
    pub fn reset_tab_root_for_test(&mut self) {
        self.reset_tab_root();
    }

    /// Test-only: reveal a path in the All Files tree, resetting the view
    /// root when the path lives outside it.
    #[doc(hidden)]
    pub fn reveal_all_files_selection_for_test(&mut self, path: PathBuf) {
        self.reveal_all_files_selection(path);
    }

    /// Dismiss (or restore) the discovery errors under the selected Git row.
    ///
    /// - On an issue row: ignore that exact error path.
    /// - On a repository row: ignore every error under the repository and
    ///   suppress the repository's own status error.
    /// - On a virtual directory row: ignore every error under the group.
    ///
    /// Ignored paths are persisted in the Lens state file so the dismissal
    /// survives restarts.
    fn toggle_selected_issue_ignore(&mut self) {
        let Some(row) = self.selected_git_row() else {
            return;
        };
        let path = match &row.identity {
            GitRowIdentity::Issue(path) => path.clone(),
            GitRowIdentity::Repository(repo_id) => repo_id.path().to_path_buf(),
            GitRowIdentity::VirtualDirectory(relative) => self.root.join(relative),
            _ => return,
        };
        let normalized = crate::config::normalize_path(&path);
        if self.ignored_error_paths.contains(&normalized) {
            self.ignored_error_paths.remove(&normalized);
        } else {
            self.ignored_error_paths.insert(normalized);
        }
        if let Err(error) = crate::config::save_ignored_error_paths(&self.ignored_error_paths) {
            self.last_error = Some(format!("cannot save ignore config: {error:#}"));
        }
        self.rebuild_git_rows();
    }

    /// Rebuild the Git tree from the current graph and ignore set, keeping
    /// the selection on the same row where possible.
    fn rebuild_git_rows(&mut self) {
        let (rows, error_count) = if let Some(graph) = self.repo_graph.as_ref() {
            let error_count = graph
                .repositories()
                .iter()
                .filter(|snapshot| {
                    snapshot.status_error.is_some()
                        && !crate::config::is_ignored_error_path(
                            snapshot.node.id.path(),
                            &self.ignored_error_paths,
                        )
                })
                .count()
                .saturating_add(
                    graph
                        .report()
                        .errors
                        .iter()
                        .filter(|error| {
                            !crate::config::is_ignored_error_path(
                                &error.path,
                                &self.ignored_error_paths,
                            )
                        })
                        .count(),
                );
            let rows = build_git_rows(
                &self.root,
                graph,
                &self.existing_changes,
                &self.ignored_error_paths,
            );
            (rows, error_count)
        } else {
            return;
        };
        let selected = self.selected_git_row().map(|row| row.identity.clone());
        self.git_rows = rows;
        self.repository_error_count = error_count;
        self.changed_count = self
            .git_rows
            .iter()
            .filter(|row| matches!(row.kind, GitRowKind::Change(_) | GitRowKind::Pointer(_)))
            .count();
        self.reconcile_expansion_state();
        self.rebuild_visible_rows();
        self.restore_git_selection(selected);
    }

    fn request_directory_load(&mut self, relative: PathBuf) {
        if !self.unloaded_directories.contains(&relative)
            || !self.loading_directories.insert(relative.clone())
        {
            return;
        }
        self.runtime.request_directory(DirectoryRequest {
            tree_epoch: self.tree_epoch,
            relative,
            scan_entry_limit: self.scan_entry_limit,
        });
    }

    fn select_changed(&mut self, delta: isize) {
        let len = self.tree_row_count();
        if len == 0 {
            return;
        }
        let start = self.tab_mut().tree_state.selected().unwrap_or(0);
        let target = (1..=len).find_map(|distance| {
            let distance = distance % len;
            let index = if delta.is_negative() {
                (start + len - distance) % len
            } else {
                (start + distance) % len
            };
            match self.tree_scope {
                TreeScope::AllFiles => self
                    .tab_mut()
                    .files_mut()
                    .visible_rows
                    .get(index)
                    .is_some_and(|entry| !entry.is_dir && entry.status.is_some())
                    .then_some(index),
                TreeScope::GitChanges => self
                    .visible_git_rows
                    .get(index)
                    .is_some_and(GitTreeRow::is_change)
                    .then_some(index),
                #[cfg(feature = "agent-observability")]
                TreeScope::Agents => None,
            }
        });
        if let Some(index) = target {
            self.select(index);
            self.load_selected_diff();
        }
    }

    fn sync_content_cursor_to_scroll(&mut self) {
        if self.tab_mut().content.mode != ContentMode::Preview {
            return;
        }
        let rows = self.content_visual_rows(self.content_render_width().max(1));
        self.tab_mut().content.scroll = self.effective_content_scroll(rows.len());
        if let Some(row) = rows.get(self.tab_mut().content.scroll) {
            self.tab_mut().content.cursor_line = row.line_index;
            self.tab_mut().content.navigation_caret = NavigationCaret {
                point: first_navigation_point_on_line(
                    &self.tab_mut().content.lines,
                    row.line_index,
                ),
                preferred_display_column: 0,
            };
        }
    }

    fn jump_visible_fold(&mut self, delta: isize) {
        let width = self.ui_regions.content_inner.width.max(1);
        let rows = self.content_visual_rows(width);
        let markers: Vec<(usize, usize)> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.fold_marker != FoldVisualMarker::None)
            .map(|(index, row)| (index, row.line_index))
            .collect();
        if markers.is_empty() {
            return;
        }
        let position = if delta >= 0 {
            markers
                .iter()
                .position(|(_, line)| *line > self.tab_mut().content.cursor_line)
                .unwrap_or(0)
        } else {
            markers
                .iter()
                .rposition(|(_, line)| *line < self.tab_mut().content.cursor_line)
                .unwrap_or(markers.len() - 1)
        };
        self.tab_mut().content.scroll = markers[position].0;
        self.tab_mut().content.cursor_line = markers[position].1;
        self.clear_content_selection();
    }

    fn toggle_cursor_fold(&mut self) {
        let cursor_line = self.tab().content.cursor_line;
        let Some(anchor) = self
            .tab()
            .content
            .fold_regions
            .iter()
            .find_map(|region| (region.start_line == cursor_line).then_some(region.anchor))
        else {
            return;
        };
        if !self.tab_mut().content.collapsed_folds.remove(&anchor) {
            self.tab_mut().content.collapsed_folds.insert(anchor);
        }
        self.clear_content_selection();
        let line = self.tab().content.cursor_line;
        self.scroll_to_logical_line(line, 0);
    }

    fn collapse_all_folds(&mut self) {
        let anchors: Vec<FoldAnchor> = self
            .tab()
            .content
            .fold_regions
            .iter()
            .map(|region| region.anchor)
            .collect();
        self.tab_mut().content.collapsed_folds.extend(anchors);
        self.clear_content_selection();
        self.ensure_cursor_visible();
    }

    fn expand_all_folds(&mut self) {
        self.tab_mut().content.collapsed_folds.clear();
        self.clear_content_selection();
        let line = self.tab().content.cursor_line;
        self.scroll_to_logical_line(line, 0);
    }

    fn ensure_cursor_visible(&mut self) {
        let cursor_line = self.tab().content.cursor_line;
        let collapsed = self.tab().content.collapsed_folds.clone();
        let outer_start = self
            .tab()
            .content
            .fold_regions
            .iter()
            .filter(|region| {
                collapsed.contains(&region.anchor)
                    && region.start_line < cursor_line
                    && cursor_line <= region.end_line
            })
            .min_by_key(|region| region.start_line)
            .map(|region| region.start_line);
        if let Some(start) = outer_start {
            self.tab_mut().content.cursor_line = start;
        }
        let line = self.tab().content.cursor_line;
        self.scroll_to_logical_line(line, 0);
    }

    fn reveal_folded_line(&mut self, line: usize) {
        let collapsed = self.tab().content.collapsed_folds.clone();
        let hidden_by: Vec<FoldAnchor> = self
            .tab()
            .content
            .fold_regions
            .iter()
            .filter(|region| {
                region.start_line < line
                    && line <= region.end_line
                    && collapsed.contains(&region.anchor)
            })
            .map(|region| region.anchor)
            .collect();
        for anchor in hidden_by {
            self.tab_mut().content.collapsed_folds.remove(&anchor);
        }
    }

    fn scroll_to_logical_line(&mut self, line: usize, byte: usize) {
        let width = self.ui_regions.content_inner.width.max(1);
        let rows = self.content_visual_rows(width);
        let line_len = self.tab().content.lines.get(line).map_or(0, String::len);
        let scroll = rows
            .iter()
            .position(|row| {
                row.line_index == line
                    && !row.synthetic
                    && visual_row_contains_byte(row, byte, line_len)
            })
            .or_else(|| rows.iter().position(|row| row.line_index == line))
            .unwrap_or(0);
        self.tab_mut().content.scroll = scroll;
        let cursor_line = rows.get(scroll).map_or(line, |row| row.line_index);
        self.tab_mut().content.cursor_line = cursor_line;
    }

    fn cache_current_folds(&mut self) {
        let content = &self.tab().content;
        if !content.successful || !content.fold_source.allows_folding() {
            return;
        }
        let Some(identity) = content.identity.clone() else {
            return;
        };
        let collapsed = content.collapsed_folds.clone();
        self.fold_cache
            .retain(|(candidate, _)| candidate != &identity);
        self.fold_cache.push_front((identity, collapsed));
        self.fold_cache.truncate(64);
    }

    fn cached_folds(&self, identity: &ContentIdentity) -> HashSet<FoldAnchor> {
        self.fold_cache
            .iter()
            .find(|(candidate, _)| candidate == identity)
            .map_or_else(HashSet::new, |(_, folds)| folds.clone())
    }

    fn restore_content_viewport(&mut self, viewport: ContentViewportRestore) {
        let width = self.ui_regions.content_inner.width.max(1);
        self.tab_mut().content.projection_width = width;
        let rows = self.content_visual_rows(width);
        let restored = viewport.line.and_then(|line| {
            let line_len = self
                .tab_mut()
                .content
                .lines
                .get(line)
                .map_or(0, String::len);
            rows.iter()
                .position(|row| {
                    viewport_row_matches(
                        row,
                        line,
                        viewport.byte_start,
                        viewport.synthetic,
                        line_len,
                    )
                })
                .or_else(|| {
                    if viewport.synthetic {
                        rows.iter()
                            .rposition(|row| row.line_index == line && !row.synthetic)
                    } else {
                        None
                    }
                })
        });
        self.tab_mut().content.scroll = restored
            .unwrap_or(viewport.effective_scroll)
            .min(rows.len().saturating_sub(1));
    }

    fn scroll_content(&mut self, vertical: isize, horizontal: isize) {
        let row_count = self
            .content_visual_rows(self.content_render_width().max(1))
            .len();
        self.tab_mut().content.scroll = self.effective_content_scroll(row_count);
        self.tab_mut().content.scroll = self
            .tab_mut()
            .content
            .scroll
            .saturating_add_signed(vertical)
            .min(row_count.saturating_sub(1));
        if !self.content_wraps_lines() {
            self.tab_mut().content.horizontal_scroll = self
                .tab_mut()
                .content
                .horizontal_scroll
                .saturating_add_signed(horizontal);
        }
        self.sync_content_cursor_to_scroll();
    }

    fn request_refresh(&mut self, full_repository_discovery: bool) -> u64 {
        // A refresh changes repository ownership and therefore LSP session
        // identity. Retire every request/picker tied to the old graph before
        // the worker can publish its replacement.
        self.cancel_pending_navigation();
        self.remember_current_selection();
        let generation = self.refresh_requests.begin();
        self.last_refresh_error = None;
        self.runtime.request_refresh(RefreshRequest {
            generation,
            scan_entry_limit: self.scan_entry_limit,
            scan_depth: tree::DEFAULT_INITIAL_SCAN_DEPTH,
            full_repository_discovery,
        });
        generation
    }

    #[cfg(feature = "agent-observability")]
    fn request_agent_refresh(&mut self) {
        if let Some(runtime) = &self.agent_runtime {
            let metadata = runtime.submit(AgentRuntimeRequest::RefreshMetadata {
                generation: self.agent_generation,
            });
            let providers = runtime.submit(AgentRuntimeRequest::RefreshProviders {
                generation: self.agent_generation,
            });
            if metadata.is_err() || providers.is_err() {
                self.last_error = Some("Agent refresh queue is full".to_owned());
            }
        }
    }

    pub fn poll_background(&mut self) {
        if self
            .quit_confirmation
            .is_some_and(|confirmation| Instant::now() > confirmation.deadline)
        {
            self.quit_confirmation = None;
        }
        if self
            .navigation_status
            .as_ref()
            .is_some_and(|status| Instant::now() > status.expires_at)
        {
            self.navigation_status = None;
        }
        self.dispatch_search_if_due();
        self.dispatch_edit_highlight_if_due();
        let (refresh, directories, content, external_open) = self.runtime.take_completions();
        if let Some(completion) = refresh {
            self.apply_refresh_completion(completion);
        }
        for completion in directories {
            self.apply_directory_completion(completion);
        }
        for completion in content {
            self.apply_content_completion(completion);
        }
        if let Some(completion) = external_open {
            self.apply_external_open_completion(completion);
        }
        for completion in self.navigation_runtime.take_completions() {
            self.apply_navigation_completion(completion);
        }
        for completion in self.navigation_runtime.take_symbol_completions() {
            self.apply_document_symbol_completion(completion);
        }
        let (agent_discovery, agent_send) = self.runtime.take_agent_completions();
        if let Some(completion) = agent_discovery {
            self.apply_agent_discovery_completion(completion);
        }
        if let Some(completion) = agent_send {
            self.apply_agent_send_completion(completion);
        }
        self.apply_search_events();
        #[cfg(feature = "agent-observability")]
        self.poll_agent_background();
    }

    #[cfg(feature = "agent-observability")]
    fn poll_agent_background(&mut self) {
        let completions = self
            .agent_runtime
            .as_ref()
            .map(|runtime| {
                std::iter::from_fn(|| runtime.try_next())
                    .take(64)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for completion in completions {
            let result = match completion {
                AgentRuntimeCompletion::MetadataLoaded {
                    generation,
                    snapshot,
                } => Some(self.agent_state.bootstrap_metadata(generation, snapshot)),
                AgentRuntimeCompletion::EnvelopeReceived {
                    generation,
                    workspace_hints: _,
                    envelope,
                } => Some(self.agent_state.apply_envelope(generation, *envelope)),
                AgentRuntimeCompletion::EvidenceExpired { generation, keys } => {
                    Some(self.agent_state.expire_evidence(generation, &keys))
                }
                AgentRuntimeCompletion::LiveDropped {
                    generation,
                    sessions,
                    unattributed,
                } if generation == self.agent_generation => {
                    let mut changed = false;
                    for dropped in sessions {
                        changed |= self
                            .agent_state
                            .record_live_drop(Some(&dropped.session), dropped.count);
                    }
                    changed |= self.agent_state.record_live_drop(None, unattributed);
                    if changed {
                        self.agent_view = self.agent_state.view();
                        self.restore_agent_selection();
                        if self.tree_scope == TreeScope::Agents {
                            self.load_selected_agent_detail();
                        }
                    }
                    None
                }
                AgentRuntimeCompletion::LiveDropped { .. } => None,
                AgentRuntimeCompletion::ProviderStatus { .. }
                | AgentRuntimeCompletion::RuntimeStatus { .. }
                | AgentRuntimeCompletion::MetadataWriteStatus { .. }
                | AgentRuntimeCompletion::IngressRejected { .. } => None,
                AgentRuntimeCompletion::ContractUpdated {
                    generation,
                    contract,
                } => Some(
                    self.agent_state
                        .apply_contract_update(generation, &contract),
                ),
            };
            if let Some(result) = result {
                self.reduce_agent_apply_result(result);
            }
        }
    }

    #[cfg(feature = "agent-observability")]
    fn reduce_agent_apply_result(&mut self, result: ApplyResult) {
        if let Some(runtime) = &self.agent_runtime {
            for delta in result.metadata_deltas {
                if runtime
                    .submit(AgentRuntimeRequest::PersistMetadata {
                        generation: self.agent_generation,
                        delta,
                    })
                    .is_err()
                {
                    self.last_error = Some(
                        "Agent metadata queue is full; live state remains available".to_owned(),
                    );
                }
            }
            for update in result.expiry_updates {
                if runtime
                    .submit(AgentRuntimeRequest::ScheduleExpiry {
                        generation: self.agent_generation,
                        expiry: EvidenceExpiry {
                            key: update.key,
                            valid_until: update.valid_until,
                        },
                    })
                    .is_err()
                {
                    self.last_error =
                        Some("Agent expiry queue is full; coverage is partial".to_owned());
                }
            }
        }
        if result.changed {
            self.agent_view = self.agent_state.view();
            self.restore_agent_selection();
            if self.tree_scope == TreeScope::Agents {
                self.load_selected_agent_detail();
            }
        }
    }

    /// Return a handle to bounded process/thread cleanup evidence used by the
    /// cross-platform production-spawner integration tests.
    #[cfg(feature = "navigation-test-support")]
    #[doc(hidden)]
    pub fn navigation_test_probe(&self) -> NavigationTestProbe {
        NavigationTestProbe {
            stats: self.navigation_runtime.cleanup_probe(),
        }
    }

    /// Wait until all currently requested work is reduced into application
    /// state. The interactive loop never calls this; it is useful to embedders
    /// and deterministic tests that do not own an event loop.
    #[doc(hidden)]
    pub fn wait_for_background(&mut self) {
        while self.is_refreshing()
            || self.is_directory_loading()
            || self.is_any_content_loading()
            || self.is_external_open_loading()
            || self.is_navigation_preview_loading()
            || self.is_searching()
        {
            if self.is_refreshing()
                || self.is_directory_loading()
                || self.is_any_content_loading()
                || self.is_external_open_loading()
                || self.is_navigation_preview_loading()
            {
                if !self.runtime.wait_for_completion() {
                    self.last_error =
                        Some("background worker stopped before completing work".to_owned());
                    break;
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
            self.poll_background();
        }
    }

    fn apply_refresh_completion(&mut self, completion: RefreshCompletion) {
        if !self.refresh_requests.accept(completion.generation) {
            return;
        }
        let snapshot = match completion.result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let error = format!("refresh failed: {error}");
                self.last_refresh_error = Some(error.clone());
                self.last_error = Some(error);
                return;
            }
        };
        self.apply_refresh_snapshot(snapshot);
    }

    fn apply_refresh_snapshot(&mut self, snapshot: RefreshSnapshot) {
        // Search indexing is lazy. A later refresh only invalidates an
        // existing inventory; rebuilding waits until the next text query.
        if self.has_refresh_snapshot {
            self.search_runtime.refresh_inventory();
        }
        let full_repository_discovery = snapshot.full_repository_discovery;
        let pending_git_scope_path = self.pending_git_scope_path.take();
        let pending_git_scope_fallback = self.pending_git_scope_fallback.take();
        self.remember_current_selection();
        let tree::ScanResult {
            entries,
            truncated,
            unloaded_directories,
        } = snapshot.scan;
        let changed_entries = tree::changed_only(&entries);
        self.has_refresh_snapshot = true;
        self.tree_epoch = self
            .tree_epoch
            .checked_add(1)
            .expect("tree snapshot epoch exhausted");
        self.loading_directories.clear();

        self.branch = snapshot.branch;
        self.tab_mut().files_mut().truncated = truncated;
        // Git status paths are synthesized into the filtered tree, but that
        // tree still comes from the bounded filesystem traversal. Keep the
        // conservative partial marker in both views instead of claiming the
        // filesystem-derived Git projection is complete.
        self.git_changes_truncated = truncated;
        self.all_entries = entries;
        self.unloaded_directories = unloaded_directories;
        self.changed_entries = changed_entries;
        let view_root_reset_message = self.reconcile_view_root_after_refresh();
        if let Some(graph) = snapshot.graph {
            self.repo = graph
                .repositories()
                .iter()
                .find(|snapshot| {
                    matches!(
                        snapshot.node.kind,
                        RepoKind::WorkspaceRoot | RepoKind::Containing
                    )
                })
                .and_then(|snapshot| snapshot.node.repo.clone());
            self.total_repository_count = graph.repositories().len();
            self.dirty_repository_count = graph
                .repositories()
                .iter()
                .filter(|snapshot| repo_has_activity(snapshot))
                .count();
            self.repository_error_count = graph
                .repositories()
                .iter()
                .filter(|snapshot| {
                    snapshot.status_error.is_some()
                        && !crate::config::is_ignored_error_path(
                            snapshot.node.id.path(),
                            &self.ignored_error_paths,
                        )
                })
                .count()
                .saturating_add(
                    graph
                        .report()
                        .errors
                        .iter()
                        .filter(|error| {
                            !crate::config::is_ignored_error_path(
                                &error.path,
                                &self.ignored_error_paths,
                            )
                        })
                        .count(),
                );
            self.repository_graph_truncated =
                repository_graph_is_truncated(&graph, full_repository_discovery);
            self.git_changes_truncated |= self.repository_graph_truncated;
            if full_repository_discovery
                && !self.repository_graph_truncated
                && self.repository_error_count == 0
            {
                self.reviewed_change_versions
                    .retain(|path, _| graph.change_details(path).is_some());
            }
            self.existing_changes = snapshot.existing_changes.clone();
            self.git_rows = build_git_rows(
                &self.root,
                &graph,
                &self.existing_changes,
                &self.ignored_error_paths,
            );
            self.changed_count = self
                .git_rows
                .iter()
                .filter(|row| matches!(row.kind, GitRowKind::Change(_) | GitRowKind::Pointer(_)))
                .count();
            debug_assert_eq!(self.changed_count, snapshot.projected_change_count);
            self.repo_graph = Some(graph);
        } else {
            self.repo = None;
            self.changed_count = 0;
            self.total_repository_count = 0;
            self.dirty_repository_count = 0;
            self.repository_error_count = 0;
            self.repository_graph_truncated = false;
            self.git_rows.clear();
            self.repo_graph = None;
        }
        self.rebind_navigation_sources_after_refresh();
        self.reconcile_expansion_state();
        let files_expansion = &self.tab().files().expansion;
        let expanded_boundaries: Vec<PathBuf> = self
            .unloaded_directories
            .iter()
            .filter(|path| files_expansion.get(*path).copied().unwrap_or(false))
            .cloned()
            .collect();
        for directory in expanded_boundaries {
            self.request_directory_load(directory);
        }
        self.tab_mut().tree_state = ListState::default();
        self.rebuild_visible_rows();
        let visible_navigation_path = self
            .tab()
            .content
            .navigation_source
            .as_ref()
            .and_then(|source| source.identity.workspace_path().map(Path::to_path_buf));

        match self.tree_scope {
            TreeScope::AllFiles => {
                if let Some(initial_file) = self.pending_initial_file.take() {
                    // Startup single-file mode: the first snapshot reveals
                    // the file, selects it (which loads its preview), and
                    // puts focus on the content pane like an editor opening
                    // the document. Deep files keep the reveal alive through
                    // `pending_all_scope_path` until their ancestors load.
                    self.reveal_all_files_selection(initial_file);
                    if !self.tree_hidden {
                        self.focused_pane = FocusPane::Content;
                    }
                } else if let Some(path) = visible_navigation_path {
                    self.reveal_navigation_tree_selection(path);
                } else if let Some(path) = self.pending_all_scope_path.clone() {
                    if self.pending_all_scope_navigation {
                        self.reveal_navigation_tree_selection(path);
                    } else {
                        self.reveal_all_files_selection(path);
                    }
                } else {
                    let selection = self.tab().files().selection.clone();
                    self.restore_visible_selection(selection);
                }
            }
            TreeScope::GitChanges => {
                let has_synchronized_candidate = pending_git_scope_path.is_some();
                let synchronized = pending_git_scope_path
                    .as_deref()
                    .and_then(|path| self.git_change_identity_for_workspace_path(path));
                if let Some(identity) = &synchronized {
                    self.expand_git_ancestors(identity);
                }
                let fallback = if has_synchronized_candidate {
                    pending_git_scope_fallback
                } else {
                    self.git_changes_selection.clone()
                };
                self.restore_git_selection_inner(
                    synchronized.or(fallback),
                    self.tab().content.navigation_source.is_none(),
                );
            }
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.restore_agent_selection(),
        }

        self.last_refresh_error = None;
        self.last_error = None;
        if self.search.is_some() {
            let hint = self.current_search_selection_hint().or_else(|| {
                self.search
                    .as_ref()
                    .and_then(|search| search.selection_hint.clone())
            });
            if let Some(search) = &mut self.search {
                search.selection_hint = hint;
            }
            self.rebuild_search_results();
        }
        // Surface the view-root reset after content state settles (content
        // resets clear the transient status slot).
        if let Some(message) = view_root_reset_message {
            self.clipboard_status = Some(message);
        }
    }

    fn apply_directory_completion(&mut self, completion: DirectoryCompletion) {
        if completion.tree_epoch != self.tree_epoch {
            return;
        }
        self.loading_directories.remove(&completion.relative);
        let scan = match completion.result {
            Ok(scan) => scan,
            Err(error) => {
                self.last_error = Some(format!(
                    "directory scan failed at {}: {error}",
                    completion.relative.display()
                ));
                return;
            }
        };

        self.unloaded_directories.remove(&completion.relative);
        self.unloaded_directories.extend(scan.unloaded_directories);
        self.tab_mut().files_mut().truncated |= scan.truncated;
        for entry in scan.entries {
            if let Some(existing) = self
                .all_entries
                .iter_mut()
                .find(|existing| existing.relative == entry.relative)
            {
                *existing = entry;
            } else {
                self.all_entries.push(entry);
            }
        }
        self.all_entries.sort_by(|left, right| {
            tree::compare_tree_paths(&left.relative, left.is_dir, &right.relative, right.is_dir)
        });
        self.changed_entries = tree::changed_only(&self.all_entries);
        self.reconcile_expansion_state();
        self.rebuild_visible_rows();
        match self.tree_scope {
            TreeScope::AllFiles => {
                if let Some(path) = self
                    .tab()
                    .content
                    .navigation_source
                    .as_ref()
                    .and_then(|source| source.identity.workspace_path().map(Path::to_path_buf))
                {
                    self.reveal_navigation_tree_selection(path);
                } else if let Some(path) = self.pending_all_scope_path.clone() {
                    if self.pending_all_scope_navigation {
                        self.reveal_navigation_tree_selection(path);
                    } else {
                        self.reveal_all_files_selection(path);
                    }
                } else {
                    // Anchor on the user's current selection, not on the
                    // directory that just finished loading. Lazy scans of
                    // directories above the viewport complete asynchronously;
                    // anchoring on them dragged the selection (and scroll
                    // offset) back up toward the top. When a directory was
                    // expanded explicitly, its path is already the recorded
                    // selection, so expansion positioning is preserved.
                    // Anchor on the user's current selection, not on the
                    // directory that just finished loading. Lazy scans of
                    // directories above the viewport complete asynchronously;
                    // anchoring on them dragged the selection (and scroll
                    // offset) back up toward the top. When a directory was
                    // expanded explicitly, its path is already the recorded
                    // selection, so expansion positioning is preserved.
                    self.restore_visible_selection(self.tab().files().selection.clone());
                }
            }
            TreeScope::GitChanges => {
                self.restore_git_selection_inner(
                    self.git_changes_selection.clone(),
                    self.tab().content.navigation_source.is_none(),
                );
            }
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.restore_agent_selection(),
        }
        self.last_error = None;
        if let Some(session) = &mut self.search_sessions[SearchMode::Files.index()] {
            session.needs_refresh = true;
        }
        if self.search_mode() == Some(SearchMode::Files) {
            let hint = self.current_search_selection_hint();
            if let Some(search) = &mut self.search {
                search.selection_hint = hint;
            }
            self.rebuild_file_search_results();
        }
    }

    fn default_selection_index(&self) -> Option<usize> {
        match self.tree_scope {
            TreeScope::AllFiles => (!self.tab().files().visible_rows.is_empty()).then_some(0),
            TreeScope::GitChanges => self
                .visible_git_rows
                .iter()
                .position(GitTreeRow::is_change)
                .or_else(|| (!self.visible_git_rows.is_empty()).then_some(0)),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self
                .agent_selection
                .as_ref()
                .and_then(|session| {
                    self.agent_view
                        .sessions
                        .iter()
                        .position(|candidate| &candidate.session == session)
                })
                .or_else(|| (!self.agent_view.sessions.is_empty()).then_some(0)),
        }
    }

    fn remember_current_selection(&mut self) {
        match self.tree_scope {
            TreeScope::AllFiles => {
                self.tab_mut().files_mut().selection = self.selected_relative_path()
            }
            TreeScope::GitChanges => {
                self.git_changes_selection =
                    self.selected_git_row().map(|row| row.identity.clone());
            }
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => {
                self.agent_selection = self
                    .selected_agent_session()
                    .map(|session| session.session.clone());
            }
        }
    }

    fn selected_file_path_for_scope_sync(&self) -> Option<PathBuf> {
        match self.tree_scope {
            TreeScope::AllFiles => self
                .selected_entry()
                .filter(|entry| !entry.is_dir)
                .map(|entry| entry.relative.clone()),
            TreeScope::GitChanges => {
                let row = self.selected_git_row()?;
                let GitRowKind::Change(change) = &row.kind else {
                    return None;
                };
                self.workspace_path_for_change(change)
            }
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => None,
        }
    }

    fn git_change_identity_for_workspace_path(&self, path: &Path) -> Option<GitRowIdentity> {
        self.git_rows
            .iter()
            .find(|row| {
                let GitRowKind::Change(change) = &row.kind else {
                    return false;
                };
                self.workspace_path_for_change(change).as_deref() == Some(path)
            })
            .map(|row| row.identity.clone())
    }

    fn workspace_path_for_change(&self, change: &RepoChange) -> Option<PathBuf> {
        let worktree = &self
            .repo_graph
            .as_ref()?
            .repository(&change.path.repo_id)?
            .node
            .worktree;
        worktree
            .join(&change.path.relative)
            .strip_prefix(&self.root)
            .ok()
            .map(Path::to_path_buf)
    }

    fn reveal_all_files_selection(&mut self, path: PathBuf) {
        self.pending_all_scope_navigation = false;
        self.reveal_all_files_selection_inner(path, true);
    }

    fn reveal_navigation_tree_selection(&mut self, path: PathBuf) {
        self.pending_all_scope_navigation = true;
        self.reveal_all_files_selection_inner(path, false);
    }

    fn reveal_all_files_selection_inner(&mut self, path: PathBuf, load_content: bool) {
        // A search/navigation result may live outside the tab's view root;
        // reset the view root so the target row is visible.
        if let Some(view_root) = self.tab().files().view_root.clone()
            && path != view_root
            && !path.starts_with(&view_root)
        {
            self.tab_mut().files_mut().view_root = None;
            self.tab_mut().files_mut().view_root_is_project = false;
            self.sync_tab_title();
            self.clipboard_status = Some(format!(
                "Tab root {} reset: target is outside it",
                view_root.display()
            ));
        }
        // A single-file view shows exactly one row; revealing any other
        // file broadens the view so the target row is visible.
        if let Some(single_file) = self.tab().files().single_file.clone()
            && single_file != path
        {
            self.tab_mut().files_mut().single_file = None;
            self.sync_tab_title();
        }
        // A detached-file view shows one out-of-workspace row; revealing any
        // workspace path broadens the view to the tree.
        if self.tab().files().detached_file.is_some() {
            self.tab_mut().files_mut().detached_file = None;
            self.sync_tab_title();
        }
        self.pending_all_scope_path = Some(path.clone());
        let mut parent = path.parent();
        while let Some(directory) = parent.filter(|path| !path.as_os_str().is_empty()) {
            self.tab_mut()
                .files_mut()
                .expansion
                .insert(directory.to_path_buf(), true);
            parent = directory.parent();
        }
        let unloaded_boundaries: Vec<PathBuf> = self
            .unloaded_directories
            .iter()
            .filter(|directory| path.starts_with(directory))
            .cloned()
            .collect();
        for directory in unloaded_boundaries {
            self.request_directory_load(directory);
        }
        self.rebuild_visible_rows();
        let resolved = self.visible_index_for_path(&path).is_some();
        let index = self
            .visible_index_for_path(&path)
            .or_else(|| self.nearest_visible_ancestor_index(&path))
            .or_else(|| self.default_selection_index());
        if load_content {
            self.select_optional(index);
        } else {
            self.tab_mut().tree_state.select(index);
            self.normalize_tree_state();
            self.remember_current_selection();
        }
        let waiting = self
            .loading_directories
            .iter()
            .any(|directory| path.starts_with(directory));
        if resolved || !waiting {
            self.pending_all_scope_path = None;
            self.pending_all_scope_navigation = false;
        }
    }

    fn expand_git_ancestors(&mut self, identity: &GitRowIdentity) {
        let Some(ancestors) = self
            .git_rows
            .iter()
            .find(|row| &row.identity == identity)
            .map(|row| row.ancestors.clone())
        else {
            return;
        };
        for ancestor in ancestors {
            self.git_changes_expansion.insert(ancestor, true);
        }
        self.rebuild_visible_rows();
    }

    const fn default_directory_expansion(_scope: TreeScope) -> bool {
        false
    }

    fn reconcile_expansion_state(&mut self) {
        // Directory identities live in the complete scan rather than the
        // filtered Git view. That preserves a Git-scope choice while its
        // directory is temporarily clean, but drops it once the directory is
        // genuinely gone or no longer a directory.
        //
        // Unloaded (lazy) directories stay in the map so that an explicit
        // user expansion survives a refresh; only *new* unloaded directories
        // default to collapsed.
        let directories: HashSet<PathBuf> = self
            .all_entries
            .iter()
            .filter(|entry| entry.is_dir)
            .map(|entry| entry.relative.clone())
            .collect();
        let unloaded = self.unloaded_directories.clone();
        Self::reconcile_expansion_map(
            &mut self.tab_mut().files_mut().expansion,
            &directories,
            &unloaded,
            Self::default_directory_expansion(TreeScope::AllFiles),
        );
        let git_containers: HashSet<GitRowIdentity> = self
            .git_rows
            .iter()
            .filter(|row| row.is_container())
            .map(|row| row.identity.clone())
            .collect();
        self.git_changes_expansion
            .retain(|identity, _| git_containers.contains(identity));
        for identity in git_containers {
            self.git_changes_expansion.entry(identity).or_insert(true);
        }
    }

    fn reconcile_expansion_map(
        expansion: &mut HashMap<PathBuf, bool>,
        directories: &HashSet<PathBuf>,
        unloaded: &HashSet<PathBuf>,
        default_expanded: bool,
    ) {
        expansion.retain(|path, _| directories.contains(path));
        for directory in directories {
            // New unloaded (lazy) directories default to collapsed so the
            // tree does not fan out loads on refresh; new loaded directories
            // follow the scope default. Existing entries keep their value.
            let entry_default = default_expanded && !unloaded.contains(directory);
            expansion.entry(directory.clone()).or_insert(entry_default);
        }
    }

    fn rebuild_visible_rows(&mut self) {
        // A detached-file tab shows exactly one synthesized row for the
        // out-of-workspace file; the workspace scan never contains it.
        if let Some(detached) = self.tab().files().detached_file.clone() {
            let entry = FileEntry {
                relative: detached.clone(),
                is_dir: false,
                category: crate::tree::FileCategory::from_path(&detached),
                depth: 0,
                status: None,
                contains_changes: false,
                exists: true,
                symlink_target: None,
            };
            self.tab_mut().files_mut().visible_rows = vec![entry];
            self.normalize_tree_state();
            return;
        }
        let files_expansion = self.tab().files().expansion.clone();
        let unloaded = &self.unloaded_directories;
        let view_root = self.tab().files().view_root.clone();
        let single_file = self.tab().files().single_file.clone();
        let rows: Vec<FileEntry> = self
            .entries_for_scope(TreeScope::AllFiles)
            .iter()
            .filter(|entry| {
                // With a tab view root, only entries strictly below it are
                // visible; the view root itself is the implicit top.
                if let Some(view_root) = &view_root
                    && (entry.relative == *view_root || !entry.relative.starts_with(view_root))
                {
                    return false;
                }
                // Single-file view: exactly that one row is visible.
                if let Some(single_file) = &single_file
                    && entry.relative != *single_file
                {
                    return false;
                }
                entry
                    .relative
                    .ancestors()
                    .skip(1)
                    .filter(|ancestor| !ancestor.as_os_str().is_empty())
                    // The view root and its ancestors are implicitly
                    // expanded; only ancestors below it gate visibility.
                    .filter(|ancestor| match &view_root {
                        Some(view_root) => {
                            ancestor.starts_with(view_root) && *ancestor != view_root
                        }
                        None => true,
                    })
                    .all(|ancestor| {
                        files_expansion
                            .get(ancestor)
                            .copied()
                            .unwrap_or_else(|| !unloaded.contains(ancestor))
                    })
            })
            .cloned()
            .collect();
        self.tab_mut().files_mut().visible_rows = rows;
        self.visible_git_rows = self
            .git_rows
            .iter()
            .filter(|row| {
                row.ancestors.iter().all(|ancestor| {
                    self.git_changes_expansion
                        .get(ancestor)
                        .copied()
                        .unwrap_or(true)
                })
            })
            .cloned()
            .collect();
        let changed_entries: Vec<FileEntry> = self
            .visible_git_rows
            .iter()
            .filter_map(|row| row.file_entry.clone())
            .collect();
        self.tab_mut().files_mut().visible_changed_entries = changed_entries;
        self.normalize_tree_state();
    }

    fn entries_for_scope(&self, scope: TreeScope) -> &[FileEntry] {
        match scope {
            TreeScope::AllFiles => &self.all_entries,
            TreeScope::GitChanges => &self.changed_entries,
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => &[],
        }
    }

    fn restore_visible_selection(&mut self, preferred: Option<PathBuf>) {
        let index = preferred
            .as_deref()
            .and_then(|path| self.visible_index_for_path(path))
            .or_else(|| {
                preferred
                    .as_deref()
                    .and_then(|path| self.nearest_visible_ancestor_index(path))
            })
            .or_else(|| self.default_selection_index());
        self.select_optional(index);
    }

    fn restore_git_selection(&mut self, preferred: Option<GitRowIdentity>) {
        self.restore_git_selection_inner(preferred, true);
    }

    fn restore_git_selection_inner(
        &mut self,
        preferred: Option<GitRowIdentity>,
        load_content: bool,
    ) {
        let index = preferred
            .as_ref()
            .and_then(|identity| {
                self.visible_git_rows
                    .iter()
                    .position(|row| &row.identity == identity)
            })
            .or_else(|| {
                preferred.as_ref().and_then(|identity| {
                    self.git_rows
                        .iter()
                        .find(|row| &row.identity == identity)
                        .and_then(|row| {
                            row.ancestors.iter().rev().find_map(|ancestor| {
                                self.visible_git_rows
                                    .iter()
                                    .position(|candidate| &candidate.identity == ancestor)
                            })
                        })
                })
            })
            .or_else(|| self.default_selection_index());
        if load_content {
            self.select_optional(index);
        } else {
            self.tab_mut().tree_state.select(index);
            self.normalize_tree_state();
            self.remember_current_selection();
        }
    }

    #[cfg(feature = "agent-observability")]
    fn restore_agent_selection(&mut self) {
        let index = self
            .agent_selection
            .as_ref()
            .and_then(|selected| {
                self.agent_view
                    .sessions
                    .iter()
                    .position(|candidate| &candidate.session == selected)
            })
            .or_else(|| (!self.agent_view.sessions.is_empty()).then_some(0));
        self.select_optional(index);
    }

    fn visible_index_for_path(&self, path: &Path) -> Option<usize> {
        self.visible_entries()
            .iter()
            .position(|entry| entry.relative == path)
    }

    fn nearest_visible_ancestor_index(&self, path: &Path) -> Option<usize> {
        path.ancestors()
            .filter(|ancestor| !ancestor.as_os_str().is_empty())
            .find_map(|ancestor| self.visible_index_for_path(ancestor))
    }

    fn normalize_tree_state(&mut self) {
        let row_count = self.tree_row_count();
        if row_count == 0 {
            self.tab_mut().tree_state.select(None);
            *self.tab_mut().tree_state.offset_mut() = 0;
            return;
        }

        if self
            .tab_mut()
            .tree_state
            .selected()
            .is_some_and(|selected| selected >= row_count)
        {
            self.tab_mut().tree_state.select(Some(row_count - 1));
        }
        let offset = self.tab_mut().tree_state.offset().min(row_count - 1);
        *self.tab_mut().tree_state.offset_mut() = offset;
    }

    fn load_scope_default_content(&mut self) {
        if self.tree_row_count() == 0 {
            let message = match (self.tree_scope, self.scope_is_truncated()) {
                (TreeScope::AllFiles, false) => "This directory is empty.",
                (TreeScope::AllFiles, true) => {
                    "No filesystem entries found before the scan limit; results are partial."
                }
                (TreeScope::GitChanges, false) if self.total_repository_count == 0 => {
                    "Workspace is not a Git repository and has no changed descendant repositories."
                }
                (TreeScope::GitChanges, false) => {
                    "No uncommitted Git changes in visible repositories."
                }
                (TreeScope::GitChanges, true) => {
                    "No Git changes found in the partial filesystem results."
                }
                #[cfg(feature = "agent-observability")]
                (TreeScope::Agents, _) => "No observed Agent sessions in this workspace.",
            };
            self.set_info(vec![message.to_owned()]);
            return;
        }

        match self.tree_scope {
            TreeScope::AllFiles => self.load_selected_preview(),
            TreeScope::GitChanges => self.load_selected_diff(),
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => self.load_selected_agent_detail(),
        }
    }

    #[cfg(feature = "agent-observability")]
    fn load_selected_agent_detail(&mut self) {
        let Some(session) = self.selected_agent_session().cloned() else {
            self.set_info(vec!["No observed Agent session selected.".to_owned()]);
            return;
        };
        let observers = if session.observers.is_empty() {
            "none".to_owned()
        } else {
            session
                .observers
                .iter()
                .map(|observer| observer.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut lines = vec![
            format!("Subject       {}", session.subject.as_str()),
            format!("Session       {}", session.short_key()),
            format!(
                "Discovery     {}",
                match session.discovery {
                    crate::agent::SessionDiscovery::StartConfirmed => "Start confirmed",
                    crate::agent::SessionDiscovery::DiscoveredMidSession => "Mid-session",
                }
            ),
            format!(
                "Mode          {}",
                match session.mode {
                    ObservationMode::MetadataOnly => "Metadata only",
                    ObservationMode::LiveObserved => "Live observed",
                }
            ),
            format!("Lifecycle     {}", lifecycle_label(session.lifecycle)),
            format!("Activity      {}", activity_label(session.activity)),
            format!("Freshness     {}", freshness_label(session.freshness)),
            format!(
                "Coverage      {:?}{} · gaps {} · dropped {}",
                session.completeness,
                if session.reconciling {
                    " · Reconciling"
                } else {
                    ""
                },
                session.gap_count,
                session.dropped_live_events
            ),
            format!("Observers     {observers}"),
            format!(
                "Agents        {}/{} live{}",
                session.live_agents,
                session.known_agents,
                if session.agents_truncated {
                    "+ · Partial"
                } else {
                    ""
                }
            ),
            format!("Turns         {} live", session.turns),
            format!("Changes       {} live-only", session.changes),
            format!("Artifacts     {} live-only", session.artifacts),
            String::new(),
            "Observer coverage".to_owned(),
        ];
        for coverage in &session.coverage.observers {
            let instance = coverage
                .instance
                .as_ref()
                .map(|instance| {
                    instance
                        .digest()
                        .to_hex()
                        .chars()
                        .take(8)
                        .collect::<String>()
                })
                .unwrap_or_else(|| "metadata".to_owned());
            lines.push(format!(
                "{}@{} · since {} · snapshot {:?} · gaps {}{}",
                coverage.observer.as_str(),
                instance,
                coverage.observing_since.as_unix_millis(),
                coverage.snapshot_completeness,
                coverage.stream_gap_count,
                if coverage.reconciling {
                    " · Reconciling"
                } else {
                    ""
                }
            ));
        }
        lines.extend([String::new(), "Explain".to_owned()]);
        for decision in &session.decisions {
            let observer = decision
                .winning_observer
                .as_ref()
                .map(ObserverId::as_str)
                .unwrap_or("none");
            lines.push(format!(
                "{:?}: {:?} · {:?} · {:?} · observer {}",
                decision.domain,
                decision.effective_value,
                decision.disposition,
                decision.authority,
                observer
            ));
        }
        self.set_info(lines);
    }

    fn load_selected_info(&mut self) {
        #[cfg(feature = "agent-observability")]
        if self.tree_scope == TreeScope::Agents {
            self.load_selected_agent_detail();
            return;
        }
        if let Some(row) = self.selected_git_row().cloned() {
            let action = if row.is_container() {
                if self.git_row_is_expanded(&row) {
                    "Expanded · Enter or click to collapse."
                } else {
                    "Collapsed · Enter or click to expand."
                }
            } else {
                ""
            };
            let mut lines = match row.kind {
                GitRowKind::Repository {
                    kind,
                    change_count,
                    status_error,
                    ..
                } => {
                    let mut lines = vec![format!(
                        "{} repository · {} changed file{}.",
                        repo_kind_label(kind),
                        change_count,
                        if change_count == 1 { "" } else { "s" }
                    )];
                    if !row.detail.is_empty() {
                        lines.push(row.detail);
                    }
                    if let Some(error) = status_error {
                        lines.push(format!("Status error: {error}"));
                    }
                    lines
                }
                GitRowKind::Directory => {
                    let count = match &row.identity {
                        GitRowIdentity::Directory(path) => self
                            .git_rows
                            .iter()
                            .filter(|candidate| {
                                matches!(
                                    &candidate.identity,
                                    GitRowIdentity::Change(selected)
                                        if selected.repo_id == path.repo_id
                                ) && candidate
                                    .file_entry()
                                    .is_some_and(|entry| entry.relative.starts_with(&path.relative))
                            })
                            .count(),
                        GitRowIdentity::VirtualDirectory(_) => self
                            .git_rows
                            .iter()
                            .filter(|candidate| {
                                matches!(
                                    &candidate.kind,
                                    GitRowKind::Change(_) | GitRowKind::Pointer(_)
                                ) && candidate.ancestors.contains(&row.identity)
                            })
                            .count(),
                        _ => unreachable!("directory rows use directory identities"),
                    };
                    vec![format!(
                        "{count} changed file{} in this directory.",
                        if count == 1 { "" } else { "s" }
                    )]
                }
                GitRowKind::Issue(message) => {
                    let mut lines = vec![message.clone()];
                    if let GitRowIdentity::Issue(path) = &row.identity
                        && let Some(hint) = issue_hint(path, &message)
                    {
                        lines.push(String::new());
                        lines.push(hint);
                    }
                    lines
                }
                GitRowKind::Pointer(_) => {
                    vec!["Submodule pointer change in the parent repository.".to_owned()]
                }
                GitRowKind::Change(_) => Vec::new(),
            };
            if !action.is_empty() {
                lines.push(String::new());
                lines.push(action.to_owned());
            }
            self.set_info(lines);
            return;
        }
        let Some(entry) = self.selected_entry() else {
            self.set_info(vec!["No file selected.".to_owned()]);
            return;
        };
        let relative = entry.relative.clone();
        // When the selected entry is a symbolic link, surface where it points.
        // Directory links reach this info pane (they never enter Preview mode),
        // so this is the only place their real target is shown.
        let symlink_lines = entry.symlink_target.as_ref().map(|target| {
            let absolute = self.root.join(&entry.relative);
            let real = absolute.canonicalize().unwrap_or(absolute);
            vec![
                format!("⇢ symlink → {}", target.display()),
                format!("↗ resolves to {}", real.display()),
                String::new(),
            ]
        });
        let expanded = self.directory_is_expanded(entry);
        let count = self
            .entries_for_scope(self.tree_scope)
            .iter()
            .filter(|candidate| {
                candidate.status.is_some() && candidate.relative.starts_with(&relative)
            })
            .count();
        let summary = match count {
            0 => "No changed files in this directory.".to_owned(),
            1 => "1 changed file in this directory.".to_owned(),
            count => format!("{count} changed files in this directory."),
        };
        let action = if expanded {
            if self.loading_directories.contains(&relative) {
                "Loading this directory…"
            } else {
                "Expanded · Enter or click to collapse."
            }
        } else {
            "Collapsed · Enter or click to expand."
        };
        let mut info = symlink_lines.unwrap_or_default();
        info.push(summary);
        info.push(String::new());
        info.push(action.to_owned());
        self.set_info(info);
    }

    fn load_selected_diff(&mut self) {
        #[cfg(feature = "agent-observability")]
        if self.tree_scope == TreeScope::Agents {
            self.load_selected_agent_detail();
            return;
        }
        if self.tree_scope == TreeScope::GitChanges {
            let Some(row) = self.selected_git_row().cloned() else {
                self.set_info(vec!["No repository row selected.".to_owned()]);
                return;
            };
            match row.kind {
                GitRowKind::Change(change) => {
                    let label = row.label;
                    let review_path = change.path.clone();
                    self.request_reviewable_diff(
                        label,
                        ContentTarget::Repository(change),
                        review_path,
                    );
                }
                GitRowKind::Pointer(change) => {
                    let label = row.label;
                    self.request_content(
                        ContentKind::Diff,
                        label,
                        ContentTarget::Repository(change),
                    );
                }
                GitRowKind::Repository { .. } | GitRowKind::Directory | GitRowKind::Issue(_) => {
                    self.load_selected_info()
                }
            }
            return;
        }
        let Some(entry) = self.selected_entry() else {
            self.set_info(vec!["No file selected.".to_owned()]);
            return;
        };
        if entry.is_dir {
            self.load_selected_info();
            return;
        }
        let relative = entry.relative.clone();
        let Some(change) = self.change_for_workspace_path(&relative) else {
            self.set_info(vec![
                format!("{} has no uncommitted changes.", relative.display()),
                "Select a changed file to inspect its diff.".to_owned(),
            ]);
            return;
        };

        let review_path = change.path.clone();
        self.request_reviewable_diff(
            relative.display().to_string(),
            ContentTarget::Repository(change),
            review_path,
        );
    }

    fn load_selected_preview(&mut self) {
        #[cfg(feature = "agent-observability")]
        if self.tree_scope == TreeScope::Agents {
            self.load_selected_agent_detail();
            return;
        }
        if self.tree_scope == TreeScope::GitChanges {
            let Some(row) = self.selected_git_row().cloned() else {
                self.set_info(vec!["No repository row selected.".to_owned()]);
                return;
            };
            match row.kind {
                GitRowKind::Change(change) => {
                    if !row.exists {
                        self.set_info(vec![format!(
                            "{} no longer exists in the working tree.",
                            row.label
                        )]);
                        return;
                    }
                    self.request_content(
                        ContentKind::Preview,
                        row.label,
                        ContentTarget::Repository(change),
                    );
                }
                GitRowKind::Pointer(_) => self.set_info(vec![
                    "A submodule pointer has no file preview.".to_owned(),
                    "Press d to inspect the parent repository Gitlink diff.".to_owned(),
                ]),
                GitRowKind::Repository { .. } | GitRowKind::Directory | GitRowKind::Issue(_) => {
                    self.load_selected_info()
                }
            }
            return;
        }
        let Some(entry) = self.selected_entry() else {
            self.set_info(vec!["No file selected.".to_owned()]);
            return;
        };
        if entry.is_dir {
            // Directories no longer show an info page (VS Code-style): keep
            // the current file preview if one is open, otherwise show a
            // minimal hint.
            if self.tab().content.identity.is_none() {
                self.set_info(vec!["Select a file to preview its contents.".to_owned()]);
            }
            return;
        }
        let relative = entry.relative.clone();
        if !entry.exists {
            self.set_info(vec![format!(
                "{} no longer exists in the working tree.",
                relative.display()
            )]);
            return;
        }
        // A detached-file tab reloads its out-of-workspace preview through
        // the boundary-gated dependency path instead of the workspace root,
        // and stays out of the workspace-scoped recents list.
        if self
            .tab()
            .files()
            .detached_file
            .as_ref()
            .is_some_and(|detached| *detached == relative)
        {
            self.request_detached_file_preview(&relative);
            return;
        }

        self.remember_recent_file(&relative);

        self.request_content(
            ContentKind::Preview,
            relative.display().to_string(),
            ContentTarget::Workspace(relative),
        );
    }

    /// Test-only: block until any background work item completes.
    #[doc(hidden)]
    pub fn wait_background_once(&self) -> bool {
        self.runtime.wait_for_completion()
    }

    // ------------------------------------------------------------------
    // Send selection to agent (terminal workspace manager integration)
    // ------------------------------------------------------------------

    fn send_to_agent_available(&self) -> bool {
        self.agent_provider.available()
    }

    /// Content modes whose text selection may be sent to an agent. Preview
    /// carries source coordinates and uses the anchored template; Diff is a
    /// unified-diff patch with no file identity, so it always sends plain
    /// text (the anchor is unavailable in the picker).
    fn send_to_agent_mode_active(&self) -> bool {
        matches!(
            self.tab().content.mode,
            ContentMode::Preview | ContentMode::Diff
        )
    }

    /// Whether the footer should advertise `^E send to agent` right now.
    pub fn send_agent_footer_active(&self) -> bool {
        self.agent_provider.available()
            && self.tab().content.edit.is_none()
            && self.send_to_agent_mode_active()
            && self.selected_content_text().is_some()
    }

    /// Live mid-drag arming state for the footer release hint.
    pub fn content_selection_send_armed(&self) -> bool {
        self.tab()
            .content
            .selection
            .is_some_and(|selection| selection.send_armed)
    }

    /// Gating shared by the keyboard entry and the mid-drag Ctrl arm gesture.
    fn send_to_agent_entry_active(&self) -> bool {
        self.send_to_agent_available()
            && !self.send_to_agent.is_open()
            && self.tab().content.edit.is_none()
            && self.send_to_agent_mode_active()
            && self.focused_pane == FocusPane::Content
            && self.selected_content_text().is_some()
    }

    fn open_send_to_agent_picker(&mut self) {
        if !self.send_to_agent_entry_active() {
            return;
        }
        let Some(selection) = self.tab().content.selection else {
            return;
        };
        let (start, end) = selection.normalized();
        if start == end {
            return;
        }

        // Diff selections can begin/end on metadata rows (a fragment of the
        // `@@ … @@ scope` hunk header, `index`, `---`/`+++`). Such fragments
        // are not valid patch text and would corrupt the ```diff block, so
        // trim them at the edges before building the message.
        let (text, anchor) = if self.tab().content.mode == ContentMode::Diff {
            match self.trimmed_diff_selection(start, end) {
                Some((trimmed_start, trimmed_end)) => {
                    let Some(text) = self.content_text_between(trimmed_start, trimmed_end) else {
                        return;
                    };
                    let anchor = self.diff_selection_anchor(trimmed_start.line, trimmed_end.line);
                    (text, anchor)
                }
                // Metadata-only selection: send the raw text with no anchor.
                None => {
                    let Some(text) = self.content_text_between(start, end) else {
                        return;
                    };
                    (text, None)
                }
            }
        } else {
            let Some(text) = self.content_text_between(start, end) else {
                return;
            };
            let anchor = self.preview_selection_anchor(start, end);
            (text, anchor)
        };

        let generation = self.send_to_agent_requests.begin();
        self.send_to_agent.begin_discover(generation, text, anchor);
        self.runtime
            .request_agent_discover(crate::runtime::AgentDiscoverRequest { generation });
    }

    /// Extract the exact text between two normalized selection points.
    fn content_text_between(&self, start: ContentPoint, end: ContentPoint) -> Option<String> {
        let mut selected = String::new();
        for line_index in start.line..=end.line {
            let line = self.tab().content.lines.get(line_index)?;
            let start_byte = if line_index == start.line {
                start.byte.min(line.len())
            } else {
                0
            };
            let end_byte = if line_index == end.line {
                end.byte.min(line.len())
            } else {
                line.len()
            };
            selected.push_str(line.get(start_byte..end_byte)?);
            if line_index < end.line {
                selected.push('\n');
            }
        }
        (!selected.is_empty()).then_some(selected)
    }

    /// Shrink a Diff selection to its valid patch edges. Full hunk headers
    /// (`@@ … @@`) are valid unified-diff lines and survive; fragments of a
    /// hunk header and `index`/`---`/`+++`/`diff --git` metadata are dropped
    /// from both edges. Returns None when the range contains no actual patch
    /// body (context/addition/deletion) at all.
    fn trimmed_diff_selection(
        &self,
        start: ContentPoint,
        end: ContentPoint,
    ) -> Option<(ContentPoint, ContentPoint)> {
        let content = &self.tab().content;
        let kind_at = |line: usize| content.diff_lines.get(line).map(|a| a.kind);
        let is_metadata = |line: usize| {
            matches!(kind_at(line), Some(DiffLineKind::Metadata)) || kind_at(line).is_none()
        };
        let is_hunk = |line: usize| matches!(kind_at(line), Some(DiffLineKind::Hunk));
        let line_len = |line: usize| content.lines.get(line).map_or(0, |text| text.len());

        let mut first = start.line;
        loop {
            let droppable =
                is_metadata(first) || (is_hunk(first) && first == start.line && start.byte > 0);
            if droppable && first < end.line {
                first += 1;
            } else {
                break;
            }
        }
        let mut last = end.line;
        loop {
            let droppable = is_metadata(last)
                || (is_hunk(last) && last == end.line && end.byte < line_len(last));
            if droppable && last > first {
                last -= 1;
            } else {
                break;
            }
        }
        if first > last {
            return None;
        }
        let has_patch_body = (first..=last).any(|line| {
            matches!(
                kind_at(line),
                Some(
                    DiffLineKind::Context
                        | DiffLineKind::Addition
                        | DiffLineKind::Deletion
                        | DiffLineKind::NoNewline
                )
            )
        });
        if !has_patch_body {
            return None;
        }
        let new_start = ContentPoint {
            line: first,
            byte: if first == start.line { start.byte } else { 0 },
        };
        let new_end = ContentPoint {
            line: last,
            byte: if last == end.line {
                end.byte
            } else {
                line_len(last)
            },
        };
        Some((new_start, new_end))
    }

    /// Source coordinates for the anchor template.
    ///
    /// Preview uses true file coordinates: a successful Preview with line
    /// numbers and a content identity, where selection line indices map 1:1
    /// to file lines (folded lines stay part of the range just like copy).
    /// Rendered Markdown and search snapshots return None and send plain
    /// text.
    ///
    /// Diff derives a softer anchor from the patch itself: the file named on
    /// the nearest enclosing `diff --git a/… b/…` header, plus new-file line
    /// numbers from the hunk annotations when available. A selection spanning
    /// more than one file (multiple `diff --git` headers) has no single
    /// anchor and falls back to plain text.
    fn preview_selection_anchor(
        &self,
        start: ContentPoint,
        end: ContentPoint,
    ) -> Option<crate::send_agent::SelectionAnchor> {
        let content = &self.tab().content;
        if content.mode != ContentMode::Preview || !content.show_line_numbers {
            return None;
        }
        let identity = content.identity.as_ref()?;
        let path = identity.path();
        let language = path
            .extension()
            .and_then(|ext| ext.to_str())
            .and_then(crate::send_agent::fence_language);
        Some(crate::send_agent::SelectionAnchor {
            path: path.display().to_string(),
            start_line: start.line + 1,
            end_line: end.line + 1,
            language,
            gutter: true,
        })
    }

    /// Anchor for a unified-diff selection (file from the enclosing
    /// `diff --git` header, new-side line numbers from hunk annotations).
    fn diff_selection_anchor(
        &self,
        start_line: usize,
        end_line: usize,
    ) -> Option<crate::send_agent::SelectionAnchor> {
        let content = &self.tab().content;
        let lines = &content.lines;
        // File owning the selection start: nearest `diff --git` header above.
        let header_index = lines[..=start_line]
            .iter()
            .rposition(|line| line.starts_with("diff --git "))?;
        let path = diff_header_target_path(&lines[header_index])?;
        // A range crossing a later file header belongs to more than one file.
        if lines
            .iter()
            .take(end_line + 1)
            .skip(start_line + 1)
            .any(|line| line.starts_with("diff --git "))
        {
            return None;
        }

        // New-file line numbers from the hunk annotations (additions and
        // context carry them; deletions do not).
        let new_line_at = |index: usize| {
            content
                .diff_lines
                .get(index)
                .and_then(|annotation| annotation.new_line)
        };
        let (start, finish) = match (
            (start_line..=end_line).find_map(new_line_at),
            (start_line..=end_line).rev().find_map(new_line_at),
        ) {
            (Some(first), Some(last)) => (first, last),
            // Pure-deletion selection: resolve position from the enclosing
            // hunk header's new-file start.
            _ => {
                let new_start = lines[..=start_line]
                    .iter()
                    .rev()
                    .find(|line| line.starts_with("@@ "))
                    .and_then(|header| parse_hunk_starts(header))
                    .map(|(_old, new)| new)?;
                (new_start, new_start)
            }
        };

        Some(crate::send_agent::SelectionAnchor {
            path,
            start_line: start,
            end_line: finish,
            language: Some("diff"),
            gutter: false,
        })
    }

    fn close_send_to_agent_picker(&mut self) {
        self.send_to_agent.close();
        self.send_to_agent_requests.invalidate();
    }

    fn handle_send_to_agent_picker_key(&mut self, key: KeyEvent) {
        // Annotation drafting owns printable keys: the picker opens with the
        // input focused, so typing goes straight into the note. Agent rows are
        // reached with the arrow keys only (arrows never collide with text).
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => self.close_send_to_agent_picker(),
            (KeyCode::Down, _) => self.send_to_agent.move_selection(1),
            (KeyCode::Up, _) => self.send_to_agent.move_selection(-1),
            (KeyCode::Tab, KeyModifiers::NONE) => {
                self.send_to_agent.cycle_template();
            }
            (KeyCode::Backspace, _) => self.send_to_agent.annotation_backspace(),
            (KeyCode::Left, _) => self.send_to_agent.annotation_move_caret(-1),
            (KeyCode::Right, _) => self.send_to_agent.annotation_move_caret(1),
            (KeyCode::Home, _) => self.send_to_agent.annotation_home(),
            (KeyCode::End, _) => self.send_to_agent.annotation_end(),
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if matches!(
                    self.send_to_agent.phase,
                    crate::send_agent::SendPhase::Picking
                ) =>
            {
                self.send_to_agent.insert_annotation_char(ch);
            }
            (KeyCode::Enter, _) => self.accept_send_to_agent_selection(),
            _ => {}
        }
    }

    fn accept_send_to_agent_selection(&mut self) {
        if !matches!(
            self.send_to_agent.phase,
            crate::send_agent::SendPhase::Picking
        ) {
            return;
        }
        let Some(target) = self.send_to_agent.selected_target().cloned() else {
            return;
        };
        let payload = self.send_to_agent.built_payload().text;
        let generation = self.send_to_agent_requests.begin();
        self.send_to_agent.begin_sending(generation);
        self.set_navigation_status(NavigationStatusLevel::Info, "Staging selection…");
        self.runtime
            .request_agent_send(crate::runtime::AgentSendRequest {
                generation,
                pane_id: target.pane_id,
                agent: target.agent,
                payload,
            });
    }

    fn apply_agent_discovery_completion(
        &mut self,
        completion: crate::runtime::AgentDiscoveryCompletion,
    ) {
        if completion.generation != self.send_to_agent.generation {
            return;
        }
        match completion.result {
            Ok(targets) => {
                let has_selectable = targets.iter().any(|target| target.selectable);
                if targets.is_empty() || !has_selectable {
                    self.send_to_agent.close();
                    self.set_navigation_status(
                        NavigationStatusLevel::Info,
                        if targets.is_empty() {
                            "No active agent sessions detected."
                        } else {
                            "Every agent session is blocked; resolve its prompt first."
                        },
                    );
                    return;
                }
                self.send_to_agent
                    .apply_discovery(completion.generation, targets);
            }
            Err(error) => {
                self.send_to_agent.fail_discovery(completion.generation);
                self.set_navigation_status(
                    NavigationStatusLevel::Error,
                    format!("Agent discovery failed: {error}"),
                );
            }
        }
    }

    fn apply_agent_send_completion(&mut self, completion: crate::runtime::AgentSendCompletion) {
        if completion.generation != self.send_to_agent.generation {
            return;
        }
        match completion.result {
            Ok(outcome) => {
                self.send_to_agent.close();
                self.clear_content_selection();
                let message = match outcome.focus_error {
                    None => format!(
                        "Sent {} chars to {} · {}",
                        outcome.chars, outcome.agent, outcome.pane_id
                    ),
                    Some(focus_error) => format!(
                        "Sent {} chars to {} · {} (focus: {focus_error})",
                        outcome.chars, outcome.agent, outcome.pane_id
                    ),
                };
                self.set_navigation_status(NavigationStatusLevel::Info, message);
            }
            Err(error) => {
                self.send_to_agent.close();
                self.set_navigation_status(
                    NavigationStatusLevel::Error,
                    format!("Send failed: {error}"),
                );
            }
        }
    }

    fn request_external_open(&mut self, trigger: ExternalOpenTrigger) {
        let Some((target, label)) = self.current_external_open_target() else {
            self.set_navigation_status(
                NavigationStatusLevel::Info,
                "Select an existing regular file before using system open.",
            );
            return;
        };
        let now = Instant::now();
        if self
            .last_external_opened
            .as_ref()
            .is_some_and(|(opened, at)| {
                opened == &target
                    && now.saturating_duration_since(*at) <= EXTERNAL_OPEN_DEDUP_WINDOW
            })
        {
            self.set_navigation_status(
                NavigationStatusLevel::Info,
                format!("{label} was already handed to the system app."),
            );
            return;
        }

        let pending_matches = self
            .pending_external_open_confirmation
            .as_ref()
            .is_some_and(|pending| {
                pending.target == target && pending.label == label && pending.expires_at > now
            });
        if trigger == ExternalOpenTrigger::Activate && pending_matches {
            self.set_navigation_status(
                NavigationStatusLevel::Info,
                "Unknown file type. Press o or click Open anyway to confirm.",
            );
            return;
        }
        let confirmed_fingerprint = (trigger == ExternalOpenTrigger::ExplicitConfirm)
            .then(|| {
                self.pending_external_open_confirmation
                    .as_ref()
                    .filter(|pending| {
                        pending.target == target
                            && pending.label == label
                            && pending.expires_at > now
                    })
                    .map(|pending| pending.fingerprint.clone())
            })
            .flatten();
        self.pending_external_open_confirmation = None;
        self.pending_terminal_image_preview = None;
        let generation = self.external_open_requests.begin();
        self.runtime.request_external_open(ExternalOpenRequest {
            generation,
            target,
            label: label.clone(),
            confirmed_fingerprint,
        });
        self.set_navigation_status(
            NavigationStatusLevel::Info,
            format!("Checking {label} before opening it with the system app…"),
        );
    }

    fn current_external_open_target(&self) -> Option<(ContentTarget, String)> {
        if self.focused_pane == FocusPane::Content
            && let Some(target) = self.tab().content.source_target.clone()
            && self.tab().content.successful
        {
            let label = self.tab().content.identity.as_ref().map_or_else(
                || self.selected_content_label(),
                ContentIdentity::display_label,
            );
            return Some((target, label));
        }
        self.selected_tree_external_open_target()
            .or_else(|| self.content_external_open_target())
    }

    fn selected_tree_external_open_target(&self) -> Option<(ContentTarget, String)> {
        match self.tree_scope {
            TreeScope::AllFiles => {
                let entry = self.selected_entry()?;
                (!entry.is_dir && entry.exists).then(|| {
                    (
                        ContentTarget::Workspace(entry.relative.clone()),
                        entry.relative.display().to_string(),
                    )
                })
            }
            TreeScope::GitChanges => {
                let row = self.selected_git_row()?;
                let GitRowKind::Change(change) = &row.kind else {
                    return None;
                };
                row.exists
                    .then(|| (ContentTarget::Repository(change.clone()), row.label.clone()))
            }
            #[cfg(feature = "agent-observability")]
            TreeScope::Agents => None,
        }
    }

    fn content_external_open_target(&self) -> Option<(ContentTarget, String)> {
        let target = self.tab().content.source_target.clone()?;
        if !self.tab().content.successful {
            return None;
        }
        let label = self.tab().content.identity.as_ref().map_or_else(
            || self.selected_content_label(),
            ContentIdentity::display_label,
        );
        Some((target, label))
    }

    pub(crate) fn can_open_content_externally(&self) -> bool {
        self.current_external_open_target().is_some()
    }

    pub(crate) fn external_open_confirmation_for_content(&self) -> bool {
        let Some((target, label)) = self.current_external_open_target() else {
            return false;
        };
        self.pending_external_open_confirmation
            .as_ref()
            .is_some_and(|pending| {
                pending.target == target
                    && pending.label == label
                    && pending.expires_at > Instant::now()
            })
    }

    fn confirm_terminal_image_preview(&mut self) {
        let Some(pending) = self.pending_terminal_image_preview.take() else {
            if matches!(self.tab_mut().content.preview_kind, PreviewKind::Image(_)) {
                self.set_navigation_status(
                    NavigationStatusLevel::Info,
                    "Press o first; terminal rendering is offered only when the system default app is unavailable.",
                );
            }
            return;
        };
        if !self.terminal_truecolor_supported {
            self.set_info(vec![
                "Terminal image preview unavailable: TERM=dumb does not support TrueColor."
                    .to_owned(),
                "Select the image again to return to metadata.".to_owned(),
            ]);
            return;
        }

        let terminal_image_size = TerminalImageSize {
            columns: self.ui_regions.content_inner.width.max(1),
            rows: self
                .ui_regions
                .content_inner
                .height
                .saturating_sub(7)
                .max(1),
        };
        let markdown_presentation = self.tab().content.markdown_presentation;
        self.cancel_pending_navigation();
        self.navigation_picker = None;
        self.tab_mut().content.navigation_target_highlight = None;
        let generation = self.begin_active_tab_content_request();
        self.cache_current_folds();
        self.cancel_external_open();
        self.reset_content(ContentMode::Preview);
        self.tab_mut().content.pending_diff_path = None;
        self.tab_mut().content.lines =
            vec![format!("Rendering {} for this terminal…", pending.label)];
        self.runtime.request_content(ContentRequest {
            generation,
            tab_id: self.active_tab.value(),
            kind: ContentKind::Preview,
            purpose: ContentPurpose::Display,
            target: pending.target,
            terminal_image_size: Some(terminal_image_size),
            markdown_presentation,
        });
    }

    fn request_content(&mut self, kind: ContentKind, label: String, target: ContentTarget) -> u64 {
        self.request_content_with_review_path(kind, label, target, None)
    }

    /// Toggle the focused Markdown document between rendered and raw source
    /// presentation (`m`). No-op outside a successful Markdown preview.
    fn toggle_markdown_presentation(&mut self) {
        let pending_toggle = {
            let content = &self.tab().content;
            if content.mode != ContentMode::Preview || content.edit.is_some() || !content.successful
            {
                None
            } else {
                // Gate on the loaded identity's extension, not the resolved
                // provider: a Markdown file that fell back to source (NUL/UTF-8
                // or parser budget) must still allow toggling back.
                let is_markdown = content
                    .identity
                    .as_ref()
                    .is_some_and(|identity| is_markdown_relative(identity.path()));
                let target = if is_markdown {
                    content.source_target.clone()
                } else {
                    None
                };
                target.map(|target| {
                    let label = content
                        .identity
                        .as_ref()
                        .map_or_else(|| "Markdown".to_owned(), ContentIdentity::display_label);
                    (
                        target,
                        label,
                        content.current_diff_path.clone(),
                        content.markdown_presentation.opposite(),
                    )
                })
            }
        };
        let Some((target, label, review_path, next)) = pending_toggle else {
            return;
        };
        self.dispatch_content_request(ContentKind::Preview, label, target, review_path, next);
    }

    /// Footer hint for the `m` toggle, shown only for a loaded Markdown
    /// document outside edit mode.
    pub(crate) fn markdown_presentation_hint(&self) -> Option<&'static str> {
        let content = &self.tab().content;
        if content.mode != ContentMode::Preview || content.edit.is_some() {
            return None;
        }
        let is_markdown = content
            .identity
            .as_ref()
            .is_some_and(|identity| is_markdown_relative(identity.path()));
        if !is_markdown {
            return None;
        }
        Some(match content.markdown_presentation {
            MarkdownPresentation::Rendered => "m source",
            MarkdownPresentation::Source => "m render",
        })
    }

    fn request_reviewable_diff(
        &mut self,
        label: String,
        target: ContentTarget,
        review_path: RepoPath,
    ) -> u64 {
        self.request_content_with_review_path(ContentKind::Diff, label, target, Some(review_path))
    }

    fn request_content_with_review_path(
        &mut self,
        kind: ContentKind,
        label: String,
        target: ContentTarget,
        review_path: Option<RepoPath>,
    ) -> u64 {
        let presentation = self.presentation_for_new_request(&target);
        self.dispatch_content_request(kind, label, target, review_path, presentation)
    }

    /// Decide the Markdown presentation for a fresh content request. Markdown
    /// always opens in raw source by default (accurate selection, line
    /// numbers, and send-to-agent anchors); `m` switches the currently loaded
    /// document to the rendered view for that viewing session. A request that
    /// re-addresses the document already in view (including d/p round-trips,
    /// where the Diff snapshot carries no identity) reuses the current choice,
    /// so reloading a rendered document does not silently flip back to source.
    /// Non-Markdown files ignore the value.
    fn presentation_for_new_request(&self, target: &ContentTarget) -> MarkdownPresentation {
        let same_document = self
            .tab()
            .content
            .markdown_presentation_identity
            .as_ref()
            .is_some_and(|identity| self.target_matches_identity(target, identity));
        if same_document {
            self.tab().content.markdown_presentation
        } else {
            MarkdownPresentation::Source
        }
    }

    /// Whether a new content target addresses the exact same document as a
    /// pinned identity. Repository targets resolve through their owning
    /// repository worktree before re-rooting at the workspace, so a change in a
    /// nested repository (`change.path.relative = README.md`) matches the
    /// workspace-scoped identity (`child/README.md`) instead of comparing two
    /// paths with different bases.
    fn target_matches_identity(&self, target: &ContentTarget, identity: &ContentIdentity) -> bool {
        match (target, identity) {
            (ContentTarget::Workspace(path), ContentIdentity::Workspace(current)) => {
                path == current
            }
            (ContentTarget::Repository(change), ContentIdentity::Workspace(current)) => {
                let Some(graph) = self.repo_graph.as_ref() else {
                    return false;
                };
                let Some(snapshot) = graph.repository(&change.path.repo_id) else {
                    return false;
                };
                let absolute = snapshot.node.worktree.join(&change.path.relative);
                ContentIdentity::from_absolute(&self.root, &absolute)
                    .and_then(|resolved| resolved.workspace_path().map(|path| path == current))
                    .unwrap_or(false)
            }
            (
                ContentTarget::Dependency { root, relative, .. },
                ContentIdentity::Dependency {
                    root: current_root,
                    relative: current_relative,
                    ..
                },
            ) => root == current_root && relative == current_relative,
            _ => false,
        }
    }

    fn dispatch_content_request(
        &mut self,
        kind: ContentKind,
        label: String,
        target: ContentTarget,
        review_path: Option<RepoPath>,
        presentation: MarkdownPresentation,
    ) -> u64 {
        self.cancel_pending_navigation();
        self.navigation_picker = None;
        self.tab_mut().content.navigation_target_highlight = None;
        let generation = self.begin_active_tab_content_request();
        self.cache_current_folds();
        self.cancel_external_open();
        self.reset_content(match kind {
            ContentKind::Diff => ContentMode::Diff,
            ContentKind::Preview => ContentMode::Preview,
        });
        // reset_content deliberately preserves markdown_presentation; write the
        // resolved presentation after it so toggle/search/navigation requests
        // take effect.
        self.tab_mut().content.markdown_presentation = presentation;
        self.tab_mut().content.pending_diff_path = review_path.map(|path| (generation, path));
        self.tab_mut().content.lines = vec![format!("Loading {label}…")];
        self.runtime.request_content(ContentRequest {
            generation,
            tab_id: self.active_tab.value(),
            kind,
            purpose: ContentPurpose::Display,
            target,
            terminal_image_size: None,
            markdown_presentation: presentation,
        });
        generation
    }

    fn change_for_workspace_path(&self, relative: &Path) -> Option<RepoChange> {
        let absolute = self.root.join(relative);
        self.repo_graph
            .as_ref()?
            .repositories()
            .iter()
            .flat_map(|snapshot| snapshot.changes.iter())
            .find(|change| {
                self.repo_graph
                    .as_ref()
                    .and_then(|graph| graph.repository(&change.path.repo_id))
                    .is_some_and(|snapshot| {
                        snapshot.node.worktree.join(&change.path.relative) == absolute
                    })
            })
            .cloned()
    }

    fn set_navigation_status(&mut self, level: NavigationStatusLevel, message: impl AsRef<str>) {
        let duration = match level {
            NavigationStatusLevel::Info => NAVIGATION_STATUS_INFO,
            NavigationStatusLevel::Error => NAVIGATION_STATUS_ERROR,
        };
        self.navigation_status = Some(NavigationStatus {
            level,
            message: clean_navigation_message(message.as_ref()),
            expires_at: Instant::now() + duration,
        });
    }

    fn next_navigation_generation(&mut self) -> u64 {
        self.navigation_preview_requests.invalidate();
        self.runtime
            .cancel_pending_content_for_tab(self.active_tab.value());
        if let Some(invocation) = self.navigation_invocation.take() {
            self.navigation_runtime.cancel(invocation.generation);
        }
        if let Some(stage) = self.tab_mut().content.pending_navigation_stage.take() {
            self.navigation_runtime.cancel(stage.invocation.generation);
        }
        self.navigation_picker = None;
        self.tab_mut().content.navigation_hover_highlight = None;
        self.navigation_generation = self
            .navigation_generation
            .checked_add(1)
            .expect("navigation generation exhausted");
        self.navigation_status = None;
        self.navigation_generation
    }

    fn cancel_pending_navigation(&mut self) {
        self.navigation_preview_requests.invalidate();
        self.runtime
            .cancel_pending_content_for_tab(self.active_tab.value());
        if let Some(invocation) = self.navigation_invocation.take() {
            self.navigation_runtime.cancel(invocation.generation);
        }
        if let Some(stage) = self.tab_mut().content.pending_navigation_stage.take() {
            self.navigation_runtime.cancel(stage.invocation.generation);
            self.invalidate_active_tab_content_request();
            self.runtime
                .cancel_pending_content_for_tab(self.active_tab.value());
        }
        self.navigation_picker = None;
        self.tab_mut().content.navigation_hover_highlight = None;
        self.navigation_generation = self
            .navigation_generation
            .checked_add(1)
            .expect("navigation generation exhausted");
        self.navigation_status = None;
    }

    fn rebind_navigation_sources_after_refresh(&mut self) {
        let root = self.root.clone();
        let graph = self.repo_graph.clone();
        let preferred = self.active_preferred_server_root();
        let current = self.tab().content.navigation_source.clone();
        let rebound = current.as_deref().and_then(|source| {
            rebind_navigation_source(&root, graph.as_ref(), source).map(|mut source| {
                Self::apply_view_root_preference(&mut source, &root, preferred.as_deref());
                Arc::new(source)
            })
        });
        self.tab_mut().content.navigation_source = rebound;
        if let Some(search) = &mut self.search {
            search.restore.navigation_source = search
                .restore
                .navigation_source
                .as_deref()
                .and_then(|source| {
                    rebind_navigation_source(&root, graph.as_ref(), source).map(Arc::new)
                });
        }
    }

    fn rebind_content_snapshot_navigation(&self, snapshot: &mut ContentSnapshot) {
        let preferred = self.active_preferred_server_root();
        snapshot.navigation_source = snapshot.navigation_source.as_ref().and_then(|source| {
            rebind_navigation_source(&self.root, self.repo_graph.as_ref(), source).map(
                |mut source| {
                    Self::apply_view_root_preference(&mut source, &self.root, preferred.as_deref());
                    source
                },
            )
        });
    }

    /// The active tab's preferred LSP server root: the tab's view root when
    /// it looks like a project boundary. `None` falls back to the global
    /// resolution (deepest nested repository, then the workspace root).
    fn active_preferred_server_root(&self) -> Option<PathBuf> {
        let files = self.tab().files();
        let view_root = files.view_root.as_ref()?;
        if !files.view_root_is_project {
            return None;
        }
        Some(self.root.join(view_root))
    }

    /// Override a navigation source's server root with the tab's view-root
    /// preference, but only when the global resolution fell back to the
    /// workspace root and the preferred root actually contains the document.
    fn apply_view_root_preference(
        source: &mut NavigationSource,
        app_root: &Path,
        preferred: Option<&Path>,
    ) {
        let Some(preferred) = preferred else {
            return;
        };
        if source.server_root == app_root && source.absolute_path.starts_with(preferred) {
            source.server_root = preferred.to_path_buf();
        }
    }

    fn current_navigation_entry(&self) -> Option<NavigationHistoryEntry> {
        let source = self.tab().content.navigation_source.as_ref()?;
        let rows = self.content_visual_rows(self.content_render_width().max(1));
        let effective_scroll = self.effective_content_scroll(rows.len());
        let row = rows.get(effective_scroll);
        let viewport = ContentViewportRestore {
            line: row.map(|row| row.line_index),
            byte_start: row.map_or(0, |row| row.byte_range.start),
            synthetic: row.is_some_and(|row| row.synthetic),
            effective_scroll,
        };
        let point = self.tab().content.navigation_caret.point;
        Some(NavigationHistoryEntry {
            target: NavigationTarget {
                document: source.identity.clone(),
                range: NavigationTargetRange::Source(SourceRange {
                    start: point,
                    end: point,
                }),
            },
            viewport,
        })
    }

    fn request_semantic_navigation(&mut self, operation: NavigationOperation) {
        if self.focused_pane != FocusPane::Content
            || self.tab_mut().content.mode != ContentMode::Preview
        {
            self.set_navigation_status(NavigationStatusLevel::Info, "Focus Preview to navigate.");
            return;
        }
        let Some(source) = self.tab().content.navigation_source.clone() else {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Navigation unavailable: preview is truncated or unsupported.",
            );
            return;
        };
        let generation = self.next_navigation_generation();
        if !source.structure.recognizable_tokens.complete {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Navigation token index is incomplete; refresh Preview.",
            );
            return;
        }
        let Some(token) = source
            .structure
            .recognizable_tokens
            .containing(self.tab_mut().content.navigation_caret.point)
        else {
            self.set_navigation_status(NavigationStatusLevel::Info, "No navigable token at caret.");
            return;
        };
        let Some(mut origin) = self.current_navigation_entry() else {
            return;
        };
        origin.target.range = NavigationTargetRange::Source(token);
        let invocation = NavigationInvocation {
            generation,
            operation,
            source_identity: source.identity.clone(),
            source_version: self.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: self.focused_pane,
            tab_id: self.active_tab,
        };
        let request = NavigationRuntimeRequest {
            generation,
            operation,
            origin: self.tab_mut().content.navigation_caret.point,
            source,
            version: self.tab().content.navigation_document_version,
        };
        self.navigation_invocation = Some(invocation);
        if let Err(error) = self.navigation_runtime.request(request) {
            self.navigation_invocation = None;
            self.set_navigation_status(NavigationStatusLevel::Error, format!("{error:#}"));
            return;
        }
        self.set_navigation_status(
            NavigationStatusLevel::Info,
            match operation {
                NavigationOperation::Definition => "Finding definition…",
                NavigationOperation::References => "Finding references…",
                NavigationOperation::Implementations => "Finding implementations…",
                NavigationOperation::DocumentSymbols => "Finding document symbols…",
            },
        );
    }

    fn open_document_symbols(&mut self) {
        if self.focused_pane != FocusPane::Content
            || self.tab_mut().content.mode != ContentMode::Preview
        {
            self.set_navigation_status(NavigationStatusLevel::Info, "Focus Preview to navigate.");
            return;
        }
        let Some(source) = self.tab().content.navigation_source.clone() else {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Document symbols unavailable for this Preview.",
            );
            return;
        };
        let generation = self.next_navigation_generation();
        if source.structure.symbols_complete && source.structure.symbols.is_empty() {
            self.set_navigation_status(NavigationStatusLevel::Info, "No document symbols found.");
            return;
        }
        let Some(origin) = self.current_navigation_entry() else {
            return;
        };
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::DocumentSymbols,
            source_identity: source.identity.clone(),
            source_version: self.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: self.focused_pane,
            tab_id: self.active_tab,
        };
        if !source.structure.symbols_complete {
            let request = NavigationRuntimeRequest {
                generation,
                operation: NavigationOperation::DocumentSymbols,
                origin: self.tab_mut().content.navigation_caret.point,
                source,
                version: self.tab().content.navigation_document_version,
            };
            self.navigation_invocation = Some(invocation);
            if let Err(error) = self.navigation_runtime.request(request) {
                self.navigation_invocation = None;
                self.set_navigation_status(NavigationStatusLevel::Error, format!("{error:#}"));
                return;
            }
            self.set_navigation_status(NavigationStatusLevel::Info, "Finding document symbols…");
            return;
        }
        let mut depths = HashMap::<SymbolId, usize>::new();
        let results = source
            .structure
            .symbols
            .iter()
            .map(|symbol| {
                let depth = symbol
                    .parent
                    .and_then(|parent| depths.get(&parent).copied())
                    .map_or(0, |depth| depth.saturating_add(1));
                depths.insert(symbol.id, depth);
                let position = source
                    .line_index
                    .to_utf16(symbol.selection_range.start)
                    .unwrap_or_default();
                NavigationPickerItem {
                    target: NavigationTarget {
                        document: source.identity.clone(),
                        range: NavigationTargetRange::Source(symbol.selection_range),
                    },
                    label: format!(
                        "{}{}:{}:{} · {}",
                        "  ".repeat(depth),
                        source.identity.display_label(),
                        position.line.saturating_add(1),
                        position.character.saturating_add(1),
                        symbol.name
                    ),
                    detail: symbol.detail.clone().or_else(|| symbol.container.clone()),
                }
            })
            .collect();
        self.open_navigation_picker("Document Symbols", invocation, results);
    }

    fn apply_document_symbol_completion(&mut self, completion: NavigationDocumentSymbolCompletion) {
        let Some(invocation) = self.navigation_invocation.take() else {
            return;
        };
        if invocation.operation != NavigationOperation::DocumentSymbols
            || completion.generation != invocation.generation
            || completion.source_identity != invocation.source_identity
            || completion.source_version != invocation.source_version
        {
            self.navigation_invocation = Some(invocation);
            return;
        }
        // Resolve the navigation source from the tab that initiated the
        // request, not the currently active tab — the user may have
        // switched tabs while the LSP request was in flight.
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == invocation.tab_id) else {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Document symbol source is no longer available.",
            );
            return;
        };
        let Some(source) = tab.content.navigation_source.as_ref() else {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Document symbol source is no longer available.",
            );
            return;
        };
        let source_version = tab.content.navigation_document_version;
        if source.identity != completion.source_identity
            || source_version != completion.source_version
        {
            // The runtime triple matched the invocation, but the visible
            // document moved on before this reducer turn.
            self.navigation_status = None;
            return;
        }
        if completion.symbols.is_empty() {
            self.set_navigation_status(NavigationStatusLevel::Info, "No document symbols found.");
            return;
        }
        let results = match protocol_symbol_picker_items(source, completion.symbols) {
            Ok(results) => results,
            Err(error) => {
                self.set_navigation_status(
                    NavigationStatusLevel::Error,
                    format!("Invalid document symbol range: {error:#}"),
                );
                return;
            }
        };
        self.open_navigation_picker("Document Symbols", invocation, results);
    }

    fn open_navigation_picker(
        &mut self,
        title: impl Into<String>,
        invocation: NavigationInvocation,
        results: Vec<NavigationPickerItem>,
    ) {
        let groups = navigation_picker_groups(&results);
        let visible_rows = navigation_picker_rows(&groups);
        let mut list_state = ListState::default();
        list_state.select(
            visible_rows
                .iter()
                .position(|row| matches!(row, NavigationPickerRow::Result(_))),
        );
        self.navigation_picker = Some(NavigationPickerState {
            title: title.into(),
            return_focus: invocation.return_focus,
            invocation,
            results,
            groups,
            visible_rows,
            list_state,
            preview: None,
            preview_loading: false,
            preview_error: None,
        });
        self.navigation_invocation = None;
        self.navigation_status = None;
        self.request_navigation_picker_preview();
    }

    fn apply_navigation_completion(&mut self, completion: NavigationRuntimeCompletion) {
        let Some(invocation) = self.navigation_invocation.take() else {
            return;
        };
        if completion.generation != invocation.generation
            || completion.source_identity != invocation.source_identity
            || completion.source_version != invocation.source_version
            || completion.operation != invocation.operation
        {
            self.navigation_invocation = Some(invocation);
            return;
        }
        match completion.result {
            NavigationProtocolResult::Locations(locations) => {
                self.reduce_protocol_locations(invocation, locations);
            }
            NavigationProtocolResult::Unavailable(message) => {
                self.set_navigation_status(NavigationStatusLevel::Error, message);
            }
            NavigationProtocolResult::Failed(message) => {
                self.set_navigation_status(NavigationStatusLevel::Error, message);
            }
            NavigationProtocolResult::Cancelled => {
                self.navigation_status = None;
            }
        }
    }

    fn reduce_protocol_locations(
        &mut self,
        invocation: NavigationInvocation,
        locations: Vec<ProtocolLocation>,
    ) {
        let had_locations = !locations.is_empty();
        // Resolve the navigation source from the tab that initiated the
        // navigation, not the currently active tab — the user may have
        // switched tabs while the LSP request was in flight.
        let source_server_root = self
            .tabs
            .iter()
            .find(|tab| tab.id == invocation.tab_id)
            .and_then(|tab| tab.content.navigation_source.as_ref())
            .filter(|source| source.identity == invocation.source_identity)
            .map(|source| source.server_root.clone());
        let mut targets: Vec<_> = locations
            .into_iter()
            .filter_map(|location| {
                let document = match lsp_uri_to_navigation_target(&location.uri, &self.root).ok()? {
                    NavigationFileTarget::Workspace(absolute) => {
                        ContentIdentity::from_absolute(&self.root, &absolute)?
                    }
                    NavigationFileTarget::Dependency(dependency) => {
                        let absolute = dependency.root.join(&dependency.relative);
                        ContentIdentity::dependency(
                            dependency.root,
                            &absolute,
                            source_server_root.clone()?,
                        )?
                    }
                };
                Some(NavigationTarget {
                    document,
                    range: NavigationTargetRange::Utf16(location.range),
                })
            })
            .collect();
        targets.sort_by(|left, right| {
            navigation_target_sort_key(left).cmp(&navigation_target_sort_key(right))
        });
        targets.dedup();
        if targets.is_empty() {
            self.set_navigation_status(
                if had_locations {
                    NavigationStatusLevel::Error
                } else {
                    NavigationStatusLevel::Info
                },
                if had_locations {
                    "Navigation target is outside the opened workspace or unsafe."
                } else {
                    match invocation.operation {
                        NavigationOperation::Definition => "No definition found.",
                        NavigationOperation::References => "No references found.",
                        NavigationOperation::Implementations => "No implementations found.",
                        NavigationOperation::DocumentSymbols => "No document symbols found.",
                    }
                },
            );
            return;
        }
        let items = targets
            .into_iter()
            .map(|target| NavigationPickerItem {
                label: navigation_target_label(&target),
                target,
                detail: None,
            })
            .collect::<Vec<_>>();
        let direct = invocation.operation == NavigationOperation::Definition && items.len() == 1;
        if direct {
            // Route the direct navigation to the tab that initiated it,
            // not the currently active tab.  Save and restore both
            // active_tab and tree_scope so commit_navigation_reveal's
            // scope switch does not leak to the tab the user switched to.
            if !self.tabs.iter().any(|tab| tab.id == invocation.tab_id) {
                return;
            }
            let original_tab = self.active_tab;
            let original_scope = self.tree_scope;
            self.active_tab = invocation.tab_id;
            self.accept_navigation_target(invocation, items[0].target.clone());
            self.active_tab = original_tab;
            if self.tree_scope != original_scope {
                self.apply_tree_scope(original_scope);
            }
        } else {
            let title = match invocation.operation {
                NavigationOperation::Definition => "Definitions",
                NavigationOperation::References => "References",
                NavigationOperation::Implementations => "Implementations",
                NavigationOperation::DocumentSymbols => "Document Symbols",
            };
            self.open_navigation_picker(title, invocation, items);
        }
    }

    fn accept_navigation_target(
        &mut self,
        invocation: NavigationInvocation,
        target: NavigationTarget,
    ) {
        if self
            .tab()
            .content
            .navigation_source
            .as_ref()
            .is_some_and(|source| source.identity == target.document)
        {
            let Some(range) = self.resolve_target_in_current_document(&target) else {
                self.set_navigation_status(
                    NavigationStatusLevel::Error,
                    "Navigation target range is invalid.",
                );
                return;
            };
            self.commit_navigation_reveal(&invocation, target.document.clone(), range);
            return;
        }
        let content_generation = self.begin_active_tab_content_request();
        // Semantic navigation carries source coordinates and installs a source
        // navigation snapshot, so Markdown targets must load in source view.
        if is_markdown_relative(target.document.path()) {
            self.tab_mut().content.markdown_presentation = MarkdownPresentation::Source;
        }
        self.runtime.request_content(ContentRequest {
            generation: content_generation,
            tab_id: self.active_tab.value(),
            kind: ContentKind::Preview,
            purpose: ContentPurpose::NavigationStage {
                navigation_generation: invocation.generation,
            },
            target: content_target_for_navigation(&target.document),
            terminal_image_size: None,
            markdown_presentation: MarkdownPresentation::Source,
        });
        self.tab_mut().content.pending_navigation_stage = Some(PendingNavigationStage {
            invocation,
            content_generation,
            target,
            tab_id: self.active_tab,
        });
        self.navigation_picker = None;
        self.set_navigation_status(NavigationStatusLevel::Info, "Loading navigation target…");
    }

    fn resolve_target_in_current_document(&self, target: &NavigationTarget) -> Option<SourceRange> {
        let source = self.tab().content.navigation_source.as_ref()?;
        if source.identity != target.document {
            return None;
        }
        match target.range.clone() {
            NavigationTargetRange::Source(range) => source
                .line_index
                .to_utf16(range.start)
                .and_then(|_| source.line_index.to_utf16(range.end))
                .ok()
                .map(|_| range),
            NavigationTargetRange::Utf16(range) => source.line_index.range_from_utf16(range).ok(),
        }
    }

    fn apply_navigation_stage_completion(
        &mut self,
        tab_id: TabId,
        navigation_generation: u64,
        content_generation: u64,
        result: Result<ContentSnapshot, String>,
    ) {
        let Some(stage) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.content.pending_navigation_stage.take())
        else {
            return;
        };
        if stage.invocation.generation != navigation_generation
            || stage.content_generation != content_generation
            || self.navigation_generation != navigation_generation
        {
            return;
        }
        // If the requesting tab was closed, discard the completion.
        if !self.tabs.iter().any(|tab| tab.id == stage.tab_id) {
            return;
        }
        let mut snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.set_navigation_status(
                    NavigationStatusLevel::Error,
                    format!("Unable to load navigation target: {error}"),
                );
                return;
            }
        };
        self.rebind_content_snapshot_navigation(&mut snapshot);
        let Some(source) = snapshot.navigation_source.as_ref() else {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Navigation target preview is truncated or unsupported.",
            );
            return;
        };
        if source.identity != stage.target.document {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Navigation target identity changed while loading.",
            );
            return;
        }
        let range = match stage.target.range.clone() {
            NavigationTargetRange::Source(range) => source
                .line_index
                .to_utf16(range.start)
                .and_then(|_| source.line_index.to_utf16(range.end))
                .map(|_| range),
            NavigationTargetRange::Utf16(range) => source.line_index.range_from_utf16(range),
        };
        let Ok(range) = range else {
            self.set_navigation_status(
                NavigationStatusLevel::Error,
                "Navigation target range is invalid.",
            );
            return;
        };
        // Bind the navigation stage completion to the tab that initiated it.
        let original_tab = self.active_tab;
        let original_scope = self.tree_scope;
        if stage.tab_id != original_tab && self.tabs.iter().any(|tab| tab.id == stage.tab_id) {
            self.active_tab = stage.tab_id;
        }
        self.install_navigation_snapshot(snapshot);
        self.commit_navigation_reveal(&stage.invocation, stage.target.document, range);
        self.active_tab = original_tab;
        self.tree_scope = original_scope;
    }

    fn install_navigation_snapshot(&mut self, snapshot: ContentSnapshot) {
        self.cache_current_folds();
        self.cancel_external_open();
        self.reset_content(ContentMode::Preview);
        let cached = snapshot
            .identity
            .as_ref()
            .map_or_else(HashSet::new, |identity| self.cached_folds(identity));
        self.tab_mut().content.provider = snapshot.provider;
        self.tab_mut().content.preview_kind = snapshot.preview_kind;
        self.tab_mut().content.source_target = snapshot.source_target;
        self.tab_mut().content.lines = snapshot.lines;
        self.tab_mut().content.highlights = snapshot.highlights;
        self.tab_mut().content.show_line_numbers = snapshot.show_line_numbers;
        self.tab_mut().content.identity = snapshot.identity;
        // Semantic navigation always installs source-coordinate content (the
        // stage request forces MarkdownPresentation::Source). Keep the anchor
        // in sync with the same rule as the normal completion path so that a
        // later Preview request for the navigated-to Markdown document keeps
        // its presentation instead of treating it as a new file.
        let pin_document = self
            .tab()
            .content
            .identity
            .as_ref()
            .is_some_and(|identity| is_markdown_relative(identity.path()));
        self.tab_mut().content.markdown_presentation_identity = pin_document
            .then(|| self.tab().content.identity.clone())
            .flatten();
        self.tab_mut().content.fold_source = snapshot.fold_source;
        self.tab_mut().content.fold_regions = snapshot.fold_regions;
        self.tab_mut().content.structure = snapshot.structure;
        let preferred = self.active_preferred_server_root();
        self.tab_mut().content.navigation_source = snapshot.navigation_source.map(|mut source| {
            Self::apply_view_root_preference(&mut source, &self.root, preferred.as_deref());
            Arc::new(source)
        });
        let valid_anchors: HashSet<_> = self
            .tab_mut()
            .content
            .fold_regions
            .iter()
            .map(|region| region.anchor)
            .collect();
        self.tab_mut().content.collapsed_folds =
            cached.intersection(&valid_anchors).copied().collect();
        self.tab_mut().content.successful = true;
        self.tab_mut().content.navigation_document_version = DocumentVersion(
            self.tab()
                .content
                .navigation_document_version
                .0
                .checked_add(1)
                .expect("navigation document version exhausted"),
        );
    }

    fn commit_navigation_reveal(
        &mut self,
        invocation: &NavigationInvocation,
        document: ContentIdentity,
        range: SourceRange,
    ) {
        self.reveal_folded_line(range.start.line);
        self.scroll_to_logical_line(range.start.line, range.start.byte);
        if let Some(viewport) = invocation.destination_viewport {
            self.restore_content_viewport(viewport);
        }
        self.tab_mut().content.navigation_caret = NavigationCaret {
            point: range.start,
            preferred_display_column: 0,
        };
        self.tab_mut().content.navigation_target_highlight = Some(range);
        self.focused_pane = FocusPane::Content;
        if let Some(workspace_path) = document.workspace_path() {
            if self.tree_scope != TreeScope::AllFiles {
                self.apply_tree_scope(TreeScope::AllFiles);
            }
            self.reveal_navigation_tree_selection(workspace_path.to_path_buf());
        }
        match invocation.history_intent {
            NavigationHistoryIntent::Jump => {
                push_bounded_history(&mut self.navigation_back, invocation.origin.clone());
                self.navigation_forward.clear();
            }
            NavigationHistoryIntent::Back => {
                self.navigation_back.pop_back();
                push_bounded_history(&mut self.navigation_forward, invocation.origin.clone());
            }
            NavigationHistoryIntent::Forward => {
                self.navigation_forward.pop_back();
                push_bounded_history(&mut self.navigation_back, invocation.origin.clone());
            }
        }
        self.navigation_invocation = None;
        self.tab_mut().content.pending_navigation_stage = None;
        self.navigation_picker = None;
        self.set_navigation_status(NavigationStatusLevel::Info, "Navigation target opened.");
    }

    fn navigate_history(&mut self, intent: NavigationHistoryIntent) {
        let target = match intent {
            NavigationHistoryIntent::Back => self.navigation_back.back(),
            NavigationHistoryIntent::Forward => self.navigation_forward.back(),
            NavigationHistoryIntent::Jump => None,
        }
        .cloned();
        let Some(target) = target else {
            self.set_navigation_status(
                NavigationStatusLevel::Info,
                if intent == NavigationHistoryIntent::Back {
                    "No previous navigation location."
                } else {
                    "No forward navigation location."
                },
            );
            return;
        };
        let Some(source_identity) = self
            .tab()
            .content
            .navigation_source
            .as_ref()
            .map(|source| source.identity.clone())
        else {
            return;
        };
        let Some(origin) = self.current_navigation_entry() else {
            return;
        };
        let generation = self.next_navigation_generation();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::Definition,
            source_identity,
            source_version: self.tab().content.navigation_document_version,
            origin,
            history_intent: intent,
            destination_viewport: Some(target.viewport),
            return_focus: self.focused_pane,
            tab_id: self.active_tab,
        };
        self.accept_navigation_target(invocation, target.target);
    }

    fn handle_navigation_picker_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => self.close_navigation_picker(),
            (KeyCode::Down, _) => self.move_navigation_picker(1),
            (KeyCode::Up, _) => self.move_navigation_picker(-1),
            (KeyCode::PageDown, _) => self.move_navigation_picker(10),
            (KeyCode::PageUp, _) => self.move_navigation_picker(-10),
            (KeyCode::Enter, _) => self.accept_navigation_picker_selection(),
            _ => {}
        }
    }

    fn handle_new_tab_menu_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.new_tab_menu.as_mut() else {
            return;
        };
        let item_count = NewTabMenuState::items().len();
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.new_tab_menu = None;
            }
            (KeyCode::Down, _) => {
                menu.selected = (menu.selected + 1).min(item_count - 1);
            }
            (KeyCode::Up, _) => {
                menu.selected = menu.selected.saturating_sub(1);
            }
            (KeyCode::Enter, _) => {
                let kind = NewTabMenuState::items()[menu.selected];
                self.new_tab_menu = None;
                self.open_tab(kind);
            }
            _ => {}
        }
    }

    fn open_tab_palette(&mut self) {
        let palette = TabPaletteState::new(&self.tabs, &self.all_entries);
        self.tab_palette = Some(palette);
    }

    fn handle_tab_palette_key(&mut self, key: KeyEvent) {
        let Some(palette) = self.tab_palette.as_mut() else {
            return;
        };
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.tab_palette = None;
            }
            (KeyCode::Down, _) => {
                if !palette.items.is_empty() {
                    palette.selected = (palette.selected + 1).min(palette.items.len() - 1);
                }
            }
            (KeyCode::Up, _) => {
                palette.selected = palette.selected.saturating_sub(1);
            }
            (KeyCode::Enter, _) => {
                let Some(item) = palette.items.get(palette.selected).cloned() else {
                    return;
                };
                self.tab_palette = None;
                match item {
                    PaletteItem::Tab { id, .. } => self.activate_tab(id),
                    PaletteItem::File(path) => self.open_file_in_files_tab(path),
                }
            }
            (KeyCode::Backspace, _) => {
                palette.query.pop();
                palette.rebuild(&self.tabs, &self.all_entries);
            }
            (KeyCode::Char(c), KeyModifiers::NONE) => {
                palette.query.push(c);
                palette.rebuild(&self.tabs, &self.all_entries);
            }
            _ => {}
        }
    }

    /// Open a file in the active Files tab, creating one if needed.
    fn open_file_in_files_tab(&mut self, path: PathBuf) {
        // Ensure a Files tab is active.
        let files_tab_id = self
            .tabs
            .iter()
            .find(|tab| tab.kind() == TabKind::Files)
            .map(|tab| tab.id);
        if let Some(id) = files_tab_id {
            self.activate_tab(id);
        } else {
            self.open_tab(TabKind::Files);
        }
        // Reveal and select the file.
        self.reveal_all_files_selection(path);
    }

    fn handle_navigation_picker_mouse_down(&mut self, mouse: MouseEvent) {
        if !contains(self.ui_regions.navigation_results, mouse.column, mouse.row) {
            return;
        }
        let visible_row = usize::from(mouse.row - self.ui_regions.navigation_results.y);
        let (offset, count) = self.navigation_picker.as_ref().map_or((0, 0), |picker| {
            (picker.list_state.offset(), picker.visible_rows.len())
        });
        let index = offset.saturating_add(visible_row);
        if index >= count {
            return;
        }
        if let Some(picker) = self.navigation_picker.as_mut() {
            picker.list_state.select(Some(index));
        }
        // A concrete location has one unambiguous destination, so one click
        // commits it just like Enter. File group headers remain structural
        // controls: selecting one only toggles its expansion.
        self.accept_navigation_picker_selection();
    }

    fn move_navigation_picker(&mut self, delta: isize) {
        let Some(picker) = self.navigation_picker.as_mut() else {
            return;
        };
        if picker.visible_rows.is_empty() {
            return;
        }
        let current = picker.list_state.selected().unwrap_or(0);
        picker.list_state.select(Some(
            current
                .saturating_add_signed(delta)
                .min(picker.visible_rows.len().saturating_sub(1)),
        ));
        self.request_navigation_picker_preview();
    }

    fn accept_navigation_picker_selection(&mut self) {
        let selected = self.navigation_picker.as_ref().and_then(|picker| {
            picker
                .list_state
                .selected()
                .and_then(|index| picker.visible_rows.get(index).copied())
        });
        let Some(selected) = selected else {
            return;
        };
        if let NavigationPickerRow::Group(group_index) = selected {
            if let Some(picker) = self.navigation_picker.as_mut()
                && let Some(group) = picker.groups.get_mut(group_index)
            {
                group.expanded = !group.expanded;
                picker.visible_rows = navigation_picker_rows(&picker.groups);
                picker.list_state.select(
                    picker
                        .visible_rows
                        .iter()
                        .position(|row| *row == NavigationPickerRow::Group(group_index)),
                );
            }
            self.request_navigation_picker_preview();
            return;
        }
        let NavigationPickerRow::Result(result_index) = selected else {
            return;
        };
        self.navigation_preview_requests.invalidate();
        let picker_tab_id = self
            .navigation_picker
            .as_ref()
            .map(|picker| picker.invocation.tab_id);
        if let Some(tab_id) = picker_tab_id {
            self.runtime.cancel_pending_content_for_tab(tab_id.value());
        }
        let Some(picker) = self.navigation_picker.take() else {
            return;
        };
        let Some(item) = picker.results.get(result_index) else {
            return;
        };
        // Route the navigation to the tab that initiated the picker,
        // not the currently active tab — the user may have switched
        // tabs while the picker was open.
        let target_tab = picker.invocation.tab_id;
        if !self.tabs.iter().any(|tab| tab.id == target_tab) {
            return;
        }
        let original_tab = self.active_tab;
        let original_scope = self.tree_scope;
        self.active_tab = target_tab;
        self.accept_navigation_target(picker.invocation, item.target.clone());
        self.active_tab = original_tab;
        if self.tree_scope != original_scope {
            self.apply_tree_scope(original_scope);
        }
    }

    fn close_navigation_picker(&mut self) {
        self.navigation_preview_requests.invalidate();
        let picker_tab_id = self
            .navigation_picker
            .as_ref()
            .map(|picker| picker.invocation.tab_id);
        if let Some(tab_id) = picker_tab_id {
            self.runtime.cancel_pending_content_for_tab(tab_id.value());
        }
        if let Some(picker) = self.navigation_picker.take() {
            self.focused_pane = picker.return_focus;
        }
    }

    fn request_navigation_picker_preview(&mut self) {
        let picker_tab_id = self
            .navigation_picker
            .as_ref()
            .map(|picker| picker.invocation.tab_id);
        let selected_target = self.navigation_picker.as_ref().and_then(|picker| {
            let row = picker
                .list_state
                .selected()
                .and_then(|index| picker.visible_rows.get(index))?;
            let NavigationPickerRow::Result(result_index) = *row else {
                return None;
            };
            picker
                .results
                .get(result_index)
                .map(|item| item.target.clone())
        });
        let Some(target) = selected_target else {
            self.navigation_preview_requests.invalidate();
            if let Some(tab_id) = picker_tab_id {
                self.runtime.cancel_pending_content_for_tab(tab_id.value());
            }
            if let Some(picker) = self.navigation_picker.as_mut() {
                picker.preview = None;
                picker.preview_loading = false;
                picker.preview_error = None;
            }
            return;
        };

        // Resolve the preview from the tab that initiated the picker,
        // not the currently active tab — the user may have switched tabs.
        let picker_has_source = picker_tab_id.is_some_and(|tab_id| {
            self.tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| tab.content.navigation_source.as_ref())
                .is_some_and(|source| source.identity == target.document)
        });
        if picker_has_source {
            self.navigation_preview_requests.invalidate();
            if let Some(tab_id) = picker_tab_id {
                self.runtime.cancel_pending_content_for_tab(tab_id.value());
            }
            let preview = picker_tab_id
                .and_then(|tab_id| self.tabs.iter().find(|tab| tab.id == tab_id))
                .and_then(|tab| {
                    tab.content
                        .navigation_source
                        .as_ref()
                        .filter(|source| source.identity == target.document)
                        .map(|_| (tab, target.clone()))
                })
                .and_then(|(tab, target)| {
                    let source = tab.content.navigation_source.as_ref()?;
                    let range = match target.range.clone() {
                        NavigationTargetRange::Source(range) => source
                            .line_index
                            .to_utf16(range.start)
                            .and_then(|_| source.line_index.to_utf16(range.end))
                            .ok()
                            .map(|_| range),
                        NavigationTargetRange::Utf16(range) => {
                            source.line_index.range_from_utf16(range).ok()
                        }
                    }?;
                    Some(NavigationPickerPreview {
                        path: target.document.display_path(),
                        lines: tab.content.lines.clone(),
                        highlights: tab.content.highlights.clone(),
                        target: range,
                    })
                });
            if let Some(preview) = preview {
                self.install_navigation_picker_preview(preview);
            } else if let Some(picker) = self.navigation_picker.as_mut() {
                picker.preview_loading = false;
                picker.preview_error = Some("Navigation target range is invalid.".to_owned());
                picker.preview = None;
            }
            return;
        }

        let navigation_generation = self
            .navigation_picker
            .as_ref()
            .map(|picker| picker.invocation.generation)
            .unwrap_or_default();
        let generation = self.navigation_preview_requests.begin();
        if let Some(picker) = self.navigation_picker.as_mut() {
            picker.preview = None;
            picker.preview_loading = true;
            picker.preview_error = None;
        }
        self.runtime.request_content(ContentRequest {
            generation,
            tab_id: picker_tab_id.map_or(0, |id| id.value()),
            kind: ContentKind::Preview,
            purpose: ContentPurpose::NavigationPreview {
                navigation_generation,
            },
            target: content_target_for_navigation(&target.document),
            terminal_image_size: None,
            markdown_presentation: MarkdownPresentation::Source,
        });
    }

    fn apply_navigation_preview_completion(
        &mut self,
        navigation_generation: u64,
        result: Result<ContentSnapshot, String>,
    ) {
        let selected_target = self.navigation_picker.as_ref().and_then(|picker| {
            (picker.invocation.generation == navigation_generation)
                .then_some(picker)
                .and_then(|picker| {
                    let row = picker
                        .list_state
                        .selected()
                        .and_then(|index| picker.visible_rows.get(index))?;
                    let NavigationPickerRow::Result(result_index) = *row else {
                        return None;
                    };
                    picker
                        .results
                        .get(result_index)
                        .map(|item| item.target.clone())
                })
        });
        let Some(target) = selected_target else {
            return;
        };
        let preview = match result {
            Ok(mut snapshot) => {
                self.rebind_content_snapshot_navigation(&mut snapshot);
                let Some(source) = snapshot
                    .navigation_source
                    .as_ref()
                    .filter(|source| source.identity == target.document)
                else {
                    if let Some(picker) = self.navigation_picker.as_mut() {
                        picker.preview_loading = false;
                        picker.preview_error =
                            Some("Preview has no safe navigation source.".to_owned());
                    }
                    return;
                };
                let range = match target.range.clone() {
                    NavigationTargetRange::Source(range) => source
                        .line_index
                        .to_utf16(range.start)
                        .and_then(|_| source.line_index.to_utf16(range.end))
                        .map(|_| range),
                    NavigationTargetRange::Utf16(range) => {
                        source.line_index.range_from_utf16(range)
                    }
                };
                let Ok(range) = range else {
                    if let Some(picker) = self.navigation_picker.as_mut() {
                        picker.preview_loading = false;
                        picker.preview_error =
                            Some("Navigation target range is invalid.".to_owned());
                    }
                    return;
                };
                NavigationPickerPreview {
                    path: target.document.display_path(),
                    lines: snapshot.lines,
                    highlights: snapshot.highlights,
                    target: range,
                }
            }
            Err(error) => {
                if let Some(picker) = self.navigation_picker.as_mut() {
                    picker.preview_loading = false;
                    picker.preview_error = Some(clean_navigation_message(&error));
                }
                return;
            }
        };
        self.install_navigation_picker_preview(preview);
    }

    fn install_navigation_picker_preview(&mut self, preview: NavigationPickerPreview) {
        if let Some(picker) = self.navigation_picker.as_mut() {
            let selected_result = picker
                .list_state
                .selected()
                .and_then(|index| picker.visible_rows.get(index))
                .and_then(|row| match row {
                    NavigationPickerRow::Result(index) => Some(*index),
                    NavigationPickerRow::Group(_) => None,
                });
            if let Some(item) = selected_result.and_then(|index| picker.results.get_mut(index))
                && item.detail.is_none()
            {
                item.detail = navigation_preview_summary(&preview);
            }
            picker.preview = Some(preview);
            picker.preview_loading = false;
            picker.preview_error = None;
        }
    }

    fn apply_content_completion(&mut self, completion: ContentCompletion) {
        let ContentCompletion {
            generation,
            tab_id,
            kind,
            purpose,
            result,
        } = completion;
        // 编辑态守卫：目标 tab 有活跃编辑会话时丢弃 completion（防 stale 覆盖编辑缓冲）
        if let Some(tab) = self.tabs.iter().find(|t| t.id == TabId(tab_id))
            && tab.content.edit.is_some()
        {
            return;
        }
        if let ContentPurpose::NavigationPreview {
            navigation_generation,
        } = purpose
        {
            if self.navigation_preview_requests.accept(generation) {
                self.apply_navigation_preview_completion(navigation_generation, result);
            }
            return;
        }
        // The completion carries the tab identity of the initiator.
        let tab_id = TabId(tab_id);
        if !self.accept_content_completion(tab_id, generation) {
            return;
        }
        if let ContentPurpose::NavigationStage {
            navigation_generation,
        } = purpose
        {
            self.apply_navigation_stage_completion(
                tab_id,
                navigation_generation,
                generation,
                result,
            );
            return;
        }
        // The completion carries the tab identity of the initiator, so
        // switching tabs mid-flight does not overwrite the wrong tab's content.
        let original_tab = self.active_tab;
        if !self.tabs.iter().any(|tab| tab.id == tab_id) {
            // The requesting tab was closed before the completion arrived.
            // Its ContentState (including pending_diff_path) is gone with it.
            return;
        }
        self.active_tab = tab_id;
        let mode = match kind {
            ContentKind::Diff => ContentMode::Diff,
            ContentKind::Preview => ContentMode::Preview,
        };
        let completed_diff_path = self
            .tab_mut()
            .content
            .pending_diff_path
            .take()
            .filter(|(pending_generation, _)| *pending_generation == generation)
            .map(|(_, path)| path);
        let pending_preview_find = self.preview_find.take();
        self.reset_content(mode);
        match result {
            Ok(mut snapshot) => {
                self.rebind_content_snapshot_navigation(&mut snapshot);
                let cached = snapshot
                    .identity
                    .as_ref()
                    .map_or_else(HashSet::new, |identity| self.cached_folds(identity));
                self.tab_mut().content.provider = snapshot.provider;
                self.tab_mut().content.preview_kind = snapshot.preview_kind;
                self.tab_mut().content.source_target = snapshot.source_target;
                self.tab_mut().content.lines = snapshot.lines;
                self.tab_mut().content.highlights = snapshot.highlights;
                self.tab_mut().content.identity = snapshot.identity;
                self.tab_mut().content.fold_source = snapshot.fold_source;
                // Maintain the independent Markdown presentation anchor so
                // the current choice survives a later Diff view (which loads
                // with no identity). Every successful Markdown preview is
                // anchored (source default or a rendered `m` toggle);
                // non-Markdown results, including opening a different
                // document, release the anchor.
                if mode == ContentMode::Preview {
                    let pin_document = self
                        .tab()
                        .content
                        .identity
                        .as_ref()
                        .is_some_and(|identity| is_markdown_relative(identity.path()));
                    self.tab_mut().content.markdown_presentation_identity = pin_document
                        .then(|| self.tab().content.identity.clone())
                        .flatten();
                }
                self.tab_mut().content.fold_regions = snapshot.fold_regions;
                self.tab_mut().content.structure = snapshot.structure;
                self.tab_mut().content.navigation_source = snapshot.navigation_source.map(Arc::new);
                self.tab_mut().content.navigation_document_version = DocumentVersion(
                    self.tab()
                        .content
                        .navigation_document_version
                        .0
                        .checked_add(1)
                        .expect("navigation document version exhausted"),
                );
                let valid_anchors: HashSet<_> = self
                    .tab()
                    .content
                    .fold_regions
                    .iter()
                    .map(|region| region.anchor)
                    .collect();
                self.tab_mut().content.collapsed_folds =
                    cached.intersection(&valid_anchors).copied().collect();
                self.tab_mut().content.successful = true;
                self.tab_mut().content.show_line_numbers =
                    mode == ContentMode::Diff || snapshot.show_line_numbers;
                self.tab_mut().content.diff_lines = if mode == ContentMode::Diff {
                    annotate_diff(&self.tab_mut().content.lines)
                } else {
                    Vec::new()
                };
                if mode == ContentMode::Diff {
                    self.tab_mut().content.current_diff_path = completed_diff_path;
                }
                let search_target = self
                    .search_preview_target
                    .take()
                    .filter(|target| target.generation == generation);
                if let Some(target) = search_target.as_ref() {
                    let line_index = target.line_number.saturating_sub(1);
                    let lines_len = self.tab().content.lines.len();
                    if let Some(line) = self.tab().content.lines.get(line_index)
                        && target.byte_range.end <= line.len()
                    {
                        if self.tab().content.highlights.len() < lines_len {
                            self.tab_mut()
                                .content
                                .highlights
                                .resize_with(lines_len, Vec::new);
                        }
                        self.tab_mut().content.highlights[line_index].push(HighlightSpan {
                            range: target.byte_range.clone(),
                            kind: HighlightKind::Search,
                        });
                        self.reveal_folded_line(line_index);
                        self.scroll_to_logical_line(line_index, target.byte_range.start);
                    }
                }
                if self
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("content failed:"))
                {
                    self.last_error = None;
                }
                if mode == ContentMode::Preview {
                    self.tab_mut().content.navigation_caret = NavigationCaret {
                        point: first_navigation_point(&self.tab_mut().content.lines),
                        preferred_display_column: 0,
                    };
                    self.preview_find = pending_preview_find;
                    if search_target.is_none() {
                        if self.preview_find.is_some() {
                            self.rebuild_preview_find();
                        } else {
                            self.scroll_to_logical_line(0, 0);
                        }
                    }
                }
            }
            Err(error) => {
                self.tab_mut().content.lines = vec![match kind {
                    ContentKind::Diff => format!("Unable to load diff: {error}"),
                    ContentKind::Preview => format!("Unable to preview file: {error}"),
                }];
                self.last_error = Some(format!("content failed: {error}"));
            }
        }
        self.active_tab = original_tab;
    }

    fn apply_external_open_completion(&mut self, completion: ExternalOpenCompletion) {
        let ExternalOpenCompletion {
            generation,
            target,
            label,
            result,
        } = completion;
        if !self.external_open_requests.accept(generation) {
            return;
        }
        match result {
            Ok(ExternalOpenOutcome::Opened) => {
                self.last_external_opened = Some((target, Instant::now()));
                self.pending_external_open_confirmation = None;
                self.set_navigation_status(
                    NavigationStatusLevel::Info,
                    format!("Opened {label} with the system default app."),
                );
            }
            Ok(ExternalOpenOutcome::ConfirmationRequired {
                fingerprint,
                detected,
            }) => {
                self.pending_external_open_confirmation = Some(PendingExternalOpenConfirmation {
                    target,
                    label: label.clone(),
                    fingerprint,
                    expires_at: Instant::now() + EXTERNAL_OPEN_CONFIRM_WINDOW,
                });
                self.set_navigation_status(
                    NavigationStatusLevel::Info,
                    format!(
                        "{label} is {detected}; press o again or click Open anyway within 15s."
                    ),
                );
            }
            Ok(ExternalOpenOutcome::Unavailable {
                reason,
                image_fallback,
            })
            | Ok(ExternalOpenOutcome::Failed {
                reason,
                image_fallback,
            }) if image_fallback => {
                let reason = clean_navigation_message(&reason);
                self.set_info(vec![
                    format!("System default app unavailable: {reason}."),
                    String::new(),
                    "Press i to preview in this terminal using TrueColor half-block pixels."
                        .to_owned(),
                    "Rendering quality depends on the terminal. Press Esc to cancel.".to_owned(),
                ]);
                self.pending_terminal_image_preview =
                    Some(PendingTerminalImagePreview { target, label });
            }
            Ok(ExternalOpenOutcome::Unavailable { reason, .. })
            | Ok(ExternalOpenOutcome::Failed { reason, .. }) => {
                self.set_navigation_status(
                    NavigationStatusLevel::Error,
                    format!(
                        "System default app unavailable: {}",
                        clean_navigation_message(&reason)
                    ),
                );
            }
            Err(error) => {
                self.pending_external_open_confirmation = None;
                self.set_navigation_status(
                    NavigationStatusLevel::Error,
                    format!("System open blocked: {}", clean_navigation_message(&error)),
                );
            }
        }
    }

    fn reset_content(&mut self, mode: ContentMode) {
        self.preview_find = None;
        self.tab_mut().content.scroll = 0;
        self.tab_mut().content.horizontal_scroll = 0;
        self.clear_content_selection();
        self.clipboard_status = None;
        self.tab_mut().content.mode = mode;
        self.tab_mut().content.provider = None;
        self.tab_mut().content.preview_kind = PreviewKind::Text;
        self.tab_mut().content.source_target = None;
        self.tab_mut().content.highlights.clear();
        self.tab_mut().content.show_line_numbers = false;
        self.tab_mut().content.diff_lines.clear();
        self.tab_mut().content.current_diff_path = None;
        self.tab_mut().content.identity = None;
        self.tab_mut().content.fold_source = FoldSource::None;
        self.tab_mut().content.fold_regions.clear();
        self.tab_mut().content.structure = StructureSnapshot::unavailable();
        self.tab_mut().content.navigation_source = None;
        self.tab_mut().content.navigation_hover_highlight = None;
        self.tab_mut().content.navigation_target_highlight = None;
        self.tab_mut().content.collapsed_folds.clear();
        self.tab_mut().content.cursor_line = 0;
        self.tab_mut().content.successful = false;
    }

    fn set_info(&mut self, lines: Vec<String>) {
        self.cancel_pending_navigation();
        self.invalidate_active_tab_content_request();
        self.runtime
            .cancel_pending_content_for_tab(self.active_tab.value());
        self.tab_mut().content.pending_diff_path = None;
        self.cache_current_folds();
        self.cancel_external_open();
        self.reset_content(ContentMode::Info);
        self.tab_mut().content.lines = lines;
    }

    fn cancel_external_open(&mut self) {
        self.external_open_requests.invalidate();
        self.runtime.cancel_pending_external_open();
        self.pending_terminal_image_preview = None;
        self.pending_external_open_confirmation = None;
    }

    fn toggle_current_diff_review(&mut self) {
        let Some(path) = self.tab().content.current_diff_path.clone() else {
            return;
        };
        let Some(version) = self
            .repo_graph
            .as_ref()
            .and_then(|graph| graph.change_details(&path))
            .map(|details| details.version.clone())
        else {
            return;
        };
        if self.reviewed_change_versions.get(&path) == Some(&version) {
            self.reviewed_change_versions.remove(&path);
        } else {
            self.reviewed_change_versions.insert(path, version);
        }
    }
}

fn first_navigation_point(lines: &[String]) -> SourcePosition {
    first_navigation_point_on_line(lines, 0)
}

fn protocol_symbol_picker_items(
    source: &NavigationSource,
    symbols: Vec<ProtocolDocumentSymbol>,
) -> Result<Vec<NavigationPickerItem>> {
    let mut depths = Vec::<usize>::with_capacity(symbols.len());
    symbols
        .into_iter()
        .enumerate()
        .map(|(index, symbol)| {
            let depth = symbol
                .parent
                .and_then(|parent| (parent < index).then_some(parent))
                .and_then(|parent| depths.get(parent).copied())
                .map_or(0, |depth| depth.saturating_add(1));
            depths.push(depth);
            let position = source.line_index.to_utf16(symbol.selection_range.start)?;
            Ok(NavigationPickerItem {
                target: NavigationTarget {
                    document: source.identity.clone(),
                    range: NavigationTargetRange::Source(symbol.selection_range),
                },
                label: format!(
                    "{}{}:{}:{} · {}",
                    "  ".repeat(depth),
                    source.identity.display_label(),
                    position.line.saturating_add(1),
                    position.character.saturating_add(1),
                    symbol.name
                ),
                detail: symbol.detail.or(symbol.container),
            })
        })
        .collect()
}

fn first_navigation_point_on_line(lines: &[String], line: usize) -> SourcePosition {
    let byte = lines
        .get(line)
        .and_then(|text| {
            text.char_indices()
                .find(|(_, character)| !character.is_whitespace())
                .map(|(byte, _)| byte)
        })
        .unwrap_or(0);
    SourcePosition { line, byte }
}

fn navigation_target_sort_key(target: &NavigationTarget) -> (PathBuf, u32, u32, u32, u32) {
    let (start_line, start_character, end_line, end_character) = match target.range {
        NavigationTargetRange::Utf16(range) => (
            range.start.line,
            range.start.character,
            range.end.line,
            range.end.character,
        ),
        NavigationTargetRange::Source(range) => (
            u32::try_from(range.start.line).unwrap_or(u32::MAX),
            u32::try_from(range.start.byte).unwrap_or(u32::MAX),
            u32::try_from(range.end.line).unwrap_or(u32::MAX),
            u32::try_from(range.end.byte).unwrap_or(u32::MAX),
        ),
    };
    (
        target.document.display_path(),
        start_line,
        start_character,
        end_line,
        end_character,
    )
}

fn content_target_for_navigation(document: &ContentIdentity) -> ContentTarget {
    match document {
        ContentIdentity::Workspace(path) => ContentTarget::Workspace(path.clone()),
        ContentIdentity::Dependency {
            root,
            relative,
            server_root,
        } => ContentTarget::Dependency {
            root: root.clone(),
            relative: relative.clone(),
            server_root: server_root.clone(),
        },
    }
}

/// Whether a path identifies a Markdown document by extension (case
/// insensitive), mirroring the built-in markdown provider's detection.
fn is_markdown_relative(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown"))
}

fn navigation_picker_groups(results: &[NavigationPickerItem]) -> Vec<NavigationPickerGroup> {
    let mut groups = Vec::new();
    let mut start = 0usize;
    while start < results.len() {
        let document = results[start].target.document.clone();
        let path = document.display_path();
        let mut end = start.saturating_add(1);
        while end < results.len() && results[end].target.document == document {
            end = end.saturating_add(1);
        }
        groups.push(NavigationPickerGroup {
            path,
            results: start..end,
            expanded: true,
        });
        start = end;
    }
    groups
}

fn navigation_picker_rows(groups: &[NavigationPickerGroup]) -> Vec<NavigationPickerRow> {
    let mut rows = Vec::new();
    for (group_index, group) in groups.iter().enumerate() {
        rows.push(NavigationPickerRow::Group(group_index));
        if group.expanded {
            rows.extend(group.results.clone().map(NavigationPickerRow::Result));
        }
    }
    rows
}

fn navigation_preview_summary(preview: &NavigationPickerPreview) -> Option<String> {
    let summary = preview.lines.get(preview.target.start.line)?.trim();
    if summary.is_empty() {
        return None;
    }
    let mut bounded = summary.chars().take(120).collect::<String>();
    if summary.chars().count() > 120 {
        bounded.push('…');
    }
    Some(bounded)
}

fn navigation_target_label(target: &NavigationTarget) -> String {
    let (line, column) = match target.range {
        NavigationTargetRange::Utf16(range) => (range.start.line, range.start.character),
        NavigationTargetRange::Source(range) => (
            u32::try_from(range.start.line).unwrap_or(u32::MAX),
            u32::try_from(range.start.byte).unwrap_or(u32::MAX),
        ),
    };
    format!(
        "{}:{}:{}",
        target.document.display_label(),
        line.saturating_add(1),
        column.saturating_add(1)
    )
}

fn push_bounded_history(
    history: &mut VecDeque<NavigationHistoryEntry>,
    entry: NavigationHistoryEntry,
) {
    if history.len() == NAVIGATION_HISTORY_LIMIT {
        history.pop_front();
    }
    history.push_back(entry);
}

fn clean_navigation_message(message: &str) -> String {
    message
        .chars()
        .filter(|character| !character.is_control() && *character != '\u{1b}')
        .take(240)
        .collect()
}

fn search_result(found: SearchMatch) -> SearchResult {
    SearchResult {
        path: found.path,
        is_dir: false,
        line_number: Some(found.line_number),
        line: Some(found.line),
        match_range: Some(found.summary_range),
        source_match_range: Some(found.byte_range),
    }
}

fn file_search_score(path: &Path, query: &str, case_sensitive: bool) -> Option<usize> {
    let raw_path = path.to_string_lossy().replace('\\', "/");
    let raw_name = raw_path.rsplit('/').next().unwrap_or(&raw_path).to_owned();
    let (path, name, query) = if case_sensitive {
        (raw_path, raw_name, query.to_owned())
    } else {
        (
            raw_path.to_lowercase(),
            raw_name.to_lowercase(),
            query.to_lowercase(),
        )
    };
    if name == query {
        return Some(0);
    }
    if name.starts_with(&query) {
        return Some(10 + name.len().saturating_sub(query.len()));
    }
    if let Some(index) = path
        .split('/')
        .position(|component| component.starts_with(&query))
    {
        return Some(30 + index);
    }
    if let Some(index) = path.find(&query) {
        return Some(60 + index);
    }

    let mut query_characters = query.chars();
    let mut wanted = query_characters.next()?;
    let mut first = None;
    let mut matched = 0;
    for (index, character) in path.chars().enumerate() {
        if character != wanted {
            continue;
        }
        first.get_or_insert(index);
        matched += 1;
        let Some(next) = query_characters.next() else {
            let spread = index.saturating_sub(first.unwrap_or(0));
            return Some(100 + spread + path.chars().count().saturating_sub(matched));
        };
        wanted = next;
    }
    None
}

fn byte_index_at_display_column(value: &str, target: usize) -> usize {
    let mut width: usize = 0;
    for (byte, grapheme) in value.grapheme_indices(true) {
        let grapheme_width = UnicodeWidthStr::width(grapheme).max(1);
        if target < width.saturating_add(grapheme_width) {
            return byte;
        }
        width = width.saturating_add(grapheme_width);
    }
    value.len()
}

fn grapheme_bounds_at_column(line: &str, column: usize, tab_origin: usize) -> (usize, usize) {
    let mut display_column: usize = 0;
    for (byte, grapheme) in line.grapheme_indices(true) {
        let width = grapheme_width_at(grapheme, display_column, tab_origin);
        let end = byte + grapheme.len();
        if column < display_column.saturating_add(width) {
            return (byte, end);
        }
        display_column = display_column.saturating_add(width);
    }
    (line.len(), line.len())
}

fn wrap_line_ranges(line: &str, width: usize, tab_origin: usize) -> Vec<Range<usize>> {
    if line.is_empty() {
        return std::iter::once(0..0).collect();
    }

    let width = width.max(1);
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut used_width: usize = 0;
    let mut current_tab_origin = tab_origin;
    for (byte, grapheme) in line.grapheme_indices(true) {
        let mut grapheme_width = grapheme_width_at(grapheme, used_width, current_tab_origin);
        if used_width > 0 && used_width.saturating_add(grapheme_width) > width {
            ranges.push(start..byte);
            start = byte;
            used_width = 0;
            current_tab_origin = 0;
            grapheme_width = grapheme_width_at(grapheme, used_width, current_tab_origin);
        }
        used_width = used_width.saturating_add(grapheme_width);
    }
    ranges.push(start..line.len());
    ranges
}

fn fold_summary(hidden_lines: usize, text_width: usize) -> String {
    let full = format!(" … {hidden_lines} lines");
    if UnicodeWidthStr::width(full.as_str()) <= text_width {
        full
    } else if text_width >= 2 {
        " …".to_owned()
    } else {
        "…".to_owned()
    }
}

pub(crate) fn visual_row_contains_byte(
    row: &ContentVisualRow,
    byte: usize,
    line_len: usize,
) -> bool {
    row.byte_range.start <= byte
        && (byte < row.byte_range.end || (byte == line_len && row.byte_range.end == line_len))
}

fn viewport_row_matches(
    row: &ContentVisualRow,
    line: usize,
    byte: usize,
    synthetic: bool,
    line_len: usize,
) -> bool {
    if row.line_index != line || row.synthetic != synthetic {
        return false;
    }
    if synthetic {
        row.byte_range.start == byte
    } else {
        visual_row_contains_byte(row, byte, line_len)
    }
}

fn repo_has_activity(snapshot: &RepoSnapshot) -> bool {
    if !snapshot.changes.is_empty() || snapshot.status_error.is_some() {
        return true;
    }
    snapshot
        .node
        .relation
        .as_ref()
        .is_some_and(|relation| match &relation.state {
            RepoRelationState::OrdinaryNested {
                untracked_in_parent,
                tracked_changes_in_parent,
            } => *untracked_in_parent || *tracked_changes_in_parent,
            RepoRelationState::Submodule { parent_change, .. } => {
                parent_change.as_ref().is_some_and(|change| {
                    change.submodule_pointer_changed() || change.submodule_worktree_dirty()
                })
            }
        })
}

fn clipboard_success_status(
    character_count: usize,
    delivery: clipboard::ClipboardDelivery,
) -> String {
    let noun = if character_count == 1 {
        "character"
    } else {
        "characters"
    };
    match delivery {
        clipboard::ClipboardDelivery::NativeConfirmed => {
            format!("Copied {character_count} {noun}")
        }
        clipboard::ClipboardDelivery::TerminalSequenceSent => {
            format!("Sent {character_count} {noun} to terminal clipboard")
        }
    }
}

fn build_git_rows(
    root: &Path,
    graph: &RepoGraph,
    existing_changes: &HashSet<RepoPath>,
    ignored_paths: &HashSet<PathBuf>,
) -> Vec<GitTreeRow> {
    let snapshots: HashMap<RepoId, &RepoSnapshot> = graph
        .repositories()
        .iter()
        .map(|snapshot| (snapshot.node.id.clone(), snapshot))
        .collect();
    let visible: HashSet<RepoId> = graph
        .repositories()
        .iter()
        .map(|snapshot| snapshot.node.id.clone())
        .collect();

    let mut children: HashMap<RepoId, Vec<RepoId>> = HashMap::new();
    let mut roots = Vec::new();
    for id in &visible {
        let parent = snapshots
            .get(id)
            .and_then(|snapshot| snapshot.node.relation.as_ref())
            .map(|relation| relation.parent.clone())
            .filter(|parent| visible.contains(parent));
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(id.clone());
        } else {
            roots.push(id.clone());
        }
    }
    roots.sort();
    for repositories in children.values_mut() {
        repositories.sort();
    }

    let pointer_paths: HashSet<RepoPath> = graph
        .repositories()
        .iter()
        .filter_map(
            |snapshot| match snapshot.node.relation.as_ref()?.state.clone() {
                RepoRelationState::Submodule {
                    parent_change: Some(change),
                    ..
                } => Some(change.path),
                _ => None,
            },
        )
        .collect();
    let change_projection = GitChangeProjection {
        pointer_paths: &pointer_paths,
        existing_changes,
        single_repository: snapshots.len() == 1,
        ignored_paths,
    };

    // Root repositories with a workspace-relative path are grouped by their
    // directory prefixes so the Review view cascades by directory instead of
    // flattening every worktree into one long list. Roots without a
    // workspace-relative path (repositories containing the workspace) stay
    // flat at the top level.
    let mut trie = VirtualTrie::default();
    let mut flat_roots = Vec::new();
    for id in &roots {
        match snapshots[id].node.workspace_relative.as_deref() {
            Some(relative) if !relative.as_os_str().is_empty() => {
                trie.insert(relative, id.clone());
            }
            _ => flat_roots.push(id.clone()),
        }
    }
    trie.compute_counts(&snapshots, &pointer_paths);

    // Attach each discovery error or soft warning to the deepest trie node
    // (directory or repository) that contains its path, so issues render
    // inside their group instead of a flat dump at the bottom of the list.
    // The bool marks soft, skippable warnings (invalid Git markers).
    let mut issues_by_node: HashMap<PathBuf, Vec<(&DiscoveryError, bool)>> = HashMap::new();
    let mut unattached_issues: Vec<(&DiscoveryError, bool)> = Vec::new();
    let reported_issues = graph
        .report()
        .errors
        .iter()
        .map(|error| (error, false))
        .chain(graph.report().warnings.iter().map(|error| (error, true)));
    for (error, warning) in reported_issues {
        if crate::config::is_ignored_error_path(&error.path, ignored_paths) {
            continue;
        }
        match error.path.strip_prefix(root) {
            Ok(relative) if !relative.as_os_str().is_empty() => match trie.deepest_node(relative) {
                Some((node_path, _)) => {
                    issues_by_node
                        .entry(node_path)
                        .or_default()
                        .push((error, warning));
                }
                None => unattached_issues.push((error, warning)),
            },
            _ => unattached_issues.push((error, warning)),
        }
    }

    let mut rows = Vec::new();
    for id in &flat_roots {
        append_repository_rows(
            root,
            id,
            &snapshots,
            &children,
            &change_projection,
            &[],
            None,
            &mut rows,
        );
    }
    let symlink_targets: HashMap<PathBuf, PathBuf> = graph
        .report()
        .symlinks
        .iter()
        .map(|(access, target)| (access.clone(), target.clone()))
        .collect();
    walk_virtual_trie(
        &trie,
        Path::new(""),
        &[],
        root,
        &snapshots,
        &children,
        &change_projection,
        &issues_by_node,
        &symlink_targets,
        &mut rows,
    );
    for (error, warning) in unattached_issues {
        rows.push(issue_row(root, error, warning, None));
    }
    rows
}

/// Prefix tree of root repository workspace-relative paths. Each node is
/// either a pure directory, a repository leaf, or a repository that also
/// contains nested root repositories.
///
/// Component keys are `OsString` (not `String`) so non-UTF-8 path components
/// are preserved; lossy conversion happens only at label rendering time.
#[derive(Default)]
struct VirtualTrie {
    children: BTreeMap<OsString, VirtualTrie>,
    repo: Option<RepoId>,
    repo_count: usize,
    change_count: usize,
}

impl VirtualTrie {
    fn insert(&mut self, relative: &Path, id: RepoId) {
        let components: Vec<OsString> = relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(value) => Some(value.to_os_string()),
                _ => None,
            })
            .collect();
        if components.is_empty() {
            return;
        }
        let mut node = self;
        for component in &components[..components.len() - 1] {
            node = node.children.entry(component.clone()).or_default();
        }
        node.children
            .entry(components[components.len() - 1].clone())
            .or_default()
            .repo = Some(id);
    }

    fn compute_counts(
        &mut self,
        snapshots: &HashMap<RepoId, &RepoSnapshot>,
        pointer_paths: &HashSet<RepoPath>,
    ) {
        self.repo_count = usize::from(self.repo.is_some());
        self.change_count = self
            .repo
            .as_ref()
            .map(|id| {
                snapshots[id]
                    .changes
                    .iter()
                    .filter(|change| !pointer_paths.contains(&change.path))
                    .count()
            })
            .unwrap_or(0);
        for child in self.children.values_mut() {
            child.compute_counts(snapshots, pointer_paths);
            self.repo_count += child.repo_count;
            self.change_count += child.change_count;
        }
    }

    /// Follow `relative`'s components as far as the trie reaches, returning
    /// the deepest node and its workspace-relative path.
    fn deepest_node(&self, relative: &Path) -> Option<(PathBuf, &VirtualTrie)> {
        let mut node = self;
        let mut path = PathBuf::new();
        for component in relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(value) => Some(value),
                _ => None,
            })
        {
            let Some(child) = node.children.get(component) else {
                break;
            };
            path.push(component);
            node = child;
        }
        (!path.as_os_str().is_empty()).then_some((path, node))
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_virtual_trie(
    node: &VirtualTrie,
    node_path: &Path,
    ancestors: &[GitRowIdentity],
    root: &Path,
    snapshots: &HashMap<RepoId, &RepoSnapshot>,
    children: &HashMap<RepoId, Vec<RepoId>>,
    change_projection: &GitChangeProjection<'_>,
    issues_by_node: &HashMap<PathBuf, Vec<(&DiscoveryError, bool)>>,
    symlink_targets: &HashMap<PathBuf, PathBuf>,
    rows: &mut Vec<GitTreeRow>,
) {
    // Directories (nodes with children or no repository) sort before
    // repository leaves, then alphabetically — matching compare_tree_paths.
    let mut entries: Vec<(&OsString, &VirtualTrie)> = node.children.iter().collect();
    entries.sort_by(|(left_name, left), (right_name, right)| {
        let left_is_dir = left.repo.is_none() || !left.children.is_empty();
        let right_is_dir = right.repo.is_none() || !right.children.is_empty();
        right_is_dir
            .cmp(&left_is_dir)
            .then_with(|| left_name.cmp(right_name))
    });
    for (name, child) in entries {
        let child_path = node_path.join(name);
        if let Some(repo_id) = &child.repo {
            let repo_identity = GitRowIdentity::Repository(repo_id.clone());
            append_repository_rows(
                root,
                repo_id,
                snapshots,
                children,
                change_projection,
                ancestors,
                Some(&name.to_string_lossy()),
                rows,
            );
            let mut nested_ancestors = ancestors.to_vec();
            nested_ancestors.push(repo_identity);
            walk_virtual_trie(
                child,
                &child_path,
                &nested_ancestors,
                root,
                snapshots,
                children,
                change_projection,
                issues_by_node,
                symlink_targets,
                rows,
            );
            emit_node_issues(&child_path, &nested_ancestors, root, issues_by_node, rows);
        } else {
            let dir_identity = GitRowIdentity::VirtualDirectory(child_path.clone());
            rows.push(virtual_directory_row(
                child,
                &child_path,
                &name.to_string_lossy(),
                ancestors.len(),
                ancestors,
                symlink_targets.get(&child_path).map(PathBuf::as_path),
            ));
            let mut child_ancestors = ancestors.to_vec();
            child_ancestors.push(dir_identity);
            walk_virtual_trie(
                child,
                &child_path,
                &child_ancestors,
                root,
                snapshots,
                children,
                change_projection,
                issues_by_node,
                symlink_targets,
                rows,
            );
            emit_node_issues(&child_path, &child_ancestors, root, issues_by_node, rows);
        }
    }
}

fn virtual_directory_row(
    node: &VirtualTrie,
    path: &Path,
    name: &str,
    depth: usize,
    ancestors: &[GitRowIdentity],
    symlink_target: Option<&Path>,
) -> GitTreeRow {
    let counts = format!(
        "{} repo{} · {} change{}",
        node.repo_count,
        if node.repo_count == 1 { "" } else { "s" },
        node.change_count,
        if node.change_count == 1 { "" } else { "s" },
    );
    let detail = match symlink_target {
        Some(target) => format!("→ {} · {}", target.display(), counts),
        None => counts,
    };
    GitTreeRow {
        identity: GitRowIdentity::VirtualDirectory(path.to_path_buf()),
        kind: GitRowKind::Directory,
        depth,
        label: name.to_owned(),
        detail,
        status: None,
        exists: true,
        warning: false,
        ancestors: ancestors.to_vec(),
        file_entry: None,
    }
}

fn emit_node_issues(
    node_path: &Path,
    node_ancestors: &[GitRowIdentity],
    root: &Path,
    issues_by_node: &HashMap<PathBuf, Vec<(&DiscoveryError, bool)>>,
    rows: &mut Vec<GitTreeRow>,
) {
    let Some(issues) = issues_by_node.get(node_path) else {
        return;
    };
    for (error, warning) in issues {
        rows.push(issue_row(
            root,
            error,
            *warning,
            Some((node_path, node_ancestors)),
        ));
    }
}

fn repository_graph_is_truncated(graph: &RepoGraph, full_repository_discovery: bool) -> bool {
    graph.report().truncations.iter().any(|truncation| {
        full_repository_discovery || !matches!(truncation, DiscoveryTruncation::DepthLimit { .. })
    })
}

struct GitChangeProjection<'a> {
    pointer_paths: &'a HashSet<RepoPath>,
    existing_changes: &'a HashSet<RepoPath>,
    single_repository: bool,
    ignored_paths: &'a HashSet<PathBuf>,
}

#[allow(clippy::too_many_arguments)]
fn append_repository_rows(
    root: &Path,
    id: &RepoId,
    snapshots: &HashMap<RepoId, &RepoSnapshot>,
    children: &HashMap<RepoId, Vec<RepoId>>,
    changes: &GitChangeProjection<'_>,
    repo_ancestors: &[GitRowIdentity],
    repo_label: Option<&str>,
    rows: &mut Vec<GitTreeRow>,
) {
    let snapshot = snapshots[id];
    let repo_identity = GitRowIdentity::Repository(id.clone());
    let pointer = snapshot
        .node
        .relation
        .as_ref()
        .and_then(|relation| match &relation.state {
            RepoRelationState::Submodule { parent_change, .. } => parent_change.clone(),
            RepoRelationState::OrdinaryNested { .. } => None,
        });
    let direct_count = snapshot
        .changes
        .iter()
        .filter(|change| !changes.pointer_paths.contains(&change.path))
        .count();
    let pointer_count = usize::from(
        pointer
            .as_ref()
            .is_some_and(RepoChange::submodule_pointer_changed),
    );
    // Suppress the status error when the repository path is ignored so the
    // row detail and error count stay consistent with the hidden issue rows.
    let status_error = snapshot
        .status_error
        .as_deref()
        .filter(|_| !crate::config::is_ignored_error_path(id.path(), changes.ignored_paths));
    let detail = repository_detail(snapshot, status_error);
    let label = repo_label
        .map(str::to_owned)
        .unwrap_or_else(|| repository_label(root, snapshot, changes.single_repository));
    rows.push(GitTreeRow {
        identity: repo_identity.clone(),
        kind: GitRowKind::Repository {
            repo_id: id.clone(),
            kind: snapshot.node.kind,
            change_count: direct_count + pointer_count,
            status_error: status_error.map(str::to_owned),
        },
        depth: repo_ancestors.len(),
        label,
        detail,
        status: None,
        exists: true,
        warning: false,
        ancestors: repo_ancestors.to_vec(),
        file_entry: None,
    });

    let mut owned_ancestors = repo_ancestors.to_vec();
    owned_ancestors.push(repo_identity.clone());
    if let Some(pointer) = pointer.filter(RepoChange::submodule_pointer_changed) {
        rows.push(GitTreeRow {
            identity: GitRowIdentity::Pointer(pointer.path.clone()),
            kind: GitRowKind::Pointer(pointer.clone()),
            depth: owned_ancestors.len(),
            label: "(submodule pointer)".to_owned(),
            detail: "parent Gitlink".to_owned(),
            status: Some(pointer.status),
            exists: snapshot.node.kind != RepoKind::SubmodulePlaceholder,
            warning: false,
            ancestors: owned_ancestors.clone(),
            file_entry: None,
        });
    }

    append_change_rows(root, snapshot, changes, &owned_ancestors, rows);
    if let Some(child_ids) = children.get(id) {
        for child in child_ids {
            append_repository_rows(
                root,
                child,
                snapshots,
                children,
                changes,
                &owned_ancestors,
                None,
                rows,
            );
        }
    }
}

fn append_change_rows(
    root: &Path,
    snapshot: &RepoSnapshot,
    projection: &GitChangeProjection<'_>,
    repo_ancestors: &[GitRowIdentity],
    rows: &mut Vec<GitTreeRow>,
) {
    let mut directories = HashSet::new();
    let changes: Vec<(PathBuf, RepoChange)> = snapshot
        .changes
        .iter()
        .filter(|change| !projection.pointer_paths.contains(&change.path))
        .filter_map(|change| {
            display_relative_for_change(root, snapshot, change)
                .map(|display| (display, change.clone()))
        })
        .collect();
    for (display, _) in &changes {
        let mut parent = display.parent();
        while let Some(path) = parent.filter(|path| !path.as_os_str().is_empty()) {
            directories.insert(path.to_path_buf());
            parent = path.parent();
        }
    }
    let mut items: Vec<(PathBuf, Option<RepoChange>)> = directories
        .into_iter()
        .map(|path| (path, None))
        .chain(
            changes
                .into_iter()
                .map(|(path, change)| (path, Some(change))),
        )
        .collect();
    items.sort_by(|left, right| {
        tree::compare_tree_paths(&left.0, left.1.is_none(), &right.0, right.1.is_none())
    });

    for (display, change) in items {
        let mut ancestors = repo_ancestors.to_vec();
        let directory_limit = display.parent();
        let mut prefixes = Vec::new();
        if let Some(limit) = directory_limit {
            let mut current = PathBuf::new();
            for component in limit.components() {
                current.push(component.as_os_str());
                prefixes.push(current.clone());
            }
        }
        ancestors.extend(prefixes.into_iter().map(|relative| {
            GitRowIdentity::Directory(RepoPath {
                repo_id: snapshot.node.id.clone(),
                relative,
            })
        }));

        let depth = repo_ancestors.len() + display.components().count();
        if let Some(change) = change {
            let entry = FileEntry {
                category: crate::tree::FileCategory::from_path(&display),
                relative: display.clone(),
                is_dir: false,
                depth: depth.saturating_sub(1),
                status: Some(change.status),
                contains_changes: true,
                exists: projection.existing_changes.contains(&change.path),
                symlink_target: None,
            };
            rows.push(GitTreeRow {
                identity: GitRowIdentity::Change(change.path.clone()),
                kind: GitRowKind::Change(change.clone()),
                depth,
                label: display
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| display.display().to_string()),
                detail: String::new(),
                status: Some(change.status),
                exists: entry.exists,
                warning: false,
                ancestors,
                file_entry: Some(entry),
            });
        } else {
            let identity = GitRowIdentity::Directory(RepoPath {
                repo_id: snapshot.node.id.clone(),
                relative: display.clone(),
            });
            let entry = FileEntry {
                category: crate::tree::FileCategory::Plain,
                relative: display.clone(),
                is_dir: true,
                depth: depth.saturating_sub(1),
                status: None,
                contains_changes: true,
                exists: true,
                symlink_target: None,
            };
            rows.push(GitTreeRow {
                identity,
                kind: GitRowKind::Directory,
                depth,
                label: display
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| display.display().to_string()),
                detail: String::new(),
                status: None,
                exists: entry.exists,
                warning: false,
                ancestors,
                file_entry: Some(entry),
            });
        }
    }
}

fn display_relative_for_change(
    root: &Path,
    snapshot: &RepoSnapshot,
    change: &RepoChange,
) -> Option<PathBuf> {
    if snapshot.node.kind != RepoKind::Containing {
        return Some(change.path.relative.clone());
    }
    root.strip_prefix(&snapshot.node.worktree)
        .ok()
        .and_then(|prefix| change.path.relative.strip_prefix(prefix).ok())
        .map(Path::to_path_buf)
}

fn repository_label(root: &Path, snapshot: &RepoSnapshot, single_repository: bool) -> String {
    if let Some(relative) = snapshot
        .node
        .workspace_relative
        .as_deref()
        .filter(|path| !path.as_os_str().is_empty())
    {
        return display_workspace_path(relative);
    }

    if !single_repository {
        return ".".to_owned();
    }

    snapshot
        .node
        .worktree
        .file_name()
        .or_else(|| root.file_name())
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Repository".to_owned())
}

pub(crate) fn display_workspace_path(path: &Path) -> String {
    path.iter()
        .map(|component| component.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn repository_detail(snapshot: &RepoSnapshot, status_error: Option<&str>) -> String {
    let mut parts = vec![repo_kind_label(snapshot.node.kind).to_owned()];
    if snapshot.node.kind == RepoKind::Symlinked {
        parts.push(format!("→ {}", snapshot.node.worktree.display()));
    }
    if let Some(branch) = &snapshot.branch {
        parts.push(branch.clone());
    }
    if status_error.is_some() {
        parts.push("ERROR".to_owned());
    }
    if let Some(relation) = &snapshot.node.relation {
        match &relation.state {
            RepoRelationState::OrdinaryNested {
                untracked_in_parent,
                tracked_changes_in_parent,
            } => {
                if *untracked_in_parent {
                    parts.push("untracked in parent".to_owned());
                }
                if *tracked_changes_in_parent {
                    parts.push("changed in parent".to_owned());
                }
            }
            RepoRelationState::Submodule {
                initialized,
                parent_change,
            } => {
                if !initialized {
                    parts.push("uninitialized".to_owned());
                }
                if let Some(change) = parent_change {
                    if change.submodule_pointer_changed() {
                        parts.push("pointer changed".to_owned());
                    }
                    if change.submodule.modified_content {
                        parts.push("internal modified".to_owned());
                    }
                    if change.submodule.untracked_content {
                        parts.push("internal untracked".to_owned());
                    }
                }
            }
        }
    }
    if !repo_has_activity(snapshot) {
        parts.push("clean".to_owned());
    }
    parts.join(" · ")
}

const fn repo_kind_label(kind: RepoKind) -> &'static str {
    match kind {
        RepoKind::WorkspaceRoot => "root",
        RepoKind::Containing => "containing",
        RepoKind::Nested => "nested",
        RepoKind::LinkedWorktree => "worktree",
        RepoKind::Symlinked => "symlink",
        RepoKind::Submodule => "submodule",
        RepoKind::SubmodulePlaceholder => "submodule placeholder",
    }
}

fn issue_row(
    root: &Path,
    error: &DiscoveryError,
    warning: bool,
    attachment: Option<(&Path, &[GitRowIdentity])>,
) -> GitTreeRow {
    let prefix = if warning { "[skipped]" } else { "[error]" };
    let (label, depth, ancestors) = match attachment {
        Some((node_relative, node_ancestors)) => {
            let relative = error.path.strip_prefix(root).unwrap_or(&error.path);
            let label_path = relative
                .strip_prefix(node_relative)
                .ok()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(relative);
            (
                format!("{prefix} {}", display_workspace_path(label_path)),
                node_ancestors.len(),
                node_ancestors.to_vec(),
            )
        }
        None => (
            format!("{prefix} {}", compact_workspace_path(root, &error.path)),
            0,
            Vec::new(),
        ),
    };
    GitTreeRow {
        identity: GitRowIdentity::Issue(error.path.clone()),
        kind: GitRowKind::Issue(error.message.clone()),
        depth,
        label,
        detail: error.message.clone(),
        status: None,
        exists: false,
        warning,
        ancestors,
        file_entry: None,
    }
}

/// Actionable remediation hint for known discovery error classes. Returns
/// `None` when the error message is already the best guidance.
fn issue_hint(path: &Path, _message: &str) -> Option<String> {
    // A stale worktree/submodule marker: the `.git` file points at a Git
    // directory that no longer exists. This is the "workspace was moved or
    // the worktree registration was pruned" case.
    let marker = path.join(".git");
    if marker.is_file()
        && let Ok(content) = std::fs::read_to_string(&marker)
        && let Some(rest) = content.strip_prefix("gitdir:")
    {
        let gitdir = Path::new(rest.trim());
        let resolved = if gitdir.is_absolute() {
            gitdir.to_path_buf()
        } else {
            path.join(gitdir)
        };
        if !resolved.exists() {
            return Some(format!(
                "Stale Git marker — the linked directory no longer exists. \
                 Run `git worktree prune` in the parent repository, then remove \
                 {} if it is empty.",
                path.display()
            ));
        }
    }
    None
}

fn compact_workspace_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(|relative| relative.display().to_string())
        .unwrap_or_else(|| ".".to_owned())
}

fn contains(rect: Rect, column: u16, row: u16) -> bool {
    column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

#[cfg(feature = "agent-observability")]
const fn lifecycle_label(value: SessionLifecycle) -> &'static str {
    match value {
        SessionLifecycle::Unknown => "Unknown",
        SessionLifecycle::Open => "Open",
        SessionLifecycle::Ended => "Ended",
        SessionLifecycle::Failed => "Failed",
    }
}

#[cfg(feature = "agent-observability")]
const fn activity_label(value: ActivityState) -> &'static str {
    match value {
        ActivityState::Unknown => "Unknown",
        ActivityState::Working => "Working",
        ActivityState::WaitingPermission => "Waiting permission",
        ActivityState::Idle => "Idle",
    }
}

#[cfg(feature = "agent-observability")]
const fn freshness_label(value: ObservationFreshness) -> &'static str {
    match value {
        ObservationFreshness::Unknown => "Unknown",
        ObservationFreshness::Current => "Current",
        ObservationFreshness::Stale => "Stale",
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::folding::fold_regions;
    use crate::repo_graph::DiscoveryOptions;
    use crate::runtime::{ContentSnapshot, RefreshSnapshot};
    use crate::tree::ScanResult;

    #[test]
    fn grapheme_columns_keep_wide_and_combining_characters_atomic() {
        let line = "a拿铁e\u{301}";

        assert_eq!(grapheme_bounds_at_column(line, 0, 0), (0, 1));
        assert_eq!(grapheme_bounds_at_column(line, 1, 0), (1, 4));
        assert_eq!(grapheme_bounds_at_column(line, 2, 0), (1, 4));
        assert_eq!(grapheme_bounds_at_column(line, 3, 0), (4, 7));
        assert_eq!(grapheme_bounds_at_column(line, 5, 0), (7, 10));
        assert_eq!(grapheme_bounds_at_column(line, 6, 0), (10, 10));
    }

    #[test]
    fn preview_wrap_ranges_preserve_grapheme_boundaries_and_empty_lines() {
        assert_eq!(wrap_line_ranges("ab拿c", 3, 0), [0..2, 2..6]);
        assert_eq!(wrap_line_ranges("e\u{301}xy", 2, 0), [0..4, 4..5]);
        assert_eq!(
            wrap_line_ranges("", 8, 0),
            std::iter::once(0..0).collect::<Vec<_>>()
        );
    }

    fn install_fold_fixture(app: &mut App, source: &str, path: &str) {
        app.tab_mut().content.mode = ContentMode::Preview;
        app.tab_mut().content.show_line_numbers = true;
        app.tab_mut().content.lines = source.lines().map(ToOwned::to_owned).collect();
        app.tab_mut().content.fold_regions =
            fold_regions(Path::new(path), &app.tab_mut().content.lines);
        app.tab_mut().content.fold_source = FoldSource::BuiltinText;
        app.tab_mut().content.successful = true;
        app.ui_regions.content_inner = Rect::new(0, 0, 40, 12);
        app.ui_regions.content_body = app.ui_regions.content_inner;
        app.focused_pane = FocusPane::Content;
    }

    #[test]
    fn collapsed_projection_keeps_original_bytes_and_uses_bounded_summaries() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.rs"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(&mut app, "fn 拿铁() {\n\tlet value = 1;\n}", "fixture.rs");
        let anchor = app.tab_mut().content.fold_regions[0].anchor;
        app.tab_mut().content.collapsed_folds.insert(anchor);

        let one = app.content_visual_rows(5);
        assert_eq!(one.last().and_then(|row| row.summary.as_deref()), Some("…"));
        let two = app.content_visual_rows(6);
        assert_eq!(
            two.last().and_then(|row| row.summary.as_deref()),
            Some(" …")
        );
        let full = app.content_visual_rows(20);
        assert_eq!(
            full.last().and_then(|row| row.summary.as_deref()),
            Some(" … 2 lines")
        );
        let first_line = &app.tab().content.lines[0];
        let rebuilt: String = full
            .iter()
            .filter(|row| row.line_index == 0 && !row.synthetic)
            .filter_map(|row| first_line.get(row.byte_range.clone()))
            .collect();
        assert_eq!(rebuilt, first_line.to_owned());
        assert!(full.iter().all(|row| row.line_index != 1));

        app.tab_mut().content.lines.push("tail".to_owned());
        app.tab_mut().content.selection = Some(ContentSelection {
            anchor_before: ContentPoint { line: 0, byte: 0 },
            anchor_after: ContentPoint { line: 0, byte: 1 },
            head: ContentPoint { line: 3, byte: 4 },
            dragging: false,
            dragged: true,
            send_armed: false,
            ctrl_was_down: false,
        });
        assert_eq!(
            app.selected_content_text().as_deref(),
            Some("fn 拿铁() {\n\tlet value = 1;\n}\ntail")
        );
        assert!(!app.selected_content_text().unwrap().contains("lines"));
    }

    #[test]
    fn tab_aware_fold_summary_uses_a_synthetic_row_when_expansion_would_clip() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.rs"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(&mut app, "\tfn f() {\n\tlet value = 1;\n}", "fixture.rs");
        let anchor = app.tab().content.fold_regions[0].anchor;
        app.tab_mut().content.collapsed_folds.insert(anchor);

        // 4 gutter columns leave 18 text columns. Treating the leading tab as
        // zero-width would append the full summary and clip; tab expansion does not.
        let rows = app.content_visual_rows(22);
        assert!(rows.last().is_some_and(|row| row.synthetic));
        assert_eq!(
            rows.last().and_then(|row| row.summary.as_deref()),
            Some(" … 2 lines")
        );
    }

    #[test]
    fn fold_keys_preserve_nested_state_and_find_reveals_strict_ancestors() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.rs"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(
            &mut app,
            "impl Thing {\n fn outer() {\n  fn nested() {\n   let needle = 1;\n  }\n }\n}",
            "fixture.rs",
        );
        app.collapse_all_folds();
        let collapsed = app.tab_mut().content.collapsed_folds.clone();
        assert!(collapsed.len() >= 3);

        app.tab_mut().content.cursor_line = 0;
        app.toggle_cursor_fold();
        assert!(app.tab_mut().content.collapsed_folds.len() < collapsed.len());
        assert!(
            app.tab_mut()
                .content
                .collapsed_folds
                .iter()
                .any(|anchor| collapsed.contains(anchor))
        );

        app.collapse_all_folds();
        app.open_preview_find();
        for character in "needle".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        assert_eq!(app.preview_find_position(), Some((1, 1)));
        let fold_regions = &app.tab().content.fold_regions;
        assert!(app.tab().content.collapsed_folds.iter().all(|anchor| {
            fold_regions
                .iter()
                .find(|region| region.anchor == *anchor)
                .is_none_or(|region| !(region.start_line < 3 && 3 <= region.end_line))
        }));
        assert_eq!(app.tab_mut().content.cursor_line, 3);
    }

    #[test]
    fn fold_state_survives_search_restore_and_successful_preview_reload() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("fold.rs"),
            "fn folded() {\n let cached = true;\n}\n",
        )
        .unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();
        app.focused_pane = FocusPane::Content;
        app.collapse_all_folds();
        let collapsed = app.tab_mut().content.collapsed_folds.clone();
        assert!(!collapsed.is_empty());

        app.open_search(SearchMode::Files);
        app.close_search(true);
        assert_eq!(app.tab_mut().content.collapsed_folds, collapsed);

        app.load_selected_preview();
        app.wait_for_background();
        assert_eq!(app.tab_mut().content.collapsed_folds, collapsed);
        assert!(
            app.content_visual_rows(40)
                .iter()
                .any(|row| row.fold_marker == FoldVisualMarker::Collapsed)
        );
    }

    #[test]
    fn slash_search_restores_preview_folds_and_effective_viewport() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.rs"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(
            &mut app,
            "fn folded() {\n let hidden = true;\n}\nfn tail() {\n let shown = true;\n}",
            "fixture.rs",
        );
        app.collapse_all_folds();
        let collapsed = app.tab_mut().content.collapsed_folds.clone();
        let rows = app.content_visual_rows(40);
        app.tab_mut().content.scroll = rows.len().saturating_sub(1);
        let expected_scroll = app.effective_content_scroll(rows.len());

        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert_eq!(
            app.search.as_ref().map(|search| search.mode),
            Some(SearchMode::Files)
        );
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        assert!(app.search.is_none());
        assert_eq!(app.tab_mut().content.mode, ContentMode::Preview);
        assert_eq!(app.tab_mut().content.collapsed_folds, collapsed);
        assert_eq!(app.tab_mut().content.scroll, expected_scroll);
    }

    #[test]
    fn effective_scroll_normalizes_huge_raw_offsets_before_navigation() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.txt"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(&mut app, "one\ntwo\nthree", "fixture.txt");
        app.ui_regions.content_inner.width = 40;
        let rows = app.content_visual_rows(40);
        app.tab_mut().content.scroll = usize::MAX;

        app.scroll_content(-1, 0);

        assert_eq!(app.tab_mut().content.scroll, rows.len() - 2);
        assert_eq!(
            app.tab_mut().content.cursor_line,
            rows[rows.len() - 2].line_index
        );
    }

    #[test]
    fn resizing_preserves_the_top_logical_line() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.rs"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(
            &mut app,
            "fn first_with_a_long_header_name() {\n let one = 1;\n}\nfn second_with_a_long_header_name() {\n let two = 2;\n}",
            "fixture.rs",
        );
        app.tab_mut().content.projection_width = 18;
        let old = app.content_visual_rows(18);
        app.tab_mut().content.scroll = old.iter().position(|row| row.line_index == 3).unwrap();
        app.prepare_content_width(50);
        let new = app.content_visual_rows(50);
        assert_eq!(new[app.tab_mut().content.scroll].line_index, 3);
    }

    #[test]
    fn search_restore_reanchors_wrapped_viewport_at_the_new_width() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.rs"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(
            &mut app,
            "fn a_very_long_function_header_for_wrapping() {\n let hidden = true;\n}",
            "fixture.rs",
        );
        app.collapse_all_folds();
        let collapsed = app.tab_mut().content.collapsed_folds.clone();
        app.ui_regions.content_inner.width = 14;
        app.tab_mut().content.projection_width = 14;
        let old_rows = app.content_visual_rows(14);
        let old_index = old_rows
            .iter()
            .position(|row| row.line_index == 0 && !row.synthetic && row.byte_range.start > 0)
            .unwrap();
        let anchor_byte = old_rows[old_index].byte_range.start;
        app.tab_mut().content.scroll = old_index;

        app.open_search(SearchMode::Files);
        app.ui_regions.content_inner.width = 28;
        app.prepare_content_width(28);
        app.close_search(true);

        let new_rows = app.content_visual_rows(28);
        let restored = &new_rows[app.tab_mut().content.scroll];
        assert_eq!(restored.line_index, 0);
        assert!(visual_row_contains_byte(
            restored,
            anchor_byte,
            app.tab_mut().content.lines[0].len()
        ));
        assert_eq!(app.tab_mut().content.collapsed_folds, collapsed);
    }

    #[test]
    fn search_restore_maps_a_removed_synthetic_summary_to_the_last_source_row() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.rs"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(
            &mut app,
            "fn long_fold_header() {\n let hidden = true;\n}",
            "fixture.rs",
        );
        app.collapse_all_folds();
        app.ui_regions.content_inner.width = 8;
        app.tab_mut().content.projection_width = 8;
        let old_rows = app.content_visual_rows(8);
        app.tab_mut().content.scroll = old_rows.iter().position(|row| row.synthetic).unwrap();

        app.open_search(SearchMode::Files);
        app.ui_regions.content_inner.width = 80;
        app.prepare_content_width(80);
        app.close_search(true);

        let new_rows = app.content_visual_rows(80);
        assert!(!new_rows[app.tab_mut().content.scroll].synthetic);
        assert_eq!(new_rows[app.tab_mut().content.scroll].line_index, 0);
        assert_eq!(
            app.tab_mut().content.scroll,
            new_rows
                .iter()
                .rposition(|row| row.line_index == 0 && !row.synthetic)
                .unwrap()
        );
    }

    #[test]
    fn find_byte_at_wrap_boundary_selects_the_following_visual_row() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.txt"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        install_fold_fixture(&mut app, "abcdef", "fixture.txt");
        app.ui_regions.content_inner.width = 7; // 4-column gutter + 3 text columns.
        app.scroll_to_logical_line(0, 3);
        let rows = app.content_visual_rows(7);
        assert_eq!(rows[app.tab_mut().content.scroll].byte_range, 3..6);
    }

    #[test]
    fn test_backend_renders_and_hits_rows_beyond_u16_scroll_without_aliasing() {
        const AFTER_LIMIT_LINE: usize = 66_000;
        const FINAL_LINE: usize = 70_000;

        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("fixture.txt"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.invalidate_all_content_requests();
        app.runtime.cancel_pending_content();
        app.tab_mut().content.mode = ContentMode::Preview;
        app.tab_mut().content.show_line_numbers = true;
        app.focused_pane = FocusPane::Content;
        app.tab_mut().content.lines = (0..=FINAL_LINE)
            .map(|index| format!("row-{index}"))
            .collect();
        app.tab_mut().content.lines[AFTER_LIMIT_LINE] = "UNIQUE_AFTER_U16_LIMIT".to_owned();
        app.tab_mut().content.lines[AFTER_LIMIT_LINE + 1] =
            "wrapped metadata stays attached to its original logical source line across continuations"
                .to_owned();
        app.tab_mut().content.lines[FINAL_LINE] = "UNIQUE_FINAL_SENTINEL".to_owned();
        app.tab_mut().content.highlights = vec![Vec::new(); app.tab_mut().content.lines.len()];
        // A 100-column terminal produces a 54-column content inner area with
        // the default tree width.
        app.ui_regions.content_inner.width = 54;
        app.tab_mut().content.projection_width = 54;
        let visual_rows = app.content_visual_rows(54);
        let after_limit_row = visual_rows
            .iter()
            .position(|row| row.line_index == AFTER_LIMIT_LINE)
            .unwrap();
        assert!(after_limit_row > usize::from(u16::MAX));
        let wrapped: Vec<_> = visual_rows
            .iter()
            .filter(|row| row.line_index == AFTER_LIMIT_LINE + 1)
            .collect();
        assert!(wrapped.len() > 1);
        assert!(wrapped[1].continuation);
        assert_eq!(wrapped[1].line_index, AFTER_LIMIT_LINE + 1);

        app.tab_mut().content.scroll = after_limit_row;
        let backend = TestBackend::new(100, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let area = app.ui_regions.content_inner;
        let top_row: String = (area.x..area.right())
            .map(|column| terminal.backend().buffer()[(column, area.y)].symbol())
            .collect();
        assert!(top_row.contains("66001"), "{top_row:?}");
        assert!(top_row.contains("UNIQUE_AFTER_U16_LIMIT"), "{top_row:?}");

        let text_column = area.x.saturating_add(app.content_gutter_width() as u16);
        let point = app
            .content_point_bounds(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: text_column,
                row: area.y,
                modifiers: KeyModifiers::NONE,
            })
            .unwrap();
        assert_eq!(point.0.line, AFTER_LIMIT_LINE);
        app.sync_content_cursor_to_scroll();
        assert_eq!(app.tab_mut().content.cursor_line, AFTER_LIMIT_LINE);
        drag_content(
            &mut app,
            text_column,
            area.y,
            text_column.saturating_add(6),
            area.y,
        );
        assert!(
            app.selected_content_text()
                .is_some_and(|selected| selected.starts_with("UNIQUE"))
        );

        app.tab_mut().content.scroll = usize::MAX;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let area = app.ui_regions.content_inner;
        let final_top: String = (area.x..area.right())
            .map(|column| terminal.backend().buffer()[(column, area.y)].symbol())
            .collect();
        assert!(final_top.contains("70001"), "{final_top:?}");
        assert!(final_top.contains("UNIQUE_FINAL_SENTINEL"), "{final_top:?}");
        assert!(!final_top.contains('▸'));
        assert!(
            app.content_point_bounds(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: text_column,
                row: area.y.saturating_add(3),
                modifiers: KeyModifiers::NONE,
            })
            .is_none(),
            "blank rows below EOF must not alias the final source row"
        );

        app.tab_mut().content.horizontal_scroll = usize::MAX;
        assert_eq!(app.effective_content_horizontal_scroll(), 0);
        app.tab_mut().content.mode = ContentMode::Info;
        assert_eq!(
            app.effective_content_horizontal_scroll(),
            usize::from(u16::MAX)
        );
        app.tab_mut().content.lines.clear();
        app.tab_mut().content.highlights.clear();
        app.tab_mut().content.scroll = usize::MAX;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
    }

    #[test]
    fn tabs_use_visible_columns_for_selection_and_wrapping() {
        assert_eq!(grapheme_bounds_at_column("\tfield", 0, 0), (0, 1));
        assert_eq!(grapheme_bounds_at_column("\tfield", 3, 0), (0, 1));
        assert_eq!(grapheme_bounds_at_column("\tfield", 4, 0), (1, 2));
        assert_eq!(wrap_line_ranges("\t1234", 6, 0), [0..3, 3..5]);
        assert_eq!(wrap_line_ranges("+\tab", 6, 1), [0..3, 3..4]);
    }

    #[test]
    fn workspace_paths_use_portable_ui_separators() {
        let path = Path::new("modules").join("child").join("nested");

        assert_eq!(display_workspace_path(&path), "modules/child/nested");
    }

    #[test]
    fn file_search_prefers_names_prefixes_and_compact_subsequences() {
        assert!(
            file_search_score(Path::new("src/app.rs"), "app", false)
                < file_search_score(Path::new("docs/app-notes.md"), "app", false)
        );
        assert!(file_search_score(Path::new("src/app_controller.rs"), "appc", false).is_some());
        assert!(file_search_score(Path::new("src/lib.rs"), "app", false).is_none());
        assert!(file_search_score(Path::new("src/App.rs"), "app", true).is_none());
    }

    #[test]
    fn search_cursor_columns_preserve_wide_and_combining_graphemes() {
        let query = "a拿e\u{301}";

        assert_eq!(byte_index_at_display_column(query, 0), 0);
        assert_eq!(byte_index_at_display_column(query, 1), 1);
        assert_eq!(byte_index_at_display_column(query, 2), 1);
        assert_eq!(byte_index_at_display_column(query, 3), 4);
        assert_eq!(byte_index_at_display_column(query, 4), query.len());
    }

    #[test]
    fn forward_and_reverse_unicode_drags_are_symmetric_in_every_content_mode() {
        for mode in [ContentMode::Preview, ContentMode::Diff, ContentMode::Info] {
            let directory = tempfile::tempdir().unwrap();
            fs::write(directory.path().join("fixture.txt"), "fixture").unwrap();
            let mut app = App::new(directory.path().to_path_buf()).unwrap();
            app.tab_mut().content.mode = mode;
            app.tab_mut().content.show_line_numbers = false;
            app.tab_mut().content.lines = vec!["a拿".to_owned(), "铁e\u{301}z".to_owned()];
            app.ui_regions.content_inner = Rect::new(10, 20, 40, 8);
            app.ui_regions.content_body = app.ui_regions.content_inner;
            let first_row = app.content_text_rows().y;

            drag_content(&mut app, 11, first_row, 11, first_row);
            assert_eq!(app.selected_content_text().as_deref(), Some("拿"));

            drag_content(&mut app, 11, first_row, 10, first_row);
            assert_eq!(app.selected_content_text().as_deref(), Some("a拿"));

            drag_content(&mut app, 10, first_row, 11, first_row);
            assert_eq!(app.selected_content_text().as_deref(), Some("a拿"));

            drag_content(&mut app, 11, first_row, 12, first_row + 1);
            assert_eq!(
                app.selected_content_text().as_deref(),
                Some("拿\n铁e\u{301}")
            );

            drag_content(&mut app, 12, first_row + 1, 11, first_row);
            assert_eq!(
                app.selected_content_text().as_deref(),
                Some("拿\n铁e\u{301}")
            );
        }
    }

    #[test]
    fn clipboard_status_only_claims_copy_for_confirmed_native_delivery() {
        assert_eq!(
            clipboard_success_status(1, clipboard::ClipboardDelivery::NativeConfirmed),
            "Copied 1 character"
        );
        assert_eq!(
            clipboard_success_status(2, clipboard::ClipboardDelivery::TerminalSequenceSent),
            "Sent 2 characters to terminal clipboard"
        );
    }

    #[test]
    fn limited_scan_propagates_partial_state_to_both_scopes() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(directory.path().join(name), name).unwrap();
        }

        let mut app = App::with_preview_registry_and_scan_limit(
            directory.path().to_path_buf(),
            PreviewRegistry::with_builtins(),
            2,
        )
        .unwrap();
        app.wait_for_background();

        assert_eq!(app.all_entries.len(), 2);
        assert!(app.tab_mut().files_mut().truncated);
        assert!(app.git_changes_truncated);
        assert!(app.scope_is_truncated());
        assert_eq!(app.scope_entry_count(), 2);

        app.set_tree_scope(TreeScope::GitChanges);
        assert!(app.scope_is_truncated());
        assert_eq!(app.scope_entry_count(), 0);
        assert_eq!(
            app.tab_mut().content.lines,
            ["No Git changes found in the partial filesystem results."]
        );
        assert!(!app.tab_mut().content.lines[0].contains("No uncommitted Git changes"));
    }

    #[cfg(unix)]
    #[test]
    fn instance_open_requests_reveal_the_target_in_the_active_files_tab() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("docs")).unwrap();
        fs::write(directory.path().join("docs").join("note.md"), "hello").unwrap();
        fs::write(directory.path().join("top.txt"), "top").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        let inbox = crate::ipc::new_request_inbox();
        app.attach_instance_inbox(inbox.clone());
        let target = directory.path().join("docs").join("note.md");
        let (reply, receiver) = std::sync::mpsc::sync_channel(1);
        inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(crate::ipc::InstanceRequest {
                paths: vec![target.display().to_string()],
                focus: crate::ipc::Focus::Active,
                reply,
            });
        app.poll_instance_requests();

        match receiver.recv().expect("reply") {
            crate::ipc::ResponseBody::Opened { opened } => {
                assert_eq!(opened, vec![target.display().to_string()])
            }
            other => panic!("expected opened reply, got {other:?}"),
        }
        assert_eq!(
            app.tab().files().selection,
            Some(PathBuf::from("docs").join("note.md"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn instance_open_request_for_the_workspace_root_is_not_rejected_as_outside() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("docs")).unwrap();
        fs::write(directory.path().join("docs").join("note.md"), "hello").unwrap();

        let deliver = |app: &mut App, focus: crate::ipc::Focus| {
            let inbox = crate::ipc::new_request_inbox();
            app.attach_instance_inbox(inbox.clone());
            let (reply, receiver) = std::sync::mpsc::sync_channel(1);
            inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(crate::ipc::InstanceRequest {
                    paths: vec![directory.path().display().to_string()],
                    focus,
                    reply,
                });
            app.poll_instance_requests();
            receiver.recv().expect("reply")
        };

        // Active focus: the root is inside the workspace, so it opens rather
        // than being rejected as an out-of-workspace directory; the existing
        // selection is left on its file instead of jumping to the tree top.
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();
        let selection_before = app.tab().files().selection.clone();
        match deliver(&mut app, crate::ipc::Focus::Active) {
            crate::ipc::ResponseBody::Opened { opened } => {
                assert_eq!(opened, vec![directory.path().display().to_string()]);
            }
            other => panic!("expected opened reply for the workspace root, got {other:?}"),
        }
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(app.tab().files().selection, selection_before);

        // New-tab focus: the root opens a fresh Files tab, again successfully.
        match deliver(&mut app, crate::ipc::Focus::NewTab) {
            crate::ipc::ResponseBody::Opened { opened } => {
                assert_eq!(opened, vec![directory.path().display().to_string()]);
            }
            other => panic!("expected opened reply for the workspace root, got {other:?}"),
        }
        assert_eq!(app.tabs().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn instance_open_requests_outside_the_workspace_open_a_detached_preview_tab() {
        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("elsewhere.md"), "detached").unwrap();
        fs::write(directory.path().join("note.md"), "hello").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();
        assert_eq!(app.tabs().len(), 1);
        let selection_before = app.tab().files().selection.clone();

        let inbox = crate::ipc::new_request_inbox();
        app.attach_instance_inbox(inbox.clone());
        let target = outside.path().join("elsewhere.md");
        let (reply, receiver) = std::sync::mpsc::sync_channel(1);
        inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(crate::ipc::InstanceRequest {
                paths: vec![target.display().to_string()],
                focus: crate::ipc::Focus::Active,
                reply,
            });
        app.poll_instance_requests();

        match receiver.recv().expect("reply") {
            crate::ipc::ResponseBody::Opened { opened } => {
                assert_eq!(opened, vec![target.display().to_string()])
            }
            other => panic!("expected opened reply, got {other:?}"),
        }
        // The file lives outside the workspace, so it always lands in its own
        // fresh tab regardless of the requested focus: the original tab keeps
        // its selection while the new tab's content pane resolves the request
        // through a dependency-style identity bounded at the parent.
        assert_eq!(app.tabs().len(), 2);
        assert_eq!(app.tab().kind(), TabKind::Files);
        assert_eq!(app.tabs()[0].files().selection, selection_before);
        // The detached tab's tree shows exactly the one file — never the
        // workspace scan (note.md stays out of the rows).
        let files = app.tab().files();
        assert_eq!(files.detached_file, Some(target.clone()));
        assert_eq!(files.visible_rows.len(), 1);
        assert_eq!(files.visible_rows[0].relative, target);
        assert!(!files.visible_rows[0].is_dir);
        assert_eq!(files.selection, Some(target.clone()));
        assert_eq!(app.tab().tree_state.selected(), Some(0));
        assert_eq!(app.tab().title, "elsewhere.md");
        app.wait_for_background();
        let identity = app
            .tab()
            .content
            .identity
            .clone()
            .expect("preview identity");
        match identity {
            crate::runtime::ContentIdentity::Dependency { root, relative, .. } => {
                assert_eq!(root, outside.path());
                assert_eq!(relative, PathBuf::from("elsewhere.md"));
            }
            other => panic!("expected a detached dependency identity, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn instance_open_requests_missing_paths_or_outside_directories_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(outside.path().join("nested")).unwrap();
        fs::write(directory.path().join("note.md"), "hello").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();
        let selection_before = app.tab().files().selection.clone();

        let inbox = crate::ipc::new_request_inbox();
        app.attach_instance_inbox(inbox.clone());
        let (reply, receiver) = std::sync::mpsc::sync_channel(1);
        inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(crate::ipc::InstanceRequest {
                paths: vec![
                    outside.path().join("nested").display().to_string(),
                    directory.path().join("missing.md").display().to_string(),
                ],
                focus: crate::ipc::Focus::Active,
                reply,
            });
        app.poll_instance_requests();

        match receiver.recv().expect("reply") {
            crate::ipc::ResponseBody::Error { message } => {
                assert!(message.contains("cannot open"));
                assert!(message.contains("nested"));
                assert!(message.contains("missing.md"));
                assert!(message.contains("directories outside the workspace"));
            }
            other => panic!("expected error reply, got {other:?}"),
        }
        assert_eq!(app.tab().files().selection, selection_before);
    }

    #[cfg(unix)]
    #[test]
    fn instance_open_requests_with_new_tab_focus_open_a_files_tab() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("note.md"), "hello").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();
        assert_eq!(app.tabs().len(), 1);

        let inbox = crate::ipc::new_request_inbox();
        app.attach_instance_inbox(inbox.clone());
        let (reply, receiver) = std::sync::mpsc::sync_channel(1);
        inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(crate::ipc::InstanceRequest {
                paths: vec![directory.path().join("note.md").display().to_string()],
                focus: crate::ipc::Focus::NewTab,
                reply,
            });
        app.poll_instance_requests();

        receiver.recv().expect("reply");
        assert_eq!(app.tabs().len(), 2);
        assert_eq!(app.tab().kind(), TabKind::Files);
        assert_eq!(app.tab().files().selection, Some(PathBuf::from("note.md")));
    }

    #[test]
    fn stale_refresh_completion_cannot_replace_the_latest_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("existing.txt"), "existing").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        let original_count = app.all_entries.len();

        let stale = app.refresh_requests.begin();
        let current = app.refresh_requests.begin();
        app.apply_refresh_completion(RefreshCompletion {
            generation: stale,
            result: Ok(empty_snapshot()),
        });

        assert!(app.is_refreshing());
        assert_eq!(app.all_entries.len(), original_count);
        assert_eq!(app.changed_count, 0);

        app.apply_refresh_completion(RefreshCompletion {
            generation: current,
            result: Ok(empty_snapshot()),
        });
        assert!(!app.is_refreshing());
        assert!(app.all_entries.is_empty());
        assert_eq!(app.changed_count, 0);
    }

    #[test]
    fn stale_preview_cannot_overwrite_a_newer_diff_selection() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("file.txt"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();

        let stale_preview = app.begin_active_tab_content_request();
        let current_diff = app.begin_active_tab_content_request();
        app.reset_content(ContentMode::Diff);
        app.tab_mut().content.lines = vec!["Loading current diff…".to_owned()];
        app.apply_content_completion(ContentCompletion {
            generation: stale_preview,
            tab_id: 0,
            kind: ContentKind::Preview,
            purpose: ContentPurpose::Display,
            result: Ok(content_snapshot("obsolete preview")),
        });

        assert!(app.is_content_loading());
        assert_eq!(app.tab_mut().content.mode, ContentMode::Diff);
        assert_eq!(app.tab_mut().content.lines, ["Loading current diff…"]);

        app.apply_content_completion(ContentCompletion {
            generation: current_diff,
            tab_id: 0,
            kind: ContentKind::Diff,
            purpose: ContentPurpose::Display,
            result: Ok(content_snapshot("current diff")),
        });
        assert!(!app.is_content_loading());
        assert_eq!(app.tab_mut().content.mode, ContentMode::Diff);
        assert_eq!(app.tab_mut().content.lines, ["current diff"]);
    }

    #[test]
    fn concurrent_tab_content_requests_route_completions_to_originator() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("file.txt"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();

        // Capture the first tab's identity before opening a second one.
        let tab_a = app.active_tab_id();

        // Open a second Files tab so both tabs share the same TreeScope.
        // open_tab activates the new tab, so tab_b is now active.
        let tab_b = app.open_tab(TabKind::Files).expect("second tab");
        assert_ne!(tab_a, tab_b);

        // Start a content request on tab A.
        app.activate_tab(tab_a);
        let gen_a = app.begin_active_tab_content_request();

        // Switch to tab B and start a content request there too.
        // Each tab has its own RequestGeneration counter; the tab_id
        // carried by the completion is what routes it correctly.
        app.activate_tab(tab_b);
        let gen_b = app.begin_active_tab_content_request();

        // Tab A's completion arrives first (out of order) and must land on
        // tab A, not the currently-active tab B.
        app.apply_content_completion(ContentCompletion {
            generation: gen_a,
            tab_id: tab_a.value(),
            kind: ContentKind::Preview,
            purpose: ContentPurpose::Display,
            result: Ok(content_snapshot("tab A content")),
        });

        let content_a = app
            .tabs
            .iter()
            .find(|tab| tab.id == tab_a)
            .unwrap()
            .content
            .lines
            .clone();
        let content_b = app
            .tabs
            .iter()
            .find(|tab| tab.id == tab_b)
            .unwrap()
            .content
            .lines
            .clone();
        assert_eq!(content_a, ["tab A content"]);
        assert_ne!(
            content_b, content_a,
            "tab B must not receive tab A's completion"
        );

        // Tab B's completion then arrives and lands on tab B.
        app.apply_content_completion(ContentCompletion {
            generation: gen_b,
            tab_id: tab_b.value(),
            kind: ContentKind::Preview,
            purpose: ContentPurpose::Display,
            result: Ok(content_snapshot("tab B content")),
        });

        let content_b = app
            .tabs
            .iter()
            .find(|tab| tab.id == tab_b)
            .unwrap()
            .content
            .lines
            .clone();
        assert_eq!(content_b, ["tab B content"]);
    }

    #[test]
    fn concurrent_tab_diff_requests_bind_review_identity_to_originator() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("file.txt"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();

        let tab_a = app.active_tab_id();
        let tab_b = app.open_tab(TabKind::Files).expect("second tab");
        assert_ne!(tab_a, tab_b);

        // Simulate a diff request on tab A with review path "a.txt".
        app.activate_tab(tab_a);
        let gen_a = app.begin_active_tab_content_request();
        let path_a = RepoPath {
            repo_id: RepoId::for_test("repo"),
            relative: PathBuf::from("a.txt"),
        };
        app.tab_mut().content.pending_diff_path = Some((gen_a, path_a.clone()));

        // Switch to tab B and start a diff request with review path "b.txt".
        // Without per-tab pending_diff_path, this would overwrite tab A's
        // review identity.
        app.activate_tab(tab_b);
        let gen_b = app.begin_active_tab_content_request();
        let path_b = RepoPath {
            repo_id: RepoId::for_test("repo"),
            relative: PathBuf::from("b.txt"),
        };
        app.tab_mut().content.pending_diff_path = Some((gen_b, path_b.clone()));

        // Tab A's diff completion arrives first and must bind path_a.
        app.apply_content_completion(ContentCompletion {
            generation: gen_a,
            tab_id: tab_a.value(),
            kind: ContentKind::Diff,
            purpose: ContentPurpose::Display,
            result: Ok(content_snapshot("diff a")),
        });

        let diff_a = app
            .tabs
            .iter()
            .find(|tab| tab.id == tab_a)
            .unwrap()
            .content
            .current_diff_path
            .clone();
        assert_eq!(diff_a, Some(path_a), "tab A must bind its own review path");

        // Tab B's diff completion then arrives and must bind path_b.
        app.apply_content_completion(ContentCompletion {
            generation: gen_b,
            tab_id: tab_b.value(),
            kind: ContentKind::Diff,
            purpose: ContentPurpose::Display,
            result: Ok(content_snapshot("diff b")),
        });

        let diff_b = app
            .tabs
            .iter()
            .find(|tab| tab.id == tab_b)
            .unwrap()
            .content
            .current_diff_path
            .clone();
        assert_eq!(diff_b, Some(path_b), "tab B must bind its own review path");
    }

    #[test]
    fn current_worker_errors_leave_snapshots_intact_and_end_loading() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("file.txt"), "fixture").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        let original_entries = app.all_entries.clone();

        let refresh = app.refresh_requests.begin();
        app.apply_refresh_completion(RefreshCompletion {
            generation: refresh,
            result: Err("fixture refresh error".to_owned()),
        });
        assert!(!app.is_refreshing());
        assert_eq!(app.all_entries, original_entries);
        assert_eq!(
            app.last_error.as_deref(),
            Some("refresh failed: fixture refresh error")
        );

        let content = app.begin_active_tab_content_request();
        app.apply_content_completion(ContentCompletion {
            generation: content,
            tab_id: 0,
            kind: ContentKind::Preview,
            purpose: ContentPurpose::Display,
            result: Ok(content_snapshot("recovered content")),
        });
        assert_eq!(
            app.last_error.as_deref(),
            Some("refresh failed: fixture refresh error")
        );

        let content = app.begin_active_tab_content_request();
        app.apply_content_completion(ContentCompletion {
            generation: content,
            tab_id: 0,
            kind: ContentKind::Preview,
            purpose: ContentPurpose::Display,
            result: Err("fixture content error".to_owned()),
        });
        assert!(!app.is_content_loading());
        assert!(app.tab_mut().content.lines[0].contains("Unable to preview file"));
        assert_eq!(
            app.last_error.as_deref(),
            Some("content failed: fixture content error")
        );
    }

    #[test]
    fn startup_depth_boundary_is_not_reported_as_partial() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir_all(directory.path().join("nested/deeper")).unwrap();
        let graph = RepoGraph::discover_with_options(
            directory.path(),
            DiscoveryOptions {
                max_entries: 8,
                max_repositories: 8,
                max_depth: 1,
            },
        )
        .unwrap();
        assert!(graph.report().is_truncated());

        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: false,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        assert!(!app.repository_graph_truncated);
        assert!(!app.git_changes_truncated);
        assert!(
            app.visible_git_rows()
                .iter()
                .all(|row| !row.label.starts_with("[partial]"))
        );
    }

    #[test]
    fn full_repository_truncation_sets_status_without_a_selectable_row() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir_all(directory.path().join("nested/deeper")).unwrap();
        let graph = RepoGraph::discover_with_options(
            directory.path(),
            DiscoveryOptions {
                max_entries: 8,
                max_repositories: 8,
                max_depth: 1,
            },
        )
        .unwrap();
        assert!(graph.report().is_truncated());

        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        assert!(app.repository_graph_truncated);
        assert!(app.git_changes_truncated);
        assert!(
            app.visible_git_rows()
                .iter()
                .all(|row| !row.label.starts_with("[partial]"))
        );
    }

    #[test]
    fn truncated_scan_keeps_single_file_filter_for_an_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("late-notes.md");
        fs::write(&file, "kept\n").unwrap();

        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.tab_mut().files_mut().single_file = Some(PathBuf::from("late-notes.md"));
        // A scan truncated inside the workspace root leaves root-level tail
        // entries unenumerated, and the root itself cannot appear in
        // unloaded_directories (its relative path is empty). The in-memory
        // scan therefore proves nothing about existence; the deletion check
        // must consult the filesystem.
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: true,
                unloaded_directories: HashSet::new(),
            },
            graph: None,
            existing_changes: HashSet::new(),
            full_repository_discovery: false,
        });

        assert_eq!(
            app.tab().files().single_file,
            Some(PathBuf::from("late-notes.md"))
        );
        assert_eq!(app.clipboard_status, None);
    }

    #[test]
    fn truncated_scan_still_drops_filter_for_a_deleted_file() {
        let directory = tempfile::tempdir().unwrap();

        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.tab_mut().files_mut().single_file = Some(PathBuf::from("late-notes.md"));
        // The filesystem check is authoritative in both directions: a
        // truncated (inconclusive) scan must not keep a filter whose file
        // is really gone.
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: true,
                unloaded_directories: HashSet::new(),
            },
            graph: None,
            existing_changes: HashSet::new(),
            full_repository_discovery: false,
        });

        assert_eq!(app.tab().files().single_file, None);
        assert!(
            app.clipboard_status
                .as_deref()
                .is_some_and(|status| status.contains("no longer exists"))
        );
    }

    #[test]
    fn startup_hard_limit_still_sets_partial_status() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("nested")).unwrap();
        let graph = RepoGraph::discover_with_options(
            directory.path(),
            DiscoveryOptions {
                max_entries: 0,
                max_repositories: 8,
                max_depth: 1,
            },
        )
        .unwrap();
        assert!(graph.report().is_truncated());

        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: false,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        assert!(app.repository_graph_truncated);
        assert!(app.git_changes_truncated);
        assert!(
            app.visible_git_rows()
                .iter()
                .all(|row| !row.label.starts_with("[partial]"))
        );
    }

    #[test]
    fn git_changes_groups_root_repositories_by_directory() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        init_git_repository(&root.join("team-a/repo-one"));
        init_git_repository(&root.join("team-a/repo-two"));
        init_git_repository(&root.join("solo"));

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        let rows = app.visible_git_rows();
        let team_a = rows
            .iter()
            .find(|row| {
                row.label == "team-a" && matches!(row.identity, GitRowIdentity::VirtualDirectory(_))
            })
            .expect("virtual directory team-a");
        assert_eq!(team_a.depth, 0);
        assert!(team_a.is_container());

        let repo_one = rows
            .iter()
            .find(|row| row.label == "repo-one")
            .expect("repo-one row");
        assert_eq!(repo_one.depth, 1);
        assert!(repo_one.ancestors.contains(&team_a.identity));

        // A repository at the workspace root stays flat, not grouped.
        let solo = rows
            .iter()
            .find(|row| row.label == "solo")
            .expect("solo row");
        assert_eq!(solo.depth, 0);
    }

    #[cfg(unix)]
    #[test]
    fn git_changes_follows_directory_symlink_to_repo() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let external = tempfile::tempdir().unwrap();
        init_git_repository(&external.path().join("linked-repo"));
        symlink(external.path(), root.join("link")).unwrap();

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        assert!(
            graph.report().errors.is_empty(),
            "{:?}",
            graph.report().errors
        );
        let snapshot = graph
            .repositories()
            .iter()
            .find(|snapshot| snapshot.node.kind == RepoKind::Symlinked)
            .expect("symlinked repository");
        assert_eq!(
            snapshot.node.workspace_relative,
            Some(PathBuf::from("link/linked-repo"))
        );
        assert!(
            graph
                .report()
                .symlinks
                .iter()
                .any(|(access, _)| access == Path::new("link"))
        );

        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        let rows = app.visible_git_rows();
        let link = rows
            .iter()
            .find(|row| {
                row.label == "link" && matches!(row.identity, GitRowIdentity::VirtualDirectory(_))
            })
            .expect("virtual directory for the symlink");
        assert!(link.detail.starts_with("→ "), "{}", link.detail);
        let repo = rows
            .iter()
            .find(|row| row.label == "linked-repo")
            .expect("linked repository row");
        assert!(repo.ancestors.contains(&link.identity));
    }

    #[cfg(unix)]
    #[test]
    fn git_changes_follows_symlink_to_repository_root() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let external = tempfile::tempdir().unwrap();
        let repo_path = external.path().join("direct-repo");
        init_git_repository(&repo_path);
        symlink(&repo_path, root.join("repo-link")).unwrap();

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        assert!(
            graph.report().errors.is_empty(),
            "{:?}",
            graph.report().errors
        );
        let snapshot = graph
            .repositories()
            .iter()
            .find(|snapshot| snapshot.node.kind == RepoKind::Symlinked)
            .expect("symlinked repository");
        assert_eq!(
            snapshot.node.workspace_relative,
            Some(PathBuf::from("repo-link"))
        );

        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        let rows = app.visible_git_rows();
        let repo = rows
            .iter()
            .find(|row| row.label == "repo-link")
            .expect("repository row labeled by link name");
        assert!(repo.detail.starts_with("symlink · → "), "{}", repo.detail);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_repo_changes_render_with_relative_paths() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let external = tempfile::tempdir().unwrap();
        let repo_path = external.path().join("dirty-repo");
        init_git_repository(&repo_path);
        fs::write(repo_path.join("untracked.txt"), "hello\n").unwrap();
        symlink(&repo_path, root.join("dirty-link")).unwrap();

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        let projected_change_count = graph.projected_change_count();
        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        let rows = app.visible_git_rows();
        let repo = rows
            .iter()
            .find(|row| row.label == "dirty-link")
            .expect("symlinked repository row");
        let change = rows
            .iter()
            .find(|row| row.label == "untracked.txt")
            .expect("change row with relative label");
        assert!(change.ancestors.contains(&repo.identity));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_repo_diff_and_preview_load_through_repo_boundary() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let external = tempfile::tempdir().unwrap();
        let repo_path = external.path().join("diff-repo");
        init_git_repository(&repo_path);
        fs::write(repo_path.join("tracked.txt"), "before\n").unwrap();
        for args in [
            ["add", "."].as_slice(),
            ["commit", "-m", "initial", "--quiet"].as_slice(),
        ] {
            let output = Command::new("git")
                .args(["-c", "user.email=test@example.com", "-c", "user.name=Test"])
                .args(args)
                .current_dir(&repo_path)
                .output()
                .unwrap();
            assert!(output.status.success());
        }
        fs::write(repo_path.join("tracked.txt"), "after\n").unwrap();
        symlink(&repo_path, root.join("diff-link")).unwrap();

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        let change = graph
            .repositories()
            .iter()
            .flat_map(|snapshot| snapshot.changes.iter())
            .find(|change| change.path.relative == Path::new("tracked.txt"))
            .expect("tracked change")
            .clone();

        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: graph.projected_change_count(),
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        app.request_content(
            ContentKind::Diff,
            "tracked.txt".to_owned(),
            ContentTarget::Repository(change.clone()),
        );
        app.wait_for_background();
        assert!(
            app.tab().content.lines.iter().any(|line| line == "+after"),
            "diff lines: {:?}",
            app.tab().content.lines
        );

        app.request_content(
            ContentKind::Preview,
            "tracked.txt".to_owned(),
            ContentTarget::Repository(change),
        );
        app.wait_for_background();
        assert!(
            app.tab().content.lines.iter().any(|line| line == "after"),
            "preview lines: {:?}",
            app.tab().content.lines
        );
    }

    #[test]
    fn ctrl_b_toggles_tree_visibility_and_width() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(temp.path().join("state").into_os_string()),
        )]);
        let workspace = tempfile::tempdir().unwrap();
        let mut app = App::new(workspace.path().to_path_buf()).unwrap();
        assert!(!app.tree_hidden);
        let shown = app.tree_panel_width(120);
        assert!(shown >= ui::MIN_TREE_WIDTH);

        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert!(app.tree_hidden);
        assert_eq!(app.tree_panel_width(120), 0);

        // Uppercase variant toggles back.
        app.handle_key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::CONTROL));
        assert!(!app.tree_hidden);
        assert_eq!(app.tree_panel_width(120), shown);
    }

    #[test]
    fn hiding_tree_moves_focus_to_content_and_keeps_it_on_show() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(temp.path().join("state").into_os_string()),
        )]);
        let workspace = tempfile::tempdir().unwrap();
        let mut app = App::new(workspace.path().to_path_buf()).unwrap();
        assert_eq!(app.focused_pane, FocusPane::Tree);

        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert!(app.tree_hidden);
        assert_eq!(app.focused_pane, FocusPane::Content);

        // Showing again keeps content focus; the tree does not steal it back.
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert!(!app.tree_hidden);
        assert_eq!(app.focused_pane, FocusPane::Content);
    }

    #[test]
    fn hidden_tree_rejects_focus_migration_keys() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(temp.path().join("state").into_os_string()),
        )]);
        let workspace = tempfile::tempdir().unwrap();
        let mut app = App::new(workspace.path().to_path_buf()).unwrap();
        app.toggle_tree_visibility();
        assert_eq!(app.focused_pane, FocusPane::Content);

        // Neither the global `h` binding nor the content-pane Left binding may
        // route focus back to the invisible tree.
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.focused_pane, FocusPane::Content);
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.focused_pane, FocusPane::Content);
    }

    #[test]
    fn hidden_layout_starts_with_content_focus() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(
            state_dir.join("layout.json"),
            r#"{"tree_side":"right","tree_hidden":true}"#,
        )
        .unwrap();
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(state_dir.into_os_string()),
        )]);
        let workspace = tempfile::tempdir().unwrap();
        let app = App::new(workspace.path().to_path_buf()).unwrap();
        assert!(app.tree_hidden);
        assert_eq!(app.focused_pane, FocusPane::Content);
    }

    #[test]
    fn tree_docks_right_by_default() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(temp.path().join("state").into_os_string()),
        )]);
        let workspace = tempfile::tempdir().unwrap();
        let mut app = App::new(workspace.path().to_path_buf()).unwrap();
        assert_eq!(app.tree_side(), crate::config::TreeSide::Right);

        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        // Tree body sits to the right of the content body.
        assert!(app.ui_regions.tree_body.x > app.ui_regions.content_body.x);
        assert!(app.ui_regions.divider.width > 0);
    }

    #[test]
    fn hidden_tree_yields_full_width_content() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(temp.path().join("state").into_os_string()),
        )]);
        let workspace = tempfile::tempdir().unwrap();
        let mut app = App::new(workspace.path().to_path_buf()).unwrap();
        app.toggle_tree_visibility();

        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.ui_regions.tree_body.width, 0);
        assert_eq!(app.ui_regions.divider.width, 0);
        // Content takes the full body width (minus the 1-col text inset).
        assert!(app.ui_regions.content_body.width >= 119);
    }

    #[test]
    fn tree_visibility_persists_across_instances() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(state_dir.clone().into_os_string()),
        )]);
        let workspace = tempfile::tempdir().unwrap();
        let mut app = App::new(workspace.path().to_path_buf()).unwrap();
        app.toggle_tree_visibility();
        assert!(app.tree_hidden);

        // A fresh instance loads the persisted hidden state.
        let second = App::new(workspace.path().to_path_buf()).unwrap();
        assert!(second.tree_hidden);
    }

    #[test]
    fn git_changes_nests_issues_under_their_directory() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        init_git_repository(&root.join("team-a/healthy"));
        // A stale worktree marker: `.git` points at a missing Git directory.
        let stale = root.join("team-a/stale-marker");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join(".git"), "gitdir: /nonexistent/git/directory\n").unwrap();

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        assert!(graph.report().errors.is_empty());
        assert!(!graph.report().warnings.is_empty());

        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);
        // A stale marker is a soft warning: visible in the tree but it does not
        // raise the repository-error count.
        assert_eq!(app.repository_error_count, 0);

        let rows = app.visible_git_rows();
        let team_a = rows
            .iter()
            .find(|row| {
                row.label == "team-a" && matches!(row.identity, GitRowIdentity::VirtualDirectory(_))
            })
            .expect("virtual directory team-a");
        let issue = rows
            .iter()
            .find(|row| matches!(row.kind, GitRowKind::Issue(_)))
            .expect("issue row");
        assert!(issue.warning);
        assert_eq!(issue.label, "[skipped] stale-marker");
        assert_eq!(issue.depth, team_a.depth + 1);
        assert!(issue.ancestors.contains(&team_a.identity));
    }

    #[test]
    fn git_changes_hides_ignored_error_paths() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        init_git_repository(&root.join("repo"));
        let stale = root.join("stale-marker");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join(".git"), "gitdir: /nonexistent/git/directory\n").unwrap();

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        let stale_path = stale.canonicalize().unwrap();

        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);
        // The warning row is visible but never counted as a repository error.
        assert_eq!(app.repository_error_count, 0);
        assert!(
            app.visible_git_rows()
                .iter()
                .any(|row| matches!(row.kind, GitRowKind::Issue(_)) && row.warning)
        );

        app.ignored_error_paths.insert(stale_path);
        app.rebuild_git_rows();
        assert!(
            app.visible_git_rows()
                .iter()
                .all(|row| !matches!(row.kind, GitRowKind::Issue(_)))
        );
        // The header error count must stay in sync with the hidden rows.
        assert_eq!(app.repository_error_count, 0);
    }

    #[test]
    fn ignoring_repository_path_suppresses_status_error() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        // A repository whose index is corrupt: `git rev-parse` still succeeds
        // (so it is discovered) but `git status` fails, producing a hard
        // status_error on the repository row. A nested stale submodule marker
        // adds a soft warning under the same repository.
        let repo = root.join("broken-repo");
        init_git_repository(&repo);
        fs::write(repo.join("tracked"), "content\n").unwrap();
        let output = Command::new("git")
            .args(["add", "tracked"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = Command::new("git")
            .args([
                "-c",
                "user.email=test@test.com",
                "-c",
                "user.name=Test",
                "commit",
                "-m",
                "seed index",
            ])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
        fs::write(
            repo.join(".git").join("index"),
            b"not a valid git index\xff\xfe",
        )
        .unwrap();
        // Soft warning nested under the repository.
        let submodule = repo.join("proto");
        fs::create_dir_all(&submodule).unwrap();
        fs::write(
            submodule.join(".git"),
            "gitdir: /nonexistent/modules/proto\n",
        )
        .unwrap();

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();

        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        // Only the repository's status failure is a hard error; the stale
        // submodule marker is a soft warning and is not counted.
        assert_eq!(app.repository_error_count, 1);
        assert!(
            app.visible_git_rows()
                .iter()
                .any(|row| matches!(row.kind, GitRowKind::Issue(_)) && row.warning)
        );

        let repo_path = repo.canonicalize().unwrap();
        app.ignored_error_paths.insert(repo_path);
        app.rebuild_git_rows();

        // After ignoring the repository path, the hard status error and the
        // soft warning beneath it are both suppressed; the count drops to zero.
        assert!(app.visible_git_rows().iter().all(|row| matches!(
            &row.kind,
            GitRowKind::Repository {
                status_error: None,
                ..
            }
        )));
        assert_eq!(app.repository_error_count, 0);
    }

    #[test]
    fn lazy_directory_completion_keeps_selection_below_the_loaded_folder() {
        use crate::tree::FileCategory;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().to_path_buf();

        let mk = |relative: &str, is_dir: bool| FileEntry {
            relative: PathBuf::from(relative),
            is_dir,
            category: FileCategory::Plain,
            depth: relative.matches('/').count(),
            status: None,
            contains_changes: false,
            exists: true,
            symlink_target: None,
        };

        // Initial shallow scan: a lazy (unloaded) folder `a` at the top plus
        // many regular files below it.
        let mut initial = vec![mk("a", true)];
        for index in 0..40 {
            initial.push(mk(&format!("f{index:02}"), false));
        }
        let mut unloaded = HashSet::new();
        unloaded.insert(PathBuf::from("a"));

        let mut app = App::new(root).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            scan: ScanResult {
                entries: initial,
                truncated: false,
                unloaded_directories: unloaded,
            },
            ..empty_snapshot()
        });
        app.apply_tree_scope(TreeScope::AllFiles);

        // The folder is expanded (its scan is pending), but the user moves the
        // selection down near the bottom, like scrolling or pressing ↓ past the
        // not-yet-loaded folder.
        app.tab_mut()
            .files_mut()
            .expansion
            .insert(PathBuf::from("a"), true);
        app.rebuild_visible_rows();
        let bottom = app.tree_row_count() - 1;
        app.select(bottom);
        assert_eq!(
            app.selected_relative_path().as_deref(),
            Some(Path::new("f39"))
        );
        let index_before = app.tab().tree_state.selected().unwrap();

        // The pending scan of `a` completes; its children sort in above the
        // current selection.
        let children = vec![mk("a/a1", false), mk("a/a2", false)];
        app.apply_directory_completion(DirectoryCompletion {
            tree_epoch: app.tree_epoch,
            relative: PathBuf::from("a"),
            result: Ok(ScanResult {
                entries: children,
                truncated: false,
                unloaded_directories: HashSet::new(),
            }),
        });

        // The selection stays on the same entry instead of jumping back up to
        // the freshly loaded folder; its index only shifts down by the inserted
        // rows.
        assert_eq!(
            app.selected_relative_path().as_deref(),
            Some(Path::new("f39")),
            "a lazy directory completion must not drag the selection to the top"
        );
        assert_eq!(app.tab().tree_state.selected().unwrap(), index_before + 2);
    }

    #[test]
    fn lazy_directory_completion_after_expand_keeps_the_expanded_folder_selected() {
        use crate::tree::FileCategory;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().to_path_buf();
        let mk = |relative: &str, is_dir: bool| FileEntry {
            relative: PathBuf::from(relative),
            is_dir,
            category: FileCategory::Plain,
            depth: relative.matches('/').count(),
            status: None,
            contains_changes: false,
            exists: true,
            symlink_target: None,
        };

        let mut unloaded = HashSet::new();
        unloaded.insert(PathBuf::from("a"));
        let mut app = App::new(root).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            scan: ScanResult {
                entries: vec![mk("a", true), mk("f0", false)],
                truncated: false,
                unloaded_directories: unloaded,
            },
            ..empty_snapshot()
        });
        app.apply_tree_scope(TreeScope::AllFiles);
        // Expanding the folder selects it immediately (as toggle_expand does).
        app.tab_mut()
            .files_mut()
            .expansion
            .insert(PathBuf::from("a"), true);
        app.restore_visible_selection(Some(PathBuf::from("a")));
        assert_eq!(
            app.selected_relative_path().as_deref(),
            Some(Path::new("a"))
        );

        app.apply_directory_completion(DirectoryCompletion {
            tree_epoch: app.tree_epoch,
            relative: PathBuf::from("a"),
            result: Ok(ScanResult {
                entries: vec![mk("a/a1", false)],
                truncated: false,
                unloaded_directories: HashSet::new(),
            }),
        });

        // Expansion positioning is preserved even though the completion is
        // anchored through the recorded selection rather than completion.relative.
        assert_eq!(
            app.selected_relative_path().as_deref(),
            Some(Path::new("a"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_changes_preserves_non_utf8_path_components() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        // A directory whose name is not valid UTF-8 (0x80, 0x81 are
        // continuation bytes without a leading byte).
        let non_utf8 = OsString::from_vec(vec![0x80, 0x81]);
        let group = root.join("group");
        let repo_dir = group.join(&non_utf8);
        init_git_repository(&repo_dir);

        let graph = RepoGraph::discover_with_options(
            root,
            DiscoveryOptions {
                max_entries: 128,
                max_repositories: 16,
                max_depth: 8,
            },
        )
        .unwrap();
        let mut app = App::new(root.to_path_buf()).unwrap();
        app.apply_refresh_snapshot(RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            graph: Some(graph),
            existing_changes: HashSet::new(),
            full_repository_discovery: true,
        });
        app.apply_tree_scope(TreeScope::GitChanges);

        // The repository must appear even though its path is not UTF-8.
        assert!(
            app.visible_git_rows()
                .iter()
                .any(|row| matches!(&row.kind, GitRowKind::Repository { .. })),
            "repository with non-UTF-8 path must appear in the Git tree"
        );
    }

    #[test]
    fn issue_hint_detects_stale_worktree_marker() {
        let workspace = tempfile::tempdir().unwrap();
        let stale = workspace.path().join("stale-wt");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join(".git"), "gitdir: /nonexistent/git/directory\n").unwrap();
        let hint = issue_hint(&stale, "Git marker is not a valid worktree")
            .expect("stale marker should produce a hint");
        assert!(hint.contains("git worktree prune"));
    }

    fn empty_snapshot() -> RefreshSnapshot {
        RefreshSnapshot {
            branch: None,
            projected_change_count: 0,
            graph: None,
            existing_changes: HashSet::new(),
            scan: ScanResult {
                entries: Vec::new(),
                truncated: false,
                unloaded_directories: HashSet::new(),
            },
            full_repository_discovery: true,
        }
    }

    fn content_snapshot(line: &str) -> ContentSnapshot {
        ContentSnapshot {
            provider: None,
            lines: vec![line.to_owned()],
            highlights: Vec::new(),
            show_line_numbers: false,
            identity: None,
            fold_source: FoldSource::None,
            fold_regions: Vec::new(),
            structure: crate::folding::StructureSnapshot::unavailable(),
            navigation_source: None,
            preview_kind: PreviewKind::Text,
            source_target: None,
        }
    }

    fn navigation_app(source: &str) -> App {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.keep();
        fs::write(root.join("caller.rs"), source).unwrap();
        fs::write(root.join("target.rs"), "fn target() {}\n").unwrap();
        let mut app = App::new(root).unwrap();
        app.wait_for_background();
        app.request_content(
            ContentKind::Preview,
            "caller.rs".to_owned(),
            ContentTarget::Workspace(PathBuf::from("caller.rs")),
        );
        app.wait_for_background();
        app.focused_pane = FocusPane::Content;
        app.ui_regions.content_inner = Rect::new(0, 0, 80, 20);
        app.ui_regions.content_body = app.ui_regions.content_inner;
        app.tab_mut().content.navigation_caret = NavigationCaret {
            point: SourcePosition { line: 0, byte: 3 },
            preferred_display_column: 3,
        };
        app
    }

    fn init_git_repository(path: &Path) {
        fs::create_dir_all(path).unwrap();
        let output = Command::new("git")
            .args(["-c", "init.defaultBranch=main", "init", "--quiet"])
            .current_dir(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn mark_local_symbols_incomplete(app: &mut App) {
        let mut structure = app.tab_mut().content.structure.clone();
        structure.symbols.clear();
        structure.symbols_complete = false;
        app.tab_mut().content.structure = structure.clone();
        let mut source = app
            .tab()
            .content
            .navigation_source
            .as_ref()
            .map(|source| source.as_ref().clone())
            .unwrap();
        source.structure = Arc::new(structure);
        app.tab_mut().content.navigation_source = Some(Arc::new(source));
    }

    fn protocol_symbol(
        name: &str,
        selection_range: SourceRange,
        parent: Option<usize>,
    ) -> ProtocolDocumentSymbol {
        ProtocolDocumentSymbol::for_app_test(
            name,
            selection_range,
            selection_range,
            parent,
            None,
            None,
        )
    }

    fn set_search_result(app: &mut App, path: &str) {
        let search = app.search.as_mut().unwrap();
        search.results = vec![SearchResult {
            path: PathBuf::from(path),
            is_dir: false,
            line_number: None,
            line: None,
            match_range: None,
            source_match_range: None,
        }];
        app.search_list_state.select(Some(0));
    }

    #[test]
    fn search_cancel_restores_navigation_identity_and_rejects_late_preview_state() {
        let mut app = navigation_app("fn caller() {}\n");
        let caller_source = app.tab().content.navigation_source.clone().unwrap();
        let caller_version = app.tab().content.navigation_document_version;
        let caller_caret = NavigationCaret {
            point: SourcePosition { line: 0, byte: 4 },
            preferred_display_column: 4,
        };
        let caller_highlight = SourceRange {
            start: SourcePosition { line: 0, byte: 3 },
            end: SourcePosition { line: 0, byte: 9 },
        };
        app.tab_mut().content.navigation_caret = caller_caret;
        app.tab_mut().content.navigation_target_highlight = Some(caller_highlight);
        app.set_navigation_status(NavigationStatusLevel::Info, "caller navigation state");
        let history_entry = app.current_navigation_entry().unwrap();
        app.navigation_back.push_back(history_entry);
        let original_tree_scope = app.tree_scope;
        let original_tree_selection = app.tab_mut().tree_state.selected();

        app.open_search(SearchMode::Files);
        set_search_result(&mut app, "target.rs");
        app.preview_search_selection();
        app.wait_for_background();
        let target_source = app.tab().content.navigation_source.clone().unwrap();
        let target_version = app.tab().content.navigation_document_version;
        assert_ne!(target_source.identity, caller_source.identity);

        app.close_search(true);
        assert_eq!(
            app.tab()
                .content
                .navigation_source
                .as_ref()
                .map(|source| &source.identity),
            Some(&caller_source.identity)
        );
        assert_eq!(
            app.tab().content.navigation_document_version,
            caller_version
        );
        assert_eq!(app.tab_mut().content.navigation_caret, caller_caret);
        assert_eq!(
            app.tab_mut().content.navigation_target_highlight,
            Some(caller_highlight)
        );
        let restored_source = app.tab().content.navigation_source.as_ref().unwrap();
        assert_eq!(restored_source.absolute_path, caller_source.absolute_path);
        assert_eq!(restored_source.server_root, caller_source.server_root);
        assert_eq!(restored_source.text, caller_source.text);
        assert_eq!(app.navigation_back.len(), 1);
        assert_eq!(app.tree_scope, original_tree_scope);
        assert_eq!(app.tab_mut().tree_state.selected(), original_tree_selection);

        app.request_semantic_navigation(NavigationOperation::Definition);
        let current = app.navigation_invocation.clone().unwrap();
        assert_eq!(current.source_identity, caller_source.identity);
        assert_eq!(current.source_version, caller_version);
        assert!(matches!(
            current.origin.target.range,
            NavigationTargetRange::Source(range) if range.contains(caller_caret.point)
        ));
        app.apply_navigation_completion(NavigationRuntimeCompletion {
            generation: current.generation,
            operation: NavigationOperation::Definition,
            source_identity: target_source.identity.clone(),
            source_version: target_version,
            result: NavigationProtocolResult::Locations(Vec::new()),
        });
        assert_eq!(
            app.navigation_invocation
                .as_ref()
                .map(|invocation| (&invocation.source_identity, invocation.source_version)),
            Some((&caller_source.identity, caller_version))
        );
        app.cancel_pending_navigation();
    }

    #[test]
    fn search_accept_adopts_target_navigation_identity_while_empty_and_error_cancel_restore() {
        let mut app = navigation_app("fn caller() {}\n");
        let caller = app.tab().content.navigation_source.clone().unwrap();

        app.open_search(SearchMode::Files);
        set_search_result(&mut app, "target.rs");
        app.preview_search_selection();
        app.wait_for_background();
        app.accept_search_selection();
        app.wait_for_background();
        assert!(app.search.is_none());
        assert_eq!(
            app.tab()
                .content
                .navigation_source
                .as_ref()
                .map(|source| source.identity.path()),
            Some(Path::new("target.rs"))
        );

        app.request_content(
            ContentKind::Preview,
            "caller.rs".to_owned(),
            ContentTarget::Workspace(PathBuf::from("caller.rs")),
        );
        app.wait_for_background();
        let restored_caller = app.tab().content.navigation_source.clone().unwrap();
        assert_eq!(restored_caller.identity, caller.identity);

        for (lines, error) in [
            (vec!["No matches".to_owned()], None),
            (
                vec!["Search failed".to_owned()],
                Some("search fixture error".to_owned()),
            ),
        ] {
            app.open_search(SearchMode::Text);
            app.set_info(lines);
            app.last_error = error;
            app.close_search(true);
            assert_eq!(
                app.tab()
                    .content
                    .navigation_source
                    .as_ref()
                    .map(|source| &source.identity),
                Some(&restored_caller.identity)
            );
            assert_eq!(
                app.tab_mut().content.identity.as_ref(),
                Some(&restored_caller.identity)
            );
        }
    }

    #[test]
    fn complete_local_document_symbols_open_immediately_without_runtime_pending() {
        let mut app = navigation_app("mod outer {\n    fn inner() {}\n}\n");
        assert!(app.tab_mut().content.structure.symbols_complete);

        app.open_document_symbols();

        assert!(app.navigation_invocation.is_none());
        let picker = app.navigation_picker.as_ref().unwrap();
        assert_eq!(picker.title, "Document Symbols");
        assert!(
            picker
                .results
                .iter()
                .any(|item| item.label.contains("outer"))
        );
        assert!(
            picker
                .results
                .iter()
                .any(|item| item.label.contains("inner"))
        );
    }

    #[test]
    fn incomplete_document_symbols_without_lsp_report_unavailable_and_stay_put() {
        let mut app = navigation_app("fn caller() {}\n");
        mark_local_symbols_incomplete(&mut app);
        let before = app.tab_mut().content.identity.clone();

        app.open_document_symbols();
        assert!(app.navigation_invocation.is_some());
        for _ in 0..100 {
            app.poll_background();
            if app.navigation_invocation.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        assert_eq!(app.tab_mut().content.identity, before);
        assert!(app.navigation_picker.is_none());
        assert!(
            app.navigation_status
                .as_ref()
                .is_some_and(|status| status.message.contains("unavailable for Rust"))
        );
    }

    #[test]
    fn lsp_document_symbols_preserve_nested_and_flat_labels_utf16_and_atomic_selection() {
        let mut app = navigation_app("// 😀 target\nfn caller() {}\n");
        mark_local_symbols_incomplete(&mut app);
        app.open_document_symbols();
        let invocation = app.navigation_invocation.clone().unwrap();
        let emoji_name = SourceRange {
            start: SourcePosition { line: 0, byte: 8 },
            end: SourcePosition { line: 0, byte: 14 },
        };
        let caller_name = SourceRange {
            start: SourcePosition { line: 1, byte: 3 },
            end: SourcePosition { line: 1, byte: 9 },
        };
        app.apply_document_symbol_completion(NavigationDocumentSymbolCompletion {
            generation: invocation.generation,
            source_identity: invocation.source_identity.clone(),
            source_version: invocation.source_version,
            symbols: vec![
                protocol_symbol("target", emoji_name, None),
                protocol_symbol("caller", caller_name, Some(0)),
            ],
        });

        let picker = app.navigation_picker.as_ref().unwrap();
        assert_eq!(picker.results.len(), 2);
        assert!(picker.results[0].label.contains("caller.rs:1:7 · target"));
        assert!(
            picker.results[1]
                .label
                .starts_with("  caller.rs:2:4 · caller")
        );
        app.move_navigation_picker(1);
        app.accept_navigation_picker_selection();
        assert!(app.navigation_picker.is_none());
        assert_eq!(
            app.tab_mut().content.navigation_caret.point,
            caller_name.start
        );
        assert_eq!(
            app.tab_mut().content.navigation_target_highlight,
            Some(caller_name)
        );
        assert_eq!(app.navigation_back.len(), 1);

        mark_local_symbols_incomplete(&mut app);
        app.open_document_symbols();
        let invocation = app.navigation_invocation.clone().unwrap();
        app.apply_document_symbol_completion(NavigationDocumentSymbolCompletion {
            generation: invocation.generation,
            source_identity: invocation.source_identity,
            source_version: invocation.source_version,
            symbols: vec![
                protocol_symbol("flat-a", emoji_name, None),
                protocol_symbol("flat-b", caller_name, None),
            ],
        });
        let picker = app.navigation_picker.as_ref().unwrap();
        assert!(!picker.results[0].label.starts_with(' '));
        assert!(!picker.results[1].label.starts_with(' '));
    }

    #[test]
    fn late_document_symbol_completion_is_rejected_without_clearing_current_pending() {
        let mut app = navigation_app("fn caller() {}\n");
        mark_local_symbols_incomplete(&mut app);
        app.open_document_symbols();
        let invocation = app.navigation_invocation.clone().unwrap();
        let name = SourceRange {
            start: SourcePosition { line: 0, byte: 3 },
            end: SourcePosition { line: 0, byte: 9 },
        };

        app.apply_document_symbol_completion(NavigationDocumentSymbolCompletion {
            generation: invocation.generation.saturating_sub(1),
            source_identity: invocation.source_identity.clone(),
            source_version: invocation.source_version,
            symbols: vec![protocol_symbol("late", name, None)],
        });

        assert!(app.navigation_picker.is_none());
        assert_eq!(
            app.navigation_invocation
                .as_ref()
                .map(|current| current.generation),
            Some(invocation.generation)
        );
        app.cancel_pending_navigation();
    }

    #[test]
    fn lsp_document_symbol_zero_sets_status_and_single_still_uses_picker() {
        let mut app = navigation_app("fn caller() {}\n");
        mark_local_symbols_incomplete(&mut app);
        app.open_document_symbols();
        let first = app.navigation_invocation.clone().unwrap();
        app.apply_document_symbol_completion(NavigationDocumentSymbolCompletion {
            generation: first.generation,
            source_identity: first.source_identity,
            source_version: first.source_version,
            symbols: Vec::new(),
        });
        assert!(app.navigation_picker.is_none());
        assert!(
            app.navigation_status
                .as_ref()
                .is_some_and(|status| status.message == "No document symbols found.")
        );

        app.open_document_symbols();
        let second = app.navigation_invocation.clone().unwrap();
        let name = SourceRange {
            start: SourcePosition { line: 0, byte: 3 },
            end: SourcePosition { line: 0, byte: 9 },
        };
        app.apply_document_symbol_completion(NavigationDocumentSymbolCompletion {
            generation: second.generation,
            source_identity: second.source_identity,
            source_version: second.source_version,
            symbols: vec![protocol_symbol("caller", name, None)],
        });
        assert_eq!(
            app.navigation_picker
                .as_ref()
                .map(|picker| picker.results.len()),
            Some(1)
        );
    }

    #[test]
    fn terminal_navigation_failures_clear_pending_and_surface_status() {
        for message in [
            "language server initialize failed",
            "File revalidation worker became wedged.",
            "language server selected unsupported position encoding utf-8",
        ] {
            let mut app = navigation_app("fn caller() {}\n");
            app.request_semantic_navigation(NavigationOperation::Definition);
            let invocation = app.navigation_invocation.clone().unwrap();
            let before = app.tab_mut().content.identity.clone();
            app.apply_navigation_completion(NavigationRuntimeCompletion {
                generation: invocation.generation,
                operation: invocation.operation,
                source_identity: invocation.source_identity,
                source_version: invocation.source_version,
                result: NavigationProtocolResult::Failed(message.to_owned()),
            });
            assert!(app.navigation_invocation.is_none());
            assert_eq!(app.tab_mut().content.identity, before);
            assert!(
                app.navigation_status
                    .as_ref()
                    .is_some_and(|status| status.message.contains(message))
            );
        }
    }

    #[test]
    fn refresh_cancels_pending_definition_and_document_symbols_and_rejects_late_results() {
        let mut app = navigation_app("fn caller() {}\n");
        let identity = app.tab_mut().content.identity.clone();

        app.request_semantic_navigation(NavigationOperation::Definition);
        let definition = app.navigation_invocation.clone().unwrap();
        app.request_refresh(false);
        assert!(app.is_refreshing());
        assert!(app.navigation_invocation.is_none());
        assert!(app.tab().content.pending_navigation_stage.is_none());
        assert!(app.navigation_picker.is_none());
        assert!(!app.is_content_loading());
        assert!(app.navigation_status.is_none());

        app.apply_navigation_completion(NavigationRuntimeCompletion {
            generation: definition.generation,
            operation: definition.operation,
            source_identity: definition.source_identity,
            source_version: definition.source_version,
            result: NavigationProtocolResult::Locations(Vec::new()),
        });
        assert!(app.navigation_invocation.is_none());
        assert!(app.navigation_status.is_none());
        assert_eq!(app.tab_mut().content.identity, identity);

        app.wait_for_background();
        assert!(!app.is_refreshing());

        mark_local_symbols_incomplete(&mut app);
        app.open_document_symbols();
        let symbols = app.navigation_invocation.clone().unwrap();
        app.request_refresh(false);
        assert!(app.navigation_invocation.is_none());
        app.apply_document_symbol_completion(NavigationDocumentSymbolCompletion {
            generation: symbols.generation,
            source_identity: symbols.source_identity,
            source_version: symbols.source_version,
            symbols: vec![protocol_symbol(
                "late",
                SourceRange {
                    start: SourcePosition { line: 0, byte: 3 },
                    end: SourcePosition { line: 0, byte: 9 },
                },
                None,
            )],
        });
        assert!(app.navigation_picker.is_none());
        assert!(app.navigation_status.is_none());
        app.wait_for_background();
        assert!(!app.is_refreshing());
        assert!(!app.is_content_loading());
    }

    #[test]
    fn refresh_failure_keeps_the_installed_graph_root_but_cancels_navigation_loading() {
        let mut app = navigation_app("fn caller() {}\n");
        let source = app.tab().content.navigation_source.clone().unwrap();
        let graph = app.repo_graph.clone();
        app.request_semantic_navigation(NavigationOperation::Definition);
        let pending = app.navigation_invocation.clone().unwrap();

        let refresh = app.request_refresh(false);
        app.apply_refresh_completion(RefreshCompletion {
            generation: refresh,
            result: Err("fixture refresh failure".to_owned()),
        });

        assert!(!app.is_refreshing());
        assert!(!app.is_content_loading());
        assert!(app.navigation_invocation.is_none());
        assert!(app.tab().content.pending_navigation_stage.is_none());
        assert_eq!(
            app.tab()
                .content
                .navigation_source
                .as_ref()
                .map(|source| &source.server_root),
            Some(&source.server_root)
        );
        assert_eq!(
            app.repo_graph.as_ref().map(RepoGraph::workspace_root),
            graph.as_ref().map(RepoGraph::workspace_root)
        );
        assert_eq!(
            app.last_refresh_error.as_deref(),
            Some("refresh failed: fixture refresh failure")
        );

        app.apply_navigation_completion(NavigationRuntimeCompletion {
            generation: pending.generation,
            operation: pending.operation,
            source_identity: pending.source_identity,
            source_version: pending.source_version,
            result: NavigationProtocolResult::Locations(Vec::new()),
        });
        assert!(app.navigation_status.is_none());
    }

    #[test]
    fn refresh_closes_picker_and_cancels_navigation_stage_content_loading() {
        let mut picker_app = navigation_picker_app(4);
        assert!(picker_app.navigation_picker.is_some());
        let refresh = picker_app.request_refresh(false);
        assert!(picker_app.navigation_picker.is_none());
        picker_app.apply_refresh_completion(RefreshCompletion {
            generation: refresh,
            result: Ok(empty_snapshot()),
        });

        let mut stage_app = navigation_app("fn caller() {}\n");
        let origin = stage_app.current_navigation_entry().unwrap();
        let generation = stage_app.next_navigation_generation();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::Definition,
            source_identity: origin.target.document.clone(),
            source_version: stage_app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: FocusPane::Content,
            tab_id: stage_app.active_tab,
        };
        let target =
            ContentIdentity::from_absolute(&stage_app.root, &stage_app.root.join("target.rs"))
                .unwrap();
        stage_app.accept_navigation_target(
            invocation,
            NavigationTarget {
                document: target,
                range: NavigationTargetRange::Utf16(lsp_types::Range::new(
                    lsp_types::Position::new(0, 3),
                    lsp_types::Position::new(0, 9),
                )),
            },
        );
        assert!(stage_app.tab().content.pending_navigation_stage.is_some());
        assert!(stage_app.is_content_loading());

        let refresh = stage_app.request_refresh(false);
        assert!(stage_app.tab().content.pending_navigation_stage.is_none());
        assert!(!stage_app.is_content_loading());
        stage_app.apply_refresh_completion(RefreshCompletion {
            generation: refresh,
            result: Ok(empty_snapshot()),
        });
        assert!(!stage_app.is_refreshing());
        assert!(!stage_app.is_content_loading());
    }

    #[test]
    fn view_root_preference_overrides_server_root_only_for_contained_docs() {
        let app_root = PathBuf::from("/workspace");
        let preferred = app_root.join("subproject");
        let doc_under = preferred.join("src/main.rs");
        let doc_outside = app_root.join("other.rs");

        // Document under the preferred root: server root moves to it.
        let mut source = NavigationSource {
            identity: ContentIdentity::Workspace(PathBuf::from("subproject/src/main.rs")),
            absolute_path: doc_under.clone(),
            content_root: app_root.clone(),
            disk_raw_len: 0,
            server_root: app_root.clone(),
            language: crate::navigation::language_for_path(Path::new("main.rs")).unwrap(),
            text: Arc::from(""),
            line_index: Arc::new(crate::navigation::LineIndex::new(Arc::from("")).unwrap()),
            structure: Arc::new(crate::folding::StructureSnapshot::unavailable()),
        };
        App::apply_view_root_preference(&mut source, &app_root, Some(&preferred));
        assert_eq!(source.server_root, preferred);

        // Document outside the preferred root: server root stays the app root.
        let mut source = NavigationSource {
            identity: ContentIdentity::Workspace(PathBuf::from("other.rs")),
            absolute_path: doc_outside,
            content_root: app_root.clone(),
            disk_raw_len: 0,
            server_root: app_root.clone(),
            language: crate::navigation::language_for_path(Path::new("other.rs")).unwrap(),
            text: Arc::from(""),
            line_index: Arc::new(crate::navigation::LineIndex::new(Arc::from("")).unwrap()),
            structure: Arc::new(crate::folding::StructureSnapshot::unavailable()),
        };
        App::apply_view_root_preference(&mut source, &app_root, Some(&preferred));
        assert_eq!(source.server_root, app_root);

        // A nested-repository server root (not the app root) is never
        // overridden by the preference.
        let nested = app_root.join("vendor/repo");
        let mut source = NavigationSource {
            identity: ContentIdentity::Workspace(PathBuf::from("vendor/repo/lib.rs")),
            absolute_path: nested.join("lib.rs"),
            content_root: app_root.clone(),
            disk_raw_len: 0,
            server_root: nested.clone(),
            language: crate::navigation::language_for_path(Path::new("lib.rs")).unwrap(),
            text: Arc::from(""),
            line_index: Arc::new(crate::navigation::LineIndex::new(Arc::from("")).unwrap()),
            structure: Arc::new(crate::folding::StructureSnapshot::unavailable()),
        };
        App::apply_view_root_preference(&mut source, &app_root, Some(&preferred));
        assert_eq!(source.server_root, nested);
    }

    #[test]
    fn successful_refresh_rebinds_nested_server_root_without_reloading_visible_content() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let old_root = root.join("a");
        let new_root = old_root.join("b");
        init_git_repository(&old_root);
        let relative = PathBuf::from("a/b/caller.rs");
        let source_text = "fn caller() {\n    caller();\n}\nfn helper() {}\n";
        fs::create_dir_all(&new_root).unwrap();
        fs::write(root.join(&relative), source_text).unwrap();

        let mut app = App::new(root.clone()).unwrap();
        app.wait_for_background();
        app.request_content(
            ContentKind::Preview,
            relative.display().to_string(),
            ContentTarget::Workspace(relative.clone()),
        );
        app.wait_for_background();
        app.focused_pane = FocusPane::Content;
        app.ui_regions.content_inner = Rect::new(0, 0, 30, 3);
        app.ui_regions.content_body = app.ui_regions.content_inner;
        app.collapse_all_folds();
        app.tab_mut().content.scroll = 1;
        app.tab_mut().content.navigation_caret = NavigationCaret {
            point: SourcePosition { line: 1, byte: 4 },
            preferred_display_column: 4,
        };
        let highlight = SourceRange {
            start: SourcePosition { line: 1, byte: 4 },
            end: SourcePosition { line: 1, byte: 10 },
        };
        app.tab_mut().content.navigation_target_highlight = Some(highlight);
        app.navigation_back
            .push_back(app.current_navigation_entry().unwrap());

        let old_source = app.tab().content.navigation_source.clone().unwrap();
        assert_eq!(old_source.server_root, old_root.canonicalize().unwrap());
        let lines = app.tab_mut().content.lines.clone();
        let folds = app.tab_mut().content.collapsed_folds.clone();
        let viewport = app.tab_mut().content.scroll;
        let version = app.tab().content.navigation_document_version;
        let caret = app.tab_mut().content.navigation_caret;
        let history = app.navigation_back.clone();
        app.open_search(SearchMode::Files);

        fs::remove_dir_all(old_root.join(".git")).unwrap();
        init_git_repository(&new_root);
        let canonical_new_root = new_root.canonicalize().unwrap();
        app.request_refresh(true);
        app.wait_for_background();

        let rebound = app.tab().content.navigation_source.as_ref().unwrap();
        assert_eq!(rebound.server_root, canonical_new_root);
        assert_eq!(rebound.identity, old_source.identity);
        assert_eq!(rebound.absolute_path, old_source.absolute_path);
        assert_eq!(rebound.disk_raw_len, old_source.disk_raw_len);
        assert_eq!(rebound.language, old_source.language);
        assert_eq!(rebound.text, old_source.text);
        assert!(Arc::ptr_eq(&rebound.text, &old_source.text));
        assert!(Arc::ptr_eq(&rebound.line_index, &old_source.line_index));
        assert!(Arc::ptr_eq(&rebound.structure, &old_source.structure));
        assert_eq!(app.tab_mut().content.lines, lines);
        assert_eq!(app.tab_mut().content.collapsed_folds, folds);
        assert_eq!(app.tab_mut().content.scroll, viewport);
        assert_eq!(app.tab().content.navigation_document_version, version);
        assert_eq!(app.tab_mut().content.navigation_caret, caret);
        assert_eq!(
            app.tab_mut().content.navigation_target_highlight,
            Some(highlight)
        );
        assert_eq!(app.navigation_back.len(), history.len());
        let actual_history = app.navigation_back.back().unwrap();
        let expected_history = history.back().unwrap();
        assert_eq!(actual_history.target, expected_history.target);
        assert_eq!(actual_history.viewport.line, expected_history.viewport.line);
        assert_eq!(
            actual_history.viewport.byte_start,
            expected_history.viewport.byte_start
        );
        assert_eq!(
            actual_history.viewport.effective_scroll,
            expected_history.viewport.effective_scroll
        );
        assert!(!app.is_refreshing());
        assert!(!app.is_content_loading());

        app.close_search(true);
        assert_eq!(
            app.tab()
                .content
                .navigation_source
                .as_ref()
                .map(|source| source.server_root.as_path()),
            Some(canonical_new_root.as_path())
        );
        assert_eq!(app.tab_mut().content.lines, lines);
        assert_eq!(app.tab_mut().content.collapsed_folds, folds);
        assert_eq!(app.tab_mut().content.scroll, viewport);
        assert_eq!(app.navigation_back.len(), history.len());
        assert_eq!(
            app.navigation_back.back().unwrap().target,
            history.back().unwrap().target
        );

        app.request_semantic_navigation(NavigationOperation::Definition);
        assert!(app.navigation_invocation.is_some());
        assert_eq!(
            app.tab()
                .content
                .navigation_source
                .as_ref()
                .map(|source| source.server_root.as_path()),
            Some(canonical_new_root.as_path())
        );
        app.cancel_pending_navigation();

        let generation = app.begin_active_tab_content_request();
        app.apply_content_completion(ContentCompletion {
            generation,
            tab_id: 0,
            kind: ContentKind::Preview,
            purpose: ContentPurpose::Display,
            result: Ok(ContentSnapshot {
                provider: Some("builtin:text".to_owned()),
                lines: lines.clone(),
                highlights: Vec::new(),
                show_line_numbers: true,
                identity: Some(old_source.identity.clone()),
                fold_source: FoldSource::BuiltinText,
                fold_regions: old_source.structure.folds.clone(),
                structure: old_source.structure.as_ref().clone(),
                navigation_source: Some(old_source.as_ref().clone()),
                preview_kind: PreviewKind::Text,
                source_target: None,
            }),
        });
        assert_eq!(
            app.tab()
                .content
                .navigation_source
                .as_ref()
                .map(|source| source.server_root.as_path()),
            Some(canonical_new_root.as_path())
        );
    }

    #[test]
    fn refresh_degrades_a_source_whose_workspace_identity_is_no_longer_valid() {
        let mut app = navigation_app("fn caller() {}\n");
        let lines = app.tab_mut().content.lines.clone();
        let mut invalid = app
            .tab()
            .content
            .navigation_source
            .as_ref()
            .unwrap()
            .as_ref()
            .clone();
        invalid.absolute_path = app.root.join("../outside.rs");
        app.tab_mut().content.navigation_source = Some(Arc::new(invalid));

        app.rebind_navigation_sources_after_refresh();

        assert!(app.tab().content.navigation_source.is_none());
        assert_eq!(app.tab_mut().content.lines, lines);
        assert!(app.tab_mut().content.identity.is_some());
    }

    fn navigation_picker_app(count: usize) -> App {
        let source = (0..count)
            .map(|index| format!("fn item_{index}() {{}}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut app = navigation_app(&source);
        let origin = app.current_navigation_entry().unwrap();
        let generation = app.next_navigation_generation();
        let identity = app
            .tab()
            .content
            .navigation_source
            .as_ref()
            .unwrap()
            .identity
            .clone();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::DocumentSymbols,
            source_identity: identity.clone(),
            source_version: app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: FocusPane::Content,
            tab_id: app.active_tab,
        };
        let results = (0..count)
            .map(|index| {
                let range = SourceRange {
                    start: SourcePosition {
                        line: index,
                        byte: 3,
                    },
                    end: SourcePosition {
                        line: index,
                        byte: 9,
                    },
                };
                NavigationPickerItem {
                    target: NavigationTarget {
                        document: identity.clone(),
                        range: NavigationTargetRange::Source(range),
                    },
                    label: format!("caller.rs:{}:4 · item_{index}", index + 1),
                    detail: None,
                }
            })
            .collect();
        app.open_navigation_picker("Document Symbols", invocation, results);
        app
    }

    #[test]
    fn navigation_picker_uses_preview_and_grouped_results_only_when_wide_enough() {
        let mut app = navigation_picker_app(3);
        let backend = TestBackend::new(140, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();

        assert!(app.ui_regions.navigation_preview.width >= 48);
        assert!(app.ui_regions.navigation_results.width >= 32);
        let wide = terminal.backend().buffer().content();
        let wide = wide.iter().map(|cell| cell.symbol()).collect::<String>();
        assert!(wide.contains("fn item_0"));
        assert!(wide.contains("caller.rs"));

        let backend = TestBackend::new(70, 18);
        let mut narrow_terminal = Terminal::new(backend).unwrap();
        narrow_terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.ui_regions.navigation_preview, Rect::default());
        assert!(app.ui_regions.navigation_results.width > 0);
    }

    #[test]
    fn scrolled_navigation_picker_mouse_click_commits_the_visible_location() {
        let mut app = navigation_picker_app(40);
        app.navigation_picker
            .as_mut()
            .unwrap()
            .list_state
            .select(Some(30));
        let backend = TestBackend::new(50, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let offset = app.navigation_picker.as_ref().unwrap().list_state.offset();
        assert!(offset > 0);
        let visible_row =
            1usize.min(usize::from(app.ui_regions.navigation_results.height).saturating_sub(1));
        let expected = offset + visible_row;
        let expected_result = match app
            .navigation_picker
            .as_ref()
            .and_then(|picker| picker.visible_rows.get(expected))
        {
            Some(NavigationPickerRow::Result(index)) => *index,
            row => panic!("expected a result row, got {row:?}"),
        };
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.ui_regions.navigation_results.x,
            row: app
                .ui_regions
                .navigation_results
                .y
                .saturating_add(u16::try_from(visible_row).unwrap()),
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(mouse);
        assert!(app.navigation_picker.is_none());
        assert_eq!(
            app.tab_mut().content.navigation_caret.point.line,
            expected_result
        );
    }

    #[test]
    fn resized_narrow_navigation_picker_ignores_outside_hit_and_commits_visible_location() {
        let mut app = navigation_picker_app(40);
        app.navigation_picker
            .as_mut()
            .unwrap()
            .list_state
            .select(Some(35));
        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        terminal.resize(Rect::new(0, 0, 32, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let picker = app.navigation_picker.as_ref().unwrap();
        let offset = picker.list_state.offset();
        let visible = usize::from(app.ui_regions.navigation_results.height);
        assert!(visible > 0);
        let last_visible = visible - 1;
        let expected = offset + last_visible;
        let expected_result = match picker.visible_rows.get(expected) {
            Some(NavigationPickerRow::Result(index)) => *index,
            row => panic!("expected a result row, got {row:?}"),
        };

        // The row immediately outside the results viewport must not select or
        // commit a location.
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.ui_regions.navigation_results.x,
            row: app.ui_regions.navigation_results.bottom(),
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            app.navigation_picker
                .as_ref()
                .unwrap()
                .list_state
                .selected(),
            Some(35)
        );

        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.ui_regions.navigation_results.x,
            row: app
                .ui_regions
                .navigation_results
                .y
                .saturating_add(u16::try_from(last_visible).unwrap()),
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.navigation_picker.is_none());
        assert_eq!(
            app.tab_mut().content.navigation_caret.point.line,
            expected_result
        );
    }

    #[test]
    fn semantic_navigation_without_an_available_engine_keeps_the_preview_in_place() {
        let mut app = navigation_app("fn caller() {}\n");
        let before = app.tab_mut().content.lines.clone();
        let identity = app.tab_mut().content.identity.clone();

        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        for _ in 0..100 {
            app.poll_background();
            if app.navigation_invocation.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        assert_eq!(app.tab_mut().content.lines, before);
        assert_eq!(app.tab_mut().content.identity, identity);
        assert!(
            app.navigation_status
                .as_ref()
                .is_some_and(|status| status.message.contains("unavailable for Rust"))
        );
        assert!(app.navigation_back.is_empty());
    }

    #[test]
    fn unified_control_shortcuts_dispatch_semantic_navigation() {
        let cases = [
            (
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
                NavigationOperation::Definition,
            ),
            (
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                NavigationOperation::References,
            ),
            (
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                NavigationOperation::Implementations,
            ),
        ];

        for (key, expected) in cases {
            let mut app = navigation_app("fn caller() {}\n");
            app.handle_key(key);
            assert_eq!(
                app.navigation_invocation
                    .as_ref()
                    .map(|invocation| invocation.operation),
                Some(expected)
            );
            app.cancel_pending_navigation();
        }
    }

    #[test]
    fn ctrl_s_opens_local_document_symbols_in_the_results_popup() {
        let mut app = navigation_app("fn caller() {}\n");

        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));

        let picker = app.navigation_picker.as_ref().unwrap();
        assert_eq!(picker.title, "Document Symbols");
        assert_eq!(picker.results.len(), 1);
        assert!(picker.preview.is_some());
    }

    #[test]
    fn references_and_implementations_always_open_results_even_for_one_location() {
        for operation in [
            NavigationOperation::References,
            NavigationOperation::Implementations,
        ] {
            let mut app = navigation_app("fn caller() {}\n");
            app.request_semantic_navigation(operation);
            let invocation = app.navigation_invocation.clone().unwrap();
            let uri = crate::navigation::path_to_lsp_uri(&app.root.join("caller.rs")).unwrap();
            app.apply_navigation_completion(NavigationRuntimeCompletion {
                generation: invocation.generation,
                operation,
                source_identity: invocation.source_identity,
                source_version: invocation.source_version,
                result: NavigationProtocolResult::Locations(vec![ProtocolLocation::for_app_test(
                    uri,
                    lsp_types::Range::new(
                        lsp_types::Position::new(0, 3),
                        lsp_types::Position::new(0, 9),
                    ),
                )]),
            });

            let picker = app.navigation_picker.as_ref().unwrap();
            assert_eq!(picker.results.len(), 1);
            assert_eq!(picker.groups.len(), 1);
            assert_eq!(
                picker.visible_rows,
                [
                    NavigationPickerRow::Group(0),
                    NavigationPickerRow::Result(0)
                ]
            );
            assert!(picker.preview.is_some());
        }
    }

    #[test]
    fn navigation_opens_a_dependency_source_without_selecting_it_in_the_tree() {
        let mut app = navigation_app("fn caller() {}\n");
        let dependency = app
            .root
            .parent()
            .unwrap()
            .join("dependency-cache/example.com/module@v1.2.3");
        fs::create_dir_all(&dependency).unwrap();
        fs::write(dependency.join("go.mod"), "module example.com/module\n").unwrap();
        fs::write(dependency.join("source.rs"), "pub fn dependency() {}\n").unwrap();
        // Windows temporary-directory paths can carry an extended-length
        // prefix until normalized. Model the URI sent by a language server,
        // which uses its canonical filesystem spelling.
        let dependency = dependency.canonicalize().unwrap();
        let target_path = dependency.join("source.rs");
        let uri = crate::navigation::path_to_lsp_uri(&target_path).unwrap();
        let classified_target = crate::navigation::lsp_uri_to_navigation_target(&uri, &app.root)
            .expect("the external package fixture must classify as a safe dependency target");
        assert!(matches!(
            classified_target,
            NavigationFileTarget::Dependency(_)
        ));
        let caller = app.tab_mut().content.identity.clone().unwrap();

        app.request_semantic_navigation(NavigationOperation::Definition);
        let invocation = app.navigation_invocation.clone().unwrap();
        app.apply_navigation_completion(NavigationRuntimeCompletion {
            generation: invocation.generation,
            operation: invocation.operation,
            source_identity: invocation.source_identity,
            source_version: invocation.source_version,
            result: NavigationProtocolResult::Locations(vec![ProtocolLocation::for_app_test(
                uri,
                lsp_types::Range::new(
                    lsp_types::Position::new(0, 7),
                    lsp_types::Position::new(0, 17),
                ),
            )]),
        });
        app.wait_for_background();

        let Some(ContentIdentity::Dependency { root, relative, .. }) =
            app.tab().content.identity.as_ref()
        else {
            panic!(
                "expected an external navigation target, got {:?}; status: {:?}",
                app.tab().content.identity,
                app.navigation_status
            );
        };
        assert!(root.ends_with(Path::new("dependency-cache/example.com/module@v1.2.3")));
        assert_eq!(relative, Path::new("source.rs"));
        assert_eq!(app.selected_content_title(), "Dependency Source");
        assert!(app.selected_content_label().starts_with("Dependency ·"));
        assert_eq!(app.tree_scope, TreeScope::AllFiles);
        assert!(
            app.all_entries
                .iter()
                .all(|entry| !entry.relative.starts_with("dependency-cache"))
        );
        assert_eq!(app.navigation_back.len(), 1);

        app.navigate_history(NavigationHistoryIntent::Back);
        app.wait_for_background();
        assert_eq!(app.tab_mut().content.identity.as_ref(), Some(&caller));
    }

    #[test]
    fn results_preview_loads_cross_file_without_replacing_content_until_accept() {
        let mut app = navigation_app("fn caller() {}\n");
        let caller = app.tab_mut().content.identity.clone().unwrap();
        let origin = app.current_navigation_entry().unwrap();
        let generation = app.next_navigation_generation();
        let target =
            ContentIdentity::from_absolute(&app.root, &app.root.join("target.rs")).unwrap();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::References,
            source_identity: caller.clone(),
            source_version: app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: FocusPane::Content,
            tab_id: app.active_tab,
        };
        app.open_navigation_picker(
            "References",
            invocation,
            vec![NavigationPickerItem {
                target: NavigationTarget {
                    document: target.clone(),
                    range: NavigationTargetRange::Utf16(lsp_types::Range::new(
                        lsp_types::Position::new(0, 3),
                        lsp_types::Position::new(0, 9),
                    )),
                },
                label: "target.rs:1:4".to_owned(),
                detail: None,
            }],
        );

        assert!(app.is_navigation_preview_loading());
        assert!(!app.is_content_loading());
        assert_eq!(app.tab_mut().content.identity.as_ref(), Some(&caller));
        app.wait_for_background();

        let picker = app.navigation_picker.as_ref().unwrap();
        let preview = picker.preview.as_ref().unwrap();
        assert_eq!(preview.path, Path::new("target.rs"));
        assert_eq!(preview.lines, ["fn target() {}"]);
        assert_eq!(app.tab_mut().content.identity.as_ref(), Some(&caller));

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.wait_for_background();
        assert!(app.navigation_picker.is_none());
        assert_eq!(app.tab_mut().content.identity.as_ref(), Some(&target));
        assert_eq!(app.navigation_back.len(), 1);
    }

    #[test]
    fn picker_preview_request_uses_invocation_tab_when_active_tab_has_switched() {
        // Regression: the picker was opened on tab A, then the active tab
        // switched to B which has a pending content request. The picker
        // preview request must be tagged with tab A (the invoker); tagged
        // with B it coalesces with and silently replaces tab B's request.
        //
        // Real tab switches close the picker, so the switch is simulated by
        // moving `active_tab` directly — this locks the routing invariant
        // independently of that UI behavior.
        let mut app = navigation_app("fn caller() {}\n");
        let tab_a = app.active_tab;

        app.runtime.suspend_content_processing();

        // Open tab B; its activation loads B's default content, leaving a
        // pending display request tagged with B.
        let tab_b = app.open_tab(TabKind::Files).unwrap();
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![(tab_b.value(), "display")]
        );

        // Switch back to A without reloading A's content (which would clear
        // its navigation source), then open a cross-file picker on A.
        app.active_tab = tab_a;
        let caller = app.tab().content.identity.clone().unwrap();
        let origin = app.current_navigation_entry().unwrap();
        let generation = app.next_navigation_generation();
        let target =
            ContentIdentity::from_absolute(&app.root, &app.root.join("target.rs")).unwrap();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::References,
            source_identity: caller,
            source_version: app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: FocusPane::Content,
            tab_id: tab_a,
        };
        app.open_navigation_picker(
            "References",
            invocation,
            vec![NavigationPickerItem {
                target: NavigationTarget {
                    document: target,
                    range: NavigationTargetRange::Utf16(lsp_types::Range::new(
                        lsp_types::Position::new(0, 3),
                        lsp_types::Position::new(0, 9),
                    )),
                },
                label: "target.rs:1:4".to_owned(),
                detail: None,
            }],
        );
        // The first preview request is tagged A and coexists with B's display.
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![
                (tab_b.value(), "display"),
                (tab_a.value(), "navigation_preview")
            ]
        );

        // The active tab switches to B while the picker stays open, then the
        // picker requests its preview again (e.g. on a selection change).
        app.active_tab = tab_b;
        app.request_navigation_picker_preview();

        // B's display request survives intact; the new preview request
        // coalesces with A's existing preview under tab A.
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![
                (tab_b.value(), "display"),
                (tab_a.value(), "navigation_preview")
            ]
        );
    }

    #[test]
    fn picker_preview_local_cancel_targets_invocation_tab_not_active_tab() {
        // Regression: local (same-file) preview resolution cancels the picker
        // invoker's stale pending request, never the active tab's. The tab
        // switch is simulated directly (see the async test above).
        let mut app = navigation_app("fn caller() {}\n");
        let tab_a = app.active_tab;

        app.runtime.suspend_content_processing();

        // Tab B opens with a pending display request of its own.
        let tab_b = app.open_tab(TabKind::Files).unwrap();
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![(tab_b.value(), "display")]
        );

        // Switch back to A without reloading its content and open a
        // same-file picker there.
        app.active_tab = tab_a;
        let identity = app
            .tab()
            .content
            .navigation_source
            .as_ref()
            .unwrap()
            .identity
            .clone();
        let origin = app.current_navigation_entry().unwrap();
        let generation = app.next_navigation_generation();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::DocumentSymbols,
            source_identity: identity.clone(),
            source_version: app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: FocusPane::Content,
            tab_id: tab_a,
        };
        app.open_navigation_picker(
            "Document Symbols",
            invocation,
            vec![NavigationPickerItem {
                target: NavigationTarget {
                    document: identity,
                    range: NavigationTargetRange::Source(SourceRange {
                        start: SourcePosition { line: 0, byte: 3 },
                        end: SourcePosition { line: 0, byte: 9 },
                    }),
                },
                label: "caller.rs:1:4 · caller".to_owned(),
                detail: None,
            }],
        );
        // Local resolution needs no worker request; B's display survives.
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![(tab_b.value(), "display")]
        );

        // The active tab switches to B while the picker stays open, then the
        // picker re-requests its local preview.
        app.active_tab = tab_b;
        app.request_navigation_picker_preview();

        // The cancel targets tab A (the invoker, which has nothing pending),
        // leaving tab B's display request untouched.
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![(tab_b.value(), "display")]
        );
    }

    /// Set up a cross-file navigation picker opened on tab A while the
    /// active tab is B (which has a pending display request). The tab switch
    /// is simulated directly because real switches close the picker.
    fn cross_file_picker_with_active_tab_switched() -> (App, TabId, TabId) {
        let mut app = navigation_app("fn caller() {}\n");
        let tab_a = app.active_tab;

        app.runtime.suspend_content_processing();

        let tab_b = app.open_tab(TabKind::Files).unwrap();
        app.active_tab = tab_a;

        let caller = app.tab().content.identity.clone().unwrap();
        let origin = app.current_navigation_entry().unwrap();
        let generation = app.next_navigation_generation();
        let target =
            ContentIdentity::from_absolute(&app.root, &app.root.join("target.rs")).unwrap();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::References,
            source_identity: caller,
            source_version: app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: FocusPane::Content,
            tab_id: tab_a,
        };
        app.open_navigation_picker(
            "References",
            invocation,
            vec![NavigationPickerItem {
                target: NavigationTarget {
                    document: target,
                    range: NavigationTargetRange::Utf16(lsp_types::Range::new(
                        lsp_types::Position::new(0, 3),
                        lsp_types::Position::new(0, 9),
                    )),
                },
                label: "target.rs:1:4".to_owned(),
                detail: None,
            }],
        );
        app.active_tab = tab_b;
        (app, tab_a, tab_b)
    }

    #[test]
    fn picker_enter_accept_cancels_invocation_tab_not_active_tab() {
        // Regression: accepting the picker (Enter) cancels the invoker's
        // pending preview request, never the active tab's pending content.
        let (mut app, tab_a, tab_b) = cross_file_picker_with_active_tab_switched();
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![
                (tab_b.value(), "display"),
                (tab_a.value(), "navigation_preview")
            ]
        );

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // B's display request survives; A's preview was cancelled and
        // replaced by A's navigation-stage request.
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![
                (tab_b.value(), "display"),
                (tab_a.value(), "navigation_stage")
            ]
        );
        assert!(app.navigation_picker.is_none());
    }

    #[test]
    fn picker_esc_close_cancels_invocation_tab_not_active_tab() {
        // Regression: closing the picker (Esc) cancels the invoker's pending
        // preview request, never the active tab's pending content.
        let (mut app, tab_a, tab_b) = cross_file_picker_with_active_tab_switched();
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![
                (tab_b.value(), "display"),
                (tab_a.value(), "navigation_preview")
            ]
        );

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // B's display request survives; A's preview was cancelled.
        assert_eq!(
            app.runtime.pending_content_summary(),
            vec![(tab_b.value(), "display")]
        );
        assert!(app.navigation_picker.is_none());
    }

    #[test]
    fn navigation_file_group_click_only_collapses_without_committing() {
        let mut app = navigation_picker_app(3);
        assert_eq!(
            app.navigation_picker.as_ref().unwrap().visible_rows.len(),
            4
        );

        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.ui_regions.navigation_results.x,
            row: app.ui_regions.navigation_results.y,
            modifiers: KeyModifiers::NONE,
        });

        let picker = app.navigation_picker.as_ref().unwrap();
        assert_eq!(picker.visible_rows, [NavigationPickerRow::Group(0)]);
        assert!(picker.preview.is_none());
        assert_eq!(
            app.tab_mut()
                .content
                .identity
                .as_ref()
                .map(ContentIdentity::path),
            Some(Path::new("caller.rs"))
        );
    }

    #[test]
    fn alt_hover_underlines_the_complete_token_and_alt_click_requests_definition() {
        let mut app = navigation_app("fn caller() {}\n");
        let column = u16::try_from(app.content_gutter_width().saturating_add(3)).unwrap();
        let hover = MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row: 0,
            modifiers: KeyModifiers::ALT,
        };

        app.handle_mouse(hover);
        let token = SourceRange {
            start: SourcePosition { line: 0, byte: 3 },
            end: SourcePosition { line: 0, byte: 9 },
        };
        assert_eq!(
            app.tab_mut().content.navigation_hover_highlight,
            Some(token)
        );
        assert!(app.navigation_highlights(0).iter().any(|highlight| {
            highlight.kind == HighlightKind::NavigationHover && highlight.range == (3..9)
        }));

        app.handle_mouse(MouseEvent {
            modifiers: KeyModifiers::NONE,
            ..hover
        });
        assert!(app.tab_mut().content.navigation_hover_highlight.is_none());

        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            ..hover
        });
        assert_eq!(
            app.navigation_invocation
                .as_ref()
                .map(|invocation| invocation.operation),
            Some(NavigationOperation::Definition)
        );
    }

    #[test]
    fn retired_navigation_aliases_do_not_dispatch_semantic_navigation() {
        let _env = crate::test_support::lock_env();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::EnvironmentGuard::apply(&[(
            "LATTE_LENS_STATE_DIR",
            Some(temp.path().join("state").into_os_string()),
        )]);
        let mut app = navigation_app("fn caller() {}\n");
        for key in [
            KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::F(7), KeyModifiers::ALT),
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
        ] {
            app.handle_key(key);
        }
        assert!(app.navigation_invocation.is_none());
    }

    #[test]
    fn stale_navigation_completion_cannot_replace_the_current_invocation() {
        let mut app = navigation_app("fn caller() {}\n");
        app.request_semantic_navigation(NavigationOperation::Definition);
        let invocation = app.navigation_invocation.clone().unwrap();
        let before = app.tab_mut().content.lines.clone();

        app.apply_navigation_completion(NavigationRuntimeCompletion {
            generation: invocation.generation.saturating_sub(1),
            operation: invocation.operation,
            source_identity: invocation.source_identity.clone(),
            source_version: invocation.source_version,
            result: NavigationProtocolResult::Locations(Vec::new()),
        });

        assert_eq!(app.tab_mut().content.lines, before);
        assert_eq!(
            app.navigation_invocation
                .as_ref()
                .map(|current| current.generation),
            Some(invocation.generation)
        );
        app.cancel_pending_navigation();
    }

    #[test]
    fn failed_cross_file_navigation_stage_is_atomic() {
        let mut app = navigation_app("fn caller() {}\n");
        let before_lines = app.tab_mut().content.lines.clone();
        let before_identity = app.tab_mut().content.identity.clone();
        let before_scope = app.tree_scope;
        let origin = app.current_navigation_entry().unwrap();
        let generation = app.next_navigation_generation();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::Definition,
            source_identity: origin.target.document.clone(),
            source_version: app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: app.focused_pane,
            tab_id: app.active_tab,
        };
        let target_path = app.root.join("target.rs");
        let target_identity = ContentIdentity::from_absolute(&app.root, &target_path).unwrap();
        app.accept_navigation_target(
            invocation,
            NavigationTarget {
                document: target_identity,
                range: NavigationTargetRange::Utf16(lsp_types::Range::new(
                    lsp_types::Position::new(0, 3),
                    lsp_types::Position::new(0, 9),
                )),
            },
        );
        let stage = app.tab().content.pending_navigation_stage.clone().unwrap();

        app.apply_content_completion(ContentCompletion {
            generation: stage.content_generation,
            tab_id: 0,
            kind: ContentKind::Preview,
            purpose: ContentPurpose::NavigationStage {
                navigation_generation: stage.invocation.generation,
            },
            result: Err("fixture stage failure".to_owned()),
        });

        assert_eq!(app.tab_mut().content.lines, before_lines);
        assert_eq!(app.tab_mut().content.identity, before_identity);
        assert_eq!(app.tree_scope, before_scope);
        assert!(app.navigation_back.is_empty());
        assert!(app.tab().content.pending_navigation_stage.is_none());
        assert!(
            app.navigation_status
                .as_ref()
                .is_some_and(|status| status.message.contains("fixture stage failure"))
        );
    }

    #[test]
    fn successful_cross_file_stage_commits_history_then_back_and_forward() {
        let mut app = navigation_app("fn caller() {}\n");
        let caller = app.tab_mut().content.identity.clone().unwrap();
        let origin = app.current_navigation_entry().unwrap();
        let generation = app.next_navigation_generation();
        let invocation = NavigationInvocation {
            generation,
            operation: NavigationOperation::Definition,
            source_identity: caller.clone(),
            source_version: app.tab().content.navigation_document_version,
            origin,
            history_intent: NavigationHistoryIntent::Jump,
            destination_viewport: None,
            return_focus: app.focused_pane,
            tab_id: app.active_tab,
        };
        let target_path = app.root.join("target.rs");
        let target = ContentIdentity::from_absolute(&app.root, &target_path).unwrap();
        app.accept_navigation_target(
            invocation,
            NavigationTarget {
                document: target.clone(),
                range: NavigationTargetRange::Utf16(lsp_types::Range::new(
                    lsp_types::Position::new(0, 3),
                    lsp_types::Position::new(0, 9),
                )),
            },
        );
        app.wait_for_background();

        assert_eq!(app.tab_mut().content.identity.as_ref(), Some(&target));
        assert_eq!(app.navigation_back.len(), 1);
        assert!(app.navigation_forward.is_empty());

        app.navigate_history(NavigationHistoryIntent::Back);
        app.wait_for_background();
        assert_eq!(app.tab_mut().content.identity.as_ref(), Some(&caller));
        assert!(app.navigation_back.is_empty());
        assert_eq!(app.navigation_forward.len(), 1);

        app.navigate_history(NavigationHistoryIntent::Forward);
        app.wait_for_background();
        assert_eq!(app.tab_mut().content.identity.as_ref(), Some(&target));
        assert_eq!(app.navigation_back.len(), 1);
        assert!(app.navigation_forward.is_empty());
    }

    #[test]
    fn copy_path_relative_returns_workspace_relative_path() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        let path = app
            .selected_copy_path(false)
            .expect("selected_copy_path returns Some for a file");
        assert_eq!(path, PathBuf::from("helper.rs"));
    }

    #[test]
    fn copy_path_relative_for_directory_has_no_trailing_slash() {
        let directory = tempfile::tempdir().unwrap();
        let src = directory.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("lib.rs"), "// lib\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        // Select the directory entry (first entry should be "src").
        let dir_path = app
            .all_entries
            .iter()
            .find(|e| e.relative == Path::new("src"))
            .map(|e| e.relative.clone())
            .expect("src directory is present");
        assert_eq!(dir_path, PathBuf::from("src"));

        let path = app
            .selected_copy_path(false)
            .expect("selected_copy_path returns Some");
        // The method does not append a slash; the caller adds it.
        assert_eq!(path, PathBuf::from("src"));
    }

    #[cfg(unix)]
    #[test]
    fn copy_path_resolve_returns_real_path_for_all_files_symlink() {
        use std::os::unix::fs::symlink;

        let parent = tempfile::tempdir().unwrap();
        let workspace = parent.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("real-target.txt");
        fs::write(&target, "real content\n").unwrap();
        symlink(&target, workspace.join("a-link.txt")).unwrap();

        let mut app = App::new(workspace.clone()).unwrap();
        app.wait_for_background();
        assert_eq!(app.tree_scope, TreeScope::AllFiles);

        let resolved = app
            .selected_copy_path(true)
            .expect("selected_copy_path(true) returns Some");
        // The resolved real path should point to the target, not the link.
        assert_eq!(resolved, target.canonicalize().unwrap_or(target.clone()));
        assert_ne!(resolved, workspace.join("a-link.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn copy_path_resolve_git_changes_scope_returns_none_without_git_repo() {
        use std::os::unix::fs::symlink;

        let parent = tempfile::tempdir().unwrap();
        let workspace = parent.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("real-target.txt");
        fs::write(&target, "real content\n").unwrap();
        symlink(&target, workspace.join("a-link.txt")).unwrap();

        let mut app = App::new(workspace.clone()).unwrap();
        app.wait_for_background();
        // Switch to Git Changes scope: without a git repo there are no rows,
        // so selected_entry() yields None and selected_copy_path() returns None.
        app.tree_scope = TreeScope::GitChanges;
        assert!(app.selected_copy_path(true).is_none());
    }

    #[test]
    fn copy_path_resolve_regular_file_returns_absolute_path() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("plain.txt"), "hello\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        let path = app
            .selected_copy_path(true)
            .expect("selected_copy_path returns Some");
        // App::new canonicalizes the root, so the resolved path uses the
        // canonical root. It does NOT additionally canonicalize the entry.
        let expected = directory
            .path()
            .canonicalize()
            .unwrap_or_else(|_| directory.path().to_path_buf())
            .join("plain.txt");
        assert_eq!(path, expected);
    }

    #[test]
    fn queue_selected_path_copy_sets_status_for_relative_file() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        app.queue_selected_path_copy(false);

        // Either the clipboard succeeded (status set) or failed (last_error set).
        // The path must appear in the status message on success.
        if let Some(status) = &app.clipboard_status {
            assert!(status.contains("Copied path"), "status: {status}");
            assert!(status.contains("helper.rs"), "status: {status}");
        } else {
            // Clipboard unavailable in test env: last_error should be set.
            assert!(app.last_error.is_some());
        }
    }

    #[test]
    fn queue_selected_path_copy_directory_gets_trailing_slash() {
        let directory = tempfile::tempdir().unwrap();
        let src = directory.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("lib.rs"), "// lib\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        // Select the "src" directory.
        let idx = app
            .all_entries
            .iter()
            .position(|e| e.relative == Path::new("src"))
            .expect("src directory exists");
        app.tab_mut().tree_state.select(Some(idx));
        app.queue_selected_path_copy(false);

        if let Some(status) = &app.clipboard_status {
            assert!(
                status.ends_with("src/"),
                "directory path should end with slash: {status}"
            );
        }
    }

    #[test]
    fn queue_selected_path_copy_no_selection_shows_guidance() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        // Clear the selection to simulate no entry selected.
        app.tab_mut().tree_state.select(None);
        app.queue_selected_path_copy(false);

        assert_eq!(
            app.clipboard_status.as_deref(),
            Some("Select a file or directory to copy its path")
        );
    }

    #[test]
    fn queue_selected_path_copy_sets_status_for_absolute_file() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        app.queue_selected_path_copy(true);

        // App::new canonicalizes the root, so use app.root for the expected path.
        let expected = app.root.join("helper.rs").display().to_string();
        let status = app
            .clipboard_status
            .as_deref()
            .expect("clipboard_status is set on successful copy");
        assert_eq!(status, format!("Copied absolute path: {expected}"));
    }

    #[test]
    fn queue_selected_path_copy_clears_pending_clipboard_text() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        // Simulate a stale content-selection copy pending flush.
        app.pending_clipboard_text = Some("stale selection text".to_owned());
        app.queue_selected_path_copy(false);

        // The path copy always clears the pending content-selection copy.
        assert!(
            app.pending_clipboard_text.is_none(),
            "pending_clipboard_text must be cleared after a path copy"
        );
    }

    #[test]
    fn queue_selected_path_copy_clears_last_error_on_success() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        // Simulate a stale copy error from a previous attempt.
        app.last_error = Some("copy failed: stale clipboard error".to_owned());
        app.queue_selected_path_copy(false);

        // A successful copy clears a prior "copy failed:" error.
        assert!(
            app.last_error.is_none(),
            "last_error should be cleared after a successful copy"
        );
        assert!(
            app.clipboard_status.is_some(),
            "clipboard_status should be set on success"
        );
    }

    #[test]
    fn queue_selected_path_copy_preserves_non_copy_error() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        // A non-copy error (not starting with "copy failed:") must be preserved.
        app.last_error = Some("scan failed: permission denied".to_owned());
        app.queue_selected_path_copy(false);

        assert_eq!(
            app.last_error.as_deref(),
            Some("scan failed: permission denied"),
            "non-copy errors must not be cleared by a successful path copy"
        );
    }

    #[cfg(feature = "rich-media")]
    fn image_preview_app() -> App {
        use std::io::Cursor;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.keep();
        let image = image::DynamicImage::ImageRgba8(image::ImageBuffer::from_fn(4, 2, |x, y| {
            image::Rgba([x as u8 * 60, y as u8 * 120, 80, 255])
        }));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        fs::write(root.join("sample.png"), bytes.into_inner()).unwrap();
        let mut app = App::new(root).unwrap();
        app.wait_for_background();
        app.ui_regions.content_inner = Rect::new(0, 0, 24, 12);
        app.ui_regions.content_body = app.ui_regions.content_inner;
        app
    }

    #[cfg(feature = "rich-media")]
    #[test]
    fn terminal_image_requires_an_explicit_unavailable_viewer_prompt() {
        let mut app = image_preview_app();
        assert!(matches!(
            app.tab_mut().content.preview_kind,
            PreviewKind::Image(crate::preview::ImagePreviewFormat::Png)
        ));
        let original_lines = app.tab_mut().content.lines.clone();

        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));

        assert_eq!(app.tab_mut().content.lines, original_lines);
        assert!(app.pending_terminal_image_preview.is_none());
        assert!(
            app.navigation_status
                .as_ref()
                .is_some_and(|status| status.message.contains("Press o first"))
        );
    }

    #[cfg(feature = "rich-media")]
    #[test]
    fn unavailable_viewer_prompt_can_render_or_cancel_truecolor_preview() {
        let mut app = image_preview_app();
        app.terminal_truecolor_supported = true;
        let target = app.tab_mut().content.source_target.clone().unwrap();
        let generation = app.external_open_requests.begin();
        app.apply_external_open_completion(ExternalOpenCompletion {
            generation,
            target: target.clone(),
            label: "sample.png".to_owned(),
            result: Ok(ExternalOpenOutcome::Unavailable {
                reason: "no graphical session".to_owned(),
                image_fallback: true,
            }),
        });
        assert!(app.pending_terminal_image_preview.is_some());
        assert!(
            app.tab_mut()
                .content
                .lines
                .iter()
                .any(|line| line.contains("Press i"))
        );

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.wait_for_background();
        assert!(app.pending_terminal_image_preview.is_none());
        assert!(
            app.tab_mut()
                .content
                .lines
                .iter()
                .any(|line| line.contains("Press o"))
        );

        let generation = app.external_open_requests.begin();
        app.apply_external_open_completion(ExternalOpenCompletion {
            generation,
            target,
            label: "sample.png".to_owned(),
            result: Ok(ExternalOpenOutcome::Unavailable {
                reason: "no graphical session".to_owned(),
                image_fallback: true,
            }),
        });
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        app.wait_for_background();

        assert!(app.pending_terminal_image_preview.is_none());
        assert!(
            app.tab_mut()
                .content
                .lines
                .iter()
                .any(|line| line.contains('▀')),
            "expected terminal image rows, got {:?}",
            app.tab_mut().content.lines
        );
        assert!(
            app.tab_mut()
                .content
                .highlights
                .iter()
                .flatten()
                .any(|highlight| { matches!(highlight.kind, HighlightKind::ImagePixel { .. }) })
        );
    }

    #[test]
    fn navigation_snapshot_syncs_markdown_presentation_anchor() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("a.md"), "# A\n").unwrap();
        fs::write(
            directory.path().join("b.md"),
            "# Navigated\n\nnav body marker\n",
        )
        .unwrap();
        fs::write(directory.path().join("c.rs"), "fn c() {}\n").unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        app.wait_for_background();

        // Simulate a cross-document semantic-navigation stage landing on
        // b.md: stages always request source presentation and then install the
        // loaded source snapshot.
        app.tab_mut().content.markdown_presentation = MarkdownPresentation::Source;
        app.install_navigation_snapshot(ContentSnapshot {
            provider: Some("text".to_owned()),
            lines: vec![
                "# Navigated".to_owned(),
                String::new(),
                "nav body marker".to_owned(),
            ],
            highlights: vec![Vec::new(), Vec::new(), Vec::new()],
            show_line_numbers: true,
            identity: Some(ContentIdentity::Workspace(PathBuf::from("b.md"))),
            fold_source: FoldSource::BuiltinText,
            fold_regions: Vec::new(),
            structure: StructureSnapshot::unavailable(),
            navigation_source: None,
            preview_kind: PreviewKind::Text,
            source_target: Some(ContentTarget::Workspace(PathBuf::from("b.md"))),
        });
        assert_eq!(
            app.tab().content.markdown_presentation_identity,
            Some(ContentIdentity::Workspace(PathBuf::from("b.md")))
        );

        // A subsequent Preview request for b.md (e.g. pressing p) keeps source.
        app.request_content(
            ContentKind::Preview,
            "b.md".to_owned(),
            ContentTarget::Workspace(PathBuf::from("b.md")),
        );
        app.wait_for_background();
        assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
        assert!(app.tab().content.show_line_numbers);

        // Navigating on to a non-Markdown document releases the pin; Markdown
        // still reopens in source under the new default.
        app.install_navigation_snapshot(ContentSnapshot {
            provider: Some("text".to_owned()),
            lines: vec!["fn c() {}".to_owned()],
            highlights: vec![Vec::new()],
            show_line_numbers: true,
            identity: Some(ContentIdentity::Workspace(PathBuf::from("c.rs"))),
            fold_source: FoldSource::BuiltinText,
            fold_regions: Vec::new(),
            structure: StructureSnapshot::unavailable(),
            navigation_source: None,
            preview_kind: PreviewKind::Text,
            source_target: Some(ContentTarget::Workspace(PathBuf::from("c.rs"))),
        });
        assert_eq!(app.tab().content.markdown_presentation_identity, None);
        assert_eq!(
            app.presentation_for_new_request(&ContentTarget::Workspace(PathBuf::from("b.md"))),
            MarkdownPresentation::Source
        );
    }

    fn drag_content(
        app: &mut App,
        start_column: u16,
        start_row: u16,
        end_column: u16,
        end_row: u16,
    ) {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: start_column,
            row: start_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: end_column,
            row: end_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: end_column,
            row: end_row,
            modifiers: KeyModifiers::NONE,
        });
    }

    fn resolve_diff_anchor(app: &App) -> Option<crate::send_agent::SelectionAnchor> {
        let content = &app.tab().content;
        let selection = content.selection?;
        let (start, end) = selection.normalized();
        let (trimmed_start, trimmed_end) = app.trimmed_diff_selection(start, end)?;
        app.diff_selection_anchor(trimmed_start.line, trimmed_end.line)
    }

    fn install_diff_selection(lines: Vec<&str>, start: usize, end: usize) -> App {
        install_diff_selection_offsets(lines, start, 0, end, 64)
    }

    fn install_diff_selection_offsets(
        lines: Vec<&str>,
        start_line: usize,
        start_byte: usize,
        end_line: usize,
        end_byte: usize,
    ) -> App {
        let directory = tempfile::tempdir().unwrap();
        let mut app = App::new(directory.path().to_path_buf()).unwrap();
        let owned: Vec<String> = lines.into_iter().map(str::to_owned).collect();
        let content = &mut app.tab_mut().content;
        content.mode = ContentMode::Diff;
        content.show_line_numbers = true;
        content.successful = true;
        content.diff_lines = annotate_diff(&owned);
        content.lines = owned;
        content.selection = Some(ContentSelection {
            anchor_before: ContentPoint {
                line: start_line,
                byte: start_byte,
            },
            anchor_after: ContentPoint {
                line: end_line,
                byte: end_byte,
            },
            head: ContentPoint {
                line: end_line,
                byte: end_byte,
            },
            dragging: false,
            dragged: true,
            send_armed: false,
            ctrl_was_down: false,
        });
        app
    }

    #[test]
    fn diff_edge_trimming_drops_a_mid_hunk_header_fragment() {
        // Mirrors the real gesture that began mid-way on git's
        // `@@ … @@ scope` hunk header and dragged across the change.
        let lines = vec![
            "diff --git a/docs/x.md b/docs/x.md",
            "@@ -56,8 +56,10 @@ Lens scope suffix here",
            " 1. gate one",
            " 2. gate two",
            "-old line",
            "+new line",
        ];
        let app = install_diff_selection_offsets(
            lines, 1, 30, // starts inside the hunk header, on its scope suffix
            5, 9,
        );
        let content = &app.tab().content;
        let (start, end) = content.selection.unwrap().normalized();
        let (trimmed_start, trimmed_end) = app
            .trimmed_diff_selection(start, end)
            .expect("patch body remains");
        assert_eq!(trimmed_start.line, 2, "hunk-header fragment is dropped");
        assert_eq!(trimmed_end.line, 5);
        let text = app
            .content_text_between(trimmed_start, trimmed_end)
            .unwrap();
        assert_eq!(text, " 1. gate one\n 2. gate two\n-old line\n+new line");
        assert!(!text.contains("scope suffix"));
        let anchor = resolve_diff_anchor(&app).expect("anchor resolves after trimming");
        assert_eq!(anchor.path, "docs/x.md");
        assert_eq!(anchor.start_line, 56);
    }

    #[test]
    fn diff_edge_trimming_keeps_a_full_hunk_header_and_drops_file_metadata() {
        let lines = vec![
            "diff --git a/x.rs b/x.rs",
            "index 000..111 100644",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1 +1 @@",
            "-old",
            "+new",
        ];
        // Drag from the index/metadata rows (full lines) through the hunk.
        let app = install_diff_selection_offsets(lines, 1, 0, 6, 4);
        let content = &app.tab().content;
        let (start, end) = content.selection.unwrap().normalized();
        let (trimmed_start, trimmed_end) = app
            .trimmed_diff_selection(start, end)
            .expect("patch body remains");
        assert_eq!(trimmed_start.line, 4, "the full @@ hunk header survives");
        let text = app
            .content_text_between(trimmed_start, trimmed_end)
            .unwrap();
        assert!(text.starts_with("@@ -1 +1 @@\n"));
        assert!(!text.contains("index 000"));
    }

    #[test]
    fn diff_metadata_only_selection_has_no_anchor() {
        let lines = vec![
            "diff --git a/x.rs b/x.rs",
            "index 000..111 100644",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1 +1 @@",
            "-old",
        ];
        // Select only metadata rows.
        let app = install_diff_selection_offsets(lines, 0, 0, 3, 64);
        assert!(resolve_diff_anchor(&app).is_none());
    }

    #[test]
    fn diff_anchor_resolves_file_and_new_lines_within_one_file() {
        let app = install_diff_selection(
            vec![
                "── WORKTREE ──",
                "diff --git a/a-first.txt b/a-first.txt",
                "--- a/a-first.txt",
                "+++ b/a-first.txt",
                "@@ -1 +1 @@",
                "-old",
                "+new",
            ],
            6,
            7,
        );
        let anchor = resolve_diff_anchor(&app).expect("single-file hunk anchors");
        assert_eq!(anchor.path, "a-first.txt");
        // -old has no new line; +new replaces it at the first new line.
        assert_eq!(anchor.start_line, 1);
        assert_eq!(anchor.end_line, 1);
        assert_eq!(anchor.language, Some("diff"));
        assert!(!anchor.gutter);
    }

    #[test]
    fn diff_anchor_is_none_when_selection_crosses_a_file_header() {
        let app = install_diff_selection(
            vec![
                "diff --git a/a.txt b/a.txt",
                "@@ -1 +1 @@",
                "-old",
                "+first",
                "diff --git a/b.txt b/b.txt",
                "@@ -1 +1 @@",
                "-old",
                "+second",
            ],
            2,
            7,
        );
        assert!(
            resolve_diff_anchor(&app).is_none(),
            "a multi-file patch cannot have one file anchor"
        );
    }

    #[test]
    fn diff_anchor_for_pure_deletion_uses_hunk_new_start() {
        let app = install_diff_selection(
            vec![
                "diff --git a/a.txt b/a.txt",
                "@@ -5,2 +5 @@",
                " keep",
                "-gone",
            ],
            3,
            3,
        );
        let anchor = resolve_diff_anchor(&app).expect("deletion anchors to the hunk");
        assert_eq!(anchor.path, "a.txt");
        assert_eq!((anchor.start_line, anchor.end_line), (5, 5));
    }
}
