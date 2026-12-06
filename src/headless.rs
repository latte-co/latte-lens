//! Headless, UI-agnostic workspace inspection API for embedding Latte Lens
//! capabilities inside sibling tools such as Latte Code without duplicating
//! tree traversal, content-safe previewing, syntax highlighting, or read-only
//! Git diff logic.
//!
//! All filesystem reads preserve Latte Lens's non-following, workspace-bounded
//! safety contract (`PreviewRequest::open_regular`), and all Git queries route
//! through the read-only system Git boundary (`GitRepo`) with optional locks
//! disabled.

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use crate::{
    diff::{DiffLineAnnotation, DiffLineKind, annotate_diff},
    git::{FileStatus, GitRepo, GitStatusEntry, StatusMap},
    preview::{
        DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, HighlightSpan, PreviewKind, PreviewRegistry,
        PreviewRequest,
    },
    tree::{DEFAULT_MAX_ENTRIES, FileEntry, ScanResult, scan_directory, scan_with_depth},
};

/// Maximum number of changed files whose diff line stats are computed eagerly
/// in [`HeadlessWorkspace::load_git_changes`].
const MAX_EAGER_DIFF_STATS: usize = 64;

/// Default depth enumerated during initial workspace tree listing.
const INITIAL_TREE_DEPTH: usize = 2;

/// Bounded directory listing returned by [`HeadlessWorkspace::list_tree`] or
/// [`HeadlessWorkspace::expand_directory`].
#[derive(Clone, Debug)]
pub struct WorkspaceTreeSnapshot {
    pub entries: Vec<FileEntry>,
    pub truncated: bool,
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

/// Content-safe, syntax-highlighted preview for a single relative workspace
/// file.
#[derive(Clone, Debug)]
pub struct FilePreviewSnapshot {
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub highlights: Vec<Vec<HighlightSpan>>,
    pub truncated: bool,
    pub show_line_numbers: bool,
    pub kind: PreviewKind,
    /// Present when no preview provider supports the file (for example binary
    /// or non-regular files).
    pub unsupported_reason: Option<String>,
}

/// Summary of one uncommitted Git change, optionally enriched with line counts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitChangeSummary {
    pub path: PathBuf,
    pub original_path: Option<PathBuf>,
    pub status: FileStatus,
    pub added: usize,
    pub deleted: usize,
}

/// Read-only snapshot of repository Git status for a workspace.
#[derive(Clone, Debug, Default)]
pub struct GitChangesSnapshot {
    pub is_git_repo: bool,
    pub branch: Option<String>,
    pub changes: Vec<GitChangeSummary>,
}

/// Unified diff lines with semantic line annotations and totals for one path.
#[derive(Clone, Debug)]
pub struct FileDiffSnapshot {
    pub path: PathBuf,
    pub status: Option<FileStatus>,
    pub lines: Vec<String>,
    pub annotations: Vec<DiffLineAnnotation>,
    pub added: usize,
    pub deleted: usize,
}

/// UI-agnostic handle for bounded workspace tree, preview, and Git diff queries.
///
/// Construct one per workspace root and drive it from a background worker
/// thread so slow filesystem or Git operations never block UI rendering.
pub struct HeadlessWorkspace {
    root: PathBuf,
    preview_registry: PreviewRegistry,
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
        }
    }

    /// Returns the workspace root configured for this handle.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Performs the bounded two-level initial workspace scan (capped at
    /// `DEFAULT_MAX_ENTRIES`), merged with read-only Git statuses when the
    /// workspace belongs to a Git repository.
    pub fn list_tree(&self) -> Result<WorkspaceTreeSnapshot> {
        let statuses = self.read_statuses();
        let scan = scan_with_depth(
            &self.root,
            &statuses,
            DEFAULT_MAX_ENTRIES,
            INITIAL_TREE_DEPTH,
        )?;
        Ok(scan.into())
    }

    /// Lazily enumerates one relative directory below the workspace root.
    ///
    /// Rejects empty, absolute, or parent-traversing paths (`..`).
    pub fn expand_directory(&self, relative_dir: &Path) -> Result<WorkspaceTreeSnapshot> {
        validate_relative_path(relative_dir)?;
        let statuses = self.read_statuses();
        let scan = scan_directory(&self.root, relative_dir, &statuses, DEFAULT_MAX_ENTRIES)?;
        Ok(scan.into())
    }

    /// Loads a bounded, syntax-highlighted preview for a relative workspace
    /// path through Latte Lens's non-following safety gate.
    ///
    /// Rejects paths that escape the workspace root.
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

    /// Queries read-only Git branch and uncommitted changes for the workspace.
    ///
    /// Non-Git workspaces degrade gracefully with `is_git_repo = false` and an
    /// empty change list.
    pub fn load_git_changes(&self) -> Result<GitChangesSnapshot> {
        let Some(repo) = GitRepo::discover(&self.root)? else {
            return Ok(GitChangesSnapshot::default());
        };
        let branch = repo.branch().ok();
        let entries = repo.status_entries()?;
        let mut changes = Vec::with_capacity(entries.len());
        for (index, entry) in entries.into_iter().enumerate() {
            let (added, deleted) = if index < MAX_EAGER_DIFF_STATS {
                count_diff_lines(&repo, &entry)
            } else {
                (0, 0)
            };
            changes.push(GitChangeSummary {
                path: entry.path,
                original_path: entry.original_path,
                status: entry.status,
                added,
                deleted,
            });
        }
        Ok(GitChangesSnapshot {
            is_git_repo: true,
            branch,
            changes,
        })
    }

    /// Loads annotated unified diff lines for a single relative path.
    ///
    /// Rejects paths that escape the workspace root. Returns an empty diff
    /// explanation when the workspace is not a Git repository or the file has
    /// no uncommitted changes.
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
        let repo_rel = self
            .workspace_to_repo_relative(&repo, relative_path)
            .unwrap_or_else(|| relative_path.to_path_buf());
        let entries = repo.status_entries().unwrap_or_default();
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

    fn read_statuses(&self) -> StatusMap {
        let Ok(Some(repo)) = GitRepo::discover(&self.root) else {
            return HashMap::new();
        };
        repo.statuses().unwrap_or_default()
    }

    fn workspace_to_repo_relative(&self, repo: &GitRepo, relative_path: &Path) -> Option<PathBuf> {
        let workspace_canon = self.root.canonicalize().ok()?;
        let repo_canon = repo.root().canonicalize().ok()?;
        let prefix = workspace_canon.strip_prefix(&repo_canon).ok()?;
        if prefix.as_os_str().is_empty() {
            Some(relative_path.to_path_buf())
        } else {
            Some(prefix.join(relative_path))
        }
    }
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

fn count_diff_lines(repo: &GitRepo, entry: &GitStatusEntry) -> (usize, usize) {
    let Ok(lines) = repo.diff_for_change(
        &entry.path,
        entry.original_path.as_deref(),
        Some(entry.status),
    ) else {
        return (0, 0);
    };
    let annotations = annotate_diff(&lines);
    tally_annotations(&annotations)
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
    fn headless_workspace_reads_git_changes_and_annotated_diffs() -> Result<()> {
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

        let ws = HeadlessWorkspace::new(temp.path());
        let changes = ws.load_git_changes()?;
        assert!(changes.is_git_repo);
        let modified = changes
            .changes
            .iter()
            .find(|item| item.path == Path::new("hello.rs"))
            .expect("hello.rs should appear in git changes");
        assert_eq!(modified.added, 2);
        assert_eq!(modified.deleted, 1);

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

        // Clean tracked file returns an empty diff with status = None.
        fs::create_dir_all(temp.path().join("sub"))?;
        fs::write(
            temp.path().join("sub/clean.rs"),
            "pub const OK: bool = true;\n",
        )?;
        git(temp.path(), &["add", "sub/clean.rs"]);
        git(temp.path(), &["commit", "-m", "add sub/clean.rs"]);

        let sub_ws = HeadlessWorkspace::new(temp.path().join("sub"));
        let sub_tree = sub_ws.list_tree()?;
        assert!(
            sub_tree
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("clean.rs"))
        );
        let clean_diff = sub_ws.load_file_diff(Path::new("clean.rs"))?;
        assert!(clean_diff.status.is_none());
        assert_eq!(clean_diff.added, 0);
        assert_eq!(clean_diff.deleted, 0);
        Ok(())
    }
}
