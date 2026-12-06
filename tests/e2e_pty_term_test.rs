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
use latte_term_test::PtySession;

/// Scrollback capacity used for both the live session and the resize baseline replay.
#[cfg(unix)]
const SCROLLBACK: usize = 128;

/// Waits until the product has repainted for `to` after a live resize.
///
/// The embedded emulator keeps the previous frame when it is resized, so a size check alone
/// passes before the product has reacted to `SIGWINCH`. A repaint is proven by requiring the
/// frame to differ from what the emulator shows when the same resize is replayed, with no
/// product output, over the bytes captured before the resize.
#[cfg(unix)]
fn wait_for_resize_redraw(
    session: &PtySession,
    output_before_resize: &[u8],
    from: (u16, u16),
    to: (u16, u16),
    markers: &[&str],
    timeout: Duration,
) -> bool {
    let mut replay = TerminalEmulator::with_scrollback(from.0, from.1, SCROLLBACK);
    replay.process(output_before_resize);
    replay.resize(to.0, to.1);
    let untouched = replay.screen().rows();

    let repainted = session.wait_for_screen(timeout, |screen| {
        screen.size() == to
            && markers.iter().all(|marker| screen.contains(marker))
            && screen.rows() != untouched
    });
    // The product must also have written something after the resize was requested.
    repainted && session.output().len() > output_before_resize.len()
}

/// Guards the oracle above: a program that ignores `SIGWINCH` never repaints, so the live frame
/// must equal the replayed baseline and the oracle must stay silent.
#[cfg(unix)]
#[test]
fn resize_oracle_stays_silent_when_nothing_repaints_for_the_new_size() {
    use latte_term_test::{PtyOptions, TerminalEmulator};
    use std::process::Command;

    let mut command = Command::new("/bin/sh");
    command.args(["-c", "trap '' WINCH; printf 'LINE_ONE\\nLINE_TWO'; sleep 5"]);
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
    assert!(session.wait_for_screen_text(&["LINE_TWO"], &[], Duration::from_secs(5)));

    let output_before_resize = session.output();
    session.resize(6, 24).expect("resize");

    let mut replay = TerminalEmulator::with_scrollback(8, 40, SCROLLBACK);
    replay.process(&output_before_resize);
    replay.resize(6, 24);

    assert!(
        !wait_for_resize_redraw(
            &session,
            &output_before_resize,
            (8, 40),
            (6, 24),
            &["LINE_ONE"],
            Duration::from_millis(300)
        ),
        "a program that ignores SIGWINCH must not be reported as redrawn"
    );
    assert_eq!(
        session.screen().rows(),
        replay.screen().rows(),
        "the baseline must reproduce the frame exactly when nothing repainted"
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

    // Live resize + redraw while keeping TerminalModes ledger intact.
    let output_before_resize = session.output();
    session.resize(24, 96).expect("resize down");
    assert!(
        wait_for_resize_redraw(
            &session,
            &output_before_resize,
            (30, 120),
            (24, 96),
            &["LATTE LENS"],
            Duration::from_secs(5)
        ),
        "24x96 viewport did not redraw:\n{}",
        session.screen().frame_dump()
    );
    let output_before_resize = session.output();
    session.resize(30, 120).expect("resize restore");
    assert!(
        wait_for_resize_redraw(
            &session,
            &output_before_resize,
            (24, 96),
            (30, 120),
            &["alpha.rs"],
            Duration::from_secs(5)
        ),
        "30x120 viewport did not redraw:\n{}",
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
