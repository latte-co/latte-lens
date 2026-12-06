//! Incremental VT100/TrueColor screen model, style inspection, and canvas invariants.

use std::fmt::Write as _;
use std::num::NonZeroU16;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::modes::{ModeEvent, ModeScanner, TerminalModes};
use crate::visual::{CastEvent, CastEventKind};

/// Default scrollback history preserved by [`TerminalEmulator`].
pub const DEFAULT_SCROLLBACK: usize = 256;

/// Resolved terminal color independent of the underlying VT parser crate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalColor {
    /// Inherited terminal default color (no explicit foreground or background paint).
    #[default]
    Default,
    /// Indexed ANSI-16 (`0..=15`) or ANSI-256 (`16..=255`) color.
    Indexed {
        /// Palette index (`0..=255`).
        index: u8,
    },
    /// 24-bit TrueColor RGB triple.
    Rgb {
        /// Red channel (`0..=255`).
        r: u8,
        /// Green channel (`0..=255`).
        g: u8,
        /// Blue channel (`0..=255`).
        b: u8,
    },
}

impl From<vt100::Color> for TerminalColor {
    fn from(color: vt100::Color) -> Self {
        match color {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(index) => Self::Indexed { index },
            vt100::Color::Rgb(r, g, b) => Self::Rgb { r, g, b },
        }
    }
}

/// Resolved SGR attributes for one rendered terminal cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellStyle {
    /// Foreground color.
    pub fg: TerminalColor,
    /// Background color.
    pub bg: TerminalColor,
    /// Bold intensity flag (`SGR 1`).
    pub bold: bool,
    /// Faint / dim intensity flag (`SGR 2`).
    pub dim: bool,
    /// Italic flag (`SGR 3`).
    pub italic: bool,
    /// Underline flag (`SGR 4`).
    pub underline: bool,
    /// Reverse video flag (`SGR 7`).
    pub inverse: bool,
}

impl From<&vt100::Cell> for CellStyle {
    fn from(cell: &vt100::Cell) -> Self {
        Self {
            fg: cell.fgcolor().into(),
            bg: cell.bgcolor().into(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
        }
    }
}

/// Coalesced run of consecutive cells on a single row sharing one [`CellStyle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledRun {
    /// Zero-based starting column on the terminal grid.
    pub start_col: u16,
    /// Grid column width occupied by this run (including wide-character continuations).
    pub col_width: u16,
    /// Visible UTF-8 text of the run.
    pub text: String,
    /// Shared style across every cell in this run.
    pub style: CellStyle,
}

/// One cell that painted an explicit non-default background color.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundViolation {
    /// Zero-based row coordinate.
    pub row: u16,
    /// Zero-based column coordinate.
    pub col: u16,
    /// Rendered cell text.
    pub text: String,
    /// Explicit background color painted on the cell.
    pub bg: TerminalColor,
}

/// Immutable 2D snapshot of a rendered VT100/TrueColor terminal screen.
#[derive(Clone, Debug)]
pub struct TerminalScreen {
    screen: vt100::Screen,
}

impl TerminalScreen {
    /// Parses a complete raw ANSI byte slice into a fresh `rows x cols` screen snapshot.
    ///
    /// # Panics
    /// Panics if `rows` or `cols` is zero.
    #[must_use]
    pub fn from_bytes(bytes: &[u8], rows: u16, cols: u16) -> Self {
        let mut emulator = TerminalEmulator::new(rows, cols);
        emulator.process(bytes);
        emulator.screen()
    }

    /// Wraps an owned `vt100::Screen` snapshot.
    #[must_use]
    pub(crate) const fn from_vt100(screen: vt100::Screen) -> Self {
        Self { screen }
    }

    /// Returns `(rows, cols)` in terminal cells.
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.screen.size();
        (rows.get(), cols.get())
    }

    /// Returns the number of visible rows.
    #[must_use]
    pub fn rows_count(&self) -> u16 {
        self.size().0
    }

    /// Returns the number of visible columns.
    #[must_use]
    pub fn cols_count(&self) -> u16 {
        self.size().1
    }

    /// Returns `true` if the screen is currently displaying the alternate screen buffer.
    #[must_use]
    pub fn is_alternate_screen(&self) -> bool {
        self.screen.alternate_screen()
    }

    /// Returns `true` if bracketed paste mode (`?2004`) is active.
    #[must_use]
    pub fn bracketed_paste_enabled(&self) -> bool {
        self.screen.bracketed_paste()
    }

    /// Returns `true` when the cursor is visible (`?25h`).
    #[must_use]
    pub fn cursor_visible(&self) -> bool {
        !self.screen.hide_cursor()
    }

    /// Returns zero-based `(row, col)` cursor coordinates.
    #[must_use]
    pub fn cursor_position(&self) -> (u16, u16) {
        self.screen.cursor_position()
    }

    /// Returns the raw `vt100::Cell` at zero-based `(row, col)`.
    #[must_use]
    pub fn cell(&self, row: u16, col: u16) -> Option<&vt100::Cell> {
        self.screen.cell(row, col)
    }

    /// Returns the resolved [`CellStyle`] at zero-based `(row, col)`.
    #[must_use]
    pub fn style_at(&self, row: u16, col: u16) -> Option<CellStyle> {
        self.screen.cell(row, col).map(CellStyle::from)
    }

    /// Extracts one visible row with trailing ASCII spaces trimmed.
    #[must_use]
    pub fn row(&self, row: u16) -> String {
        let (_, cols) = self.size();
        self.screen
            .rows(0, cols)
            .nth(usize::from(row))
            .unwrap_or_default()
            .trim_end_matches(' ')
            .to_owned()
    }

    /// Returns every visible row (`0..rows`) with trailing ASCII spaces trimmed.
    #[must_use]
    pub fn rows(&self) -> Vec<String> {
        let (_, cols) = self.size();
        self.screen
            .rows(0, cols)
            .map(|line| line.trim_end_matches(' ').to_owned())
            .collect()
    }

    /// Returns the full 2D visible screen joined by `\n`.
    #[must_use]
    pub fn text(&self) -> String {
        self.rows().join("\n")
    }

    /// Extracts trimmed lines from a rectangular sub-region.
    #[must_use]
    pub fn region_text(&self, start_row: u16, start_col: u16, height: u16, width: u16) -> String {
        let (rows, cols) = self.size();
        if start_row >= rows || start_col >= cols || height == 0 || width == 0 {
            return String::new();
        }
        let clamped_width = width.min(cols - start_col);
        let row_count = usize::from(height.min(rows - start_row));
        self.screen
            .rows(start_col, clamped_width)
            .skip(usize::from(start_row))
            .take(row_count)
            .map(|line| line.trim_end_matches(' ').to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Returns `true` if `needle` appears anywhere on the current visible screen.
    #[must_use]
    pub fn contains(&self, needle: &str) -> bool {
        self.text().contains(needle)
    }

    /// Counts non-overlapping occurrences of `needle` across the visible screen.
    #[must_use]
    pub fn count_occurrences(&self, needle: &str) -> usize {
        self.text().matches(needle).count()
    }

    /// Returns the zero-based `(row, col)` grid coordinate of the first visible match of `needle`.
    #[must_use]
    pub fn find(&self, needle: &str) -> Option<(u16, u16)> {
        self.find_styled(needle).map(|(row, col, _)| (row, col))
    }

    /// Returns every `(row_index, row_text)` pair containing `needle`.
    #[must_use]
    pub fn find_rows(&self, needle: &str) -> Vec<(u16, String)> {
        self.rows()
            .into_iter()
            .enumerate()
            .filter_map(|(idx, line)| {
                line.contains(needle)
                    .then(|| (u16::try_from(idx).unwrap_or(u16::MAX), line))
            })
            .collect()
    }

    /// Finds `needle` on the visible screen and returns `(row, start_col, per_cell_styles)`.
    #[must_use]
    pub fn find_styled(&self, needle: &str) -> Option<(u16, u16, Vec<CellStyle>)> {
        if needle.is_empty() {
            return None;
        }
        let (rows, cols) = self.size();
        for row in 0..rows {
            let mut line = String::with_capacity(usize::from(cols));
            let mut byte_to_col: Vec<u16> = Vec::with_capacity(usize::from(cols));
            for col in 0..cols {
                let Some(cell) = self.screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let text = if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                };
                line.push_str(text);
                for _ in 0..text.len() {
                    byte_to_col.push(col);
                }
            }
            if let Some(byte_offset) = line.find(needle) {
                let end_offset = byte_offset + needle.len();
                let mut matched_cols: Vec<u16> = Vec::new();
                for &col in &byte_to_col[byte_offset..end_offset] {
                    if matched_cols.last() != Some(&col) {
                        matched_cols.push(col);
                    }
                }
                let start_col = *matched_cols.first()?;
                let styles = matched_cols
                    .into_iter()
                    .filter_map(|col| self.style_at(row, col))
                    .collect();
                return Some((row, start_col, styles));
            }
        }
        None
    }

    /// Checks whether any cell in `row` satisfies `predicate`.
    pub fn row_has_cell(&self, row: u16, mut predicate: impl FnMut(&vt100::Cell) -> bool) -> bool {
        let (rows, cols) = self.size();
        if row >= rows {
            return false;
        }
        (0..cols).any(|col| self.screen.cell(row, col).is_some_and(&mut predicate))
    }

    /// Returns column indices carrying one of `glyphs` across at least half of interior rows.
    #[must_use]
    pub fn vertical_rule_columns(&self, glyphs: &str) -> Vec<u16> {
        let (rows, cols) = self.size();
        let end_row = rows.saturating_sub(1).max(3).min(rows);
        let start_row = 2_u16.min(end_row);
        let sampled = usize::from(end_row.saturating_sub(start_row));
        if sampled == 0 {
            return Vec::new();
        }
        let threshold = sampled.div_ceil(2).max(1);
        (0..cols)
            .filter(|&col| {
                let hits = (start_row..end_row)
                    .filter(|&row| {
                        self.screen
                            .cell(row, col)
                            .filter(|cell| cell.has_contents())
                            .is_some_and(|cell| {
                                cell.contents().chars().all(|ch| glyphs.contains(ch))
                            })
                    })
                    .count();
                hits >= threshold
            })
            .collect()
    }

    /// Coalesces consecutive equal-style cells on `row` into renderable [`StyledRun`] spans.
    #[must_use]
    pub fn styled_runs(&self, row: u16) -> Vec<StyledRun> {
        let (rows, cols) = self.size();
        if row >= rows {
            return Vec::new();
        }
        let mut runs = Vec::new();
        let mut col: u16 = 0;
        while col < cols {
            let Some(cell) = self.screen.cell(row, col) else {
                col = col.saturating_add(1);
                continue;
            };
            if cell.is_wide_continuation() {
                col = col.saturating_add(1);
                continue;
            }
            let start_col = col;
            let style = CellStyle::from(cell);
            let mut text = String::new();
            while col < cols {
                let Some(current) = self.screen.cell(row, col) else {
                    col = col.saturating_add(1);
                    break;
                };
                if current.is_wide_continuation() {
                    col = col.saturating_add(1);
                    continue;
                }
                if CellStyle::from(current) != style {
                    break;
                }
                if current.has_contents() {
                    text.push_str(current.contents());
                } else {
                    text.push(' ');
                }
                let is_wide = current.is_wide();
                col = col.saturating_add(1);
                if is_wide {
                    if col < cols
                        && self
                            .screen
                            .cell(row, col)
                            .is_some_and(vt100::Cell::is_wide_continuation)
                    {
                        col = col.saturating_add(1);
                    }
                    // Break after wide glyphs so SVG callers snap subsequent columns back to the grid.
                    break;
                }
            }
            runs.push(StyledRun {
                start_col,
                col_width: col.saturating_sub(start_col).max(1),
                text,
                style,
            });
        }
        runs
    }

    /// Collects every cell painting an explicit non-default background not allowed by `allowed`.
    pub fn background_cells(
        &self,
        mut allowed: impl FnMut(u16, u16, &str, CellStyle) -> bool,
    ) -> Vec<BackgroundViolation> {
        let (rows, cols) = self.size();
        let mut violations = Vec::new();
        for row in 0..rows {
            for col in 0..cols {
                let Some(cell) = self.screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let style = CellStyle::from(cell);
                if style.bg == TerminalColor::Default {
                    continue;
                }
                let text = if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                };
                if allowed(row, col, text, style) {
                    continue;
                }
                violations.push(BackgroundViolation {
                    row,
                    col,
                    text: text.to_owned(),
                    bg: style.bg,
                });
            }
        }
        violations
    }

    /// Verifies the foreground-only / matte-canvas invariant against non-allowed background fills.
    ///
    /// # Errors
    /// Returns a formatted diagnostic when explicit non-allowed background cells exceed
    /// `max_background_ratio`.
    pub fn assert_no_canvas_background(
        &self,
        allowed: impl FnMut(u16, u16, &str, CellStyle) -> bool,
        max_background_ratio: f64,
    ) -> Result<(), String> {
        let violations = self.background_cells(allowed);
        let (rows, cols) = self.size();
        let total = usize::from(rows).saturating_mul(usize::from(cols)).max(1);
        let ratio = violations.len() as f64 / total as f64;
        if !violations.is_empty() && (max_background_ratio <= 0.0 || ratio > max_background_ratio) {
            let sample = violations
                .iter()
                .take(5)
                .map(|v| format!("({},{})={:?} bg={:?}", v.row, v.col, v.text, v.bg))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "canvas background invariant violated: {}/{total} cells ({:.1}%) painted explicit background (allowed <= {:.1}%); samples: {sample}",
                violations.len(),
                ratio * 100.0,
                max_background_ratio * 100.0
            ));
        }
        Ok(())
    }

    /// Formats a numbered 2D screen dump with cursor and alternate-screen metadata.
    #[must_use]
    pub fn frame_dump(&self) -> String {
        let (rows, cols) = self.size();
        let (cursor_row, cursor_col) = self.cursor_position();
        let mut dump = String::new();
        let _ = writeln!(
            dump,
            "screen {rows}x{cols} alt={} cursor_visible={} cursor=({cursor_row},{cursor_col})",
            self.is_alternate_screen(),
            self.cursor_visible()
        );
        for (idx, line) in self.rows().into_iter().enumerate() {
            let _ = writeln!(dump, "{idx:02} | {line}");
        }
        dump
    }
}

/// Stateful streaming terminal emulator combining `vt100`, [`TerminalModes`], pre-exit snapshots,
/// and optional asciicast v2 event capture.
///
/// Use this directly for stream-based hosts (such as `latte-work-server`'s `TerminalOutput` RPC),
/// or indirectly through `PtySession` when spawning a local final binary.
pub struct TerminalEmulator {
    parser: vt100::Parser,
    mode_scanner: ModeScanner,
    last_alt_screen: Option<TerminalScreen>,
    raw_bytes: Vec<u8>,
    record_cast: bool,
    started_at: Instant,
    cast_events: Vec<CastEvent>,
    utf8_pending: Vec<u8>,
}

impl TerminalEmulator {
    /// Creates an emulator with the default scrollback buffer.
    ///
    /// # Panics
    /// Panics if `rows` or `cols` is zero.
    #[must_use]
    pub fn new(rows: u16, cols: u16) -> Self {
        Self::with_scrollback(rows, cols, DEFAULT_SCROLLBACK)
    }

    /// Creates an emulator with an explicit scrollback line capacity.
    ///
    /// # Panics
    /// Panics if `rows` or `cols` is zero.
    #[must_use]
    pub fn with_scrollback(rows: u16, cols: u16, scrollback: usize) -> Self {
        let nz_rows = NonZeroU16::new(rows).expect("terminal rows must be non-zero");
        let nz_cols = NonZeroU16::new(cols).expect("terminal cols must be non-zero");
        Self {
            parser: vt100::Parser::new(nz_rows, nz_cols, scrollback),
            mode_scanner: ModeScanner::new(),
            last_alt_screen: None,
            raw_bytes: Vec::new(),
            record_cast: false,
            started_at: Instant::now(),
            cast_events: Vec::new(),
            utf8_pending: Vec::new(),
        }
    }

    /// Enables timestamped asciicast v2 event recording for subsequent bytes and resizes.
    pub fn enable_recording(&mut self) {
        self.record_cast = true;
    }

    /// Feeds raw PTY / terminal output bytes incrementally into the emulator.
    pub fn process(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.raw_bytes.extend_from_slice(bytes);

        let mut slice_start = 0usize;
        for (idx, &byte) in bytes.iter().enumerate() {
            if let Some(event) = self.mode_scanner.feed_byte(byte) {
                match event {
                    ModeEvent::LeaveAltScreen => {
                        // Feed everything BEFORE the final `l` of `?1049l`, capture the live
                        // alternate-screen frame, then finish processing the leave sequence.
                        if idx > slice_start {
                            self.parser.process(&bytes[slice_start..idx]);
                        }
                        self.last_alt_screen = Some(self.screen());
                        self.parser.process(&bytes[idx..=idx]);
                        slice_start = idx + 1;
                    }
                    ModeEvent::EnterAltScreen => {
                        self.parser.process(&bytes[slice_start..=idx]);
                        slice_start = idx + 1;
                    }
                }
            }
        }
        if slice_start < bytes.len() {
            self.parser.process(&bytes[slice_start..]);
        }

        if self.record_cast {
            let decoded = self.decode_utf8_stream(bytes, false);
            if !decoded.is_empty() {
                self.cast_events.push(CastEvent {
                    elapsed_seconds: self.started_at.elapsed().as_secs_f64(),
                    kind: CastEventKind::Output,
                    payload: decoded,
                });
            }
        }
    }

    /// Flushes any incomplete trailing UTF-8 bytes into the recording buffer at EOF.
    pub fn finish_recording(&mut self) {
        if !self.record_cast {
            return;
        }
        let tail = self.decode_utf8_stream(&[], true);
        if !tail.is_empty() {
            self.cast_events.push(CastEvent {
                elapsed_seconds: self.started_at.elapsed().as_secs_f64(),
                kind: CastEventKind::Output,
                payload: tail,
            });
        }
    }

    /// Resizes the virtual terminal screen while preserving the [`TerminalModes`] ledger.
    ///
    /// # Panics
    /// Panics if `rows` or `cols` is zero.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let nz_rows = NonZeroU16::new(rows).expect("terminal rows must be non-zero");
        let nz_cols = NonZeroU16::new(cols).expect("terminal cols must be non-zero");
        self.parser.set_size(nz_rows, nz_cols);
        if self.record_cast {
            self.cast_events.push(CastEvent {
                elapsed_seconds: self.started_at.elapsed().as_secs_f64(),
                kind: CastEventKind::Resize,
                payload: format!("{cols}x{rows}"),
            });
        }
    }

    /// Returns a cloned immutable snapshot of the current visible screen.
    #[must_use]
    pub fn screen(&self) -> TerminalScreen {
        TerminalScreen::from_vt100(self.parser.screen().clone())
    }

    /// Returns the best representative TUI screen for post-exit evidence or visual export.
    #[must_use]
    pub fn export_screen(&self) -> TerminalScreen {
        let live = self.screen();
        if let Some(alt) = &self.last_alt_screen
            && live.text().trim().is_empty()
        {
            return alt.clone();
        }
        live
    }

    /// Returns the last alternate-screen snapshot captured just before `?1049l`, if any.
    #[must_use]
    pub fn last_alt_screen(&self) -> Option<&TerminalScreen> {
        self.last_alt_screen.as_ref()
    }

    /// Borrows the paired terminal-mode ledger.
    #[must_use]
    pub fn modes(&self) -> &TerminalModes {
        self.mode_scanner.modes()
    }

    /// Borrows all raw terminal output bytes observed so far.
    #[must_use]
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    /// Borrows recorded asciicast v2 events.
    #[must_use]
    pub fn cast_events(&self) -> &[CastEvent] {
        &self.cast_events
    }

    fn decode_utf8_stream(&mut self, incoming: &[u8], final_flush: bool) -> String {
        self.utf8_pending.extend_from_slice(incoming);
        let mut output = String::new();
        loop {
            match std::str::from_utf8(&self.utf8_pending) {
                Ok(valid) => {
                    output.push_str(valid);
                    self.utf8_pending.clear();
                    break;
                }
                Err(error) => {
                    let valid_up_to = error.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&self.utf8_pending[..valid_up_to]) {
                            output.push_str(valid);
                        }
                        self.utf8_pending.drain(..valid_up_to);
                    }
                    match error.error_len() {
                        Some(invalid_len) => {
                            output.push(char::REPLACEMENT_CHARACTER);
                            self.utf8_pending.drain(..invalid_len);
                        }
                        None => {
                            if final_flush && !self.utf8_pending.is_empty() {
                                output.push(char::REPLACEMENT_CHARACTER);
                                self.utf8_pending.clear();
                            }
                            break;
                        }
                    }
                }
            }
        }
        output
    }
}
