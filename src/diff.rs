//! Semantic classification and line-number annotation for unified diffs.

/// Semantic role of one line in a unified diff output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffLineKind {
    /// Diff header, section divider, or informational note outside a hunk.
    Metadata,
    /// Unified hunk header (`@@ -old,+new @@`).
    Hunk,
    /// Unchanged context line (` ` prefix) present in both old and new files.
    Context,
    /// Added line (`+` prefix) present only in the new file.
    Addition,
    /// Deleted line (`-` prefix) present only in the old file.
    Deletion,
    /// Trailing newline marker (`\ No newline at end of file`).
    NoNewline,
}

/// Semantic kind and old/new 1-based line numbers for one unified diff line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiffLineAnnotation {
    /// Semantic classification of the diff line.
    pub kind: DiffLineKind,
    /// 1-based line number in the old file, present for context and deletion lines.
    pub old_line: Option<usize>,
    /// 1-based line number in the new file, present for context and addition lines.
    pub new_line: Option<usize>,
}

/// Annotates every line of a unified diff with its [`DiffLineKind`] and old/new
/// line numbers.
///
/// The returned vector always has the same length and ordering as `lines`.
pub fn annotate_diff(lines: &[String]) -> Vec<DiffLineAnnotation> {
    let mut old_line = None;
    let mut new_line = None;
    lines
        .iter()
        .map(|line| {
            if let Some((old_start, new_start)) = parse_hunk_starts(line) {
                old_line = Some(old_start);
                new_line = Some(new_start);
                return annotation(DiffLineKind::Hunk, None, None);
            }

            let Some(old) = old_line else {
                return annotation(DiffLineKind::Metadata, None, None);
            };
            let Some(new) = new_line else {
                return annotation(DiffLineKind::Metadata, None, None);
            };

            match line.as_bytes().first() {
                Some(b' ') => {
                    old_line = Some(old.saturating_add(1));
                    new_line = Some(new.saturating_add(1));
                    annotation(DiffLineKind::Context, Some(old), Some(new))
                }
                Some(b'+') => {
                    new_line = Some(new.saturating_add(1));
                    annotation(DiffLineKind::Addition, None, Some(new))
                }
                Some(b'-') => {
                    old_line = Some(old.saturating_add(1));
                    annotation(DiffLineKind::Deletion, Some(old), None)
                }
                Some(b'\\') => annotation(DiffLineKind::NoNewline, None, None),
                _ => {
                    old_line = None;
                    new_line = None;
                    annotation(DiffLineKind::Metadata, None, None)
                }
            }
        })
        .collect()
}

/// Returns the decimal digit width required to align all old/new line numbers
/// in `annotations` (at least `1`).
pub fn line_number_width(annotations: &[DiffLineAnnotation]) -> usize {
    annotations
        .iter()
        .flat_map(|annotation| [annotation.old_line, annotation.new_line])
        .flatten()
        .max()
        .unwrap_or(1)
        .to_string()
        .len()
}

const fn annotation(
    kind: DiffLineKind,
    old_line: Option<usize>,
    new_line: Option<usize>,
) -> DiffLineAnnotation {
    DiffLineAnnotation {
        kind,
        old_line,
        new_line,
    }
}

pub(crate) fn parse_hunk_starts(line: &str) -> Option<(usize, usize)> {
    let mut fields = line.split_ascii_whitespace();
    if fields.next()? != "@@" {
        return None;
    }
    let old_start = parse_range_start(fields.next()?, '-')?;
    let new_start = parse_range_start(fields.next()?, '+')?;
    (fields.next()? == "@@").then_some((old_start, new_start))
}

/// Target path (new-file side) named on a `diff --git a/old b/new` header.
/// Quoted paths from `core.quotePath` have their surrounding quotes removed;
/// other C-style escapes are left as Git wrote them.
pub(crate) fn diff_header_target_path(line: &str) -> Option<String> {
    let rest = line.strip_prefix("diff --git ")?;
    // The new path follows " b/" (plain) or `"b/` (quoted by quotePath).
    let target = match rest.rsplit_once(" b/").or_else(|| rest.rsplit_once("\"b/")) {
        Some((_, path)) => path,
        None => return None,
    };
    let target = target
        .strip_prefix('"')
        .unwrap_or(target)
        .strip_suffix('"')
        .unwrap_or(target);
    (!target.is_empty()).then(|| target.to_owned())
}

fn parse_range_start(field: &str, prefix: char) -> Option<usize> {
    field.strip_prefix(prefix)?.split(',').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{
        DiffLineAnnotation, DiffLineKind, annotate_diff, diff_header_target_path,
        line_number_width, parse_hunk_starts,
    };

    #[test]
    fn diff_header_target_path_reads_the_new_side() {
        assert_eq!(
            diff_header_target_path("diff --git a/src/app.rs b/src/app.rs").as_deref(),
            Some("src/app.rs")
        );
        // Rename: the new path wins.
        assert_eq!(
            diff_header_target_path("diff --git a/old.txt b/new.txt").as_deref(),
            Some("new.txt")
        );
        // Quoted path loses its surrounding quotes.
        assert_eq!(
            diff_header_target_path("diff --git \"a/a b.md\" \"b/a b.md\"").as_deref(),
            Some("a b.md")
        );
        assert_eq!(diff_header_target_path("index 000..111 100644"), None);
    }

    #[test]
    fn hunk_starts_parse_both_sides() {
        assert_eq!(parse_hunk_starts("@@ -8,3 +8,4 @@ x"), Some((8, 8)));
        assert_eq!(parse_hunk_starts("@@ -1 +0,0 @@"), Some((1, 0)));
        assert_eq!(parse_hunk_starts("not a hunk"), None);
    }

    #[test]
    fn annotates_unified_diff_with_old_and_new_line_numbers() {
        let lines = [
            "diff --git a/demo.txt b/demo.txt",
            "--- a/demo.txt",
            "+++ b/demo.txt",
            "@@ -8,3 +8,4 @@ heading",
            " unchanged",
            "-old",
            "+new",
            "+another",
            "\\ No newline at end of file",
        ]
        .map(str::to_owned);

        let annotations = annotate_diff(&lines);

        assert_eq!(
            annotations[4],
            DiffLineAnnotation {
                kind: DiffLineKind::Context,
                old_line: Some(8),
                new_line: Some(8),
            }
        );
        assert_eq!(annotations[5].old_line, Some(9));
        assert_eq!(annotations[5].new_line, None);
        assert_eq!(annotations[6].old_line, None);
        assert_eq!(annotations[6].new_line, Some(9));
        assert_eq!(annotations[7].new_line, Some(10));
        assert_eq!(annotations[8].kind, DiffLineKind::NoNewline);
        assert_eq!(line_number_width(&annotations), 2);
    }

    #[test]
    fn file_headers_are_not_mistaken_for_changes() {
        let lines = ["--- a/demo.txt", "+++ b/demo.txt"].map(str::to_owned);

        assert!(
            annotate_diff(&lines)
                .iter()
                .all(|annotation| annotation.kind == DiffLineKind::Metadata)
        );
    }
}
