//! Production-binary PTY E2E tests driven directly by the shared `latte-term-test` crate.

use latte_term_test::{
    CastEventKind, TerminalEmulator, ThemePreset, format_asciicast_v2, render_screen_svg,
};

#[test]
fn stream_emulator_contract_supports_incremental_rpc_terminal_consumers() {
    // Mirrors how `continue-server` feeds `TerminalOutput` bytes into `latte-term-test`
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
#[test]
fn production_latte_lens_pty_verifies_foreground_only_truecolor_resize_and_mode_restoration() {
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use latte_term_test::{
        PtyOptions, PtySession, TerminalColor, input, maybe_write_failure_svg, write_asciicast_v2,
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
            scrollback: 128,
            record_cast: true,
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
    session.resize(24, 96).expect("resize down");
    assert!(
        session.wait_for_screen(Duration::from_secs(5), |screen| {
            screen.size() == (24, 96) && screen.contains("LATTE LENS")
        }),
        "24x96 viewport did not redraw:\n{}",
        session.screen().frame_dump()
    );
    session.resize(30, 120).expect("resize restore");
    assert!(
        session.wait_for_screen(Duration::from_secs(5), |screen| {
            screen.size() == (30, 120) && screen.contains("alpha.rs")
        }),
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
    for expected in [1000_u16, 1002, 1003, 1006, 1049, 2004] {
        assert!(
            report.modes.disabled_private_modes.contains(&expected),
            "expected ?{expected} to be disabled on exit: {:?}",
            report.modes
        );
    }
    assert_eq!(report.modes.kitty_keyboard_pushes, 1);
    assert_eq!(report.modes.kitty_keyboard_pops, 1);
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
