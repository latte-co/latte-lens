use super::{TRACKED_PRIVATE_MODES, TerminalModes};
use crate::screen::TerminalEmulator;

/// Feeds `chunks` through a fresh emulator and returns the resulting mode ledger.
fn modes_after(chunks: &[&[u8]]) -> TerminalModes {
    let mut emulator = TerminalEmulator::with_scrollback(4, 20, 8);
    for chunk in chunks {
        emulator.process(chunk);
    }
    emulator.modes().clone()
}

#[test]
fn scanner_matches_vte_for_restarted_and_aborted_csi_sequences() {
    // ESC inside a CSI aborts it and starts the next sequence.
    let modes = modes_after(&[b"\x1b[?1\x1b[?1000h"]);
    assert!(modes.is_private_active(1000));
    assert!(!modes.is_private_active(1049));

    // ESC ESC restarts the escape instead of cancelling it.
    assert!(modes_after(&[b"\x1b\x1b[?1049h"]).is_private_active(1049));

    // CAN and SUB abort the pending sequence entirely.
    for abort in [0x18_u8, 0x1a] {
        let mut bytes = vec![0x1b, b'[', b'?', b'1', b'0', b'4', b'9'];
        bytes.push(abort);
        bytes.extend_from_slice(b"\x1b[?1000h");
        let modes = modes_after(&[&bytes]);
        assert!(
            !modes.is_private_active(1049),
            "CAN/SUB byte {abort:#04x} must abort the CSI"
        );
        assert!(
            modes.is_private_active(1000),
            "CAN/SUB byte {abort:#04x} must not cancel the following CSI"
        );
    }
}

#[test]
fn scanner_ignores_noise_inside_csi_parameters_like_vte() {
    // C0 controls are executed and DEL or non-ASCII bytes are dropped: none becomes a parameter byte.
    for noise in [0x00_u8, 0x0a, 0x1f, 0x7f, 0x9b, 0xff] {
        let mut bytes = Vec::from(&b"\x1b[?10"[..]);
        bytes.push(noise);
        bytes.extend_from_slice(b"49h");
        assert!(
            modes_after(&[&bytes]).is_private_active(1049),
            "noise byte {noise:#04x} must not split the parameter"
        );
    }

    // `vte` keeps `:` sub-parameters attached to their parent, and vt100 only toggles bare modes.
    assert!(!modes_after(&[b"\x1b[?1049:1h"]).is_private_active(1049));

    // An intermediate or a private marker after a parameter makes `vte` drop the entire sequence,
    // including valid parameters that appeared earlier in the same CSI.
    assert!(!modes_after(&[b"\x1b[?1049$h"]).is_private_active(1049));
    assert!(!modes_after(&[b"\x1b[?1049;1$h"]).is_private_active(1049));
    assert!(!modes_after(&[b"\x1b[?1049;1?2h"]).is_private_active(1049));
    assert!(!modes_after(&[b"\x1b[1?1049h"]).is_private_active(1049));
    assert_eq!(
        modes_after(&[b"\x1b[>1$u"]).summary().kitty_keyboard_pushes,
        0
    );
    assert_eq!(modes_after(&[b"\x1b[>1u\x1b[<1$u"]).kitty_depth(), 1);
}

#[test]
fn scanner_ends_osc_and_dcs_strings_like_vte() {
    // An unterminated OSC is closed by the next ESC, which also starts the following sequence.
    let modes = modes_after(&[b"\x1b[?1049h\x1b]0;title\x1b[?1049l"]);
    assert!(
        modes.is_restored(),
        "ESC must end an OSC without waiting for a backslash: {modes:?}"
    );

    // CAN and SUB abort a string just like they abort a CSI.
    let modes = modes_after(&[b"\x1b]0;title\x18\x1b[?2004h"]);
    assert!(modes.is_private_active(2004));

    // OSC may end with BEL, and `ESC \` (ST) ends any string.
    let modes = modes_after(&[
        b"\x1b]0;title\x07\x1b[?1000h",
        b"\x1bP+q544e\x1b\\\x1b[?1002h",
    ]);
    assert!(modes.is_private_active(1000));
    assert!(modes.is_private_active(1002));

    // DCS, SOS, PM, and APC bodies swallow everything up to the next ESC.
    for introducer in *b"PX^_" {
        let modes = modes_after(&[
            &[0x1b, introducer],
            b"payload ; [ ? 1006 h text",
            b"\x1b[?1006h",
        ]);
        assert!(
            modes.is_private_active(1006),
            "introducer {introducer:?} must not hide the following CSI"
        );
        assert!(
            !modes.is_private_active(1049),
            "introducer {introducer:?} body must stay inside the string"
        );
    }
}

#[test]
fn scanner_tracks_every_private_mode_crossterm_toggles() {
    assert!(TRACKED_PRIVATE_MODES.contains(&1015));

    // crossterm 0.29 `EnableMouseCapture` followed by `DisableMouseCapture`.
    let enable = b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1015h\x1b[?1006h";
    let disable = b"\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l";
    let enabled = modes_after(&[enable]);
    for mode in [1000, 1002, 1003, 1015, 1006] {
        assert!(enabled.is_private_active(mode), "?{mode} must be tracked");
    }
    assert!(!enabled.is_restored());

    let restored = modes_after(&[enable, disable]);
    assert!(restored.is_restored());
    assert!(
        restored
            .assert_restored(&[1000, 1002, 1003, 1015, 1006])
            .is_ok()
    );
}

#[test]
fn scanner_counts_kitty_pushes_and_pops_but_not_queries_or_sets() {
    // `CSI ? u` queries the protocol and `CSI = flags;mode u` overwrites the top frame.
    let modes = modes_after(&[b"\x1b[?u\x1b[>1u\x1b[=1;1u"]);
    assert_eq!(modes.summary().kitty_keyboard_pushes, 1);
    assert_eq!(modes.kitty_depth(), 1);

    // `CSI < number u` pops `number` frames.
    let modes = modes_after(&[b"\x1b[>1u\x1b[>1u\x1b[<2u"]);
    assert_eq!(modes.summary().kitty_keyboard_pops, 2);
    assert_eq!(modes.kitty_depth(), 0);

    // Popping past the bottom saturates instead of underflowing.
    assert_eq!(modes_after(&[b"\x1b[<5u"]).kitty_depth(), 0);
}

#[test]
fn scanner_handles_sequences_split_across_every_byte_boundary() {
    let bytes = b"\x1b[?1049h\x1b]0;ti\x18\x1b[?10\n49l\x1b[>1u\x1b[<u";
    let mut emulator = TerminalEmulator::with_scrollback(4, 20, 8);
    for byte in bytes {
        emulator.process(&[*byte]);
    }

    let modes = emulator.modes();
    assert!(
        modes.is_restored(),
        "ledger after byte-wise input: {modes:?}"
    );
    assert!(modes.was_private_disabled(1049));
    assert!(
        emulator.last_alt_screen().is_some(),
        "the pre-exit alternate-screen snapshot must survive a split `?1049l`"
    );
}
