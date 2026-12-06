"""Visual snapshot (SVG/PNG) and asciicast v2 exporters for TerminalScreen."""

from __future__ import annotations

import html
import json
import os
import shutil
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Sequence

from .terminal import CellStyle, ColorValue, TerminalScreen


@dataclass(frozen=True)
class ThemePreset:
    """Shared Latte Co terminal palette used when rendering visual artifacts."""

    name: str
    background: str
    foreground: str
    ansi16: tuple[str, ...]


THEME_PRESETS: dict[str, ThemePreset] = {
    # Aligned with latte-lens/src/theme.rs (LATTE_DARK).
    "latte-dark": ThemePreset(
        name="latte-dark",
        background="#1e1e1e",
        foreground="#d4d4d4",
        ansi16=(
            "#1e1e1e",
            "#d76d77",
            "#86b86f",
            "#d09a69",
            "#7fb7d7",
            "#c792ea",
            "#72b7c2",
            "#d4d4d4",
            "#6f6f6f",
            "#e07b85",
            "#99c982",
            "#d7ba7d",
            "#8ec4e2",
            "#b6a6e8",
            "#7fc7d8",
            "#ececec",
        ),
    ),
    # Aligned with latte-design/TUI-DESIGN.md (matte charcoal + warm oat).
    "latte-tui": ThemePreset(
        name="latte-tui",
        background="#181818",
        foreground="#ececec",
        ansi16=(
            "#181818",
            "#d4746a",
            "#6bb87a",
            "#c8a882",
            "#7aa2d4",
            "#b69ad6",
            "#6eb5be",
            "#d8d4ce",
            "#5a5a5a",
            "#e0867d",
            "#81c98f",
            "#d8bb97",
            "#92b6e3",
            "#c7b0e2",
            "#86cad2",
            "#ececec",
        ),
    ),
    # Aligned with continue/apps/desktop/src/terminalTheme.ts & tokens.css.
    "continue-dark": ThemePreset(
        name="continue-dark",
        background="#161514",
        foreground="#f2f0ec",
        ansi16=(
            "#161514",
            "#e57373",
            "#81c784",
            "#e0b77c",
            "#64b5f6",
            "#ba9ce8",
            "#6ec6cc",
            "#dcd8d0",
            "#6b6660",
            "#ef9a9a",
            "#a5d6a7",
            "#edd0a0",
            "#90caf9",
            "#d1bcf0",
            "#8ed8de",
            "#f2f0ec",
        ),
    ),
}

DEFAULT_THEME_PRESET = "latte-dark"
FONT_STACK = "'JetBrains Mono', 'SF Mono', 'Menlo', 'Apple Symbols', monospace"


def get_theme_preset(name: str = DEFAULT_THEME_PRESET) -> ThemePreset:
    if name not in THEME_PRESETS:
        supported = ", ".join(sorted(THEME_PRESETS))
        raise ValueError(f"unknown theme preset {name!r}; expected one of: {supported}")
    return THEME_PRESETS[name]


def _ansi256_hex(index: int, preset: ThemePreset) -> str:
    if index < 16:
        return preset.ansi16[index]
    if index >= 232:
        level = 8 + (index - 232) * 10
        return f"#{level:02x}{level:02x}{level:02x}"
    offset = index - 16
    r_idx = offset // 36
    g_idx = (offset % 36) // 6
    b_idx = offset % 6
    ramp = (0, 95, 135, 175, 215, 255)
    return f"#{ramp[r_idx]:02x}{ramp[g_idx]:02x}{ramp[b_idx]:02x}"


def resolve_color(color: ColorValue, preset: ThemePreset, *, is_fg: bool) -> str:
    if color is None:
        return preset.foreground if is_fg else preset.background
    kind = color[0]
    if kind == "rgb":
        return f"#{color[1]:02x}{color[2]:02x}{color[3]:02x}"
    if kind == "ansi16":
        return preset.ansi16[int(color[1]) % 16]
    if kind == "ansi256":
        return _ansi256_hex(int(color[1]) % 256, preset)
    return preset.foreground if is_fg else preset.background


def resolve_cell_colors(style: CellStyle, preset: ThemePreset) -> tuple[str, str]:
    fg = resolve_color(style.fg, preset, is_fg=True)
    bg = resolve_color(style.bg, preset, is_fg=False)
    if style.reverse:
        fg, bg = bg, fg
    return fg, bg


def _xml_safe(text: str) -> str:
    """Escape XML entities and strip illegal XML 1.0 control codepoints."""

    cleaned = "".join(
        ch if (ord(ch) >= 0x20 or ch in ("\t", "\n", "\r")) else " " for ch in text
    )
    return html.escape(cleaned, quote=True)


def render_screen_svg(
    screen: TerminalScreen,
    *,
    preset: str = DEFAULT_THEME_PRESET,
    title: str | None = None,
    font_size: int = 14,
    cell_width: float = 8.4,
    line_height: float = 20.0,
    padding_x: int = 16,
    padding_y: int = 14,
) -> str:
    """Render a TerminalScreen into a zero-dependency standalone TrueColor SVG."""

    theme = get_theme_preset(preset)
    header_height = 28 if title else 0
    width = round(padding_x * 2 + screen.columns * cell_width, 2)
    height = round(header_height + padding_y * 2 + screen.rows * line_height, 2)
    baseline_offset = round(font_size * 1.06, 2)

    lines: list[str] = [
        f'<svg xmlns="http://www.w3.org/2000/svg" '
        f'viewBox="0 0 {width} {height}" width="{width}" height="{height}">',
        f'  <rect width="{width}" height="{height}" rx="8" fill="{theme.background}" />',
    ]
    if title:
        lines.append(
            f'  <text x="{padding_x}" y="19" fill="{theme.ansi16[8]}" '
            f'font-family="{FONT_STACK}" font-size="12">{_xml_safe(title)}</text>'
        )
        lines.append(
            f'  <line x1="0" y1="{header_height}" x2="{width}" y2="{header_height}" '
            f'stroke="#2f2f2f" stroke-width="1" />'
        )

    lines.append(
        f'  <g font-family="{FONT_STACK}" font-size="{font_size}" xml:space="preserve">'
    )
    for row in range(screen.rows):
        y_top = round(header_height + padding_y + row * line_height, 2)
        y_text = round(y_top + baseline_offset, 2)
        for start_col, run_cols, run_text, style in screen.styled_runs(row):
            fg, bg = resolve_cell_colors(style, theme)
            x_pos = round(padding_x + start_col * cell_width, 2)
            if bg != theme.background:
                rect_w = round(max(1, run_cols) * cell_width + 0.2, 2)
                lines.append(
                    f'    <rect x="{x_pos}" y="{y_top}" width="{rect_w}" '
                    f'height="{line_height}" fill="{bg}" />'
                )
            if not run_text.strip():
                continue
            attrs = [f'x="{x_pos}"', f'y="{y_text}"', f'fill="{fg}"']
            if style.bold:
                attrs.append('font-weight="700"')
            if style.italic:
                attrs.append('font-style="italic"')
            decorations: list[str] = []
            if style.underline:
                decorations.append("underline")
            if style.strike:
                decorations.append("line-through")
            if decorations:
                attrs.append(f'text-decoration="{" ".join(decorations)}"')
            if style.dim:
                attrs.append('opacity="0.62"')
            lines.append(f'    <text {" ".join(attrs)}>{_xml_safe(run_text)}</text>')
    lines.append("  </g>")
    lines.append("</svg>\n")
    return "\n".join(lines)


def write_screen_svg(
    screen: TerminalScreen,
    output_path: Path,
    *,
    preset: str = DEFAULT_THEME_PRESET,
    title: str | None = None,
) -> Path:
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(
        render_screen_svg(screen, preset=preset, title=title),
        encoding="utf-8",
    )
    return output_path


def render_screen_html(
    screen: TerminalScreen,
    *,
    preset: str = DEFAULT_THEME_PRESET,
    window_chrome: bool = True,
    title: str | None = None,
    font_size: int = 14,
    line_height: int = 20,
) -> str:
    """Render a TerminalScreen into self-contained HTML suitable for Retina PNG capture."""

    theme = get_theme_preset(preset)
    rows_html: list[str] = []
    for row in range(screen.rows):
        spans: list[str] = []
        for _start_col, _run_cols, run_text, style in screen.styled_runs(row):
            fg, bg = resolve_cell_colors(style, theme)
            css: list[str] = [f"color:{fg}"]
            if bg != theme.background:
                css.append(f"background:{bg}")
            if style.bold:
                css.append("font-weight:700")
            if style.italic:
                css.append("font-style:italic")
            if style.dim:
                css.append("opacity:0.62")
            decorations: list[str] = []
            if style.underline:
                decorations.append("underline")
            if style.strike:
                decorations.append("line-through")
            if decorations:
                css.append(f"text-decoration:{' '.join(decorations)}")
            spans.append(f'<span style="{";".join(css)}">{_xml_safe(run_text)}</span>')
        rows_html.append(f'<div class="row">{"".join(spans)}</div>')

    chrome_html = ""
    if window_chrome:
        label = _xml_safe(title or "latte-lens")
        chrome_html = (
            '<div class="titlebar">'
            '<span class="dot r"></span><span class="dot y"></span><span class="dot g"></span>'
            f'<span class="title">{label}</span>'
            "</div>"
        )

    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  html, body {{
    background: #101010;
    width: fit-content;
    height: fit-content;
    overflow: hidden;
  }}
  .frame {{
    padding: 20px;
    background: #101010;
    display: inline-block;
  }}
  .window {{
    background: {theme.background};
    border: 1px solid #2e2e2e;
    border-radius: 12px;
    overflow: hidden;
    box-shadow: 0 18px 48px rgba(0, 0, 0, 0.55);
  }}
  .titlebar {{
    height: 32px;
    background: #242424;
    border-bottom: 1px solid #2f2f2f;
    display: flex;
    align-items: center;
    padding: 0 14px;
    gap: 8px;
    font-family: -apple-system, BlinkMacSystemFont, 'SF Pro Text', sans-serif;
    font-size: 12px;
    color: #9e9e9e;
  }}
  .dot {{ width: 11px; height: 11px; border-radius: 50%; display: inline-block; }}
  .dot.r {{ background: #ff5f56; }}
  .dot.y {{ background: #ffbd2e; }}
  .dot.g {{ background: #27c93f; }}
  .title {{ margin-left: 8px; font-weight: 500; }}
  .terminal {{
    padding: 14px 16px 16px 16px;
    background: {theme.background};
    color: {theme.foreground};
    font-family: {FONT_STACK};
    font-size: {font_size}px;
    line-height: {line_height}px;
    font-variant-ligatures: none;
    white-space: pre;
    -webkit-font-smoothing: antialiased;
  }}
  .row {{
    height: {line_height}px;
    white-space: pre;
  }}
</style>
</head>
<body>
  <div class="frame">
    <div class="window">
      {chrome_html}
      <div class="terminal">{"".join(rows_html)}</div>
    </div>
  </div>
</body>
</html>
"""


MISSING_CHROME_MESSAGE = (
    "Headless Chrome/Chromium was not found for --export-png; set LATTE_TERM_CHROME_BIN "
    "or LATTELENS_CHROME_BIN, or use --export-svg for zero-dependency vector export"
)

# Environment overrides checked in order; mirrors `find_chrome_binary` in the Rust
# `latte-term-test` crate so both harnesses resolve the same browser.
CHROME_BIN_ENVIRONMENT_KEYS = ("LATTE_TERM_CHROME_BIN", "LATTELENS_CHROME_BIN")

# Upper bound on one Headless Chrome capture. A wedged browser is killed rather than
# blocking a documentation or demo export forever.
CHROME_TIMEOUT_SECONDS = 30.0


def find_chrome_binary(override: str | None = None) -> Path | None:
    """Locate Chrome/Chromium: explicit override, then environment overrides, then defaults."""

    candidates: list[str] = []
    if override:
        candidates.append(override)
    for environment_key in CHROME_BIN_ENVIRONMENT_KEYS:
        env_override = os.environ.get(environment_key)
        if env_override:
            candidates.append(env_override)
    candidates.extend(
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
    )
    for binary_name in ("google-chrome", "chromium", "chromium-browser"):
        resolved = shutil.which(binary_name)
        if resolved:
            candidates.append(resolved)
    for candidate in candidates:
        path = Path(candidate)
        if path.is_file():
            return path
    return None


def render_screen_png(
    screen: TerminalScreen,
    output_path: Path,
    *,
    preset: str = DEFAULT_THEME_PRESET,
    chrome_binary: str | None = None,
    window_chrome: bool = True,
    title: str | None = None,
    device_scale_factor: int = 2,
    timeout: float = CHROME_TIMEOUT_SECONDS,
) -> Path:
    """Export a TerminalScreen to a Retina PNG using isolated Headless Chrome.

    Raises `RuntimeError` when no browser is available or the capture fails, and
    `subprocess.TimeoutExpired` when the browser has not exited after `timeout` seconds.
    """

    chrome = find_chrome_binary(chrome_binary)
    if chrome is None:
        raise RuntimeError(MISSING_CHROME_MESSAGE)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    # Approximate viewport bounds tightly around the rendered grid + frame.
    cell_px = 8.43
    line_px = 20
    chrome_px = 32 if window_chrome else 0
    viewport_w = int(round(screen.columns * cell_px + 74))
    viewport_h = int(round(screen.rows * line_px + chrome_px + 72))

    with tempfile.TemporaryDirectory(prefix="latte-lens-png-") as tmp:
        tmp_dir = Path(tmp)
        html_path = tmp_dir / "frame.html"
        profile_dir = tmp_dir / "chrome-profile"
        html_path.write_text(
            render_screen_html(
                screen,
                preset=preset,
                window_chrome=window_chrome,
                title=title,
                line_height=line_px,
            ),
            encoding="utf-8",
        )
        command = [
            str(chrome),
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--no-first-run",
            "--no-default-browser-check",
            f"--user-data-dir={profile_dir}",
            f"--force-device-scale-factor={device_scale_factor}",
            f"--window-size={viewport_w},{viewport_h}",
            f"--screenshot={output_path}",
            html_path.as_uri(),
        ]
        completed = subprocess.run(
            command,
            check=False,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        if completed.returncode != 0 or not output_path.is_file():
            raise RuntimeError(
                f"Headless Chrome PNG export failed (rc={completed.returncode}): "
                f"{completed.stderr.strip()}"
            )
    return output_path


def format_asciicast_v2(
    columns: int,
    rows: int,
    events: Sequence[tuple[float, str, str]],
    *,
    preset: str = DEFAULT_THEME_PRESET,
    title: str | None = None,
    timestamp: int | None = None,
) -> str:
    """Serialize PTY events into standard asciicast v2 NDJSON."""

    theme = get_theme_preset(preset)
    header: dict[str, object] = {
        "version": 2,
        "width": columns,
        "height": rows,
        "timestamp": int(time.time()) if timestamp is None else timestamp,
        "env": {"TERM": "xterm-256color", "SHELL": "/bin/sh"},
        "theme": {
            "fg": theme.foreground,
            "bg": theme.background,
            "palette": ":".join(theme.ansi16),
        },
    }
    if title:
        header["title"] = title
    lines = [json.dumps(header, ensure_ascii=False, separators=(",", ":"))]
    for elapsed, event_type, payload in events:
        lines.append(
            json.dumps(
                [round(max(0.0, float(elapsed)), 6), event_type, payload],
                ensure_ascii=False,
                separators=(",", ":"),
            )
        )
    return "\n".join(lines) + "\n"


def write_asciicast(
    output_path: Path,
    columns: int,
    rows: int,
    events: Sequence[tuple[float, str, str]],
    *,
    preset: str = DEFAULT_THEME_PRESET,
    title: str | None = None,
) -> Path:
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(
        format_asciicast_v2(columns, rows, events, preset=preset, title=title),
        encoding="utf-8",
    )
    return output_path
