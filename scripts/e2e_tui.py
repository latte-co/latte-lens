#!/usr/bin/env python3
"""Run named Latte Lens production-binary E2E scenarios."""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

from e2e.runner import print_summary, run_suite
from e2e.scenarios import selected_cases, validate_clipboard_mode
from e2e.visual import DEFAULT_THEME_PRESET, THEME_PRESETS


def parse_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "binary",
        nargs="?",
        help="path to the latte-lens production binary (not needed with --self-test)",
    )
    parser.add_argument(
        "--scenario",
        choices=(
            "files",
            "git-changes",
            "search-preview",
            "code-navigation",
            "tab-shell",
            "all",
        ),
        default="all",
        help="named scenario group to execute (default: all)",
    )
    parser.add_argument(
        "--case",
        action="append",
        dest="cases",
        help="optional individual scenario id filter (may be repeated)",
    )
    parser.add_argument(
        "--artifact-dir",
        type=Path,
        help="optional directory for bounded JSON evidence, failure SVGs, and cleanup receipts",
    )
    parser.add_argument(
        "--export-svg",
        type=Path,
        help="optional directory to export final TrueColor SVG snapshots per scenario",
    )
    parser.add_argument(
        "--export-png",
        type=Path,
        help="optional directory to export Retina PNG snapshots per scenario (requires Chrome/Chromium)",
    )
    parser.add_argument(
        "--record-cast",
        type=Path,
        help="optional directory to record standard asciicast v2 (.cast) sessions per scenario",
    )
    parser.add_argument(
        "--theme-preset",
        choices=tuple(sorted(THEME_PRESETS)),
        default=DEFAULT_THEME_PRESET,
        help=f"visual export palette preset (default: {DEFAULT_THEME_PRESET})",
    )
    parser.add_argument(
        "--columns",
        type=int,
        default=120,
        help="initial PTY columns (default: 120)",
    )
    parser.add_argument(
        "--rows",
        type=int,
        default=30,
        help="initial PTY rows (default: 30)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="test the parser, visual exporter, sandbox, timeout evidence, and cleanup without Latte Lens",
    )
    return parser.parse_args()


def run_self_test() -> int:
    import unittest

    suite = unittest.defaultTestLoader.discover(
        str(Path(__file__).resolve().parent), pattern="test_e2e*.py"
    )
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main() -> int:
    arguments = parse_arguments()
    if sys.platform == "win32":
        print("PTY E2E is supported on Linux and macOS", file=sys.stderr)
        return 2
    if arguments.self_test:
        if arguments.binary is not None:
            print("binary is not accepted with --self-test", file=sys.stderr)
            return 2
        return run_self_test()
    if arguments.binary is None:
        print("a production binary path is required", file=sys.stderr)
        return 2
    if arguments.columns <= 0 or arguments.rows <= 0:
        print("--columns and --rows must be positive integers", file=sys.stderr)
        return 2

    binary = Path(arguments.binary).resolve()
    if not binary.is_file():
        print(f"binary does not exist: {binary}", file=sys.stderr)
        return 2
    clipboard_mode = os.environ.get("LATTELENS_E2E_CLIPBOARD", "osc52")
    try:
        validate_clipboard_mode(clipboard_mode)
    except ValueError as error:
        print(str(error), file=sys.stderr)
        return 2

    cases = selected_cases(arguments.scenario)
    if arguments.cases:
        requested = set(arguments.cases)
        available = {case.id for case in cases}
        unknown = sorted(requested - available)
        if unknown:
            print(
                f"unknown scenario case(s) for --scenario {arguments.scenario}: {', '.join(unknown)}",
                file=sys.stderr,
            )
            return 2
        cases = [case for case in cases if case.id in requested]

    artifact_directory = arguments.artifact_dir.resolve() if arguments.artifact_dir else None
    export_svg_dir = arguments.export_svg.resolve() if arguments.export_svg else None
    export_png_dir = arguments.export_png.resolve() if arguments.export_png else None
    record_cast_dir = arguments.record_cast.resolve() if arguments.record_cast else None

    summary = run_suite(
        cases,
        binary,
        clipboard_mode,
        artifact_directory,
        columns=arguments.columns,
        rows=arguments.rows,
        theme_preset=arguments.theme_preset,
        export_svg_dir=export_svg_dir,
        export_png_dir=export_png_dir,
        record_cast_dir=record_cast_dir,
    )
    print_summary(summary)
    return 0 if summary["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
