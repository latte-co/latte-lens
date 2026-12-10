"""POSIX PTY driver, TrueColor VT screen model, and bounded terminal evidence."""

from __future__ import annotations

import codecs
import fcntl
import os
import pty
import select
import signal
import struct
import subprocess
import termios
import time
import unicodedata
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Optional, Tuple, Union


DEFAULT_WAIT_SECONDS = 10.0
MAX_EVIDENCE_BYTES = 200 * 1024
OLD_CANVAS_ESCAPE = b"48;2;12;10;9"

# DEC private modes whose enable/disable lifecycle must be paired on clean exit.
# Keep identical to TRACKED_PRIVATE_MODES in crates/latte-term-test/src/modes.rs.
TRACKED_PRIVATE_MODES: tuple[int, ...] = (1049, 1000, 1002, 1003, 1015, 1006, 2004)

ColorValue = Optional[Union[Tuple[str, int], Tuple[str, int, int, int]]]
BackgroundPredicate = Callable[[int, int, str, "CellStyle"], bool]


@dataclass(frozen=True)
class CellStyle:
    """Resolved SGR style attributes for one terminal grid cell."""

    fg: ColorValue = None
    bg: ColorValue = None
    bold: bool = False
    dim: bool = False
    italic: bool = False
    underline: bool = False
    reverse: bool = False
    strike: bool = False


DEFAULT_STYLE = CellStyle()


@dataclass
class TerminalModes:
    """Lifecycle ledger for DEC private modes and Kitty keyboard enhancement."""

    enabled_ever: set[int] = field(default_factory=set)
    disabled_ever: set[int] = field(default_factory=set)
    active_private: set[int] = field(default_factory=set)
    kitty_pushes: int = 0
    kitty_pops: int = 0
    kitty_depth: int = 0

    def set_private(self, mode: int, enabled: bool) -> None:
        if mode not in TRACKED_PRIVATE_MODES:
            return
        if enabled:
            self.enabled_ever.add(mode)
            self.active_private.add(mode)
        else:
            self.disabled_ever.add(mode)
            self.active_private.discard(mode)

    def push_kitty(self) -> None:
        self.kitty_pushes += 1
        self.kitty_depth += 1

    def pop_kitty(self, count: int = 1) -> None:
        steps = max(1, count)
        self.kitty_pops += steps
        self.kitty_depth = max(0, self.kitty_depth - steps)

    def leaked_private_modes(self) -> list[int]:
        return sorted(self.active_private)

    def is_restored(self) -> bool:
        return not self.active_private and self.kitty_depth == 0

    def summary(self) -> dict[str, object]:
        return {
            "enabled_private_modes": sorted(self.enabled_ever),
            "disabled_private_modes": sorted(self.disabled_ever),
            "active_private_modes": sorted(self.active_private),
            "kitty_keyboard_pushes": self.kitty_pushes,
            "kitty_keyboard_pops": self.kitty_pops,
            "kitty_keyboard_depth": self.kitty_depth,
            "restored": self.is_restored(),
        }


def _clamp_byte(value: int) -> int:
    if value < 0:
        return 0
    if value > 255:
        return 255
    return value


def _parse_int(token: str, default: int = 0) -> int:
    if not token:
        return default
    try:
        return int(token)
    except ValueError:
        return default


def _apply_sgr(style: CellStyle, parameters: str) -> CellStyle:
    """Apply an ANSI SGR sequence (CSI ... m) onto a CellStyle."""

    if not parameters:
        return DEFAULT_STYLE

    fg = style.fg
    bg = style.bg
    bold = style.bold
    dim = style.dim
    italic = style.italic
    underline = style.underline
    reverse = style.reverse
    strike = style.strike

    tokens = parameters.split(";")
    index = 0
    while index < len(tokens):
        raw = tokens[index]
        if ":" in raw:
            sub = raw.split(":")
            code = _parse_int(sub[0], 0)
            if code in (38, 48):
                color = _parse_colon_color(sub[1:])
                if color is not None:
                    if code == 38:
                        fg = color
                    else:
                        bg = color
            elif code == 4:
                underline_kind = _parse_int(sub[1], 1) if len(sub) > 1 else 1
                underline = underline_kind != 0
            index += 1
            continue

        code = _parse_int(raw, 0)
        if code == 0:
            fg = None
            bg = None
            bold = False
            dim = False
            italic = False
            underline = False
            reverse = False
            strike = False
        elif code == 1:
            bold = True
        elif code == 2:
            dim = True
        elif code == 3:
            italic = True
        elif code == 4:
            underline = True
        elif code == 7:
            reverse = True
        elif code == 9:
            strike = True
        elif code == 22:
            bold = False
            dim = False
        elif code == 23:
            italic = False
        elif code == 24:
            underline = False
        elif code == 27:
            reverse = False
        elif code == 29:
            strike = False
        elif 30 <= code <= 37:
            fg = ("ansi16", code - 30)
        elif code == 39:
            fg = None
        elif 40 <= code <= 47:
            bg = ("ansi16", code - 40)
        elif code == 49:
            bg = None
        elif 90 <= code <= 97:
            fg = ("ansi16", code - 90 + 8)
        elif 100 <= code <= 107:
            bg = ("ansi16", code - 100 + 8)
        elif code in (38, 48):
            if index + 1 < len(tokens):
                mode = _parse_int(tokens[index + 1], -1)
                if mode == 5 and index + 2 < len(tokens):
                    color: ColorValue = ("ansi256", _clamp_byte(_parse_int(tokens[index + 2], 0)))
                    if code == 38:
                        fg = color
                    else:
                        bg = color
                    index += 3
                    continue
                if mode == 2 and index + 4 < len(tokens):
                    red = _clamp_byte(_parse_int(tokens[index + 2], 0))
                    green = _clamp_byte(_parse_int(tokens[index + 3], 0))
                    blue = _clamp_byte(_parse_int(tokens[index + 4], 0))
                    rgb: ColorValue = ("rgb", red, green, blue)
                    if code == 38:
                        fg = rgb
                    else:
                        bg = rgb
                    index += 5
                    continue
        index += 1

    return CellStyle(
        fg=fg,
        bg=bg,
        bold=bold,
        dim=dim,
        italic=italic,
        underline=underline,
        reverse=reverse,
        strike=strike,
    )


def _parse_colon_color(parts: list[str]) -> ColorValue:
    """Parse ISO 8613-6 colon-separated extended color subparameters."""

    if not parts:
        return None
    mode = _parse_int(parts[0], -1)
    if mode == 5 and len(parts) >= 2:
        return ("ansi256", _clamp_byte(_parse_int(parts[1], 0)))
    if mode == 2:
        # Both 38:2:R:G:B and 38:2:<colorspace>:R:G:B are emitted in the wild.
        if len(parts) >= 5:
            r, g, b = parts[2], parts[3], parts[4]
        elif len(parts) == 4:
            r, g, b = parts[1], parts[2], parts[3]
        else:
            return None
        return (
            "rgb",
            _clamp_byte(_parse_int(r, 0)),
            _clamp_byte(_parse_int(g, 0)),
            _clamp_byte(_parse_int(b, 0)),
        )
    return None


class TerminalScreen:
    """Streaming TrueColor VT screen model for the ANSI subset emitted by Crossterm."""

    def __init__(self, columns: int, rows: int) -> None:
        self.columns = columns
        self.rows = rows
        self.cursor_column = 0
        self.cursor_row = 0
        self.cells = self._blank_cells()
        self.styles = self._blank_styles()
        self.wide_continuations = self._blank_continuations()
        self.current_style: CellStyle = DEFAULT_STYLE
        self.modes = TerminalModes()
        self.last_alt_screen: TerminalScreen | None = None
        self._primary_buffer: tuple[
            list[list[str]],
            list[list[CellStyle]],
            list[list[bool]],
            int,
            int,
        ] | None = None
        self._text = bytearray()
        self._escape_kind: str | None = None
        self._sequence = bytearray()

    def clone(self) -> "TerminalScreen":
        """Create a detached snapshot of the current rendered grid and styles."""

        snapshot = TerminalScreen(self.columns, self.rows)
        snapshot.cursor_column = self.cursor_column
        snapshot.cursor_row = self.cursor_row
        snapshot.cells = [row[:] for row in self.cells]
        snapshot.styles = [row[:] for row in self.styles]
        snapshot.wide_continuations = [row[:] for row in self.wide_continuations]
        snapshot.current_style = self.current_style
        snapshot.modes = TerminalModes(
            enabled_ever=set(self.modes.enabled_ever),
            disabled_ever=set(self.modes.disabled_ever),
            active_private=set(self.modes.active_private),
            kitty_pushes=self.modes.kitty_pushes,
            kitty_pops=self.modes.kitty_pops,
            kitty_depth=self.modes.kitty_depth,
        )
        return snapshot

    def resize(self, columns: int, rows: int) -> None:
        """Reset the grid to new dimensions while preserving terminal mode state."""

        self.columns = columns
        self.rows = rows
        self.cursor_column = 0
        self.cursor_row = 0
        self.cells = self._blank_cells()
        self.styles = self._blank_styles()
        self.wide_continuations = self._blank_continuations()
        self._primary_buffer = None

    def feed(self, data: bytes) -> None:
        for byte in data:
            if self._escape_kind is not None:
                self._consume_escape(byte)
            elif byte == 0x1B:
                self._flush_text(final=True)
                self._escape_kind = "intro"
            elif byte < 0x20 or byte == 0x7F:
                self._flush_text(final=True)
                self._consume_control(byte)
            else:
                self._text.append(byte)
                self._flush_text()

    def text(self) -> str:
        return "\n".join("".join(row).rstrip() for row in self.cells)

    def find(self, marker: str) -> tuple[int, int] | None:
        for row, cells in enumerate(self.cells):
            column = "".join(cells).find(marker)
            if column >= 0:
                return column, row
        return None

    def style_at(self, column: int, row: int) -> CellStyle:
        """Return the CellStyle at zero-based (column, row)."""

        return self.styles[row][column]

    def find_styled(self, marker: str) -> tuple[int, int, list[CellStyle]] | None:
        """Find visible text and return (column, row, per-cell styles)."""

        if not marker:
            return None
        for row, cells in enumerate(self.cells):
            # Map each rendered character index back to its grid column so
            # combining marks or multi-codepoint cells stay aligned.
            rendered_chars: list[str] = []
            column_map: list[int] = []
            for column, cell in enumerate(cells):
                if self.wide_continuations[row][column]:
                    continue
                for char in cell:
                    rendered_chars.append(char)
                    column_map.append(column)
            line = "".join(rendered_chars)
            offset = line.find(marker)
            if offset >= 0:
                matched_columns = column_map[offset : offset + len(marker)]
                unique_columns: list[int] = []
                for col in matched_columns:
                    if not unique_columns or unique_columns[-1] != col:
                        unique_columns.append(col)
                return (
                    unique_columns[0],
                    row,
                    [self.styles[row][col] for col in unique_columns],
                )
        return None

    def styled_runs(self, row: int) -> list[tuple[int, int, str, CellStyle]]:
        """Coalesce consecutive equal-style cells on a row into (start_col, col_width, text, style)."""

        runs: list[tuple[int, int, str, CellStyle]] = []
        col = 0
        while col < self.columns:
            if self.wide_continuations[row][col]:
                col += 1
                continue
            start_col = col
            style = self.styles[row][col]
            chars: list[str] = []
            while col < self.columns:
                if self.wide_continuations[row][col]:
                    col += 1
                    continue
                if self.styles[row][col] != style:
                    break
                cell = self.cells[row][col]
                chars.append(cell)
                col += 1
                if col < self.columns and self.wide_continuations[row][col]:
                    # Break after wide glyphs so SVG callers keep exact grid
                    # alignment for subsequent columns regardless of font metrics.
                    col += 1
                    break
            runs.append((start_col, col - start_col, "".join(chars), style))
        return runs

    def background_cells(
        self,
        *,
        allowed_bg_predicate: BackgroundPredicate | None = None,
    ) -> list[tuple[int, int, str, CellStyle]]:
        """Return every cell with an explicit non-default background not allowed by predicate."""

        violations: list[tuple[int, int, str, CellStyle]] = []
        for row in range(self.rows):
            for col in range(self.columns):
                style = self.styles[row][col]
                if style.bg is None:
                    continue
                char = self.cells[row][col]
                if allowed_bg_predicate is not None and allowed_bg_predicate(
                    col, row, char, style
                ):
                    continue
                violations.append((col, row, char, style))
        return violations

    def assert_no_canvas_background(
        self,
        *,
        allowed_bg_predicate: BackgroundPredicate | None = None,
        max_background_ratio: float = 0.0,
        label: str = "foreground-only canvas",
    ) -> None:
        """Fail if non-allowed cells paint explicit backgrounds beyond the allowed ratio."""

        violations = self.background_cells(allowed_bg_predicate=allowed_bg_predicate)
        total_cells = max(1, self.columns * self.rows)
        ratio = len(violations) / total_cells
        if violations and (max_background_ratio <= 0.0 or ratio > max_background_ratio):
            sample = ", ".join(
                f"({col},{row})={char!r} bg={style.bg!r}"
                for col, row, char, style in violations[:5]
            )
            raise E2EAssertionError(
                "terminal_style",
                f"{label} violated: {len(violations)}/{total_cells} cells "
                f"({ratio:.1%}) painted explicit background (allowed <= {max_background_ratio:.1%}); "
                f"samples: {sample}",
            )

    def vertical_rule_columns(self, glyphs: str = "│┃") -> list[int]:
        """Return columns that are a rule on most non-header rows."""

        sampled_rows = list(range(2, max(3, self.rows - 1)))
        threshold = max(1, (len(sampled_rows) + 1) // 2)
        return [
            column
            for column in range(self.columns)
            if sum(self.cells[row][column] in glyphs for row in sampled_rows)
            >= threshold
        ]

    def _blank_cells(self) -> list[list[str]]:
        return [[" "] * self.columns for _ in range(self.rows)]

    def _blank_styles(self, fill: CellStyle = DEFAULT_STYLE) -> list[list[CellStyle]]:
        return [[fill] * self.columns for _ in range(self.rows)]

    def _blank_continuations(self) -> list[list[bool]]:
        return [[False] * self.columns for _ in range(self.rows)]

    def _erase_style(self) -> CellStyle:
        if self.current_style.bg is None:
            return DEFAULT_STYLE
        return CellStyle(bg=self.current_style.bg)

    def _flush_text(self, final: bool = False) -> None:
        if not self._text:
            return
        raw = bytes(self._text)
        try:
            decoded = raw.decode("utf-8")
        except UnicodeDecodeError as error:
            if not final and error.reason == "unexpected end of data":
                if error.start == 0:
                    return
                decoded = raw[: error.start].decode("utf-8")
                del self._text[: error.start]
            else:
                decoded = raw.decode("utf-8", errors="replace")
                self._text.clear()
        else:
            self._text.clear()
        for char in decoded:
            self._write(char)

    def _consume_control(self, byte: int) -> None:
        if byte == 0x08:
            self.cursor_column = max(0, self.cursor_column - 1)
        elif byte == 0x09:
            self.cursor_column = min(self.columns - 1, (self.cursor_column // 8 + 1) * 8)
        elif byte in (0x0A, 0x0B, 0x0C):
            self._line_feed()
        elif byte == 0x0D:
            self.cursor_column = 0

    def _consume_escape(self, byte: int) -> None:
        # Mirrors the `vte` state machine behind the Rust `vt100` emulator so both harnesses
        # agree on where a sequence ends. Shared rules: ESC restarts an escape, CAN/SUB abort
        # to ground, C0 controls are executed rather than collected, and DEL is ignored.
        if self._escape_kind == "intro":
            if byte == 0x1B:
                return
            if byte in (0x18, 0x1A):
                self._escape_kind = None
            elif byte <= 0x1F:
                self._consume_control(byte)
            elif byte <= 0x2F:
                # `ESC ( B`, `ESC SP F`, `ESC # 8`: wait for the final byte.
                self._escape_kind = "escape_intermediate"
            elif byte == 0x7F or byte >= 0x80:
                pass
            else:
                self._escape_kind = self._escape_intro_target(byte)
                self._sequence.clear()
            return
        if self._escape_kind == "escape_intermediate":
            if byte == 0x1B:
                self._escape_kind = "intro"
            elif byte in (0x18, 0x1A):
                self._escape_kind = None
            elif byte <= 0x1F:
                self._consume_control(byte)
            elif 0x30 <= byte <= 0x7E:
                self._escape_kind = None
            return
        if self._escape_kind == "csi":
            if byte == 0x1B:
                self._escape_kind = "intro"
                return
            if byte in (0x18, 0x1A):
                self._escape_kind = None
                return
            if byte <= 0x1F:
                self._consume_control(byte)
                return
            if byte == 0x7F or byte >= 0x80:
                return
            self._sequence.append(byte)
            if 0x40 <= byte <= 0x7E:
                self._execute_csi(bytes(self._sequence))
                self._escape_kind = None
            return
        # OSC, DCS, SOS, PM, and APC strings swallow everything until BEL (OSC only), CAN,
        # or SUB. ESC always ends the string: the `\` of a following ST then dispatches
        # harmlessly from the escape state.
        if byte == 0x1B:
            self._escape_kind = "intro"
        elif byte in (0x18, 0x1A) or (byte == 0x07 and self._escape_kind == "osc"):
            self._escape_kind = None

    @staticmethod
    def _escape_intro_target(byte: int) -> str | None:
        """Return the state entered by `byte` after ESC, or None for a standalone escape."""

        if byte == ord("["):
            return "csi"
        if byte == ord("]"):
            return "osc"
        if byte in (ord("P"), ord("X"), ord("^"), ord("_")):
            return "string"
        # `ESC 7`, `ESC =`, `ESC M`, `ESC \` (stray ST), ... complete on their final byte.
        return None

    def _execute_csi(self, sequence: bytes) -> None:
        final = chr(sequence[-1])
        raw_params = sequence[:-1].decode("ascii", errors="ignore")
        prefix = ""
        if raw_params and raw_params[0] in ">?<!=":
            prefix = raw_params[0]
            body = raw_params[1:]
        else:
            body = raw_params

        if final == "m" and not prefix:
            self.current_style = _apply_sgr(self.current_style, body)
            return
        if final in ("H", "f") and not prefix:
            values = self._parameters(body, default=1)
            self.cursor_row = min(self.rows - 1, max(0, values[0] - 1))
            column = values[1] if len(values) > 1 else 1
            self.cursor_column = min(self.columns - 1, max(0, column - 1))
        elif final == "A" and not prefix:
            self.cursor_row = max(0, self.cursor_row - max(1, self._parameters(body, 1)[0]))
        elif final == "B" and not prefix:
            self.cursor_row = min(
                self.rows - 1, self.cursor_row + max(1, self._parameters(body, 1)[0])
            )
        elif final == "C" and not prefix:
            self.cursor_column = min(
                self.columns - 1, self.cursor_column + max(1, self._parameters(body, 1)[0])
            )
        elif final == "D" and not prefix:
            self.cursor_column = max(
                0, self.cursor_column - max(1, self._parameters(body, 1)[0])
            )
        elif final == "G" and not prefix:
            self.cursor_column = min(
                self.columns - 1, max(0, self._parameters(body, 1)[0] - 1)
            )
        elif final == "d" and not prefix:
            self.cursor_row = min(
                self.rows - 1, max(0, self._parameters(body, 1)[0] - 1)
            )
        elif final == "J" and not prefix:
            self._erase_display(self._parameters(body, default=0)[0])
        elif final == "K" and not prefix:
            self._erase_line(self._parameters(body, default=0)[0])
        elif final == "X" and not prefix:
            count = max(1, self._parameters(body, default=1)[0])
            self._erase_chars(count)
        elif final in ("h", "l") and prefix == "?":
            if not self._is_csi_parameter_body(body):
                return
            enabled = final == "h"
            for mode in self._private_modes(body):
                self.modes.set_private(mode, enabled)
                if mode == 1049:
                    if enabled:
                        self._enter_alt_screen()
                    else:
                        self._leave_alt_screen()
        elif final == "u" and prefix == ">":
            if self._is_csi_parameter_body(body):
                self.modes.push_kitty()
        elif final == "u" and prefix == "<":
            if self._is_csi_parameter_body(body):
                count = self._parameters(body, default=1)[0]
                self.modes.pop_kitty(count)

    @staticmethod
    def _is_csi_parameter_body(body: str) -> bool:
        """Return whether `body` contains only CSI parameter bytes (`0-9`, `;`, `:`)."""

        return all("0" <= char <= "9" or char in ";:" for char in body)

    @staticmethod
    def _parameters(parameters: str, default: int) -> list[int]:
        values: list[int] = []
        for value in parameters.split(";"):
            try:
                values.append(int(value) if value else default)
            except ValueError:
                values.append(default)
        return values or [default]

    @staticmethod
    def _private_modes(parameters: str) -> list[int]:
        """Return DEC private mode numbers for `CSI ? ... h` / `l`.

        vt100 only matches a parameter that is exactly `[mode]`, so a sub-parameter group such
        as `1049:1`, or a token with a sign such as `+1049`, never toggles the mode ledger.
        """

        modes: list[int] = []
        for token in parameters.split(";"):
            if ":" in token or not token.isdigit():
                continue
            try:
                modes.append(int(token))
            except ValueError:
                continue
        return modes

    def _enter_alt_screen(self) -> None:
        if self._primary_buffer is None:
            self._primary_buffer = (
                [row[:] for row in self.cells],
                [row[:] for row in self.styles],
                [row[:] for row in self.wide_continuations],
                self.cursor_column,
                self.cursor_row,
            )
        self._reset()

    def _leave_alt_screen(self) -> None:
        self.last_alt_screen = self.clone()
        if self._primary_buffer is not None:
            cells, styles, continuations, cursor_col, cursor_row = self._primary_buffer
            self._primary_buffer = None
            if len(cells) == self.rows and self.rows > 0 and len(cells[0]) == self.columns:
                self.cells = cells
                self.styles = styles
                self.wide_continuations = continuations
                self.cursor_column = min(self.columns - 1, max(0, cursor_col))
                self.cursor_row = min(self.rows - 1, max(0, cursor_row))

    def _reset(self) -> None:
        self.cells = self._blank_cells()
        self.styles = self._blank_styles()
        self.wide_continuations = self._blank_continuations()
        self.cursor_column = 0
        self.cursor_row = 0

    def _clear_cell(self, row: int, col: int, style: CellStyle) -> None:
        if col < 0 or col >= self.columns:
            return
        if self.wide_continuations[row][col] and col > 0:
            self.cells[row][col - 1] = " "
            self.styles[row][col - 1] = style
            self.wide_continuations[row][col - 1] = False
        if col + 1 < self.columns and self.wide_continuations[row][col + 1]:
            self.cells[row][col + 1] = " "
            self.styles[row][col + 1] = style
            self.wide_continuations[row][col + 1] = False
        self.cells[row][col] = " "
        self.styles[row][col] = style
        self.wide_continuations[row][col] = False

    def _write(self, char: str) -> None:
        width = self._character_width(char)
        if width == 0:
            # Attach combining marks onto the preceding non-blank cell.
            prev_col = self.cursor_column - 1
            while prev_col >= 0 and self.wide_continuations[self.cursor_row][prev_col]:
                prev_col -= 1
            if 0 <= prev_col < self.columns and self.cells[self.cursor_row][prev_col] != " ":
                self.cells[self.cursor_row][prev_col] += char
            return
        if self.cursor_column >= self.columns:
            self.cursor_column = 0
            self._line_feed()
        if width == 2 and self.cursor_column == self.columns - 1:
            self._clear_cell(self.cursor_row, self.cursor_column, self._erase_style())
            self.cursor_column = 0
            self._line_feed()

        row = self.cursor_row
        col = self.cursor_column
        self._clear_cell(row, col, self._erase_style())
        if width == 2 and col + 1 < self.columns:
            self._clear_cell(row, col + 1, self._erase_style())

        self.cells[row][col] = char
        self.styles[row][col] = self.current_style
        self.wide_continuations[row][col] = False
        for offset in range(1, width):
            if col + offset < self.columns:
                self.cells[row][col + offset] = " "
                self.styles[row][col + offset] = self.current_style
                self.wide_continuations[row][col + offset] = True
        self.cursor_column += width

    @staticmethod
    def _character_width(char: str) -> int:
        if unicodedata.combining(char):
            return 0
        return 2 if unicodedata.east_asian_width(char) in ("F", "W") else 1

    def _line_feed(self) -> None:
        if self.cursor_row < self.rows - 1:
            self.cursor_row += 1
        else:
            fill = self._erase_style()
            del self.cells[0]
            del self.styles[0]
            del self.wide_continuations[0]
            self.cells.append([" "] * self.columns)
            self.styles.append([fill] * self.columns)
            self.wide_continuations.append([False] * self.columns)

    def _erase_display(self, mode: int) -> None:
        fill = self._erase_style()
        if mode in (2, 3):
            self.cells = self._blank_cells()
            self.styles = self._blank_styles(fill)
            self.wide_continuations = self._blank_continuations()
        elif mode == 1:
            for row in range(self.cursor_row + 1):
                end = self.cursor_column + 1 if row == self.cursor_row else self.columns
                self.cells[row][:end] = [" "] * end
                self.styles[row][:end] = [fill] * end
                self.wide_continuations[row][:end] = [False] * end
        else:
            for row in range(self.cursor_row, self.rows):
                start = self.cursor_column if row == self.cursor_row else 0
                count = self.columns - start
                self.cells[row][start:] = [" "] * count
                self.styles[row][start:] = [fill] * count
                self.wide_continuations[row][start:] = [False] * count

    def _erase_line(self, mode: int) -> None:
        fill = self._erase_style()
        row = self.cursor_row
        if mode == 1:
            end = self.cursor_column + 1
            self.cells[row][:end] = [" "] * end
            self.styles[row][:end] = [fill] * end
            self.wide_continuations[row][:end] = [False] * end
        elif mode == 2:
            self.cells[row] = [" "] * self.columns
            self.styles[row] = [fill] * self.columns
            self.wide_continuations[row] = [False] * self.columns
        else:
            count = self.columns - self.cursor_column
            self.cells[row][self.cursor_column :] = [" "] * count
            self.styles[row][self.cursor_column :] = [fill] * count
            self.wide_continuations[row][self.cursor_column :] = [False] * count

    def _erase_chars(self, count: int) -> None:
        fill = self._erase_style()
        end = min(self.columns, self.cursor_column + count)
        for col in range(self.cursor_column, end):
            self._clear_cell(self.cursor_row, col, fill)


class E2EAssertionError(AssertionError):
    """An assertion with a stable failure kind for machine-readable evidence."""

    def __init__(self, kind: str, message: str) -> None:
        super().__init__(message)
        self.kind = kind


def _process_group_alive(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def _signal_process_group(pid: int, sig: int) -> bool:
    """Signal the child's own process group if it leads a dedicated group."""

    try:
        pgid = os.getpgid(pid)
    except ProcessLookupError:
        return False
    except OSError:
        return False
    if pgid != pid:
        return False
    try:
        os.killpg(pgid, sig)
        return True
    except (ProcessLookupError, PermissionError):
        return False


def _leads_dedicated_group(pid: int) -> bool:
    """Return whether `pid` leads its own process group.

    `os.getpgid` fails once the leader has been reaped. A group that still carries the leader's
    pid then proves the group was dedicated to it, so its surviving members stay reapable.
    """

    try:
        return os.getpgid(pid) == pid
    except ProcessLookupError:
        return _process_group_alive(pid)
    except OSError:
        return False


@dataclass
class PtySession:
    process: subprocess.Popen[bytes]
    master_fd: int
    screen: TerminalScreen
    output: bytearray = field(default_factory=bytearray)
    assertions: list[str] = field(default_factory=list)
    master_closed: bool = False
    forced_termination: bool = False
    process_group_reaped: bool = True
    # Whether the child leads its own process group (`start_new_session=True`). Unknown (`None`)
    # until `launch()` or the first `close()` settles it; a dedicated group is the only one
    # `close()` may reap as a whole.
    dedicated_group: bool | None = None
    record_cast: bool = False
    started_monotonic: float = field(default_factory=time.monotonic)
    cast_events: list[tuple[float, str, str]] = field(default_factory=list)
    final_screen: TerminalScreen | None = None
    _cast_decoder: codecs.IncrementalDecoder = field(
        default_factory=lambda: codecs.getincrementaldecoder("utf-8")("replace"),
        repr=False,
    )

    @classmethod
    def launch(
        cls,
        binary: Path,
        repository: Path,
        environment: dict[str, str],
        *,
        columns: int = 120,
        rows: int = 30,
        record_cast: bool = False,
    ) -> "PtySession":
        master_fd, slave_fd = pty.openpty()
        fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
        try:
            process = subprocess.Popen(
                [str(binary), str(repository)],
                cwd=repository,
                stdin=slave_fd,
                stdout=slave_fd,
                stderr=slave_fd,
                env=environment,
                close_fds=True,
                start_new_session=True,
            )
        finally:
            os.close(slave_fd)
        return cls(
            process,
            master_fd,
            TerminalScreen(columns, rows),
            record_cast=record_cast,
            dedicated_group=True,
        )

    def drain(self) -> None:
        while True:
            if self.master_closed:
                return
            ready, _, _ = select.select([self.master_fd], [], [], 0)
            if not ready:
                return
            try:
                chunk = os.read(self.master_fd, 65_536)
            except OSError:
                return
            if not chunk:
                return
            self.output.extend(chunk)
            self.screen.feed(chunk)
            if self.record_cast:
                decoded = self._cast_decoder.decode(chunk)
                if decoded:
                    elapsed = round(max(0.0, time.monotonic() - self.started_monotonic), 6)
                    self.cast_events.append((elapsed, "o", decoded))

    def resize(self, columns: int, rows: int) -> None:
        if columns <= 0 or rows <= 0:
            raise ValueError("terminal dimensions must be positive")
        fcntl.ioctl(
            self.master_fd,
            termios.TIOCSWINSZ,
            struct.pack("HHHH", rows, columns, 0, 0),
        )
        self.screen.resize(columns, rows)
        if self.record_cast:
            elapsed = round(max(0.0, time.monotonic() - self.started_monotonic), 6)
            self.cast_events.append((elapsed, "r", f"{columns}x{rows}"))
        os.killpg(self.process.pid, signal.SIGWINCH)

    def export_screen(self) -> TerminalScreen:
        """Return the best representative TUI screen frame for evidence or visual export."""

        if self.final_screen is not None:
            return self.final_screen
        if self.screen.last_alt_screen is not None and not self.screen.text().strip():
            return self.screen.last_alt_screen
        return self.screen

    def wait_raw(
        self,
        markers: tuple[bytes, ...],
        label: str,
        *,
        start: int = 0,
        timeout: float = DEFAULT_WAIT_SECONDS,
    ) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.drain()
            window = self.output[start:]
            if all(marker in window for marker in markers):
                self.assertions.append(label)
                return
            if self.process.poll() is not None:
                break
            time.sleep(0.02)
        missing = [
            marker.decode(errors="replace")
            for marker in markers
            if marker not in self.output[start:]
        ]
        raise E2EAssertionError(
            "raw_convergence",
            f"{label} is missing: {', '.join(missing)}; terminal tail={self.raw_tail()!r}",
        )

    def wait_screen(
        self,
        markers: tuple[str, ...],
        label: str,
        *,
        absent: tuple[str, ...] = (),
        timeout: float = DEFAULT_WAIT_SECONDS,
    ) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.drain()
            rendered = self.screen.text()
            missing = [marker for marker in markers if marker not in rendered]
            visible = [marker for marker in absent if marker in rendered]
            if not missing and not visible:
                self.assertions.append(label)
                return
            if self.process.poll() is not None:
                break
            time.sleep(0.02)
        rendered = self.screen.text()
        missing = [marker for marker in markers if marker not in rendered]
        visible = [marker for marker in absent if marker in rendered]
        details = []
        if missing:
            details.append(f"missing: {', '.join(missing)}")
        if visible:
            details.append(f"unexpectedly visible: {', '.join(visible)}")
        raise E2EAssertionError(
            "screen_convergence",
            f"{label} did not reach expected state ({'; '.join(details)})."
            f"\ncurrent terminal screen:\n{rendered}\nterminal tail={self.raw_tail()!r}",
        )

    def wait_until(
        self,
        predicate,
        label: str,
        *,
        timeout: float = DEFAULT_WAIT_SECONDS,
    ) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.drain()
            if predicate(self.screen):
                self.assertions.append(label)
                return
            if self.process.poll() is not None:
                break
            time.sleep(0.02)
        raise E2EAssertionError(
            "screen_convergence",
            f"{label} did not reach expected semantic state.\n{self.screen.text()}",
        )

    def key(self, sequence: bytes) -> None:
        os.write(self.master_fd, sequence)

    def click(self, column: int, row: int) -> None:
        position = f"{column + 1};{row + 1}".encode()
        os.write(self.master_fd, b"\x1b[<0;" + position + b"M")
        os.write(self.master_fd, b"\x1b[<0;" + position + b"m")

    def alt_move(self, column: int, row: int) -> None:
        """Send an SGR no-button mouse move with the Alt modifier."""

        position = f"{column + 1};{row + 1}".encode()
        os.write(self.master_fd, b"\x1b[<43;" + position + b"M")

    def alt_click(self, column: int, row: int) -> None:
        """Send a left click with the SGR Alt-modifier bit set."""

        position = f"{column + 1};{row + 1}".encode()
        os.write(self.master_fd, b"\x1b[<8;" + position + b"M")
        os.write(self.master_fd, b"\x1b[<8;" + position + b"m")

    def double_click(self, column: int, row: int) -> None:
        position = f"{column + 1};{row + 1}".encode()
        down = b"\x1b[<0;" + position + b"M"
        up = b"\x1b[<0;" + position + b"m"
        os.write(self.master_fd, down + up + down + up)

    def click_marker(self, marker: str, *, offset: int = 0) -> None:
        position = self.screen.find(marker)
        if position is None:
            raise E2EAssertionError("input_target", f"cannot click missing marker: {marker}")
        column, row = position
        self.click(column + offset, row)

    def drag(self, start_column: int, start_row: int, end_column: int, end_row: int) -> None:
        start = f"{start_column + 1};{start_row + 1}".encode()
        end = f"{end_column + 1};{end_row + 1}".encode()
        os.write(self.master_fd, b"\x1b[<0;" + start + b"M")
        os.write(self.master_fd, b"\x1b[<32;" + end + b"M")
        os.write(self.master_fd, b"\x1b[<0;" + end + b"m")

    def scroll_down(self, column: int, row: int) -> None:
        position = f"{column + 1};{row + 1}".encode()
        os.write(self.master_fd, b"\x1b[<65;" + position + b"M")

    def scroll_up(self, column: int, row: int) -> None:
        position = f"{column + 1};{row + 1}".encode()
        os.write(self.master_fd, b"\x1b[<64;" + position + b"M")

    def assert_terminal_modes_restored(self) -> None:
        """Verify paired teardown of DEC private modes and Kitty keyboard stack."""

        modes = self.screen.modes
        if 1000 not in modes.disabled_ever:
            raise E2EAssertionError("terminal_cleanup", "mouse capture was not disabled on exit")
        leaked = modes.leaked_private_modes()
        if leaked:
            formatted = ", ".join(f"?{mode}" for mode in leaked)
            raise E2EAssertionError(
                "terminal_cleanup",
                f"terminal private modes remained active after exit: {formatted}",
            )
        if modes.kitty_depth != 0:
            raise E2EAssertionError(
                "terminal_cleanup",
                f"Kitty keyboard enhancement stack was not popped on exit "
                f"(pushes={modes.kitty_pushes}, pops={modes.kitty_pops})",
            )

    def quit_cleanly(self, timeout: float = DEFAULT_WAIT_SECONDS) -> None:
        self.drain()
        # Capture the last live TUI frame before sending quit keys so visual
        # exports and post-exit checks inspect the exact final rendered screen.
        self.final_screen = self.screen.clone()
        self.final_screen.assert_no_canvas_background(
            allowed_bg_predicate=lambda _col, _row, char, _style: char == "▀",
            max_background_ratio=0.15,
            label="foreground-only canvas invariant",
        )
        self.key(b"qq")
        deadline = time.monotonic() + timeout
        while self.process.poll() is None and time.monotonic() < deadline:
            self.drain()
            time.sleep(0.02)
        if self.process.poll() is None:
            raise E2EAssertionError(
                "child_exit_timeout", "TUI did not exit after receiving q twice"
            )
        self.drain()
        if self.process.returncode != 0:
            raise E2EAssertionError(
                "child_exit", f"TUI exited with status {self.process.returncode}"
            )
        self.assert_terminal_modes_restored()
        if OLD_CANVAS_ESCAPE in self.output:
            raise E2EAssertionError(
                "terminal_protocol", "removed hard-coded canvas background was emitted"
            )
        self.assertions.extend(
            [
                "clean child exit",
                "terminal modes restored",
                "foreground-only canvas invariant",
                "legacy canvas escape absent",
            ]
        )

    def close(self) -> None:
        try:
            pid = self.process.pid
            # Settle group ownership before anything reaps the leader: `os.getpgid` fails once the
            # leader is gone, and a clean exit must not shield descendants left in its group.
            if self.dedicated_group is None:
                self.dedicated_group = _leads_dedicated_group(pid)
            dedicated_group = self.dedicated_group

            if self.process.poll() is None:
                self.forced_termination = True
                if not _signal_process_group(pid, signal.SIGTERM):
                    self.process.terminate()
                deadline = time.monotonic() + 2.0
                while self.process.poll() is None and time.monotonic() < deadline:
                    self.drain()
                    time.sleep(0.02)
                if self.process.poll() is None:
                    if not _signal_process_group(pid, signal.SIGKILL):
                        self.process.kill()
                    self.process.wait()

            # Reap any lingering descendants that survived inside the child's dedicated group,
            # whether the leader was forced to exit or exited cleanly and was already reaped.
            if dedicated_group and _process_group_alive(pid):
                self.forced_termination = True
                killed = True
                try:
                    os.killpg(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                except PermissionError:
                    # Do not abort the suite on EPERM; leave `process_group_reaped = False` in the
                    # receipt so only this case fails cleanup cleanly.
                    killed = False
                if killed:
                    deadline = time.monotonic() + 1.0
                    while _process_group_alive(pid) and time.monotonic() < deadline:
                        self.drain()
                        time.sleep(0.02)
            # Truthful receipt: a dedicated group that outlives or rejects SIGKILL is reported.
            self.process_group_reaped = (not dedicated_group) or (not _process_group_alive(pid))
        finally:
            self.drain()
            if self.record_cast:
                tail = self._cast_decoder.decode(b"", final=True)
                if tail:
                    elapsed = round(max(0.0, time.monotonic() - self.started_monotonic), 6)
                    self.cast_events.append((elapsed, "o", tail))
            if not self.master_closed:
                os.close(self.master_fd)
                self.master_closed = True

    def raw_tail(self) -> bytes:
        return bytes(self.output[-MAX_EVIDENCE_BYTES:])

    def evidence(self) -> dict[str, object]:
        return {
            "pid": self.process.pid,
            "returncode": self.process.poll(),
            "terminal_bytes": len(self.output),
            "assertions": list(self.assertions),
            "terminal_modes": self.screen.modes.summary(),
            "screen": self.export_screen().text()[-MAX_EVIDENCE_BYTES:],
            "terminal_tail_hex": self.raw_tail().hex(),
        }

    def cleanup_receipt(self) -> dict[str, object]:
        return {
            "pid": self.process.pid,
            "process_exited": self.process.poll() is not None,
            "returncode": self.process.poll(),
            "forced_termination": self.forced_termination,
            "process_group_reaped": self.process_group_reaped,
            "pty_closed": self.master_closed,
        }
