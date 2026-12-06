//! Paired terminal-mode lifecycle ledger for DEC private modes and Kitty keyboard stacks.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// DEC private modes whose enable/disable transitions must be paired on clean exit.
pub const TRACKED_PRIVATE_MODES: &[u16] = &[1049, 1000, 1002, 1003, 1006, 2004];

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
    Csi,
    Osc,
    StringSeq,
    Charset,
}

/// Streaming ANSI/CSI scanner that updates [`TerminalModes`] across arbitrary byte chunks.
#[derive(Clone, Debug)]
pub(crate) struct ModeScanner {
    state: ScanState,
    buffer: Vec<u8>,
    saw_esc_in_string: bool,
    modes: TerminalModes,
}

impl ModeScanner {
    pub(crate) fn new() -> Self {
        Self {
            state: ScanState::Ground,
            buffer: Vec::with_capacity(32),
            saw_esc_in_string: false,
            modes: TerminalModes::new(),
        }
    }

    pub(crate) const fn modes(&self) -> &TerminalModes {
        &self.modes
    }

    /// Advances the scanner by one byte and returns an optional alt-screen transition event.
    pub(crate) fn feed_byte(&mut self, byte: u8) -> Option<ModeEvent> {
        match self.state {
            ScanState::Ground => {
                if byte == 0x1b {
                    self.state = ScanState::Escape;
                }
                None
            }
            ScanState::Escape => {
                match byte {
                    b'[' => {
                        self.buffer.clear();
                        self.state = ScanState::Csi;
                    }
                    b']' => {
                        self.saw_esc_in_string = false;
                        self.state = ScanState::Osc;
                    }
                    b'P' | b'_' | b'^' | b'X' => {
                        self.saw_esc_in_string = false;
                        self.state = ScanState::StringSeq;
                    }
                    b'(' | b')' | b'*' | b'+' => {
                        self.state = ScanState::Charset;
                    }
                    _ => {
                        self.state = ScanState::Ground;
                    }
                }
                None
            }
            ScanState::Charset => {
                self.state = ScanState::Ground;
                None
            }
            ScanState::Osc | ScanState::StringSeq => {
                if self.saw_esc_in_string {
                    if byte == b'\\' {
                        self.saw_esc_in_string = false;
                        self.state = ScanState::Ground;
                    } else {
                        self.saw_esc_in_string = byte == 0x1b;
                    }
                } else if byte == 0x07 && self.state == ScanState::Osc {
                    self.state = ScanState::Ground;
                } else if byte == 0x1b {
                    self.saw_esc_in_string = true;
                }
                None
            }
            ScanState::Csi => {
                if self.buffer.len() < 128 {
                    self.buffer.push(byte);
                }
                if (0x40..=0x7e).contains(&byte) {
                    let event = self.handle_csi();
                    self.buffer.clear();
                    self.state = ScanState::Ground;
                    return event;
                }
                None
            }
        }
    }

    fn handle_csi(&mut self) -> Option<ModeEvent> {
        let (&final_byte, params) = self.buffer.split_last()?;
        let raw = std::str::from_utf8(params).ok()?;
        let (prefix, body) = match raw.as_bytes().first().copied() {
            Some(b'?' | b'>' | b'<' | b'!' | b'=') => (&raw[..1], &raw[1..]),
            _ => ("", raw),
        };

        let mut transition = None;
        match (prefix, final_byte) {
            ("?", b'h' | b'l') => {
                let enabled = final_byte == b'h';
                for part in body.split(';') {
                    if let Ok(mode) = part.parse::<u16>() {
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
            }
            (">", b'u') => {
                self.modes.push_kitty();
            }
            ("<", b'u') => {
                let count = body
                    .split(';')
                    .next()
                    .and_then(|part| part.parse::<usize>().ok())
                    .unwrap_or(1);
                self.modes.pop_kitty(count);
            }
            _ => {}
        }
        transition
    }
}
