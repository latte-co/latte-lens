//! Headless, UI-agnostic workspace inspection API for embedding Latte Lens
//! capabilities inside sibling tools such as Latte Code without duplicating
//! tree traversal, content-safe previewing, syntax highlighting, or read-only
//! Git diff logic.
//!
//! # Path and Safety Contract
//!
//! - Every path accepted by or returned from [`HeadlessWorkspace`] (except
//!   [`HeadlessWorkspace::root`]) is relative to the configured workspace root,
//!   even when the workspace is a subdirectory of a larger Git repository.
//! - [`HeadlessWorkspace::load_preview`] routes through Latte Lens's
//!   non-following, workspace-bounded [`PreviewRequest::open_regular`] safety
//!   gate and rejects empty, absolute, or parent-traversing (`..`) paths.
//! - [`HeadlessWorkspace::expand_directory`] follows directory symlinks just
//!   like Latte Lens's TUI All Files view while rejecting empty, absolute, or
//!   parent-traversing (`..`) paths.
//! - All Git queries route through the read-only system Git boundary
//!   ([`GitRepo`]) with optional locks disabled.

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

use anyhow::{Context, Result, bail};

pub use crate::git::DiffStat;
use crate::{
    diff::{DiffLineAnnotation, DiffLineKind, annotate_diff},
    git::{FileStatus, GitRepo, StatusMap},
    preview::{
        DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, HighlightSpan, PreviewKind, PreviewRegistry,
        PreviewRequest,
    },
    tree::{
        DEFAULT_INITIAL_SCAN_DEPTH, DEFAULT_MAX_ENTRIES, FileEntry, ScanResult, scan_directory,
        scan_with_depth,
    },
};

/// Bounded directory listing returned by [`HeadlessWorkspace::list_tree`] or
/// [`HeadlessWorkspace::expand_directory`].
#[derive(Clone, Debug)]
pub struct WorkspaceTreeSnapshot {
    /// Discovered files and directories in deterministic tree order, with every
    /// [`FileEntry::relative`] anchored to [`HeadlessWorkspace::root`].
    pub entries: Vec<FileEntry>,
    /// `true` when the scan stopped early after hitting [`DEFAULT_MAX_ENTRIES`].
    pub truncated: bool,
    /// Workspace-relative directory paths whose children were not yet
    /// enumerated (at the depth boundary or after hitting the entry cap) and
    /// can be loaded lazily via [`HeadlessWorkspace::expand_directory`].
    pub unloaded_directories: HashSet<PathBuf>,
}

impl From<ScanResult> for WorkspaceTreeSnapshot {
    fn from(value: ScanResult) -> Self {
        Self {
            entries: value.entries,
            truncated: value.truncated,
            unloaded_directories: value.unloaded_directories,
        }
    }
}

/// Content-safe, syntax-highlighted preview for a single workspace-relative
/// file.
#[derive(Clone, Debug)]
pub struct FilePreviewSnapshot {
    /// Path relative to [`HeadlessWorkspace::root`].
    pub path: PathBuf,
    /// Preview text lines produced by the winning preview provider.
    pub lines: Vec<String>,
    /// Per-line highlight spans aligned with `lines` (empty when unhighlighted).
    pub highlights: Vec<Vec<HighlightSpan>>,
    /// `true` when preview output hit the byte ([`DEFAULT_MAX_BYTES`]) or line
    /// ([`DEFAULT_MAX_LINES`]) cap.
    pub truncated: bool,
    /// Whether the preview provider recommends displaying a line-number gutter.
    pub show_line_numbers: bool,
    /// Semantic kind of the resolved preview (plain/highlighted text or image).
    pub kind: PreviewKind,
    /// Present when no preview provider supports the file (for example binary
    /// or non-regular files).
    pub unsupported_reason: Option<String>,
}

/// Summary of one uncommitted Git change inside the workspace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitChangeSummary {
    /// Path relative to [`HeadlessWorkspace::root`]. Passing this path directly
    /// to [`HeadlessWorkspace::load_file_diff`] resolves the same change.
    pub path: PathBuf,
    /// Previous path relative to [`HeadlessWorkspace::root`] for renames/copies
    /// whose origin also lies inside the workspace; `None` otherwise.
    pub original_path: Option<PathBuf>,
    /// Staged and working-tree status flags reported by Git porcelain v2.
    pub status: FileStatus,
    /// Batched line-count statistics from `git diff --numstat` or bounded
    /// untracked-file inspection, or `None` when stats were not requested or
    /// are unavailable (for example oversized untracked files or non-regular
    /// entries).
    pub diff_stat: Option<DiffStat>,
}

/// Read-only snapshot of Git status scoped to a [`HeadlessWorkspace`].
#[derive(Clone, Debug, Default)]
pub struct GitChangesSnapshot {
    /// `true` when the workspace belongs to a discovered Git repository.
    pub is_git_repo: bool,
    /// Active branch name (or `detached@<short-sha>`), or `None` when the
    /// workspace is not a Git repository, `HEAD` is unborn with no commits yet,
    /// or the revision could not be read.
    pub branch: Option<String>,
    /// Uncommitted changes inside [`HeadlessWorkspace::root`], each carrying a
    /// workspace-relative [`GitChangeSummary::path`].
    pub changes: Vec<GitChangeSummary>,
}

/// Unified diff lines with semantic line annotations and totals for one
/// workspace-relative path.
#[derive(Clone, Debug)]
pub struct FileDiffSnapshot {
    /// Path relative to [`HeadlessWorkspace::root`].
    pub path: PathBuf,
    /// Git status for this path, or `None` when the workspace is not a Git
    /// repository, the file is tracked and clean, or the path is ignored /
    /// absent from `git status`.
    pub status: Option<FileStatus>,
    /// Rendered unified diff lines (or an informational message when no diff is
    /// available).
    pub lines: Vec<String>,
    /// Per-line semantic annotations aligned 1:1 with `lines`.
    pub annotations: Vec<DiffLineAnnotation>,
    /// Count of [`DiffLineKind::Addition`] lines present in `annotations`.
    pub added: usize,
    /// Count of [`DiffLineKind::Deletion`] lines present in `annotations`.
    pub deleted: usize,
}

/// UI-agnostic handle for bounded workspace tree, preview, and Git diff queries.
///
/// Construct one per workspace root and drive it from a background worker
/// thread so slow filesystem or Git operations never block UI rendering.
///
/// The handle caches the latest workspace-relative Git [`StatusMap`] populated
/// by [`Self::list_tree`] or [`Self::load_git_changes_with_stats`] so repeated
/// [`Self::expand_directory`] calls avoid re-running `git status`. Call
/// [`Self::invalidate_git_cache`] to force a fresh Git read before the next
/// expansion.
pub struct HeadlessWorkspace {
    root: PathBuf,
    preview_registry: PreviewRegistry,
    cached_statuses: Mutex<Option<StatusMap>>,
}

impl std::fmt::Debug for HeadlessWorkspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessWorkspace")
            .field("root", &self.root)
            .finish()
    }
}

impl HeadlessWorkspace {
    /// Creates a headless workspace inspector anchored at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let root = root.canonicalize().unwrap_or(root);
        Self {
            root,
            preview_registry: PreviewRegistry::with_builtins(),
            cached_statuses: Mutex::new(None),
        }
    }

    /// Returns the canonicalized workspace root configured for this handle.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Clears the cached workspace-relative Git status map so the next
    /// [`Self::expand_directory`] call queries Git again.
    pub fn invalidate_git_cache(&self) {
        let mut cache = self
            .cached_statuses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = None;
    }

    /// Performs the bounded two-level initial workspace scan (capped at
    /// [`DEFAULT_MAX_ENTRIES`]), merged with workspace-relative read-only Git
    /// statuses when the workspace belongs to a Git repository.
    ///
    /// Also refreshes the internal Git status cache reused by
    /// [`Self::expand_directory`].
    pub fn list_tree(&self) -> Result<WorkspaceTreeSnapshot> {
        let statuses = self.refresh_statuses();
        let scan = scan_with_depth(
            &self.root,
            &statuses,
            DEFAULT_MAX_ENTRIES,
            DEFAULT_INITIAL_SCAN_DEPTH,
        )?;
        Ok(scan.into())
    }

    /// Lazily enumerates one relative directory below the workspace root.
    ///
    /// Rejects empty, absolute, or parent-traversing paths (`..`). Follows
    /// directory symlinks (matching the TUI All Files view) and reuses the
    /// cached workspace-relative Git status map when available instead of
    /// spawning `git status` on every expansion.
    pub fn expand_directory(&self, relative_dir: &Path) -> Result<WorkspaceTreeSnapshot> {
        validate_relative_path(relative_dir)?;
        let statuses = self.cached_or_refresh_statuses();
        let scan = scan_directory(&self.root, relative_dir, &statuses, DEFAULT_MAX_ENTRIES)?;
        Ok(scan.into())
    }

    /// Loads a bounded, syntax-highlighted preview for a workspace-relative
    /// path through Latte Lens's non-following safety gate.
    ///
    /// Rejects empty, absolute, or parent-traversing (`..`) paths.
    pub fn load_preview(&self, relative_path: &Path) -> Result<FilePreviewSnapshot> {
        validate_relative_path(relative_path)?;
        let absolute_path = self.root.join(relative_path);
        let request = PreviewRequest::new(&absolute_path, relative_path)
            .within_root(&self.root)
            .with_limits(DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES);
        match self.preview_registry.preview(&request)? {
            Some(preview) => Ok(FilePreviewSnapshot {
                path: relative_path.to_path_buf(),
                lines: preview.lines,
                highlights: preview.highlights,
                truncated: preview.truncated,
                show_line_numbers: preview.show_line_numbers,
                kind: preview.kind,
                unsupported_reason: None,
            }),
            None => Ok(FilePreviewSnapshot {
                path: relative_path.to_path_buf(),
                lines: Vec::new(),
                highlights: Vec::new(),
                truncated: false,
                show_line_numbers: false,
                kind: PreviewKind::Text,
                unsupported_reason: Some("Preview unavailable for this file type.".into()),
            }),
        }
    }

    /// Queries read-only Git branch and uncommitted changes inside the
    /// workspace, including batched [`DiffStat`] line counts.
    ///
    /// Equivalent to [`Self::load_git_changes_with_stats`]`(true)`. Non-Git
    /// workspaces degrade gracefully with `is_git_repo = false` and an empty
    /// change list.
    pub fn load_git_changes(&self) -> Result<GitChangesSnapshot> {
        self.load_git_changes_with_stats(true)
    }

    /// Queries read-only Git branch and uncommitted changes inside the
    /// workspace, optionally computing batched [`DiffStat`] line counts.
    ///
    /// Pass `include_stats = false` when only the workspace-relative change
    /// list and statuses are needed. Also refreshes the cached Git status map
    /// reused by [`Self::expand_directory`].
    pub fn load_git_changes_with_stats(&self, include_stats: bool) -> Result<GitChangesSnapshot> {
        let Some(repo) = GitRepo::discover(&self.root)? else {
            self.store_cached_statuses(HashMap::new());
            return Ok(GitChangesSnapshot::default());
        };
        let prefix = self.workspace_prefix(&repo)?;
        let branch = repo.branch().ok();
        let all_entries = repo.status_entries()?;

        let mut scoped_entries = Vec::new();
        let mut status_map = StatusMap::new();
        for entry in all_entries {
            if let Some(workspace_rel) = rebase_repo_path(&prefix, &entry.path) {
                status_map.insert(workspace_rel.clone(), entry.status);
                scoped_entries.push((workspace_rel, entry));
            }
        }
        self.store_cached_statuses(status_map);

        let mut stats = if include_stats {
            let repo_entries: Vec<_> = scoped_entries
                .iter()
                .map(|(_, entry)| entry.clone())
                .collect();
            repo.diff_stats(&repo_entries)
        } else {
            HashMap::new()
        };

        let changes = scoped_entries
            .into_iter()
            .map(|(workspace_rel, entry)| {
                let original_path = entry
                    .original_path
                    .as_deref()
                    .and_then(|orig| rebase_repo_path(&prefix, orig));
                let diff_stat = stats.remove(&entry.path);
                GitChangeSummary {
                    path: workspace_rel,
                    original_path,
                    status: entry.status,
                    diff_stat,
                }
            })
            .collect();

        Ok(GitChangesSnapshot {
            is_git_repo: true,
            branch,
            changes,
        })
    }

    /// Loads annotated unified diff lines for a single workspace-relative path.
    ///
    /// Rejects empty, absolute, or parent-traversing (`..`) paths. Returns an
    /// informational message with `status = None` when the workspace is not a
    /// Git repository or the file has no uncommitted changes; propagates Git
    /// status or diff command failures as `Err`.
    pub fn load_file_diff(&self, relative_path: &Path) -> Result<FileDiffSnapshot> {
        validate_relative_path(relative_path)?;
        let Some(repo) = GitRepo::discover(&self.root)? else {
            return Ok(FileDiffSnapshot {
                path: relative_path.to_path_buf(),
                status: None,
                lines: vec!["This workspace is not a Git repository.".into()],
                annotations: vec![DiffLineAnnotation {
                    kind: DiffLineKind::Metadata,
                    old_line: None,
                    new_line: None,
                }],
                added: 0,
                deleted: 0,
            });
        };
        let prefix = self.workspace_prefix(&repo)?;
        let repo_rel = if prefix.as_os_str().is_empty() {
            relative_path.to_path_buf()
        } else {
            prefix.join(relative_path)
        };
        let entries = repo.status_entries().with_context(|| {
            format!("failed to read Git status for {}", relative_path.display())
        })?;
        let matched = entries.into_iter().find(|entry| entry.path == repo_rel);
        let (status, original_path) = match matched {
            Some(entry) => (Some(entry.status), entry.original_path),
            None => (None, None),
        };
        let lines = repo
            .diff_for_change(&repo_rel, original_path.as_deref(), status)
            .with_context(|| format!("failed to read diff for {}", relative_path.display()))?;
        let annotations = annotate_diff(&lines);
        let (added, deleted) = tally_annotations(&annotations);
        Ok(FileDiffSnapshot {
            path: relative_path.to_path_buf(),
            status,
            lines,
            annotations,
            added,
            deleted,
        })
    }

    fn refresh_statuses(&self) -> StatusMap {
        let statuses = self.read_rebased_statuses();
        self.store_cached_statuses(statuses.clone());
        statuses
    }

    fn cached_or_refresh_statuses(&self) -> StatusMap {
        {
            let cache = self
                .cached_statuses
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(statuses) = cache.as_ref() {
                return statuses.clone();
            }
        }
        self.refresh_statuses()
    }

    fn store_cached_statuses(&self, statuses: StatusMap) {
        let mut cache = self
            .cached_statuses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = Some(statuses);
    }

    fn read_rebased_statuses(&self) -> StatusMap {
        let Ok(Some(repo)) = GitRepo::discover(&self.root) else {
            return HashMap::new();
        };
        let Ok(prefix) = self.workspace_prefix(&repo) else {
            return HashMap::new();
        };
        let Ok(entries) = repo.status_entries() else {
            return HashMap::new();
        };
        entries
            .into_iter()
            .filter_map(|entry| {
                rebase_repo_path(&prefix, &entry.path).map(|rel| (rel, entry.status))
            })
            .collect()
    }

    fn workspace_prefix(&self, repo: &GitRepo) -> Result<PathBuf> {
        let workspace_canon = self
            .root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone());
        let repo_canon = repo
            .root()
            .canonicalize()
            .unwrap_or_else(|_| repo.root().to_path_buf());
        workspace_canon
            .strip_prefix(&repo_canon)
            .map(Path::to_path_buf)
            .with_context(|| {
                format!(
                    "workspace {} is not inside discovered repository {}",
                    workspace_canon.display(),
                    repo_canon.display()
                )
            })
    }
}

fn rebase_repo_path(prefix: &Path, repo_relative: &Path) -> Option<PathBuf> {
    if prefix.as_os_str().is_empty() {
        return Some(repo_relative.to_path_buf());
    }
    let stripped = repo_relative.strip_prefix(prefix).ok()?;
    (!stripped.as_os_str().is_empty()).then(|| stripped.to_path_buf())
}

fn validate_relative_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!(
            "path {} must be a relative path inside the workspace",
            path.display()
        );
    }
    Ok(())
}

fn tally_annotations(annotations: &[DiffLineAnnotation]) -> (usize, usize) {
    let mut added = 0_usize;
    let mut deleted = 0_usize;
    for ann in annotations {
        match ann.kind {
            DiffLineKind::Addition => added = added.saturating_add(1),
            DiffLineKind::Deletion => deleted = deleted.saturating_add(1),
            _ => {}
        }
    }
    (added, deleted)
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use tempfile::TempDir;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command should execute");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn headless_workspace_lists_expands_previews_and_rejects_escape_paths() -> Result<()> {
        let temp = TempDir::new()?;
        fs::create_dir_all(temp.path().join("src/nested/deep"))?;
        fs::write(
            temp.path().join("src/lib.rs"),
            "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
        )?;
        fs::write(temp.path().join("src/nested/deep/leaf.txt"), "leaf\n")?;

        let ws = HeadlessWorkspace::new(temp.path());
        assert_eq!(ws.root(), temp.path().canonicalize()?);

        // Cold expand_directory populates the status cache before list_tree.
        let cold_expanded = ws.expand_directory(Path::new("src/nested/deep"))?;
        assert!(
            cold_expanded
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("src/nested/deep/leaf.txt"))
        );

        let tree = ws.list_tree()?;
        assert!(!tree.truncated);
        assert!(
            tree.entries
                .iter()
                .any(|entry| entry.relative == Path::new("src/lib.rs"))
        );

        let expanded = ws.expand_directory(Path::new("src/nested/deep"))?;
        assert!(
            expanded
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("src/nested/deep/leaf.txt"))
        );

        ws.invalidate_git_cache();
        let after_invalidate = ws.expand_directory(Path::new("src/nested/deep"))?;
        assert_eq!(expanded.entries.len(), after_invalidate.entries.len());

        let preview = ws.load_preview(Path::new("src/lib.rs"))?;
        assert!(preview.unsupported_reason.is_none());
        assert_eq!(preview.lines.len(), 3);
        assert_eq!(preview.highlights.len(), preview.lines.len());
        assert!(preview.highlights.iter().any(|spans| !spans.is_empty()));

        // Unsupported binary content returns a structured reason rather than an error.
        fs::write(temp.path().join("blob.bin"), b"\x00\x01\x02\x03")?;
        let unsupported = ws.load_preview(Path::new("blob.bin"))?;
        assert!(unsupported.unsupported_reason.is_some());
        assert!(unsupported.lines.is_empty());

        // Exercise Debug formatting and path escape rejection.
        assert!(format!("{ws:?}").contains("HeadlessWorkspace"));
        assert!(ws.load_preview(Path::new("")).is_err());
        assert!(ws.load_preview(Path::new("../escape.txt")).is_err());
        assert!(ws.expand_directory(Path::new("../outside")).is_err());
        assert!(ws.load_file_diff(Path::new("/etc/passwd")).is_err());

        let non_git = ws.load_git_changes()?;
        assert!(!non_git.is_git_repo);
        assert!(non_git.changes.is_empty());

        let non_git_diff = ws.load_file_diff(Path::new("src/lib.rs"))?;
        assert!(non_git_diff.status.is_none());
        assert_eq!(non_git_diff.added, 0);
        assert_eq!(non_git_diff.deleted, 0);
        Ok(())
    }

    #[test]
    fn headless_workspace_reads_git_changes_stats_and_annotated_diffs() -> Result<()> {
        let temp = TempDir::new()?;
        git(temp.path(), &["init"]);
        git(temp.path(), &["config", "user.name", "Test User"]);
        git(temp.path(), &["config", "user.email", "test@example.com"]);
        fs::write(
            temp.path().join("hello.rs"),
            "fn main() {\n    println!(\"old\");\n}\n",
        )?;
        git(temp.path(), &["add", "hello.rs"]);
        git(temp.path(), &["commit", "-m", "initial"]);

        fs::write(
            temp.path().join("hello.rs"),
            "fn main() {\n    println!(\"new\");\n    println!(\"extra\");\n}\n",
        )?;
        fs::write(temp.path().join("untracked.txt"), "hello world\n")?;
        fs::write(temp.path().join("binary.bin"), b"\x00\x01\x02\x03")?;

        let ws = HeadlessWorkspace::new(temp.path());
        let list_only = ws.load_git_changes_with_stats(false)?;
        assert!(list_only.is_git_repo);
        assert!(list_only.changes.iter().all(|c| c.diff_stat.is_none()));

        let changes = ws.load_git_changes()?;
        assert!(changes.is_git_repo);
        let modified = changes
            .changes
            .iter()
            .find(|item| item.path == Path::new("hello.rs"))
            .expect("hello.rs should appear in git changes");
        assert_eq!(
            modified.diff_stat,
            Some(DiffStat {
                added: 2,
                deleted: 1,
                binary: false,
            })
        );
        let untracked_bin = changes
            .changes
            .iter()
            .find(|item| item.path == Path::new("binary.bin"))
            .expect("binary.bin should appear in git changes");
        assert_eq!(
            untracked_bin.diff_stat,
            Some(DiffStat {
                added: 0,
                deleted: 0,
                binary: true,
            })
        );

        let diff = ws.load_file_diff(Path::new("hello.rs"))?;
        assert_eq!(diff.added, 2);
        assert_eq!(diff.deleted, 1);
        assert_eq!(diff.lines.len(), diff.annotations.len());
        assert!(
            diff.annotations
                .iter()
                .any(|ann| ann.kind == DiffLineKind::Addition && ann.new_line.is_some())
        );
        assert!(
            diff.annotations
                .iter()
                .any(|ann| ann.kind == DiffLineKind::Deletion && ann.old_line.is_some())
        );

        let untracked = ws.load_file_diff(Path::new("untracked.txt"))?;
        assert!(untracked.added >= 1);
        Ok(())
    }

    #[test]
    fn subdirectory_workspace_rebases_statuses_hides_outside_changes_and_round_trips_diff()
    -> Result<()> {
        let temp = TempDir::new()?;
        git(temp.path(), &["init"]);
        git(temp.path(), &["config", "user.name", "Test User"]);
        git(temp.path(), &["config", "user.email", "test@example.com"]);

        fs::create_dir_all(temp.path().join("sub/nested"))?;
        fs::write(temp.path().join("outside.rs"), "fn outside() {}\n")?;
        fs::write(
            temp.path().join("sub/clean.rs"),
            "pub const OK: bool = true;\n",
        )?;
        fs::write(temp.path().join("sub/dirty.rs"), "pub const V: u32 = 1;\n")?;
        fs::write(
            temp.path().join("sub/nested/deep.rs"),
            "pub const D: u32 = 1;\n",
        )?;
        git(temp.path(), &["add", "."]);
        git(temp.path(), &["commit", "-m", "initial"]);

        // Dirty files both outside and inside the subdirectory workspace.
        fs::write(temp.path().join("outside.rs"), "fn outside_changed() {}\n")?;
        fs::write(temp.path().join("outside_untracked.txt"), "outside\n")?;
        fs::write(
            temp.path().join("sub/dirty.rs"),
            "pub const V: u32 = 2;\npub const EXTRA: u32 = 3;\n",
        )?;
        fs::write(
            temp.path().join("sub/nested/deep.rs"),
            "pub const D: u32 = 2;\n",
        )?;

        let sub_ws = HeadlessWorkspace::new(temp.path().join("sub"));
        let sub_tree = sub_ws.list_tree()?;

        // Every entry must be real (no ghost entries from repo-root changes).
        assert!(
            sub_tree.entries.iter().all(|entry| entry.exists),
            "subdirectory workspace must not synthesize ghost entries: {:?}",
            sub_tree.entries
        );
        assert!(
            sub_tree
                .entries
                .iter()
                .all(|entry| entry.relative != Path::new("outside.rs")
                    && entry.relative != Path::new("outside_untracked.txt"))
        );

        let clean_entry = sub_tree
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("clean.rs"))
            .expect("clean.rs should exist in sub tree");
        assert!(clean_entry.status.is_none());

        let dirty_entry = sub_tree
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("dirty.rs"))
            .expect("dirty.rs should exist in sub tree");
        assert!(
            dirty_entry.status.is_some(),
            "dirty.rs inside subdirectory workspace must carry its Git status"
        );

        // Expanding a nested subdirectory reuses cached rebased statuses.
        let nested = sub_ws.expand_directory(Path::new("nested"))?;
        assert!(nested.entries.iter().all(|entry| entry.exists));
        let deep_entry = nested
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("nested/deep.rs"))
            .expect("nested/deep.rs should exist");
        assert!(deep_entry.status.is_some());

        // load_git_changes must return only workspace-relative paths inside `sub/`.
        let changes = sub_ws.load_git_changes()?;
        assert!(changes.is_git_repo);
        let paths: Vec<&Path> = changes.changes.iter().map(|c| c.path.as_path()).collect();
        assert!(paths.contains(&Path::new("dirty.rs")));
        assert!(paths.contains(&Path::new("nested/deep.rs")));
        assert!(!paths.contains(&Path::new("outside.rs")));
        assert!(!paths.contains(&Path::new("outside_untracked.txt")));
        assert!(!paths.iter().any(|p| p.starts_with("sub")));

        // Round-tripping change.path directly into load_file_diff must work.
        let dirty_change = changes
            .changes
            .iter()
            .find(|c| c.path == Path::new("dirty.rs"))
            .unwrap();
        assert_eq!(
            dirty_change.diff_stat,
            Some(DiffStat {
                added: 2,
                deleted: 1,
                binary: false,
            })
        );
        let dirty_diff = sub_ws.load_file_diff(&dirty_change.path)?;
        assert!(dirty_diff.status.is_some());
        assert_eq!(dirty_diff.added, 2);
        assert_eq!(dirty_diff.deleted, 1);

        let clean_diff = sub_ws.load_file_diff(Path::new("clean.rs"))?;
        assert!(clean_diff.status.is_none());
        assert_eq!(clean_diff.added, 0);
        assert_eq!(clean_diff.deleted, 0);
        Ok(())
    }
}
