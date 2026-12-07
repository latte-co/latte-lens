//! Paired terminal-mode lifecycle ledger for DEC private modes and Kitty keyboard stacks.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// DEC private modes whose enable/disable transitions must be paired on clean exit.
///
/// Keep this list identical to `TRACKED_PRIVATE_MODES` in `scripts/e2e/terminal.py`.
pub const TRACKED_PRIVATE_MODES: &[u16] = &[1049, 1000, 1002, 1003, 1015, 1006, 2004];

/// Serializable summary of terminal mode transitions observed during a session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalModesSummary {
    /// Tracked DEC private modes enabled at any point during the session.
    pub enabled_private_modes: Vec<u16>,
    /// Tracked DEC private modes disabled at any point during the session.
    pub disabled_private_modes: Vec<u16>,
    /// Tracked DEC private modes still active at the time of inspection.
    pub active_private_modes: Vec<u16>,
    /// Total Kitty keyboard enhancement stack pushes (`CSI >...u`).
    pub kitty_keyboard_pushes: usize,
    /// Total Kitty keyboard enhancement stack pops (`CSI <...u`).
    pub kitty_keyboard_pops: usize,
    /// Remaining unpopped Kitty keyboard stack depth.
    pub kitty_keyboard_depth: usize,
    /// Whether every enabled private mode and Kitty keyboard push has been restored.
    pub restored: bool,
}

/// Lifecycle ledger tracking DEC private modes and Kitty keyboard enhancement flags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalModes {
    enabled_ever: BTreeSet<u16>,
    disabled_ever: BTreeSet<u16>,
    active_private: BTreeSet<u16>,
    kitty_pushes: usize,
    kitty_pops: usize,
    kitty_depth: usize,
}

impl TerminalModes {
    /// Creates an empty terminal mode ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a DEC private mode toggle (`CSI ?<mode>h` / `CSI ?<mode>l`).
    pub fn set_private(&mut self, mode: u16, enabled: bool) {
        if !TRACKED_PRIVATE_MODES.contains(&mode) {
            return;
        }
        if enabled {
            self.enabled_ever.insert(mode);
            self.active_private.insert(mode);
        } else {
            self.disabled_ever.insert(mode);
            self.active_private.remove(&mode);
        }
    }

    /// Records a Kitty keyboard enhancement push (`CSI >...u`).
    pub fn push_kitty(&mut self) {
        self.kitty_pushes = self.kitty_pushes.saturating_add(1);
        self.kitty_depth = self.kitty_depth.saturating_add(1);
    }

    /// Records a Kitty keyboard enhancement pop (`CSI <...u`).
    pub fn pop_kitty(&mut self, count: usize) {
        let steps = count.max(1);
        self.kitty_pops = self.kitty_pops.saturating_add(steps);
        self.kitty_depth = self.kitty_depth.saturating_sub(steps);
    }

    /// Returns whether a tracked private mode is currently active.
    #[must_use]
    pub fn is_private_active(&self, mode: u16) -> bool {
        self.active_private.contains(&mode)
    }

    /// Returns whether a tracked private mode was disabled at least once.
    #[must_use]
    pub fn was_private_disabled(&self, mode: u16) -> bool {
        self.disabled_ever.contains(&mode)
    }

    /// Returns all tracked DEC private modes still active.
    #[must_use]
    pub fn leaked_private_modes(&self) -> Vec<u16> {
        self.active_private.iter().copied().collect()
    }

    /// Returns the remaining Kitty keyboard enhancement stack depth.
    #[must_use]
    pub const fn kitty_depth(&self) -> usize {
        self.kitty_depth
    }

    /// Returns `true` when no tracked DEC private modes or Kitty stack frames leaked.
    #[must_use]
    pub fn is_restored(&self) -> bool {
        self.active_private.is_empty() && self.kitty_depth == 0
    }

    /// Produces a deterministic serializable summary for evidence receipts.
    #[must_use]
    pub fn summary(&self) -> TerminalModesSummary {
        TerminalModesSummary {
            enabled_private_modes: self.enabled_ever.iter().copied().collect(),
            disabled_private_modes: self.disabled_ever.iter().copied().collect(),
            active_private_modes: self.active_private.iter().copied().collect(),
            kitty_keyboard_pushes: self.kitty_pushes,
            kitty_keyboard_pops: self.kitty_pops,
            kitty_keyboard_depth: self.kitty_depth,
            restored: self.is_restored(),
        }
    }

    /// Verifies that every enabled mode and Kitty push was paired with a restore sequence.
    ///
    /// # Errors
    /// Returns a human-readable diagnostic describing any leaked modes or required
    /// modes that were never disabled.
    pub fn assert_restored(&self, required_disabled: &[u16]) -> Result<(), ModeLeakError> {
        for &mode in required_disabled {
            if !self.was_private_disabled(mode) {
                return Err(ModeLeakError::MissingRequiredDisable { mode });
            }
        }
        let leaked = self.leaked_private_modes();
        if !leaked.is_empty() {
            return Err(ModeLeakError::LeakedPrivateModes { modes: leaked });
        }
        if self.kitty_depth != 0 {
            return Err(ModeLeakError::LeakedKittyKeyboard {
                pushes: self.kitty_pushes,
                pops: self.kitty_pops,
                depth: self.kitty_depth,
            });
        }
        Ok(())
    }
}

/// Failure returned when terminal modes were not restored cleanly before exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeLeakError {
    /// A mode expected to be explicitly disabled before exit was never disabled.
    MissingRequiredDisable {
        /// The DEC private mode number (for example `1000` or `1049`).
        mode: u16,
    },
    /// One or more tracked DEC private modes remained enabled after exit.
    LeakedPrivateModes {
        /// Sorted list of leaked DEC private mode numbers.
        modes: Vec<u16>,
    },
    /// Kitty keyboard enhancement flags were pushed without matching pops.
    LeakedKittyKeyboard {
        /// Number of pushes observed.
        pushes: usize,
        /// Number of pops observed.
        pops: usize,
        /// Remaining stack depth.
        depth: usize,
    },
}

impl fmt::Display for ModeLeakError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingRequiredDisable { mode } => {
                write!(
                    f,
                    "expected DEC private mode ?{mode} to be disabled on exit"
                )
            }
            Self::LeakedPrivateModes { modes } => {
                let list = modes
                    .iter()
                    .map(|mode| format!("?{mode}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "terminal private modes remained active after exit: {list}"
                )
            }
            Self::LeakedKittyKeyboard {
                pushes,
                pops,
                depth,
            } => write!(
                f,
                "Kitty keyboard enhancement stack was not popped on exit (pushes={pushes}, pops={pops}, depth={depth})"
            ),
        }
    }
}

impl std::error::Error for ModeLeakError {}

#[cfg(test)]
mod tests;

/// Escape-sequence event emitted by [`ModeScanner`] for synchronization with a VT parser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModeEvent {
    /// Entering alternate screen (`?1049h`).
    EnterAltScreen,
    /// Leaving alternate screen (`?1049l`).
    LeaveAltScreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanState {
    Ground,
    Escape,
    /// After `ESC` plus one or more intermediate bytes (`0x20..=0x2f`), for example `ESC ( B`.
    EscapeIntermediate,
    Csi,
    Osc,
    /// DCS, SOS, PM, and APC strings, which `vte` treats alike: the body is swallowed whole.
    StringSeq,
}

/// Longest CSI parameter string kept before the final byte; longer sequences are malformed.
const MAX_CSI_PARAMETER_BYTES: usize = 128;

/// Streaming ANSI/CSI scanner that updates [`TerminalModes`] across arbitrary byte chunks.
///
/// The state machine mirrors `vte`, the parser behind the `vt100` screen, so the ledger agrees with
/// the emulated screen about which sequences took effect. Notably: `ESC` inside a CSI abandons it,
/// CAN/SUB abort any pending sequence, `ESC` ends OSC/DCS strings, and C0 controls inside CSI
/// parameters are executed rather than collected.
#[derive(Clone, Debug)]
pub(crate) struct ModeScanner {
    state: ScanState,
    buffer: Vec<u8>,
    modes: TerminalModes,
}

impl ModeScanner {
    pub(crate) fn new() -> Self {
        Self {
            state: ScanState::Ground,
            buffer: Vec::with_capacity(32),
            modes: TerminalModes::new(),
        }
    }

    pub(crate) const fn modes(&self) -> &TerminalModes {
        &self.modes
    }

    /// Advances the scanner by one byte and returns an optional alt-screen transition event.
    pub(crate) fn feed_byte(&mut self, byte: u8) -> Option<ModeEvent> {
        match byte {
            // `vte` executes CAN/SUB in every state and drops whatever sequence was pending.
            0x18 | 0x1a => {
                self.state = ScanState::Ground;
                return None;
            }
            // `vte` treats `ESC` as "escape now": it also abandons a CSI or string sequence.
            0x1b => {
                self.state = ScanState::Escape;
                return None;
            }
            _ => {}
        }
        match self.state {
            ScanState::Ground => None,
            ScanState::Escape => {
                match byte {
                    0x20..=0x2f => self.state = ScanState::EscapeIntermediate,
                    b'P' | b'X' | b'^' | b'_' => self.state = ScanState::StringSeq,
                    b'[' => {
                        self.buffer.clear();
                        self.state = ScanState::Csi;
                    }
                    b']' => self.state = ScanState::Osc,
                    // C0 controls, DEL, and non-ASCII bytes neither dispatch nor leave the state.
                    0x00..=0x1f | 0x7f..=0xff => {}
                    _ => self.state = ScanState::Ground,
                }
                None
            }
            ScanState::EscapeIntermediate => {
                match byte {
                    0x20..=0x2f | 0x00..=0x1f | 0x7f..=0xff => {}
                    _ => self.state = ScanState::Ground,
                }
                None
            }
            ScanState::Osc => {
                if byte == 0x07 {
                    self.state = ScanState::Ground;
                }
                None
            }
            ScanState::StringSeq => None,
            ScanState::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    let event = self.handle_csi(byte);
                    self.state = ScanState::Ground;
                    return event;
                }
                // Controls, DEL, and non-ASCII bytes never become parameter bytes.
                if (0x20..0x7f).contains(&byte) && self.buffer.len() < MAX_CSI_PARAMETER_BYTES {
                    self.buffer.push(byte);
                }
                None
            }
        }
    }

    fn handle_csi(&mut self, final_byte: u8) -> Option<ModeEvent> {
        let raw = std::str::from_utf8(&self.buffer).ok()?;
        let (prefix, body) = match raw.as_bytes().first() {
            Some(b'?' | b'>' | b'<' | b'=') => (&raw[..1], &raw[1..]),
            _ => ("", raw),
        };
        // Any intermediate byte (`0x20..=0x2f`) or second private marker (`<=>?`) changes the CSI
        // dispatch signature or enters `vte`'s ignore state, so drop the entire sequence.
        if !body
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b';' | b':'))
        {
            return None;
        }

        let mut transition = None;
        match (prefix, final_byte) {
            ("?", b'h' | b'l') => {
                let enabled = final_byte == b'h';
                for part in body.split(';') {
                    let Some(mode) = parse_parameter(part) else {
                        continue;
                    };
                    self.modes.set_private(mode, enabled);
                    if mode == 1049 {
                        transition = Some(if enabled {
                            ModeEvent::EnterAltScreen
                        } else {
                            ModeEvent::LeaveAltScreen
                        });
                    }
                }
            }
            (">", b'u') => {
                self.modes.push_kitty();
            }
            ("<", b'u') => {
                let count = body
                    .split(';')
                    .next()
                    .and_then(parse_parameter)
                    .unwrap_or(1);
                self.modes.pop_kitty(count);
            }
            _ => {}
        }
        transition
    }
}

/// Parses one bare CSI parameter, rejecting empty tokens and `:` sub-parameters.
///
/// `vte` keeps `a:b` attached to `a`, and `vt100` only toggles a mode for a bare `[mode]`, so
/// `CSI ?1049:1h` must not be mistaken for `CSI ?1049h`.
fn parse_parameter<T: std::str::FromStr>(part: &str) -> Option<T> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}
