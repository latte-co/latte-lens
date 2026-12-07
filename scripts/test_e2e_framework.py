"""Self-tests for the E2E harness; never launches the Latte Lens binary."""

from __future__ import annotations

import json
import os
import pty
import signal
import subprocess
import sys
import tempfile
import time
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import cast
from unittest import mock


SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

from e2e import runner as runner_module  # noqa: E402
from e2e import visual as visual_module  # noqa: E402
from e2e.fixtures import (  # noqa: E402
    ExternalIsolationOracle,
    ReadOnlyOracle,
    Sandbox,
    init_repository,
)
from e2e.runner import SCHEMA_VERSION, hard_deadline, run_case  # noqa: E402
from e2e.scenarios import ScenarioCase, ScenarioContext  # noqa: E402
from e2e.terminal import (  # noqa: E402
    DEFAULT_STYLE,
    E2EAssertionError,
    MAX_EVIDENCE_BYTES,
    TRACKED_PRIVATE_MODES,
    CellStyle,
    PtySession,
    TerminalScreen,
)
from e2e.visual import (  # noqa: E402
    THEME_PRESETS,
    find_chrome_binary,
    format_asciicast_v2,
    render_screen_html,
    render_screen_png,
    render_screen_svg,
)

# A stand-in product: enters the alternate screen with mouse capture, waits for the two quit
# keys `quit_cleanly()` sends, and restores every mode before exiting 0.
READY_HELPER = (
    "#!/usr/bin/env python3\n"
    "import os, sys, tty\n"
    "tty.setraw(sys.stdin.fileno())\n"
    "sys.stdout.write('\\x1b[?1049h\\x1b[?1000hREADY')\n"
    "sys.stdout.flush()\n"
    "os.read(sys.stdin.fileno(), 2)\n"
    "sys.stdout.write('\\x1b[?1000l\\x1b[?1049l')\n"
    "sys.stdout.flush()\n"
)

# Mirrors crossterm 0.29 `EnableMouseCapture`, alternate screen, and bracketed paste.
CROSSTERM_CAPTURE = (
    b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1015h\x1b[?1006h\x1b[?2004h"
)


def _write_text(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")
    return path


def _write_executable(path: Path, body: str) -> Path:
    path = _write_text(path, body)
    path.chmod(0o755)
    return path


def _kill_quietly(pid: int) -> None:
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def _ready_case(case_id: str) -> ScenarioCase:
    """A passing case that only waits for the helper's readiness marker."""

    return ScenarioCase(
        id=case_id,
        group="self-test",
        fixture=lambda _repo, _env: None,
        journey=lambda ctx: ctx.session.wait_screen(("READY",), "helper ready"),
    )


class TerminalScreenTests(unittest.TestCase):
    def test_streaming_utf8_cursor_erase_and_rules(self) -> None:
        screen = TerminalScreen(columns=12, rows=5)
        encoded = "A界".encode()
        screen.feed(encoded[:2])
        screen.feed(encoded[2:])
        screen.feed(b"\x1b[2;2Hrow\x1b[K")
        screen.feed(b"\x1b[1;6H\xe2\x94\x82")
        screen.feed(b"\x1b[2;6H\xe2\x94\x82")
        screen.feed(b"\x1b[3;6H\xe2\x94\x82")

        self.assertIn("A界", screen.text())
        self.assertEqual(screen.find("row"), (1, 1))
        self.assertIn(5, screen.vertical_rule_columns())

    def test_alternate_screen_resets_prior_cells_and_restores_on_leave(self) -> None:
        screen = TerminalScreen(columns=10, rows=3)
        screen.feed(b"stale\x1b[?1049hclean")
        self.assertNotIn("stale", screen.text())
        self.assertIn("clean", screen.text())
        self.assertIn(1049, screen.modes.active_private)

        screen.feed(b"\x1b[?1049l")
        self.assertNotIn(1049, screen.modes.active_private)
        self.assertIn("stale", screen.text())
        self.assertIsNotNone(screen.last_alt_screen)
        assert screen.last_alt_screen is not None
        self.assertIn("clean", screen.last_alt_screen.text())

    def test_sgr_truecolor_256_ansi16_colon_and_modifiers(self) -> None:
        screen = TerminalScreen(columns=40, rows=4)
        screen.feed(
            b"\x1b[1;3;4;38;2;200;168;130mOat\x1b[0m "
            b"\x1b[2;7;9;38;5;110;48;5;236mTag\x1b[22;27;29;39;49m "
            b"\x1b[38:2::17:34:51;48:2:1:2:3mIso\x1b[0m "
            b"\x1b[31;102mA16\x1b[0m"
        )
        oat = screen.find_styled("Oat")
        self.assertIsNotNone(oat)
        assert oat is not None
        self.assertEqual(
            oat[2][0],
            CellStyle(fg=("rgb", 200, 168, 130), bold=True, italic=True, underline=True),
        )

        tag = screen.find_styled("Tag")
        self.assertIsNotNone(tag)
        assert tag is not None
        self.assertEqual(
            tag[2][0],
            CellStyle(
                fg=("ansi256", 110),
                bg=("ansi256", 236),
                dim=True,
                reverse=True,
                strike=True,
            ),
        )

        iso = screen.find_styled("Iso")
        self.assertIsNotNone(iso)
        assert iso is not None
        self.assertEqual(
            iso[2][0],
            CellStyle(fg=("rgb", 17, 34, 51), bg=("rgb", 1, 2, 3)),
        )

        a16 = screen.find_styled("A16")
        self.assertIsNotNone(a16)
        assert a16 is not None
        self.assertEqual(
            a16[2][0],
            CellStyle(fg=("ansi16", 1), bg=("ansi16", 10)),
        )

    def test_osc_st_and_dcs_sequences_do_not_corrupt_screen(self) -> None:
        screen = TerminalScreen(columns=20, rows=2)
        screen.feed(b"\x1b]0;window title\x1b\\OK\x1bP+q544e\x1b\\!")
        self.assertEqual(screen.text().splitlines()[0], "OK!")

    def test_foreground_only_canvas_assertion_and_image_pixel_exception(self) -> None:
        screen = TerminalScreen(columns=12, rows=3)
        screen.feed(b"\x1b[38;2;212;212;212mClean text\x1b[0m")
        screen.assert_no_canvas_background()

        screen.feed(b"\x1b[2;1H\x1b[38;2;255;0;0;48;2;0;0;255m\xe2\x96\x80\x1b[0m")
        with self.assertRaises(E2EAssertionError) as strict_error:
            screen.assert_no_canvas_background()
        self.assertEqual(strict_error.exception.kind, "terminal_style")

        # Allowing half-block image pixels succeeds while still catching canvas fills.
        screen.assert_no_canvas_background(
            allowed_bg_predicate=lambda _c, _r, ch, _s: ch == "▀"
        )

        screen.feed(b"\x1b[48;2;12;10;9m\x1b[2J")
        with self.assertRaises(E2EAssertionError) as canvas_error:
            screen.assert_no_canvas_background(
                allowed_bg_predicate=lambda _c, _r, ch, _s: ch == "▀",
                max_background_ratio=0.15,
            )
        self.assertEqual(canvas_error.exception.kind, "terminal_style")

    def test_terminal_modes_ledger_persists_across_resize_and_detects_leaks(self) -> None:
        screen = TerminalScreen(columns=80, rows=24)
        screen.feed(b"\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[>1u")
        screen.resize(100, 30)
        self.assertFalse(screen.modes.is_restored())
        self.assertEqual(screen.modes.leaked_private_modes(), [1000, 1006, 1049, 2004])
        self.assertEqual(screen.modes.kitty_depth, 1)

        screen.feed(b"\x1b[<u\x1b[?1006l\x1b[?1000l\x1b[?2004l\x1b[?1049l")
        self.assertTrue(screen.modes.is_restored())
        self.assertEqual(screen.modes.summary()["kitty_keyboard_depth"], 0)

    # The scanner below mirrors `vte 0.15`, the parser behind the Rust `vt100` emulator, so both
    # harnesses derive the same mode ledger from the same byte stream.
    def test_mode_scanner_double_escape_still_dispatches_following_csi(self) -> None:
        screen = TerminalScreen(columns=20, rows=1)
        screen.feed(b"\x1b\x1b[?1049hA")
        self.assertIn(1049, screen.modes.active_private)
        self.assertEqual(screen.text(), "A")

    def test_mode_scanner_escape_inside_csi_aborts_and_restarts_sequence(self) -> None:
        screen = TerminalScreen(columns=20, rows=1)
        screen.feed(b"\x1b[?1\x1b[?1000hZ")
        self.assertNotIn(1049, screen.modes.active_private)
        self.assertIn(1000, screen.modes.active_private)
        self.assertEqual(screen.text(), "Z")

    def test_mode_scanner_can_and_sub_abort_csi(self) -> None:
        for abort in (b"\x18", b"\x1a"):
            with self.subTest(abort=abort):
                screen = TerminalScreen(columns=20, rows=2)
                screen.feed(b"\x1b[?1049" + abort + b"\x1b[?1000h")
                self.assertNotIn(1049, screen.modes.active_private)
                self.assertIn(1000, screen.modes.active_private)

    def test_mode_scanner_unterminated_osc_is_ended_by_escape(self) -> None:
        screen = TerminalScreen(columns=20, rows=2)
        screen.feed(b"\x1b[?1049h")
        screen.feed(b"\x1b]0;window title")
        screen.feed(b"\x1b[?1049l")
        self.assertNotIn(1049, screen.modes.active_private)
        self.assertIn(1049, screen.modes.disabled_ever)

    def test_mode_scanner_c0_control_inside_csi_is_executed_not_buffered(self) -> None:
        screen = TerminalScreen(columns=20, rows=4)
        screen.feed(b"\x1b[?1\n000hX")
        self.assertIn(1000, screen.modes.active_private)
        # The embedded line feed moved the cursor, exactly as vt100 executes it.
        self.assertEqual(screen.find("X"), (0, 1))

        # DEL directly before the final byte is not part of the parameter string either.
        screen.feed(b"\x1b[?1049h\x1b[?1049\x7fl")
        self.assertNotIn(1049, screen.modes.active_private)

    def test_mode_scanner_dcs_string_is_ended_by_bare_escape(self) -> None:
        screen = TerminalScreen(columns=20, rows=1)
        # A DCS payload that is never closed with ST must not swallow the next escape sequence.
        screen.feed(b"\x1bP+q544e\x1b[?1000h")
        self.assertIn(1000, screen.modes.active_private)
        self.assertEqual(screen.text(), "")

    def test_mode_scanner_escape_intermediates_wait_for_final_byte(self) -> None:
        screen = TerminalScreen(columns=20, rows=2)
        # `ESC SP F` / `ESC SP G` (7/8-bit C1 controls) and `ESC # 8` (DECALN) carry one
        # intermediate byte; `ESC ( B` designates a character set. A C0 control inside the
        # sequence is executed (the line feed moves the cursor) instead of ending it.
        screen.feed(b"\x1b Fok\x1b(B\x1b G\x1b#8\x1b(\nBfine")
        self.assertEqual(screen.text().splitlines(), ["ok", "  fine"])

    def test_mode_scanner_sub_parameters_do_not_toggle_private_modes(self) -> None:
        screen = TerminalScreen(columns=20, rows=2)
        screen.feed(b"\x1b[?1049:1h\x1b[?1000h")
        self.assertNotIn(1049, screen.modes.active_private)
        self.assertIn(1000, screen.modes.active_private)
        # A leading group without sub-parameters still matches on its own.
        screen.feed(b"\x1b[?1006;1:2h")
        self.assertIn(1006, screen.modes.active_private)

    def test_mode_scanner_only_bare_digits_form_a_private_mode(self) -> None:
        # `int()` also accepts a sign, inner spaces, and underscores. `vte` treats those bytes as
        # an intermediate or a final byte, so neither may toggle the ledger.
        for token in (b"+1049", b"-1049", b"1 049", b"1_049", b"", b"1049;1$", b"1049;1?2"):
            with self.subTest(token=token):
                screen = TerminalScreen(columns=20, rows=2)
                screen.feed(b"\x1b[?" + token + b"h")
                self.assertNotIn(1049, screen.modes.active_private)

        # Intermediate bytes must also suppress Kitty keyboard stack pushes and pops.
        screen = TerminalScreen(columns=20, rows=2)
        screen.feed(b"\x1b[>1$u")
        self.assertEqual(screen.modes.summary()["kitty_keyboard_pushes"], 0)
        screen.feed(b"\x1b[>1u\x1b[<1$u")
        self.assertEqual(screen.modes.kitty_depth, 1)

    def test_mode_scanner_state_survives_chunk_boundaries(self) -> None:
        screen = TerminalScreen(columns=20, rows=2)
        screen.feed(b"\x1b[?1049\x18")
        screen.feed(b"\x1b[?1000h")
        screen.feed(b"\x1b]0;title\x1b")
        screen.feed(b"[?1000l")
        self.assertNotIn(1049, screen.modes.active_private)
        self.assertNotIn(1000, screen.modes.active_private)
        self.assertIn(1000, screen.modes.disabled_ever)

    def test_private_mode_1015_is_tracked_and_leaks_are_reported(self) -> None:
        # Keep this list identical to `TRACKED_PRIVATE_MODES` in the Rust
        # crates/latte-term-test/src/modes.rs.
        self.assertEqual(
            TRACKED_PRIVATE_MODES, (1049, 1000, 1002, 1003, 1015, 1006, 2004)
        )
        screen = TerminalScreen(columns=20, rows=2)
        screen.feed(CROSSTERM_CAPTURE)
        # Teardown that forgets `?1015l` must be reported instead of passing silently.
        screen.feed(b"\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l")
        self.assertEqual(screen.modes.leaked_private_modes(), [1015])
        session = PtySession(mock.Mock(spec=subprocess.Popen), -1, screen)
        with self.assertRaises(E2EAssertionError) as captured:
            session.assert_terminal_modes_restored()
        self.assertEqual(captured.exception.kind, "terminal_cleanup")
        self.assertIn("?1015", str(captured.exception))


class VisualExporterTests(unittest.TestCase):
    def test_svg_html_and_asciicast_exports_are_well_formed(self) -> None:
        screen = TerminalScreen(columns=24, rows=4)
        screen.feed(
            b"\x1b[1;38;2;200;168;130mLATTE LENS\x1b[0m \xe7\x95\x8c\n"
            b"\x1b[7;3;4;9mReversed\x1b[0m \x1b[2mMuted\x1b[0m"
        )
        for preset in THEME_PRESETS:
            svg = render_screen_svg(screen, preset=preset, title="smoke")
            root = ET.fromstring(svg)
            self.assertTrue(root.tag.endswith("svg"))
            self.assertIn("#c8a882", svg)
            self.assertIn("LATTE LENS", svg)
            self.assertIn('font-weight="700"', svg)
            self.assertIn('font-style="italic"', svg)
            self.assertIn('text-decoration="underline line-through"', svg)

        rendered_html = render_screen_html(screen, preset="latte-tui", title="smoke")
        self.assertIn("#181818", rendered_html)
        self.assertIn("LATTE LENS", rendered_html)

        cast = format_asciicast_v2(
            24,
            4,
            [(0.01, "o", "hello"), (0.25, "r", "80x24")],
            preset="continue-dark",
            title="demo",
            timestamp=1_700_000_000,
        )
        lines = cast.strip().splitlines()
        self.assertEqual(len(lines), 3)
        header = json.loads(lines[0])
        self.assertEqual(header["version"], 2)
        self.assertEqual(header["width"], 24)
        self.assertEqual(header["height"], 4)
        self.assertEqual(header["theme"]["bg"], "#161514")
        self.assertEqual(len(header["theme"]["palette"].split(":")), 16)
        self.assertEqual(json.loads(lines[1]), [0.01, "o", "hello"])
        self.assertEqual(json.loads(lines[2]), [0.25, "r", "80x24"])

    def test_svg_and_html_escape_xml_specials_and_strip_controls(self) -> None:
        screen = TerminalScreen(columns=32, rows=2)
        screen.feed(b'<Oat & "Lens"> it\'s ok')
        expected = "&lt;Oat &amp; &quot;Lens&quot;&gt; it&#x27;s ok"
        title = 'T&T <"title"> \x01'
        for preset in THEME_PRESETS:
            svg = render_screen_svg(screen, preset=preset, title=title)
            ET.fromstring(svg)  # must stay well-formed XML
            self.assertIn(expected, svg)
            self.assertNotIn("<Oat", svg)
            self.assertNotIn('&"', svg)
            self.assertIn("T&amp;T &lt;&quot;title&quot;&gt;  </text>", svg)
            html_output = render_screen_html(screen, preset=preset, title=title)
            self.assertIn(expected, html_output)
            self.assertNotIn("<Oat", html_output)
            self.assertNotIn('&"', html_output)
            self.assertIn("T&amp;T &lt;&quot;title&quot;&gt;  </span>", html_output)

    def test_chrome_lookup_prefers_latte_term_env_override(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-chrome-env-") as tmp:
            lens_bin = Path(tmp) / "lens-chrome"
            term_bin = Path(tmp) / "term-chrome"
            lens_bin.write_text("#!/bin/sh\n", encoding="utf-8")
            term_bin.write_text("#!/bin/sh\n", encoding="utf-8")
            with mock.patch.dict(os.environ, {"LATTELENS_CHROME_BIN": str(lens_bin)}):
                os.environ.pop("LATTE_TERM_CHROME_BIN", None)
                self.assertEqual(find_chrome_binary(), lens_bin)
                with mock.patch.dict(os.environ, {"LATTE_TERM_CHROME_BIN": str(term_bin)}):
                    self.assertEqual(find_chrome_binary(), term_bin)
            # An explicit override still wins over both environment variables.
            with mock.patch.dict(
                os.environ,
                {"LATTELENS_CHROME_BIN": str(lens_bin), "LATTE_TERM_CHROME_BIN": str(term_bin)},
            ):
                self.assertEqual(find_chrome_binary(str(lens_bin)), lens_bin)

    @staticmethod
    def _write_chrome_stub(path: Path, body: str) -> Path:
        return _write_executable(path, f"#!/bin/sh\n{body}")

    @staticmethod
    def _png_profile_dirs() -> set[Path]:
        return set(Path(tempfile.gettempdir()).glob("latte-lens-png-*"))

    @unittest.skipIf(sys.platform == "win32", "shell stubs are POSIX-only")
    def test_render_screen_png_runs_isolated_chrome_and_cleans_up(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-png-stub-") as tmp:
            tmp_dir = Path(tmp)
            args_log = tmp_dir / "chrome-args.log"
            stub = self._write_chrome_stub(
                tmp_dir / "fake-chrome",
                f'printf "%s\\n" "$@" > "{args_log}"\n'
                'for arg in "$@"; do\n'
                '  case "$arg" in\n'
                '    --screenshot=*) printf "PNG" > "${arg#--screenshot=}" ;;\n'
                "  esac\n"
                "done\n"
                "exit 0\n",
            )
            screen = TerminalScreen(columns=12, rows=2)
            screen.feed(b"PNG_TEST")
            profiles_before = self._png_profile_dirs()
            profile_dirs: list[str] = []
            for name in ("first", "second"):
                output_path = tmp_dir / "nested" / f"{name}.png"
                self.assertEqual(
                    render_screen_png(
                        screen,
                        output_path,
                        chrome_binary=str(stub),
                        window_chrome=False,
                    ),
                    output_path,
                )
                self.assertEqual(output_path.read_bytes(), b"PNG")
                arguments = args_log.read_text(encoding="utf-8").splitlines()
                self.assertIn("--headless=new", arguments)
                self.assertIn("--force-device-scale-factor=2", arguments)
                self.assertTrue(arguments[-1].startswith("file://"))
                profile_dirs.append(
                    next(arg for arg in arguments if arg.startswith("--user-data-dir="))
                )
            # Every capture gets its own browser profile, and none of them outlive the export.
            self.assertNotEqual(profile_dirs[0], profile_dirs[1])
            self.assertEqual(self._png_profile_dirs(), profiles_before)

    @unittest.skipIf(sys.platform == "win32", "shell stubs are POSIX-only")
    def test_render_screen_png_reports_chrome_failures(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-png-fail-") as tmp:
            tmp_dir = Path(tmp)
            screen = TerminalScreen(columns=12, rows=2)
            failing = self._write_chrome_stub(
                tmp_dir / "failing-chrome", "echo boom chrome >&2\nexit 1\n"
            )
            with self.assertRaisesRegex(RuntimeError, "boom chrome"):
                render_screen_png(screen, tmp_dir / "out.png", chrome_binary=str(failing))

            # A zero exit status without the requested screenshot is still a failed export.
            silent = self._write_chrome_stub(tmp_dir / "silent-chrome", "exit 0\n")
            with self.assertRaisesRegex(RuntimeError, "PNG export failed"):
                render_screen_png(screen, tmp_dir / "out.png", chrome_binary=str(silent))

    @unittest.skipIf(sys.platform == "win32", "shell stubs are POSIX-only")
    def test_render_screen_png_times_out_hanging_chrome(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-png-hang-") as tmp:
            tmp_dir = Path(tmp)
            pid_file = tmp_dir / "chrome.pid"
            stub = self._write_chrome_stub(
                tmp_dir / "hanging-chrome", f'echo $$ > "{pid_file}"\nexec sleep 30\n'
            )
            screen = TerminalScreen(columns=12, rows=2)
            profiles_before = self._png_profile_dirs()
            started = time.monotonic()
            with self.assertRaises(subprocess.TimeoutExpired):
                render_screen_png(
                    screen, tmp_dir / "out.png", chrome_binary=str(stub), timeout=1.0
                )
            self.assertLess(time.monotonic() - started, 10.0)
            self.assertEqual(self._png_profile_dirs(), profiles_before)
            self.assertFalse((tmp_dir / "out.png").exists())
            stub_pid_text = (
                pid_file.read_text(encoding="utf-8").strip() if pid_file.exists() else ""
            )
            if not stub_pid_text:
                # Under extreme load the stub was killed before it could announce itself, which
                # leaves nothing behind either.
                return
            stub_pid = int(stub_pid_text)
            self.addCleanup(_kill_quietly, stub_pid)
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                try:
                    os.kill(stub_pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.02)
            with self.assertRaises(ProcessLookupError):
                # The timed-out browser is killed and reaped, never left behind.
                os.kill(stub_pid, 0)

    def test_render_screen_png_requires_a_chrome_binary(self) -> None:
        screen = TerminalScreen(columns=12, rows=2)
        with tempfile.TemporaryDirectory(prefix="latte-lens-png-none-") as tmp:
            with mock.patch.object(visual_module, "find_chrome_binary", return_value=None):
                with self.assertRaises(RuntimeError) as captured:
                    render_screen_png(screen, Path(tmp) / "out.png")
            message = str(captured.exception)
            self.assertIn("LATTE_TERM_CHROME_BIN", message)
            self.assertIn("LATTELENS_CHROME_BIN", message)
            self.assertIn("--export-svg", message)


class SandboxTests(unittest.TestCase):
    def test_environment_is_isolated_and_cleanup_is_receipted(self) -> None:
        with mock.patch.dict(
            os.environ,
            {
                "GIT_DIR": "/host/git",
                "LATTELENS_UNSAFE_TEST": "/host/lens",
                "LATTE_HOME": "/host/latte",
                "LATTE_LENS_STATE_DIR": "/host/latte/state",
            },
        ):
            sandbox = Sandbox("self-test")
            root = sandbox.root
            environment = sandbox.environment()
            self.assertEqual(environment["HOME"], str(sandbox.home))
            self.assertEqual(environment["PWD"], str(sandbox.repository))
            self.assertEqual(environment["XDG_DATA_HOME"], str(sandbox.xdg_data))
            self.assertEqual(environment["XDG_RUNTIME_DIR"], str(sandbox.runtime))
            self.assertEqual(environment["GIT_CONFIG_GLOBAL"], os.devnull)
            self.assertEqual(environment["GIT_OPTIONAL_LOCKS"], "0")
            self.assertNotIn("GIT_DIR", environment)
            self.assertNotIn("LATTELENS_UNSAFE_TEST", environment)
            self.assertNotIn("LATTE_HOME", environment)
            self.assertEqual(
                environment["LATTE_LENS_STATE_DIR"],
                str(sandbox.home / ".latte" / "lens" / "state"),
            )
            receipt = sandbox.cleanup()
            self.assertTrue(receipt["sandbox_removed"])
            self.assertFalse(root.exists())

    def test_read_only_oracle_allows_only_named_driver_mutation(self) -> None:
        sandbox = Sandbox("oracle-self-test")
        try:
            environment = sandbox.environment()
            init_repository(sandbox.repository, environment)
            tracked = sandbox.repository / "tracked.txt"
            tracked.write_text("before\n", encoding="utf-8")
            subprocess.run(
                ["git", "add", "tracked.txt"],
                cwd=sandbox.repository,
                env=environment,
                check=True,
                capture_output=True,
            )
            subprocess.run(
                ["git", "commit", "-q", "-m", "fixture"],
                cwd=sandbox.repository,
                env=environment,
                check=True,
                capture_output=True,
            )
            oracle = ReadOnlyOracle(sandbox.repository, environment)
            allowed = sandbox.repository / "allowed.txt"
            allowed.write_text("driver\n", encoding="utf-8")
            oracle.record_driver_write(allowed)
            self.assertTrue(oracle.verify()["expected_worktree_unchanged"])
            self.assertTrue(oracle.verify()["git_status_unchanged"])
            tracked.write_text("unexpected\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "read-only invariant"):
                oracle.verify()
        finally:
            sandbox.cleanup()

    def test_external_oracle_detects_host_config_escape_in_an_isolated_host(self) -> None:
        sandbox = Sandbox("external-oracle-self-test")
        try:
            environment = sandbox.environment()
            init_repository(sandbox.repository, environment)
            oracle = ExternalIsolationOracle(
                host_cwd=sandbox.repository, host_home=sandbox.home
            )
            self.assertTrue(oracle.verify()["host_config_unchanged"])
            (sandbox.home / ".gitconfig").write_text("[user]\nname = escaped\n")
            with self.assertRaisesRegex(AssertionError, "external isolation"):
                oracle.verify()
        finally:
            sandbox.cleanup()

    def test_external_oracle_does_not_refresh_the_host_git_index(self) -> None:
        sandbox = Sandbox("external-oracle-index-self-test")
        try:
            environment = sandbox.environment()
            init_repository(sandbox.repository, environment)
            tracked = sandbox.repository / "tracked.txt"
            tracked.write_text("stable\n", encoding="utf-8")
            subprocess.run(
                ["git", "add", "tracked.txt"],
                cwd=sandbox.repository,
                env=environment,
                check=True,
                capture_output=True,
            )
            subprocess.run(
                ["git", "commit", "-q", "-m", "fixture"],
                cwd=sandbox.repository,
                env=environment,
                check=True,
                capture_output=True,
            )

            # Make the worktree stat data differ from the index while keeping
            # the content clean, so an ordinary `git status` would refresh it.
            tracked_stat = tracked.stat()
            os.utime(
                tracked,
                ns=(tracked_stat.st_atime_ns, tracked_stat.st_mtime_ns + 5_000_000_000),
            )
            index = sandbox.repository / ".git" / "index"
            index_before = (index.read_bytes(), index.stat().st_mtime_ns)

            oracle = ExternalIsolationOracle(
                host_cwd=sandbox.repository, host_home=sandbox.home
            )

            self.assertEqual(oracle._host_git_environment()["GIT_OPTIONAL_LOCKS"], "0")
            self.assertTrue(oracle.verify()["host_checkout_unchanged"])
            self.assertEqual((index.read_bytes(), index.stat().st_mtime_ns), index_before)
        finally:
            sandbox.cleanup()


class ProcessEvidenceTests(unittest.TestCase):
    def _sleeping_session(self) -> PtySession:
        master_fd, slave_fd = pty.openpty()
        process = subprocess.Popen(
            [sys.executable, "-c", "import time; print('ready', flush=True); time.sleep(30)"],
            stdin=slave_fd,
            stdout=slave_fd,
            stderr=slave_fd,
            close_fds=True,
            start_new_session=True,
        )
        os.close(slave_fd)
        return PtySession(process, master_fd, TerminalScreen(80, 24))

    def test_timeout_has_failure_kind_bounded_evidence_and_cleanup(self) -> None:
        session = self._sleeping_session()
        try:
            session.wait_raw((b"ready",), "fake helper readiness")
            with self.assertRaises(E2EAssertionError) as captured:
                session.wait_screen(("never-visible",), "intentional timeout", timeout=0.03)
            self.assertEqual(captured.exception.kind, "screen_convergence")
            session.output.extend(b"x" * (MAX_EVIDENCE_BYTES + 10))
            self.assertEqual(len(session.raw_tail()), MAX_EVIDENCE_BYTES)
        finally:
            session.close()
        receipt = session.cleanup_receipt()
        self.assertTrue(receipt["process_exited"])
        self.assertTrue(receipt["pty_closed"])
        self.assertTrue(receipt["forced_termination"])
        self.assertTrue(receipt["process_group_reaped"])

    def test_close_terminates_entire_process_group_including_descendant(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-pgid-test-") as tmp:
            pid_file = Path(tmp) / "descendant.pid"
            script = (
                "import pathlib, subprocess, sys, time\n"
                "child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
                f"pathlib.Path({str(pid_file)!r}).write_text(str(child.pid), encoding='utf-8')\n"
                "print('spawned', flush=True)\n"
                "time.sleep(60)\n"
            )
            master_fd, slave_fd = pty.openpty()
            process = subprocess.Popen(
                [sys.executable, "-c", script],
                stdin=slave_fd,
                stdout=slave_fd,
                stderr=slave_fd,
                close_fds=True,
                start_new_session=True,
            )
            os.close(slave_fd)
            session = PtySession(process, master_fd, TerminalScreen(80, 24))
            try:
                session.wait_raw((b"spawned",), "descendant spawned")
                descendant_pid = int(pid_file.read_text(encoding="utf-8").strip())
            finally:
                session.close()
            receipt = session.cleanup_receipt()
            self.assertTrue(receipt["process_exited"])
            self.assertTrue(receipt["process_group_reaped"])
            with self.assertRaises(ProcessLookupError):
                os.kill(descendant_pid, 0)

    def test_close_reaps_group_left_behind_by_cleanly_exited_leader(self) -> None:
        # `quit_cleanly()` polls (reaps) the leader before `close()` runs. Group ownership must be
        # settled before that point, so a clean leader exit cannot shield surviving descendants.
        for launched in (False, True):
            with self.subTest(launched=launched), tempfile.TemporaryDirectory(
                prefix="latte-lens-exit-first-"
            ) as tmp:
                tmp_dir = Path(tmp)
                pid_file = tmp_dir / "sleeper.pid"
                helper = _write_executable(
                    tmp_dir / "exit-first-helper.py",
                    "#!/usr/bin/env python3\n"
                    "import pathlib, subprocess, sys\n"
                    "child = subprocess.Popen(\n"
                    "    [sys.executable, '-c', 'import time; time.sleep(60)']\n"
                    ")\n"
                    f"pathlib.Path({str(pid_file)!r}).write_text("
                    "str(child.pid), encoding='utf-8')\n"
                    "print('spawned', flush=True)\n",
                )
                if launched:
                    session = PtySession.launch(
                        helper, tmp_dir, os.environ.copy(), columns=80, rows=24
                    )
                else:
                    master_fd, slave_fd = pty.openpty()
                    process = subprocess.Popen(
                        [sys.executable, str(helper)],
                        stdin=slave_fd,
                        stdout=slave_fd,
                        stderr=slave_fd,
                        close_fds=True,
                        start_new_session=True,
                    )
                    os.close(slave_fd)
                    session = PtySession(process, master_fd, TerminalScreen(80, 24))
                sleeper_pid = -1
                try:
                    session.wait_raw((b"spawned",), "sleeper spawned")
                    sleeper_pid = int(pid_file.read_text(encoding="utf-8").strip())
                    self.addCleanup(_kill_quietly, sleeper_pid)
                    self.assertEqual(session.process.wait(timeout=10), 0)
                    session.drain()
                finally:
                    session.close()
                receipt = session.cleanup_receipt()
                self.assertEqual(receipt["returncode"], 0)
                self.assertTrue(receipt["process_exited"])
                deadline = time.monotonic() + 5.0
                while time.monotonic() < deadline:
                    try:
                        os.kill(sleeper_pid, 0)
                    except ProcessLookupError:
                        break
                    time.sleep(0.02)
                with self.assertRaises(ProcessLookupError):
                    # The leftover group member must not outlive the cleanly exited leader.
                    os.kill(sleeper_pid, 0)
                # SIGKILL was still required for it.
                self.assertTrue(receipt["forced_termination"])
                self.assertTrue(receipt["process_group_reaped"])

    def test_close_records_unreaped_group_without_crashing_on_eperm(self) -> None:
        # `os.killpg` returning EPERM during teardown must not escape `close()` and abort the
        # entire E2E suite; instead the master FD still closes, the sandbox is cleaned, and only
        # the affected case fails with `process_group_reaped = False`.
        with tempfile.TemporaryDirectory(prefix="latte-lens-eperm-") as tmp:
            tmp_dir = Path(tmp)
            helper = _write_executable(tmp_dir / "ready-helper.py", READY_HELPER)
            artifacts = tmp_dir / "artifacts"

            def reject_killpg(_pgid: int, _sig: int) -> None:
                raise PermissionError(1, "Operation not permitted")

            with mock.patch("e2e.terminal.os.killpg", side_effect=reject_killpg):
                result, cleanup = run_case(
                    _ready_case("eperm-cleanup"),
                    helper,
                    "osc52",
                    artifacts,
                    budget_seconds=10.0,
                )

            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["failure_kind"], "cleanup")
            self.assertTrue(cleanup["process_exited"])
            self.assertTrue(cleanup["pty_closed"])
            self.assertTrue(cleanup["sandbox_removed"])
            self.assertTrue(cleanup["forced_termination"])
            self.assertFalse(cleanup["process_group_reaped"])
            self.assertTrue((artifacts / "eperm-cleanup-cleanup.json").exists())

    def test_leaked_terminal_mode_fails_clean_exit(self) -> None:
        sandbox = Sandbox("leaked-mode-self-test")
        helper = sandbox.root / "leak-helper.py"
        helper.write_text(
            "#!/usr/bin/env python3\n"
            "import os, sys, tty\n"
            "tty.setraw(sys.stdin.fileno())\n"
            "sys.stdout.write('\\x1b[?1049h\\x1b[?1000h\\x1b[?2004hready')\n"
            "sys.stdout.flush()\n"
            "os.read(sys.stdin.fileno(), 2)\n"
            # Intentionally forget to disable ?2004 before exiting.
            "sys.stdout.write('\\x1b[?1000l\\x1b[?1049l')\n"
            "sys.stdout.flush()\n",
            encoding="utf-8",
        )
        helper.chmod(0o755)
        session = PtySession.launch(
            helper, sandbox.repository, sandbox.environment(), columns=80, rows=24
        )
        try:
            session.wait_screen(("ready",), "fake helper ready")
            with self.assertRaises(E2EAssertionError) as captured:
                session.quit_cleanly(timeout=3.0)
            self.assertEqual(captured.exception.kind, "terminal_cleanup")
            self.assertIn("?2004", str(captured.exception))
        finally:
            session.close()
            sandbox.cleanup()

    def test_failed_case_writes_failure_svg_and_v2_evidence(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-failure-svg-") as tmp:
            tmp_dir = Path(tmp)
            artifacts = tmp_dir / "artifacts"
            cast_dir = tmp_dir / "casts"
            helper = tmp_dir / "failing-helper.py"
            helper.write_text(
                "#!/usr/bin/env python3\n"
                "import sys, time\n"
                "sys.stdout.write('\\x1b[?1049h\\x1b[38;2;200;168;130mVISIBLE_STATE\\x1b[0m')\n"
                "sys.stdout.flush()\n"
                "time.sleep(30)\n",
                encoding="utf-8",
            )
            helper.chmod(0o755)

            case = ScenarioCase(
                id="synthetic-failure",
                group="self-test",
                fixture=lambda _repo, _env: None,
                journey=lambda ctx: (
                    ctx.session.wait_screen(("VISIBLE_STATE",), "visible before fail"),
                    ctx.session.wait_screen(("NEVER_THERE",), "forced failure", timeout=0.05),
                ),
            )
            result, cleanup = run_case(
                case,
                helper,
                "osc52",
                artifacts,
                budget_seconds=5.0,
                record_cast_dir=cast_dir,
            )
            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["failure_kind"], "screen_convergence")
            self.assertEqual(cleanup["schema_version"], SCHEMA_VERSION)
            failure_svg = artifacts / "synthetic-failure-failure.svg"
            self.assertTrue(failure_svg.is_file())
            svg_text = failure_svg.read_text(encoding="utf-8")
            ET.fromstring(svg_text)
            self.assertIn("VISIBLE_STATE", svg_text)
            self.assertIn("#c8a882", svg_text)
            cast_file = cast_dir / "synthetic-failure.cast"
            self.assertTrue(cast_file.is_file())
            self.assertIn("VISIBLE_STATE", cast_file.read_text(encoding="utf-8"))

    def test_hard_deadline_interrupts_code_outside_terminal_waits(self) -> None:
        started = time.monotonic()
        with self.assertRaises(E2EAssertionError) as captured:
            with hard_deadline(0.03, "deadline-self-test"):
                time.sleep(10)
        self.assertEqual(captured.exception.kind, "scenario_timeout")
        self.assertLess(time.monotonic() - started, 0.5)

    def test_launched_child_uses_the_sandbox_repository_as_cwd(self) -> None:
        sandbox = Sandbox("child-cwd-self-test")
        helper = sandbox.root / "cwd-helper.py"
        helper.write_text(
            "#!/usr/bin/env python3\n"
            "import os, time\n"
            "print(os.getcwd(), flush=True)\n"
            "time.sleep(30)\n",
            encoding="utf-8",
        )
        helper.chmod(0o755)
        session = PtySession.launch(
            helper, sandbox.repository, sandbox.environment(), columns=80, rows=24
        )
        try:
            session.wait_raw(
                (os.fsencode(sandbox.repository),), "child reports sandbox cwd"
            )
        finally:
            session.close()
            sandbox.cleanup()


class RunnerExportTests(unittest.TestCase):
    def _ready_helper(self, tmp_dir: Path) -> Path:
        return _write_executable(tmp_dir / "ready-helper.py", READY_HELPER)

    def test_suite_budget_excludes_visual_export_time(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-budget-") as tmp:
            tmp_dir = Path(tmp)
            helper = self._ready_helper(tmp_dir)
            suite_budget = 10.0
            export_sleep = 1.5
            budgets: list[float] = []
            real_run_case = runner_module.run_case
            real_svg = runner_module.write_screen_svg

            def recording_run_case(*args: object, **kwargs: object) -> object:
                budgets.append(cast(float, kwargs["budget_seconds"]))
                return real_run_case(*args, **kwargs)

            def slow_svg(*args: object, **kwargs: object) -> Path:
                time.sleep(export_sleep)
                return real_svg(*args, **kwargs)

            with mock.patch.object(
                runner_module, "run_case", recording_run_case
            ), mock.patch.object(runner_module, "write_screen_svg", slow_svg):
                summary = runner_module.run_suite(
                    [_ready_case("budget-one"), _ready_case("budget-two")],
                    helper,
                    "osc52",
                    None,
                    suite_budget_seconds=suite_budget,
                    export_svg_dir=tmp_dir / "svg",
                )
            self.assertEqual(summary["status"], "passed", summary)
            self.assertEqual(len(budgets), 2)
            self.assertGreater(budgets[0], suite_budget - 0.5)
            first = cast(dict[str, object], cast(list[object], summary["scenarios"])[0])
            first_journey = cast(float, first["duration_seconds"]) - cast(
                float, first["export_seconds"]
            )
            # Only journey time is charged: the SVG writing must not shrink the next case's
            # budget, however long the journey itself needed on a loaded machine.
            self.assertGreaterEqual(
                budgets[1],
                suite_budget - first_journey - 0.25,
                f"export time leaked into the suite budget: {budgets}",
            )
            for result in cast(list[dict[str, object]], summary["scenarios"]):
                self.assertGreaterEqual(cast(float, result["export_seconds"]), export_sleep)
            self.assertGreaterEqual(
                cast(float, summary["export_seconds"]), 2 * export_sleep
            )

    def test_export_failures_are_isolated_per_exporter(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-export-") as tmp:
            tmp_dir = Path(tmp)
            helper = self._ready_helper(tmp_dir)
            cast_dir = tmp_dir / "casts"
            svg_dir = tmp_dir / "svg"

            def failing_png(*args: object, **kwargs: object) -> Path:
                raise RuntimeError("png boom")

            # The preflight must not depend on a browser being installed on the host.
            with mock.patch.object(
                runner_module, "find_chrome_binary", return_value=tmp_dir / "pretend-chrome"
            ), mock.patch.object(runner_module, "render_screen_png", failing_png):
                result, _cleanup = runner_module.run_case(
                    _ready_case("export-isolation"),
                    helper,
                    "osc52",
                    None,
                    export_svg_dir=svg_dir,
                    export_png_dir=tmp_dir / "png",
                    record_cast_dir=cast_dir,
                )
            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["failure_kind"], "visual_export")
            self.assertIn("png boom", str(result["failure"]))
            # The failing PNG export must not skip the independent SVG and asciicast exports.
            self.assertTrue((svg_dir / "export-isolation.svg").is_file())
            self.assertTrue((cast_dir / "export-isolation.cast").is_file())

    def test_suite_preflights_chrome_before_running_any_scenario(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-preflight-") as tmp:
            tmp_dir = Path(tmp)
            helper = self._ready_helper(tmp_dir)
            journeys: list[str] = []

            def journey(ctx: ScenarioContext) -> None:
                journeys.append("ran")
                ctx.session.wait_screen(("READY",), "helper ready")

            case = ScenarioCase(
                id="chrome-preflight",
                group="self-test",
                fixture=lambda _repo, _env: None,
                journey=journey,
            )
            with mock.patch.object(
                runner_module, "find_chrome_binary", return_value=None
            ), mock.patch.object(
                runner_module,
                "render_screen_png",
                side_effect=AssertionError("PNG export must not run without Chrome"),
            ):
                with self.assertRaisesRegex(RuntimeError, "Chrome") as captured:
                    runner_module.run_suite(
                        [case], helper, "osc52", None, export_png_dir=tmp_dir / "png"
                    )
            self.assertIn("LATTE_TERM_CHROME_BIN", str(captured.exception))
            self.assertEqual(journeys, [], "no journey may run without a Chrome binary")

    def test_passing_case_removes_stale_failure_svg(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-stale-svg-") as tmp:
            tmp_dir = Path(tmp)
            helper = self._ready_helper(tmp_dir)
            artifacts = tmp_dir / "artifacts"
            stale = artifacts / "stale-svg-failure.svg"
            _write_text(stale, '<svg xmlns="http://www.w3.org/2000/svg" />\n')
            result, _cleanup = runner_module.run_case(
                _ready_case("stale-svg"), helper, "osc52", artifacts
            )
            self.assertEqual(result["status"], "passed", result)
            self.assertFalse(stale.exists(), "a passing run must not leave an older failure SVG")
            self.assertTrue((artifacts / "stale-svg.json").is_file())


class CoverageScriptTests(unittest.TestCase):
    def test_instrumented_target_cannot_canonicalize_to_helper_target(self) -> None:
        sandbox = Sandbox("coverage-target-collision-self-test")
        try:
            cargo_marker = sandbox.root / "cargo-invoked"
            fake_cargo = sandbox.root / "fake-cargo"
            fake_cargo.write_text(
                "#!/bin/sh\n"
                'printf invoked > "$CARGO_MARKER"\n'
                "exit 99\n",
                encoding="utf-8",
            )
            fake_cargo.chmod(0o755)
            environment = os.environ.copy()
            environment.update(
                {
                    "CARGO": str(fake_cargo),
                    "CARGO_MARKER": str(cargo_marker),
                    "PYTHON": sys.executable,
                    "E2E_COVERAGE_TARGET_DIR": "target/../target",
                }
            )
            result = subprocess.run(
                [str(SCRIPTS / "coverage-e2e.sh")],
                cwd=SCRIPTS.parent,
                env=environment,
                check=False,
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn(
                "must not resolve to the non-instrumented helper target",
                result.stderr,
            )
            self.assertFalse(cargo_marker.exists(), "collision must fail before Cargo runs")
        finally:
            sandbox.cleanup()


if __name__ == "__main__":
    unittest.main()
