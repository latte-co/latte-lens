//! Shared headless terminal, VT100/TrueColor screen, mode ledger, and visual artifact test harness.
//!
//! Designed as a lightweight `[dev-dependencies]` crate housed in `latte-lens` and shared across
//! `latte-lens`, `latte-code`, and `continue-server`:
//!
//! - **Core (always enabled, cross-platform)**: [`TerminalEmulator`], [`TerminalScreen`],
//!   [`CellStyle`], [`TerminalColor`], [`TerminalModes`], [`input`] encoders, [`evidence`]
//!   `schema_version = 2` receipts, and [`visual`] zero-dependency TrueColor SVG / asciicast v2
//!   exporters.
//! - **Local PTY (`feature = "local-pty"`, Unix)**: [`PtySession`] with `/dev/tty` isolation,
//!   `Condvar` continuous draining, `resize` + `SIGWINCH`, and whole-process-group `killpg` cleanup.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod evidence;
pub mod input;
pub mod modes;
#[cfg(all(unix, feature = "local-pty"))]
pub mod pty;
pub mod screen;
pub mod visual;

pub use evidence::{
    CaseEvidence, CleanupReceipt, MAX_EVIDENCE_BYTES, SCHEMA_VERSION, bounded_tail,
    bounded_utf8_tail, encode_hex, maybe_write_failure_svg, write_failure_triage, write_json,
};
pub use modes::{ModeLeakError, TRACKED_PRIVATE_MODES, TerminalModes, TerminalModesSummary};
#[cfg(all(unix, feature = "local-pty"))]
pub use pty::{PtyExitReport, PtyOptions, PtySession, assert_process_group_gone, wait_until};
pub use screen::{
    BackgroundViolation, CellStyle, DEFAULT_SCROLLBACK, StyledRun, TerminalColor, TerminalEmulator,
    TerminalScreen,
};
pub use visual::{
    CastEvent, CastEventKind, ThemePreset, export_screen_png, find_chrome_binary,
    format_asciicast_v2, render_screen_html, render_screen_svg, resolve_cell_colors, resolve_color,
    write_asciicast_v2, write_screen_svg,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;

    #[test]
    fn screen_parses_truecolor_256_ansi16_wide_chars_and_modifiers() {
        let mut emulator = TerminalEmulator::new(5, 48);
        emulator.process(
            b"\x1b[1;3;4;38;2;200;168;130mOat\x1b[0m \
              \x1b[2;7;38;5;110;48;5;236mTag\x1b[0m \
              \x1b[31;102mA16\x1b[0m \
              A\xe7\x95\x8c\n\
              \x1b[2;6H\xe2\x94\x82\x1b[3;6H\xe2\x94\x82\x1b[4;6H\xe2\x94\x82",
        );
        let screen = emulator.screen();
        assert_eq!(screen.size(), (5, 48));
        assert_eq!(screen.rows_count(), 5);
        assert_eq!(screen.cols_count(), 48);
        assert!(screen.contains("A界"));
        assert_eq!(screen.count_occurrences("Oat"), 1);
        assert_eq!(screen.find("Tag"), Some((0, 4)));
        assert_eq!(screen.find_rows("Oat").len(), 1);
        assert!(screen.vertical_rule_columns("│┃").contains(&5));
        assert!(screen.row_has_cell(0, vt100::Cell::bold));
        assert!(!screen.row_has_cell(99, |_| true));
        assert!(screen.region_text(0, 0, 1, 3).contains("Oat"));
        assert!(screen.region_text(99, 0, 1, 1).is_empty());

        let (row, col, oat_styles) = screen.find_styled("Oat").expect("Oat styled");
        assert_eq!((row, col), (0, 0));
        assert_eq!(
            oat_styles[0],
            CellStyle {
                fg: TerminalColor::Rgb {
                    r: 200,
                    g: 168,
                    b: 130
                },
                bg: TerminalColor::Default,
                bold: true,
                dim: false,
                italic: true,
                underline: true,
                inverse: false,
            }
        );

        let (_, _, tag_styles) = screen.find_styled("Tag").expect("Tag styled");
        assert_eq!(tag_styles[0].fg, TerminalColor::Indexed { index: 110 });
        assert_eq!(tag_styles[0].bg, TerminalColor::Indexed { index: 236 });
        assert!(tag_styles[0].dim);
        assert!(tag_styles[0].inverse);

        let (_, _, a16_styles) = screen.find_styled("A16").expect("A16 styled");
        assert_eq!(a16_styles[0].fg, TerminalColor::Indexed { index: 1 });
        assert_eq!(a16_styles[0].bg, TerminalColor::Indexed { index: 10 });

        assert!(screen.find_styled("").is_none());
        assert!(screen.frame_dump().contains("screen 5x48"));
    }

    #[test]
    fn emulator_tracks_paired_modes_across_resize_and_snapshots_pre_exit_alt_screen() {
        let mut emulator = TerminalEmulator::new(4, 24);
        emulator.enable_recording();
        emulator.process(b"\x1b]0;title\x1b\\\x1bP+q544e\x1b\\");
        emulator.process(b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?2004h");
        emulator.process(b"\x1b[>1u\x1b[1;1HLATTE LENS");
        assert!(emulator.screen().is_alternate_screen());
        assert!(emulator.screen().bracketed_paste_enabled());
        assert!(emulator.modes().is_private_active(1049));
        assert_eq!(emulator.modes().kitty_depth(), 1);

        // Resize must keep the terminal-mode ledger intact and emit an asciicast resize event.
        emulator.resize(6, 30);
        assert_eq!(emulator.modes().kitty_depth(), 1);
        assert!(!emulator.modes().is_restored());
        emulator.process(b"\x1b[1;1HRESIZED_FRAME");

        // Split `?1049l` across chunks to test streaming scanner boundary handling.
        emulator
            .process(b"\x1b[<u\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?1049");
        emulator.process(b"l");
        emulator.finish_recording();

        assert!(emulator.modes().is_restored());
        assert!(emulator.modes().assert_restored(&[1000, 1049]).is_ok());
        assert_eq!(emulator.modes().summary().kitty_keyboard_depth, 0);
        assert!(
            emulator
                .last_alt_screen()
                .expect("pre-exit alt screen snapshot")
                .contains("RESIZED_FRAME")
        );
        assert!(emulator.export_screen().contains("RESIZED_FRAME"));
        assert!(
            emulator
                .cast_events()
                .iter()
                .any(|event| event.kind == CastEventKind::Resize && event.payload == "30x6")
        );
    }

    #[test]
    fn mode_leak_errors_identify_missing_disable_private_leak_and_kitty_stack() {
        let mut modes = TerminalModes::new();
        modes.set_private(9999, true); // untracked ignored
        assert!(modes.is_restored());

        let missing = modes
            .assert_restored(&[1000])
            .expect_err("missing required disable");
        assert!(missing.to_string().contains("?1000"));

        modes.set_private(1000, true);
        modes.set_private(1000, false);
        modes.set_private(2004, true);
        let leaked = modes
            .assert_restored(&[1000])
            .expect_err("leaked bracketed paste");
        assert!(leaked.to_string().contains("?2004"));

        modes.set_private(2004, false);
        modes.push_kitty();
        modes.push_kitty();
        modes.pop_kitty(1);
        let kitty_leak = modes
            .assert_restored(&[1000])
            .expect_err("leaked kitty stack");
        assert!(kitty_leak.to_string().contains("Kitty"));
        modes.pop_kitty(1);
        assert!(modes.assert_restored(&[1000]).is_ok());
    }

    #[test]
    fn foreground_only_canvas_assertion_catches_canvas_fill_and_permits_half_block_pixels() {
        let screen = TerminalScreen::from_bytes(
            b"\x1b[38;2;212;212;212mClean\x1b[0m\n\x1b[38;2;255;0;0;48;2;0;0;255m\xe2\x96\x80\x1b[0m",
            3,
            12,
        );
        assert!(
            screen
                .assert_no_canvas_background(|_, _, _, _| false, 0.0)
                .is_err()
        );
        assert!(
            screen
                .assert_no_canvas_background(|_, _, text, _| text == "▀", 0.0)
                .is_ok()
        );

        let filled = TerminalScreen::from_bytes(b"\x1b[48;2;12;10;9m\x1b[2J", 3, 12);
        let err = filled
            .assert_no_canvas_background(|_, _, text, _| text == "▀", 0.15)
            .expect_err("full canvas fill must fail");
        assert!(err.contains("canvas background invariant violated"));
    }

    #[test]
    fn input_encoders_emit_expected_escape_sequences() {
        assert_eq!(input::bracketed_paste("hi"), b"\x1b[200~hi\x1b[201~");
        assert_eq!(input::kitty_key(27, 0), b"\x1b[27u");
        assert_eq!(input::kitty_key(112, 5), b"\x1b[112;5u");
        assert_eq!(input::sgr_mouse_click(0, 0), b"\x1b[<0;1;1M\x1b[<0;1;1m");
        assert_eq!(
            input::sgr_mouse_double_click(1, 2),
            b"\x1b[<0;2;3M\x1b[<0;2;3m\x1b[<0;2;3M\x1b[<0;2;3m"
        );
        assert_eq!(
            input::sgr_mouse_drag(0, 1, 4, 1),
            b"\x1b[<0;1;2M\x1b[<32;5;2M\x1b[<0;5;2m"
        );
        assert_eq!(input::sgr_mouse_alt_move(3, 4), b"\x1b[<43;4;5M");
        assert_eq!(
            input::sgr_mouse_alt_click(3, 4),
            b"\x1b[<8;4;5M\x1b[<8;4;5m"
        );
        assert_eq!(input::sgr_mouse_scroll_up(2, 3), b"\x1b[<64;3;4M");
        assert_eq!(input::sgr_mouse_scroll_down(2, 3), b"\x1b[<65;3;4M");
    }

    #[test]
    fn visual_svg_html_asciicast_and_evidence_triage_exports_succeed() {
        assert_eq!(
            ThemePreset::parse("latte-dark"),
            Some(ThemePreset::LatteDark)
        );
        assert_eq!(ThemePreset::parse("latte-tui"), Some(ThemePreset::LatteTui));
        assert_eq!(
            ThemePreset::parse("continue-dark"),
            Some(ThemePreset::ContinueDark)
        );
        assert_eq!(ThemePreset::parse("unknown"), None);
        assert_eq!(ThemePreset::LatteDark.as_str(), "latte-dark");
        assert_eq!(ThemePreset::LatteTui.as_str(), "latte-tui");
        assert_eq!(ThemePreset::ContinueDark.as_str(), "continue-dark");

        // Cover ansi16, 6x6x6 cube, grayscale ramp, and RGB resolution.
        assert_eq!(
            resolve_color(
                TerminalColor::Indexed { index: 232 },
                ThemePreset::LatteDark,
                true
            ),
            "#080808"
        );
        assert_eq!(
            resolve_color(
                TerminalColor::Indexed { index: 196 },
                ThemePreset::LatteDark,
                true
            ),
            "#ff0000"
        );
        assert_eq!(
            resolve_color(
                TerminalColor::Indexed { index: 2 },
                ThemePreset::LatteTui,
                true
            ),
            "#6bb87a"
        );

        let screen = TerminalScreen::from_bytes(
            b"\x1b[1;3;4;38;2;200;168;130m<Oat & \"Lens\">\x1b[0m \xe7\x95\x8c\n\
              \x1b[7;2mInv\x1b[0m",
            3,
            30,
        );
        for preset in [
            ThemePreset::LatteDark,
            ThemePreset::LatteTui,
            ThemePreset::ContinueDark,
        ] {
            let svg = render_screen_svg(&screen, preset, Some("smoke"));
            assert!(svg.starts_with("<svg "));
            assert!(svg.contains("&lt;Oat &amp; &quot;Lens&quot;&gt;"));
            assert!(svg.contains("#c8a882"));
            assert!(svg.contains("font-weight=\"700\""));
            assert!(svg.contains("font-style=\"italic\""));
            assert!(svg.contains("text-decoration=\"underline\""));
            assert!(svg.contains("opacity=\"0.62\""));
            assert!(svg.contains("<rect "));
        }
        let html = render_screen_html(&screen, ThemePreset::LatteTui, Some("smoke"), true);
        assert!(html.contains("#181818"));
        assert!(html.contains("titlebar"));
        let html_no_chrome = render_screen_html(&screen, ThemePreset::ContinueDark, None, false);
        assert!(!html_no_chrome.contains("<div class=\"titlebar\">"));

        let cast = format_asciicast_v2(
            30,
            3,
            &[
                CastEvent {
                    elapsed_seconds: 0.01,
                    kind: CastEventKind::Output,
                    payload: "hello".to_owned(),
                },
                CastEvent {
                    elapsed_seconds: 0.2,
                    kind: CastEventKind::Resize,
                    payload: "80x24".to_owned(),
                },
            ],
            ThemePreset::ContinueDark,
            Some("demo"),
            Some(1_700_000_000),
        );
        let lines: Vec<&str> = cast.lines().collect();
        assert_eq!(lines.len(), 3);
        let header: serde_json::Value = serde_json::from_str(lines[0]).expect("valid json header");
        assert_eq!(header["version"], 2);
        assert_eq!(header["width"], 30);
        assert_eq!(header["height"], 3);
        assert_eq!(header["theme"]["bg"], "#161514");

        let temp = tempfile::tempdir().expect("tempdir");
        let cast_path = temp.path().join("nested").join("demo.cast");
        write_asciicast_v2(&cast_path, 30, 3, &[], ThemePreset::LatteDark, Some("demo"))
            .expect("write cast");
        assert!(cast_path.is_file());

        let evidence = CaseEvidence {
            schema_version: SCHEMA_VERSION,
            case_id: "sample-case".to_owned(),
            status: "failed".to_owned(),
            terminal_bytes: 128,
            assertions: vec!["step 1".to_owned()],
            terminal_modes: TerminalModes::new().summary(),
            screen: bounded_utf8_tail(&screen.text()),
            terminal_tail_hex: encode_hex(bounded_tail(b"\x1b[0m")),
            failure_kind: Some("screen_convergence".to_owned()),
            failure: Some("timed out".to_owned()),
            visual_artifacts: BTreeMap::new(),
        };
        let svg_path = write_failure_triage(
            temp.path(),
            "sample-case",
            &screen,
            ThemePreset::LatteDark,
            &evidence,
        )
        .expect("write failure triage");
        assert!(svg_path.is_file());
        assert!(temp.path().join("sample-case.json").is_file());
        assert_eq!(encode_hex(&[0x0a, 0xff]), "0aff");

        // Verify explicit missing chrome binary returns NotFound cleanly.
        let missing = Path::new("/nonexistent/chrome-binary-for-latte-term-test");
        assert!(find_chrome_binary(Some(missing)).is_none());
        let png_err = export_screen_png(
            &screen,
            &temp.path().join("out.png"),
            ThemePreset::LatteDark,
            None,
            true,
            Some(missing),
        )
        .expect_err("missing chrome must fail cleanly");
        assert_eq!(png_err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn utf8_stream_decoder_handles_split_invalid_and_truncated_sequences() {
        let mut emulator = TerminalEmulator::new(2, 16);
        emulator.enable_recording();
        let bytes = "A界🙂".as_bytes();
        for chunk in bytes.chunks(1) {
            emulator.process(chunk);
        }
        // Invalid byte followed by an incomplete trailing multibyte prefix flushed on EOF.
        emulator.process(&[0xff, 0xe4, 0xb8]);
        emulator.finish_recording();
        assert!(emulator.screen().contains("A界🙂"));
        let joined: String = emulator
            .cast_events()
            .iter()
            .map(|e| e.payload.as_str())
            .collect();
        assert!(joined.starts_with("A界🙂"));
        assert!(joined.contains(char::REPLACEMENT_CHARACTER));
    }

    #[test]
    fn screen_and_evidence_edge_cases_are_bounded_and_safe() {
        let screen = TerminalScreen::from_bytes(b"\x1b[?25lhi'there\x01", 1, 16);
        assert!(!screen.cursor_visible());
        assert_eq!(screen.cursor_position().0, 0);
        assert!(screen.cell(0, 0).is_some());
        assert_eq!(screen.row(0), "hi'there");
        assert!(screen.vertical_rule_columns("│").is_empty());
        assert!(screen.styled_runs(99).is_empty());

        let svg_no_title = render_screen_svg(&screen, ThemePreset::LatteDark, None);
        assert!(svg_no_title.contains("&#39;"));

        // Verify bounded_utf8_tail respects UTF-8 boundaries when exceeding MAX_EVIDENCE_BYTES.
        let oversized = "界".repeat((MAX_EVIDENCE_BYTES / 3) + 10);
        let bounded = bounded_utf8_tail(&oversized);
        assert!(bounded.len() <= MAX_EVIDENCE_BYTES);
        assert!(bounded.ends_with('界'));
        assert_eq!(bounded_tail(oversized.as_bytes()).len(), MAX_EVIDENCE_BYTES);

        let temp = tempfile::tempdir().expect("tempdir");
        let evidence_no_kind = CaseEvidence {
            schema_version: SCHEMA_VERSION,
            case_id: "no-kind".to_owned(),
            status: "failed".to_owned(),
            terminal_bytes: 4,
            assertions: vec![],
            terminal_modes: TerminalModes::new().summary(),
            screen: String::new(),
            terminal_tail_hex: String::new(),
            failure_kind: None,
            failure: None,
            visual_artifacts: BTreeMap::new(),
        };
        let svg_path = write_failure_triage(
            temp.path(),
            "no-kind",
            &screen,
            ThemePreset::LatteTui,
            &evidence_no_kind,
        )
        .expect("write triage without kind");
        assert!(svg_path.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn export_screen_png_executes_isolated_chrome_and_handles_failure() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().expect("tempdir");
        let screen = TerminalScreen::from_bytes(b"PNG_TEST", 2, 16);

        // 1. Fake Chrome stub that extracts `--screenshot=<path>` and writes a dummy PNG file.
        let ok_stub = temp.path().join("fake-chrome-ok");
        fs::write(
            &ok_stub,
            "#!/bin/sh\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --screenshot=*) out=${arg#--screenshot=}; printf 'PNG' > \"$out\" ;;\n  esac\ndone\nexit 0\n",
        )
        .expect("write ok stub");
        fs::set_permissions(&ok_stub, fs::Permissions::from_mode(0o755)).expect("chmod");
        let png_out = temp.path().join("nested").join("shot.png");
        export_screen_png(
            &screen,
            &png_out,
            ThemePreset::LatteDark,
            Some("stub"),
            true,
            Some(&ok_stub),
        )
        .expect("stub png export succeeds");
        assert_eq!(fs::read(&png_out).expect("read png"), b"PNG");

        // 2. Failing Chrome stub returns an io::Error cleanly.
        let fail_stub = temp.path().join("fake-chrome-fail");
        fs::write(&fail_stub, "#!/bin/sh\necho boom >&2\nexit 1\n").expect("write fail stub");
        fs::set_permissions(&fail_stub, fs::Permissions::from_mode(0o755)).expect("chmod");
        let err = export_screen_png(
            &screen,
            &temp.path().join("fail.png"),
            ThemePreset::LatteDark,
            None,
            false,
            Some(&fail_stub),
        )
        .expect_err("failing chrome must return error");
        assert!(err.to_string().contains("boom"));
        let _ = find_chrome_binary(None);
    }

    #[cfg(all(unix, feature = "local-pty"))]
    #[test]
    fn pty_session_drives_io_resize_modes_and_reaps_descendant_process_group() {
        use std::fs;
        use std::process::Command;
        use std::time::Duration;

        // Invalid dimensions fail closed before spawning.
        let zero_err = PtySession::spawn_with_size(Command::new("/bin/sh"), 0, 80)
            .err()
            .expect("zero rows must fail");
        assert_eq!(zero_err.kind(), std::io::ErrorKind::InvalidInput);

        // 1. Clean interactive PTY exit exercising mouse, paste, resize, growth, and modes.
        // Use strictly POSIX `stty -echo` + `read -r` so Ubuntu's `/bin/sh` (`dash`) works identically.
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "stty -echo; printf '\\033[?1049h\\033[?1000h\\033[>1uREADY_PTY'; \
             IFS= read -r _done; \
             printf '\\033[<u\\033[?1000l\\033[?1049l'",
        ]);
        let mut session = PtySession::spawn_with_options(
            cmd,
            PtyOptions {
                rows: 10,
                cols: 40,
                scrollback: 64,
                record_cast: true,
            },
        )
        .expect("spawn sh pty");
        assert!(session.pid() > 0);
        assert!(session.wait_for_output(b"", Duration::from_millis(10)));
        assert!(session.wait_for_screen_text(&["READY_PTY"], &["MISSING"], Duration::from_secs(5)));
        assert!(!session.wait_for_screen_text(&["NEVER_VISIBLE"], &[], Duration::from_millis(25)));
        assert!(!session.wait_for_output(b"NEVER_BYTES", Duration::from_millis(25)));
        let current_len = session.output().len();
        assert!(!session.wait_for_growth(current_len + 100, Duration::from_millis(25)));
        assert!(session.is_running().expect("is_running"));

        // Exercise resize validation, live resize, paste, and all SGR mouse helpers.
        assert!(session.resize(0, 40).is_err());
        session.resize(12, 50).expect("resize pty");
        session.paste_bracketed("abc").expect("paste");
        session.click(1, 1).expect("click");
        session.double_click(1, 1).expect("double_click");
        session.drag(1, 1, 3, 1).expect("drag");
        session.alt_move(2, 2).expect("alt_move");
        session.alt_click(2, 2).expect("alt_click");
        session.scroll_up(2, 2).expect("scroll_up");
        session.scroll_down(2, 2).expect("scroll_down");
        assert!(!session.cast_events().is_empty());
        assert!(session.export_screen().contains("READY_PTY"));

        session.capture_pre_quit_screen();
        session.write(b"Q\n").expect("write quit line");
        let report = session.finish(Duration::from_secs(5)).expect("clean exit");
        assert!(report.status.success());
        assert!(report.modes.restored);
        assert!(report.cleanup.process_group_reaped);
        assert!(report.final_screen.contains("READY_PTY"));

        // 2. Default spawn + SIGINT + finish timeout forced termination path.
        let mut sleeper = Command::new("/bin/sh");
        sleeper.args(["-c", "trap '' INT; printf 'SLEEPING'; sleep 30"]);
        let timeout_session = PtySession::spawn(sleeper).expect("default spawn");
        let timeout_pgid = timeout_session.process_group();
        assert!(timeout_session.wait_for_output(b"SLEEPING", Duration::from_secs(5)));
        timeout_session.send_sigint().expect("send sigint");
        let timeout_err = timeout_session
            .finish(Duration::from_millis(50))
            .expect_err("sleeping child must time out");
        assert_eq!(timeout_err.kind(), std::io::ErrorKind::TimedOut);
        assert_process_group_gone(timeout_pgid, Duration::from_secs(3));

        // 3. Forced Drop teardown kills both direct child AND sleeping descendant in same pgid.
        let temp = tempfile::tempdir().expect("tempdir");
        let pid_file = temp.path().join("descendant.pid");
        let mut spawn_descendant = Command::new("/bin/sh");
        spawn_descendant.args([
            "-c",
            &format!(
                "sleep 60 & echo $! > '{}'; printf 'DESCENDANT_READY'; sleep 60",
                pid_file.display()
            ),
        ]);
        let session = PtySession::spawn_with_size(spawn_descendant, 10, 40).expect("spawn");
        let pgid = session.process_group();
        assert!(session.wait_for_output(b"DESCENDANT_READY", Duration::from_secs(5)));
        let descendant_pid: i32 = fs::read_to_string(&pid_file)
            .expect("read pid file")
            .trim()
            .parse()
            .expect("parse pid");
        drop(session);
        assert_process_group_gone(pgid, Duration::from_secs(3));
        assert!(
            matches!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(descendant_pid), None),
                Err(nix::errno::Errno::ESRCH)
            ),
            "descendant {descendant_pid} must be terminated on Drop"
        );
    }
}
