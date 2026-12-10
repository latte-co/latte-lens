//! Bounded `schema_version = 2` evidence receipts and automatic failure SVG triage.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::modes::TerminalModesSummary;
use crate::screen::TerminalScreen;
use crate::visual::{ThemePreset, write_screen_svg};

/// Unified evidence schema version shared across Latte Co headless terminal harnesses.
pub const SCHEMA_VERSION: u32 = 2;

/// Hard upper bound on serialized raw ANSI tail and screen snapshots (`200 KiB`).
pub const MAX_EVIDENCE_BYTES: usize = 200 * 1024;

/// Process and PTY teardown receipt recorded for every PTY test case.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupReceipt {
    /// Child process ID.
    pub pid: u32,
    /// Whether the child exited and was reaped before teardown returned.
    pub process_exited: bool,
    /// Process exit code when terminated normally.
    pub returncode: Option<i32>,
    /// Whether forced `SIGTERM`/`SIGKILL` teardown was required.
    pub forced_termination: bool,
    /// Whether the child's entire process group reached `ESRCH`.
    ///
    /// A killed process that its parent has not collected yet is a zombie, and a zombie keeps its
    /// process group answerable. Orphans are collected by `init` within milliseconds, so only a
    /// parent outside the group that never waits on its children can hold this at `false` until
    /// the reap timeout expires.
    pub process_group_reaped: bool,
    /// Whether the PTY master descriptor was closed.
    pub pty_closed: bool,
}

/// Bounded per-case terminal evidence payload (`schema_version = 2`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseEvidence {
    /// Schema version (`2`).
    pub schema_version: u32,
    /// Stable scenario or test identifier.
    pub case_id: String,
    /// Outcome (`"passed"` or `"failed"`).
    pub status: String,
    /// Total raw ANSI bytes emitted during the session.
    pub terminal_bytes: usize,
    /// Ordered assertion labels recorded by the scenario.
    pub assertions: Vec<String>,
    /// Paired terminal-mode restoration summary.
    pub terminal_modes: TerminalModesSummary,
    /// Bounded UTF-8 screen text snapshot.
    pub screen: String,
    /// Hex-encoded bounded tail of raw ANSI output (`<= MAX_EVIDENCE_BYTES`).
    pub terminal_tail_hex: String,
    /// Optional structured failure category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    /// Optional bounded failure diagnostic message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// Paths to visual/recording artifacts written for this case.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub visual_artifacts: BTreeMap<String, String>,
}

/// Returns the bounded tail slice (`<= MAX_EVIDENCE_BYTES`) of a raw byte stream.
#[must_use]
pub fn bounded_tail(bytes: &[u8]) -> &[u8] {
    let start = bytes.len().saturating_sub(MAX_EVIDENCE_BYTES);
    &bytes[start..]
}

/// Encodes `bytes` as lowercase hexadecimal without extra dependencies.
#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Truncates UTF-8 text from the end so its byte length stays within `MAX_EVIDENCE_BYTES`.
#[must_use]
pub fn bounded_utf8_tail(text: &str) -> String {
    if text.len() <= MAX_EVIDENCE_BYTES {
        return text.to_owned();
    }
    let mut start = text.len() - MAX_EVIDENCE_BYTES;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

/// Writes pretty-printed JSON to `path`, creating parent directories as needed.
///
/// # Errors
/// Returns an `io::Error` if serialization or file writing fails.
pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut encoded = serde_json::to_string_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    encoded.push('\n');
    fs::write(path, encoded)
}

/// Writes `<case_id>-failure.svg` and `<case_id>.json` inside `artifact_dir` for instant CI triage.
///
/// # Errors
/// Returns an `io::Error` if any artifact cannot be created or written.
pub fn write_failure_triage(
    artifact_dir: &Path,
    case_id: &str,
    screen: &TerminalScreen,
    preset: ThemePreset,
    evidence: &CaseEvidence,
) -> io::Result<PathBuf> {
    let svg_path = artifact_dir.join(format!("{case_id}-failure.svg"));
    let title = match &evidence.failure_kind {
        Some(kind) => format!("{case_id} ({kind})"),
        None => format!("{case_id} (failed)"),
    };
    write_screen_svg(screen, &svg_path, preset, Some(&title))?;
    let mut enriched = evidence.clone();
    enriched
        .visual_artifacts
        .insert("failure_svg".to_owned(), svg_path.display().to_string());
    write_json(&artifact_dir.join(format!("{case_id}.json")), &enriched)?;
    Ok(svg_path)
}

/// Convenience helper for Rust integration tests: writes `<case_id>-failure.svg` when
/// `LATTE_E2E_ARTIFACT_DIR` is set in the environment.
#[must_use]
pub fn maybe_write_failure_svg(
    case_id: &str,
    screen: &TerminalScreen,
    preset: ThemePreset,
) -> Option<PathBuf> {
    let dir = std::env::var_os("LATTE_E2E_ARTIFACT_DIR")?;
    if dir.is_empty() {
        return None;
    }
    let path = PathBuf::from(dir).join(format!("{case_id}-failure.svg"));
    let title = format!("{case_id} (failed)");
    write_screen_svg(screen, &path, preset, Some(&title)).ok()?;
    Some(path)
}
