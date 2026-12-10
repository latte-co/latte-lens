//! Production-binary PTY E2E tests driven directly by the shared `latte-term-test` crate.

use latte_term_test::{
    CastEventKind, TerminalEmulator, ThemePreset, format_asciicast_v2, render_screen_svg,
};

#[test]
fn stream_emulator_contract_supports_incremental_rpc_terminal_consumers() {
    // Mirrors how `latte-work-server` feeds `TerminalOutput` bytes into `latte-term-test`
    // without requiring `local-pty`.
    let mut emulator = TerminalEmulator::new(12, 60);
    emulator.enable_recording();
    emulator.process(b"\x1b[?1049h\x1b[?2004h\x1b[1;38;2;200;168;130mLATTE STREAM\x1b[0m\r\n");
    emulator.resize(16, 80);
    emulator.process(b"\x1b[2;1H\xe4\xb8\xad\xe6\x96\x87\xf0\x9f\x99\x82");
    emulator.process(b"\x1b[?2004l\x1b[?1049l");
    emulator.finish_recording();

    assert!(emulator.modes().is_restored());
    let exported = emulator.export_screen();
    assert!(exported.contains("LATTE STREAM"));
    assert!(exported.contains("中文🙂"));
    assert!(
        exported
            .assert_no_canvas_background(|_, _, _, _| false, 0.0)
            .is_ok()
    );
    let svg = render_screen_svg(&exported, ThemePreset::ContinueDark, Some("rpc-stream"));
    assert!(svg.contains("#161514"));
    assert!(svg.contains("#c8a882"));
    let cast = format_asciicast_v2(
        60,
        12,
        emulator.cast_events(),
        ThemePreset::ContinueDark,
        Some("rpc-stream"),
        Some(1_700_000_000),
    );
    assert!(
        emulator
            .cast_events()
            .iter()
            .any(|event| event.kind == CastEventKind::Resize && event.payload == "80x16")
    );
    assert!(cast.contains("\"version\":2"));
}

#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use latte_term_test::{PtySession, TerminalScreen};

/// Scrollback capacity used for both the live session and the resize baseline replay.
#[cfg(unix)]
const SCROLLBACK: usize = 128;

/// Width of the right-aligned header refresh button (`" r  Refresh "` / `" ⟳  Working "`).
#[cfg(unix)]
const HEADER_REFRESH_WIDTH: u16 = 12;

/// Mirrors `ui::tree_panel_width(total_width, None)` for default sidebar layout checks.
#[cfg(unix)]
fn expected_default_divider_column(cols: u16) -> u16 {
    (cols.saturating_mul(36) / 100).clamp(16, 36)
}

/// Checks geometry-bound anchors of Latte Lens's Files screen at `expected = (rows, cols)`.
///
/// An ordinary status or text update at the old viewport size cannot satisfy these anchors:
/// - the top-right header refresh label is pinned to the right edge (`cols - 12..cols`) on row 1;
/// - the Tree footer is pinned to the bottom row (`rows - 1`), and when growing vertically the
///   previous bottom row is cleared back to body space;
/// - the tree/content vertical divider moves to `expected_default_divider_column(cols)` and spans
///   down to the bottom body row (`rows - 2`).
#[cfg(unix)]
fn latte_lens_layout_matches(
    screen: &TerminalScreen,
    expected: (u16, u16),
    previous_rows: Option<u16>,
    previous_divider: Option<u16>,
) -> bool {
    let (rows, cols) = expected;
    if screen.size() != expected || rows < 4 || cols <= HEADER_REFRESH_WIDTH {
        return false;
    }

    let right_header = screen.region_text(
        1,
        cols.saturating_sub(HEADER_REFRESH_WIDTH),
        1,
        HEADER_REFRESH_WIDTH,
    );
    let header_aligned = right_header.contains("Refresh") || right_header.contains("Working");
    if !header_aligned {
        return false;
    }

    let footer_row = screen.row(rows - 1);
    if !footer_row.starts_with(" Tree ") {
        return false;
    }
    if let Some(old_rows) = previous_rows
        && old_rows < rows
        && screen.row(old_rows - 1).starts_with(" Tree ")
    {
        return false;
    }

    let divider = expected_default_divider_column(cols);
    let rules = screen.vertical_rule_columns("│┃");
    if !rules.contains(&divider) {
        return false;
    }
    if let Some(old_divider) = previous_divider
        && old_divider != divider
        && rules.contains(&old_divider)
    {
        return false;
    }
    screen
        .cell(rows - 2, divider)
        .is_some_and(|cell| matches!(cell.contents(), "│" | "┃"))
}

/// Waits until the product has actually reflowed its layout for `to` after a live resize.
///
/// Comparing against a replayed pre-resize frame alone would still accept an ordinary status
/// update that changed a line without reflowing for `to`. Requiring a geometry-bound `layout_ready`
/// predicate that fails on the untouched resized replay ensures the product repainted for the new
/// viewport dimensions.
#[cfg(unix)]
fn wait_for_resize_reflow(
    session: &PtySession,
    output_before_resize: &[u8],
    from: (u16, u16),
    to: (u16, u16),
    markers: &[&str],
    layout_ready: impl Fn(&TerminalScreen) -> bool,
    timeout: Duration,
) -> bool {
    let mut replay = TerminalEmulator::with_scrollback(from.0, from.1, SCROLLBACK);
    replay.process(output_before_resize);
    replay.resize(to.0, to.1);
    let replay_screen = replay.screen();
    assert!(
        !layout_ready(&replay_screen),
        "resize reflow predicate must not already hold on the untouched resized frame"
    );
    let untouched = replay_screen.rows();

    let repainted = session.wait_for_screen(timeout, |screen| {
        screen.size() == to
            && markers.iter().all(|marker| screen.contains(marker))
            && layout_ready(screen)
            && screen.rows() != untouched
    });
    // The product must also have written something after the resize was requested.
    repainted && session.output().len() > output_before_resize.len()
}

/// Guards the oracle above: a program that ignores `SIGWINCH` — even if it keeps writing ordinary
/// status updates that mutate screen rows and grow output — must not be reported as reflowed.
#[cfg(unix)]
#[test]
fn resize_oracle_ignores_status_updates_without_geometry_reflow() {
    use latte_term_test::{PtyOptions, TerminalEmulator};
    use std::process::Command;

    // Draws an 8x40 frame with a right-aligned edge marker at col 36 and footer on row 7, then
    // ignores SIGWINCH and writes an ordinary status update on row 2 after the resize.
    let script = concat!(
        "trap '' WINCH; ",
        "printf '\\033[1;1HHEADER\\033[1;37HEDGE\\033[2;1HSTATUS_0\\033[8;1HFOOTER'; ",
        "IFS= read -r _; ",
        "printf '\\033[2;1HSTATUS_AFTER_RESIZE'; ",
        "sleep 5"
    );
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    let mut session = PtySession::spawn_with_options(
        command,
        PtyOptions {
            rows: 8,
            cols: 40,
            scrollback: SCROLLBACK,
            ..PtyOptions::default()
        },
    )
    .expect("spawn sh in PTY");
    assert!(session.wait_for_screen_text(
        &["HEADER", "EDGE", "STATUS_0", "FOOTER"],
        &[],
        Duration::from_secs(5),
    ));

    let output_before_resize = session.output();
    session.resize(6, 24).expect("resize");

    // Trigger an ordinary status update after the resize so both `output().len()` and
    // `screen.rows()` genuinely change without any geometry reflow.
    session.write(b"\n").expect("trigger status update");
    assert!(session.wait_for_screen_text(&["STATUS_AFTER_RESIZE"], &[], Duration::from_secs(5)));

    let mut replay = TerminalEmulator::with_scrollback(8, 40, SCROLLBACK);
    replay.process(&output_before_resize);
    replay.resize(6, 24);
    assert!(
        session.output().len() > output_before_resize.len(),
        "expected ordinary status output after resize"
    );
    assert_ne!(
        session.screen().rows(),
        replay.screen().rows(),
        "expected status updates to alter screen rows without reflowing geometry"
    );

    let reflowed_to_6x24 = |screen: &TerminalScreen| {
        screen.size() == (6, 24)
            && screen.region_text(0, 20, 1, 4).contains("EDGE")
            && screen.row(5).contains("FOOTER")
    };
    assert!(
        !wait_for_resize_reflow(
            &session,
            &output_before_resize,
            (8, 40),
            (6, 24),
            &["HEADER"],
            reflowed_to_6x24,
            Duration::from_millis(300),
        ),
        "ordinary status updates without geometry reflow must not satisfy the resize oracle"
    );
}

#[cfg(unix)]
#[test]
fn production_latte_lens_pty_verifies_foreground_only_truecolor_resize_and_mode_restoration() {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use latte_term_test::{
        PtyOptions, TerminalColor, input, maybe_write_failure_svg, write_asciicast_v2,
        write_screen_svg,
    };

    fn run_git(repo: &Path, args: &[&str], home: &Path) {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed with {status}");
    }

    let sandbox = tempfile::tempdir().expect("sandbox tempdir");
    let repo = sandbox.path().join("workspace");
    let home = sandbox.path().join("home");
    let state_dir = home.join(".latte").join("lens").join("state");
    fs::create_dir_all(&repo).expect("create repo");
    fs::create_dir_all(&state_dir).expect("create state dir");
    fs::write(
        state_dir.join("layout.json"),
        "{\"tree_side\":\"left\",\"tree_hidden\":false}\n",
    )
    .expect("write layout.json");

    run_git(&repo, &["init", "-q", "-b", "main"], &home);
    run_git(&repo, &["config", "user.name", "Latte Term Test"], &home);
    run_git(
        &repo,
        &["config", "user.email", "term-test@latte.invalid"],
        &home,
    );
    let source = repo.join("alpha.rs");
    fs::write(
        &source,
        "pub fn greeting() -> &'static str {\n    \"hello\"\n}\n",
    )
    .expect("write");
    run_git(&repo, &["add", "alpha.rs"], &home);
    run_git(&repo, &["commit", "-q", "-m", "fixture"], &home);
    fs::write(
        &source,
        "pub fn greeting() -> &'static str {\n    \"hello latte\"\n}\n",
    )
    .expect("modify");

    let mut command = Command::new(env!("CARGO_BIN_EXE_latte-lens"));
    command
        .arg(&repo)
        .current_dir(&repo)
        .env_remove("NO_COLOR")
        .env_remove("LATTE_LENS_THEME")
        .env_remove("COLORFGBG")
        .env_remove("LATTE_HOME")
        .env("HOME", &home)
        .env("LATTE_LENS_STATE_DIR", &state_dir)
        .env("XDG_CONFIG_HOME", sandbox.path().join("xdg-config"))
        .env("XDG_DATA_HOME", sandbox.path().join("xdg-data"))
        .env("XDG_STATE_HOME", sandbox.path().join("xdg-state"))
        .env("XDG_CACHE_HOME", sandbox.path().join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", sandbox.path().join("runtime"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LATTELENS_CLIPBOARD", "osc52")
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor");

    let mut session = PtySession::spawn_with_options(
        command,
        PtyOptions {
            rows: 30,
            cols: 120,
            scrollback: SCROLLBACK,
            record_cast: true,
            ..PtyOptions::default()
        },
    )
    .expect("spawn latte-lens in PTY");

    let ready = session.wait_for_screen_text(
        &["LATTE LENS", "Files", "Tree", "alpha.rs"],
        &["Scanning files…", "Loading workspace…"],
        Duration::from_secs(10),
    );
    if !ready {
        let screen = session.screen();
        let _ =
            maybe_write_failure_svg("production_latte_lens_pty", &screen, ThemePreset::LatteDark);
        panic!(
            "latte-lens did not reach ready Files screen:\n{}",
            screen.frame_dump()
        );
    }

    // Strict foreground-only canvas & TrueColor RGB verification on the live screen.
    let initial_screen = session.screen();
    initial_screen
        .assert_no_canvas_background(|_, _, _, _| false, 0.0)
        .expect("initial latte-lens Files screen must paint zero background cells");

    let has_rgb_fg = (0..initial_screen.rows_count()).any(|row| {
        (0..initial_screen.cols_count()).any(|col| {
            matches!(
                initial_screen.style_at(row, col).map(|style| style.fg),
                Some(TerminalColor::Rgb { .. })
            )
        })
    });
    assert!(
        has_rgb_fg,
        "expected TrueColor RGB foreground styles under COLORTERM=truecolor"
    );

    // Live resize + geometry reflow while keeping TerminalModes ledger intact.
    assert!(
        latte_lens_layout_matches(&initial_screen, (30, 120), None, None),
        "initial 30x120 layout did not match expected geometry:\n{}",
        initial_screen.frame_dump()
    );
    let initial_divider = expected_default_divider_column(120);
    let output_before_resize = session.output();
    session.resize(24, 96).expect("resize down");
    assert!(
        wait_for_resize_reflow(
            &session,
            &output_before_resize,
            (30, 120),
            (24, 96),
            &["LATTE LENS"],
            |screen| latte_lens_layout_matches(screen, (24, 96), Some(30), Some(initial_divider)),
            Duration::from_secs(5),
        ),
        "24x96 viewport did not reflow:\n{}",
        session.screen().frame_dump()
    );
    let compact_divider = expected_default_divider_column(96);
    let output_before_resize = session.output();
    session.resize(30, 120).expect("resize restore");
    assert!(
        wait_for_resize_reflow(
            &session,
            &output_before_resize,
            (24, 96),
            (30, 120),
            &["alpha.rs"],
            |screen| latte_lens_layout_matches(screen, (30, 120), Some(24), Some(compact_divider)),
            Duration::from_secs(5),
        ),
        "30x120 viewport did not reflow:\n{}",
        session.screen().frame_dump()
    );

    // Open Review tab via Ctrl+N -> Down -> Enter to prove interactive Diff view.
    session.write(input::CTRL_N).expect("Ctrl+N");
    assert!(session.wait_for_screen_text(&["Files", "Review"], &[], Duration::from_secs(5)));
    session.write(input::ARROW_DOWN).expect("Down");
    session.write(input::ENTER).expect("Enter");
    assert!(
        session.wait_for_screen_text(
            &["Git changes", "Diff", "hello latte"],
            &[],
            Duration::from_secs(10)
        ),
        "Review tab did not render diff:\n{}",
        session.screen().frame_dump()
    );

    // Capture pristine pre-quit frame, then quit cleanly and verify all terminal modes restored.
    let pre_quit = session.capture_pre_quit_screen();
    pre_quit
        .assert_no_canvas_background(|_, _, text, _| text == "▀", 0.05)
        .expect("Review diff screen must remain foreground-only");
    session.write(b"qq").expect("send quit keys");

    let report = session
        .finish(Duration::from_secs(10))
        .expect("clean latte-lens exit");
    assert!(
        report.status.success(),
        "latte-lens exited with {:?}",
        report.status
    );
    assert!(
        report.cleanup.process_group_reaped,
        "child process group was not reaped"
    );
    assert!(
        report.modes.restored,
        "terminal modes leaked after exit: {:?}",
        report.modes
    );
    for expected in [1000_u16, 1002, 1003, 1015, 1006, 1049, 2004] {
        assert!(
            report.modes.disabled_private_modes.contains(&expected),
            "expected ?{expected} to be disabled on exit: {:?}",
            report.modes
        );
    }
    // Latte Lens pushes the Kitty keyboard protocol once it is enabled. What must hold is that
    // every push is paired with a pop, not how many pushes a given startup produced.
    assert!(
        report.modes.kitty_keyboard_pushes > 0,
        "expected at least one Kitty keyboard push: {:?}",
        report.modes
    );
    assert_eq!(
        report.modes.kitty_keyboard_pops, report.modes.kitty_keyboard_pushes,
        "unbalanced Kitty keyboard stack: {:?}",
        report.modes
    );
    assert_eq!(report.modes.kitty_keyboard_depth, 0);

    // Verify deterministic SVG and asciicast v2 byproducts from the same E2E run.
    let export_dir = sandbox.path().join("exports");
    let svg_path = export_dir.join("review-diff.svg");
    let cast_path = export_dir.join("review-diff.cast");
    write_screen_svg(
        &report.final_screen,
        &svg_path,
        ThemePreset::LatteDark,
        Some("latte-lens · review-diff"),
    )
    .expect("write svg");
    write_asciicast_v2(
        &cast_path,
        120,
        30,
        &report.cast_events,
        ThemePreset::LatteDark,
        Some("latte-lens · review-diff"),
    )
    .expect("write cast");

    let svg = fs::read_to_string(&svg_path).expect("read svg");
    assert!(svg.contains("LATTE LENS"));
    assert!(svg.contains("hello latte"));
    let cast = fs::read_to_string(&cast_path).expect("read cast");
    assert!(cast.contains("\"version\":2"));
    assert!(cast.contains("96x24"));
    assert!(cast.contains("120x30"));
}
