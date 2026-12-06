//! Zero-dependency SVG renderer, asciicast v2 recorder, and opt-in Retina PNG exporter.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::screen::{CellStyle, TerminalColor, TerminalScreen};

const FONT_STACK: &str = "'JetBrains Mono', 'SF Mono', 'Menlo', 'Apple Symbols', monospace";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Shared Latte Co terminal color palette used when rendering visual artifacts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemePreset {
    /// Standalone Latte Lens dark theme (`#1e1e1e` / `#d4d4d4`, aligned with `src/theme.rs`).
    #[default]
    LatteDark,
    /// Shared TUI Editorial Stage palette (`#181818` / `#ececec`, aligned with `TUI-DESIGN.md`).
    LatteTui,
    /// Continue desktop terminal theme (`#161514` / `#f2f0ec`, aligned with `terminalTheme.ts`).
    ContinueDark,
}

impl ThemePreset {
    /// Returns the canonical kebab-case preset name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LatteDark => "latte-dark",
            Self::LatteTui => "latte-tui",
            Self::ContinueDark => "continue-dark",
        }
    }

    /// Parses a preset from its kebab-case name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "latte-dark" => Some(Self::LatteDark),
            "latte-tui" => Some(Self::LatteTui),
            "continue-dark" => Some(Self::ContinueDark),
            _ => None,
        }
    }

    /// Returns the canvas background hex string.
    #[must_use]
    pub const fn background(self) -> &'static str {
        match self {
            Self::LatteDark => "#1e1e1e",
            Self::LatteTui => "#181818",
            Self::ContinueDark => "#161514",
        }
    }

    /// Returns the default foreground hex string.
    #[must_use]
    pub const fn foreground(self) -> &'static str {
        match self {
            Self::LatteDark => "#d4d4d4",
            Self::LatteTui => "#ececec",
            Self::ContinueDark => "#f2f0ec",
        }
    }

    /// Returns the 16-entry ANSI color palette (`0..=15`).
    #[must_use]
    pub const fn ansi16(self) -> [&'static str; 16] {
        match self {
            Self::LatteDark => [
                "#1e1e1e", "#d76d77", "#86b86f", "#d09a69", "#7fb7d7", "#c792ea", "#72b7c2",
                "#d4d4d4", "#6f6f6f", "#e07b85", "#99c982", "#d7ba7d", "#8ec4e2", "#b6a6e8",
                "#7fc7d8", "#ececec",
            ],
            Self::LatteTui => [
                "#181818", "#d4746a", "#6bb87a", "#c8a882", "#7aa2d4", "#b69ad6", "#6eb5be",
                "#d8d4ce", "#5a5a5a", "#e0867d", "#81c98f", "#d8bb97", "#92b6e3", "#c7b0e2",
                "#86cad2", "#ececec",
            ],
            Self::ContinueDark => [
                "#161514", "#e57373", "#81c784", "#e0b77c", "#64b5f6", "#ba9ce8", "#6ec6cc",
                "#dcd8d0", "#6b6660", "#ef9a9a", "#a5d6a7", "#edd0a0", "#90caf9", "#d1bcf0",
                "#8ed8de", "#f2f0ec",
            ],
        }
    }
}

/// Kind of event recorded inside an asciicast v2 stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CastEventKind {
    /// Terminal output bytes (`"o"`).
    Output,
    /// Terminal resize event (`"r"`, payload formatted as `"{cols}x{rows}"`).
    Resize,
}

impl CastEventKind {
    /// Returns the asciicast v2 single-character event code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Output => "o",
            Self::Resize => "r",
        }
    }
}

/// One timestamped event in an asciicast v2 recording.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CastEvent {
    /// Elapsed seconds since session launch.
    pub elapsed_seconds: f64,
    /// Event type (`Output` or `Resize`).
    pub kind: CastEventKind,
    /// UTF-8 output chunk or `"{cols}x{rows}"` resize specification.
    pub payload: String,
}

/// Resolves a [`TerminalColor`] into a `#rrggbb` hex string under `preset`.
#[must_use]
pub fn resolve_color(color: TerminalColor, preset: ThemePreset, is_fg: bool) -> String {
    match color {
        TerminalColor::Default => {
            if is_fg {
                preset.foreground().to_owned()
            } else {
                preset.background().to_owned()
            }
        }
        TerminalColor::Rgb { r, g, b } => format!("#{r:02x}{g:02x}{b:02x}"),
        TerminalColor::Indexed { index } => resolve_ansi256(index, preset),
    }
}

/// Resolves effective `(foreground, background)` hex colors, applying `inverse`.
#[must_use]
pub fn resolve_cell_colors(style: CellStyle, preset: ThemePreset) -> (String, String) {
    let fg = resolve_color(style.fg, preset, true);
    let bg = resolve_color(style.bg, preset, false);
    if style.inverse { (bg, fg) } else { (fg, bg) }
}

fn resolve_ansi256(index: u8, preset: ThemePreset) -> String {
    if index < 16 {
        return preset.ansi16()[usize::from(index)].to_owned();
    }
    if index >= 232 {
        let level = 8_u16 + u16::from(index - 232) * 10;
        let clamped = u8::try_from(level.min(255)).unwrap_or(255);
        return format!("#{clamped:02x}{clamped:02x}{clamped:02x}");
    }
    const RAMP: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let offset = usize::from(index - 16);
    let r = RAMP[offset / 36];
    let g = RAMP[(offset % 36) / 6];
    let b = RAMP[offset % 6];
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => escaped.push(' '),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Renders a [`TerminalScreen`] into a standalone zero-dependency TrueColor SVG document.
#[must_use]
pub fn render_screen_svg(
    screen: &TerminalScreen,
    preset: ThemePreset,
    title: Option<&str>,
) -> String {
    let font_size: f64 = 14.0;
    let cell_width: f64 = 8.4;
    let line_height: f64 = 20.0;
    let padding_x: f64 = 16.0;
    let padding_y: f64 = 14.0;
    let header_height: f64 = if title.is_some() { 28.0 } else { 0.0 };
    let (rows, cols) = screen.size();
    let width = padding_x * 2.0 + f64::from(cols) * cell_width;
    let height = header_height + padding_y * 2.0 + f64::from(rows) * line_height;
    let baseline = font_size * 1.06;

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width:.2} {height:.2}\" width=\"{width:.2}\" height=\"{height:.2}\">"
    );
    let _ = writeln!(
        out,
        "  <rect width=\"{width:.2}\" height=\"{height:.2}\" rx=\"8\" fill=\"{}\" />",
        preset.background()
    );
    if let Some(title_text) = title {
        let _ = writeln!(
            out,
            "  <text x=\"{padding_x:.2}\" y=\"19\" fill=\"{}\" font-family=\"{FONT_STACK}\" font-size=\"12\">{}</text>",
            preset.ansi16()[8],
            escape_xml(title_text)
        );
        let _ = writeln!(
            out,
            "  <line x1=\"0\" y1=\"{header_height:.2}\" x2=\"{width:.2}\" y2=\"{header_height:.2}\" stroke=\"#2f2f2f\" stroke-width=\"1\" />"
        );
    }
    let _ = writeln!(
        out,
        "  <g font-family=\"{FONT_STACK}\" font-size=\"{font_size:.0}\" xml:space=\"preserve\">"
    );

    for row in 0..rows {
        let y_top = header_height + padding_y + f64::from(row) * line_height;
        let y_text = y_top + baseline;
        for run in screen.styled_runs(row) {
            let (fg, bg) = resolve_cell_colors(run.style, preset);
            let x_pos = padding_x + f64::from(run.start_col) * cell_width;
            if bg != preset.background() {
                let rect_w = f64::from(run.col_width.max(1)) * cell_width + 0.2;
                let _ = writeln!(
                    out,
                    "    <rect x=\"{x_pos:.2}\" y=\"{y_top:.2}\" width=\"{rect_w:.2}\" height=\"{line_height:.2}\" fill=\"{bg}\" />"
                );
            }
            if run.text.trim().is_empty() {
                continue;
            }
            let _ = write!(
                out,
                "    <text x=\"{x_pos:.2}\" y=\"{y_text:.2}\" fill=\"{fg}\""
            );
            if run.style.bold {
                out.push_str(" font-weight=\"700\"");
            }
            if run.style.italic {
                out.push_str(" font-style=\"italic\"");
            }
            if run.style.underline {
                out.push_str(" text-decoration=\"underline\"");
            }
            if run.style.dim {
                out.push_str(" opacity=\"0.62\"");
            }
            let _ = writeln!(out, ">{}</text>", escape_xml(&run.text));
        }
    }
    out.push_str("  </g>\n</svg>\n");
    out
}

/// Writes a standalone TrueColor SVG snapshot to `output_path`, creating parent directories.
///
/// # Errors
/// Returns an `io::Error` if directory creation or file writing fails.
pub fn write_screen_svg(
    screen: &TerminalScreen,
    output_path: &Path,
    preset: ThemePreset,
    title: Option<&str>,
) -> io::Result<()> {
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output_path, render_screen_svg(screen, preset, title))
}

/// Renders a [`TerminalScreen`] into self-contained HTML suitable for Retina PNG capture.
#[must_use]
pub fn render_screen_html(
    screen: &TerminalScreen,
    preset: ThemePreset,
    title: Option<&str>,
    window_chrome: bool,
) -> String {
    let font_size = 14;
    let line_height = 20;
    let (rows, _) = screen.size();
    let mut rows_html = String::with_capacity(4096);
    for row in 0..rows {
        rows_html.push_str("<div class=\"row\">");
        for run in screen.styled_runs(row) {
            let (fg, bg) = resolve_cell_colors(run.style, preset);
            let _ = write!(rows_html, "<span style=\"color:{fg}");
            if bg != preset.background() {
                let _ = write!(rows_html, ";background:{bg}");
            }
            if run.style.bold {
                rows_html.push_str(";font-weight:700");
            }
            if run.style.italic {
                rows_html.push_str(";font-style:italic");
            }
            if run.style.underline {
                rows_html.push_str(";text-decoration:underline");
            }
            if run.style.dim {
                rows_html.push_str(";opacity:0.62");
            }
            let _ = write!(rows_html, "\">{}</span>", escape_xml(&run.text));
        }
        rows_html.push_str("</div>");
    }

    let chrome_html = if window_chrome {
        format!(
            "<div class=\"titlebar\"><span class=\"dot r\"></span><span class=\"dot y\"></span><span class=\"dot g\"></span><span class=\"title\">{}</span></div>",
            escape_xml(title.unwrap_or("latte-term-test"))
        )
    } else {
        String::new()
    };

    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\" />\n\
<style>\n\
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}\n\
  html, body {{ background: #101010; width: fit-content; height: fit-content; overflow: hidden; }}\n\
  .frame {{ padding: 20px; background: #101010; display: inline-block; }}\n\
  .window {{ background: {bg}; border: 1px solid #2e2e2e; border-radius: 12px; overflow: hidden; box-shadow: 0 18px 48px rgba(0,0,0,0.55); }}\n\
  .titlebar {{ height: 32px; background: #242424; border-bottom: 1px solid #2f2f2f; display: flex; align-items: center; padding: 0 14px; gap: 8px; font-family: -apple-system, BlinkMacSystemFont, 'SF Pro Text', sans-serif; font-size: 12px; color: #9e9e9e; }}\n\
  .dot {{ width: 11px; height: 11px; border-radius: 50%; display: inline-block; }}\n\
  .dot.r {{ background: #ff5f56; }} .dot.y {{ background: #ffbd2e; }} .dot.g {{ background: #27c93f; }}\n\
  .title {{ margin-left: 8px; font-weight: 500; }}\n\
  .terminal {{ padding: 14px 16px 16px 16px; background: {bg}; color: {fg}; font-family: {FONT_STACK}; font-size: {font_size}px; line-height: {line_height}px; font-variant-ligatures: none; white-space: pre; -webkit-font-smoothing: antialiased; }}\n\
  .row {{ height: {line_height}px; white-space: pre; }}\n\
</style>\n\
</head>\n\
<body><div class=\"frame\"><div class=\"window\">{chrome_html}<div class=\"terminal\">{rows_html}</div></div></div></body>\n\
</html>\n",
        bg = preset.background(),
        fg = preset.foreground(),
    )
}

/// Serializes terminal events into standard asciicast v2 NDJSON.
#[must_use]
pub fn format_asciicast_v2(
    cols: u16,
    rows: u16,
    events: &[CastEvent],
    preset: ThemePreset,
    title: Option<&str>,
    timestamp: Option<u64>,
) -> String {
    let ts = timestamp.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs())
    });
    let palette = preset.ansi16().join(":");
    let mut header = json!({
        "version": 2,
        "width": cols,
        "height": rows,
        "timestamp": ts,
        "env": { "TERM": "xterm-256color", "SHELL": "/bin/sh" },
        "theme": {
            "fg": preset.foreground(),
            "bg": preset.background(),
            "palette": palette,
        }
    });
    if let Some(title_text) = title
        && let Some(map) = header.as_object_mut()
    {
        map.insert("title".to_owned(), json!(title_text));
    }
    let mut out = String::new();
    let _ = writeln!(out, "{header}");
    for event in events {
        let elapsed = (event.elapsed_seconds.max(0.0) * 1_000_000.0).round() / 1_000_000.0;
        let line = json!([elapsed, event.kind.code(), event.payload]);
        let _ = writeln!(out, "{line}");
    }
    out
}

/// Writes an asciicast v2 recording file to `output_path`, creating parent directories.
///
/// # Errors
/// Returns an `io::Error` if directory creation or file writing fails.
pub fn write_asciicast_v2(
    output_path: &Path,
    cols: u16,
    rows: u16,
    events: &[CastEvent],
    preset: ThemePreset,
    title: Option<&str>,
) -> io::Result<()> {
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        output_path,
        format_asciicast_v2(cols, rows, events, preset, title, None),
    )
}

/// Locates an installed Chrome/Chromium executable for opt-in PNG export.
#[must_use]
pub fn find_chrome_binary(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
        return None;
    }
    for env_key in ["LATTE_TERM_CHROME_BIN", "LATTELENS_CHROME_BIN"] {
        if let Ok(value) = std::env::var(env_key) {
            let path = PathBuf::from(value);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    for fixed in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ] {
        let path = Path::new(fixed);
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin in ["google-chrome", "chromium", "chromium-browser"] {
                let candidate = dir.join(bin);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Opt-in Retina 2x PNG export via an isolated Headless Chrome/Chromium instance.
///
/// Always passes an isolated `--user-data-dir` to avoid profile-lock collisions across
/// consecutive captures. Intended for local docs/demo workflows outside CI gates.
///
/// # Errors
/// Returns an `io::Error` when Chrome/Chromium is unavailable or exits with failure.
pub fn export_screen_png(
    screen: &TerminalScreen,
    output_path: &Path,
    preset: ThemePreset,
    title: Option<&str>,
    window_chrome: bool,
    chrome_override: Option<&Path>,
) -> io::Result<()> {
    let Some(chrome) = find_chrome_binary(chrome_override) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Headless Chrome/Chromium was not found for PNG export; set LATTE_TERM_CHROME_BIN or use SVG export",
        ));
    };
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let (rows, cols) = screen.size();
    let chrome_px = if window_chrome { 32.0 } else { 0.0 };
    let viewport_w = (f64::from(cols) * 8.43 + 74.0).round() as u32;
    let viewport_h = (f64::from(rows) * 20.0 + chrome_px + 72.0).round() as u32;

    let temp_dir = create_isolated_temp_dir("latte-term-png")?;
    let html_path = temp_dir.join("frame.html");
    let profile_dir = temp_dir.join("chrome-profile");
    fs::write(
        &html_path,
        render_screen_html(screen, preset, title, window_chrome),
    )?;

    let file_uri = format!("file://{}", html_path.display());
    let output = Command::new(&chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--no-first-run",
            "--no-default-browser-check",
            &format!("--user-data-dir={}", profile_dir.display()),
            "--force-device-scale-factor=2",
            &format!("--window-size={viewport_w},{viewport_h}"),
            &format!("--screenshot={}", output_path.display()),
            &file_uri,
        ])
        .output();
    let _ = fs::remove_dir_all(&temp_dir);
    let output = output?;
    if !output.status.success() || !output_path.is_file() {
        return Err(io::Error::other(format!(
            "Headless Chrome PNG export failed (status={}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

fn create_isolated_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("{prefix}-{pid}-{nanos}-{seq}"));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}
