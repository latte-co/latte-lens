//! Deterministic keyboard, bracketed-paste, and SGR 1006 mouse input encoders.

/// Control-C byte (`0x03`).
pub const CTRL_C: &[u8] = b"\x03";
/// Control-D byte (`0x04`).
pub const CTRL_D: &[u8] = b"\x04";
/// Control-F byte (`0x06`).
pub const CTRL_F: &[u8] = b"\x06";
/// Control-N byte (`0x0e`).
pub const CTRL_N: &[u8] = b"\x0e";
/// Control-P byte (`0x10`).
pub const CTRL_P: &[u8] = b"\x10";
/// Control-W byte (`0x17`).
pub const CTRL_W: &[u8] = b"\x17";
/// Escape byte (`0x1b`).
pub const ESCAPE: &[u8] = b"\x1b";
/// Carriage return (`Enter`).
pub const ENTER: &[u8] = b"\r";
/// BackTab (`Shift+Tab`).
pub const BACKTAB: &[u8] = b"\x1b[Z";
/// Arrow Up (`CSI A`).
pub const ARROW_UP: &[u8] = b"\x1b[A";
/// Arrow Down (`CSI B`).
pub const ARROW_DOWN: &[u8] = b"\x1b[B";
/// Arrow Right (`CSI C`).
pub const ARROW_RIGHT: &[u8] = b"\x1b[C";
/// Arrow Left (`CSI D`).
pub const ARROW_LEFT: &[u8] = b"\x1b[D";
/// Home key (`CSI H`).
pub const HOME: &[u8] = b"\x1b[H";
/// End key (`CSI F`).
pub const END: &[u8] = b"\x1b[F";
/// F10 key (`CSI 21~`).
pub const F10: &[u8] = b"\x1b[21~";

/// Encodes `text` inside a terminal bracketed-paste frame (`ESC[200~ ... ESC[201~`).
#[must_use]
pub fn bracketed_paste(text: &str) -> Vec<u8> {
    let mut frame = Vec::with_capacity(text.len() + 12);
    frame.extend_from_slice(b"\x1b[200~");
    frame.extend_from_slice(text.as_bytes());
    frame.extend_from_slice(b"\x1b[201~");
    frame
}

/// Encodes a Kitty keyboard protocol CSI-u key event.
///
/// Pass `modifiers = 0` or `1` for an unmodified key (for example `kitty_key(27, 0)` -> `\x1b[27u`),
/// or a Kitty modifier parameter such as `2` (Shift), `3` (Alt), `5` (Ctrl).
#[must_use]
pub fn kitty_key(codepoint: u32, modifiers: u8) -> Vec<u8> {
    if modifiers <= 1 {
        format!("\x1b[{codepoint}u").into_bytes()
    } else {
        format!("\x1b[{codepoint};{modifiers}u").into_bytes()
    }
}

/// Encodes an SGR 1006 left mouse click at zero-based `(col, row)`.
#[must_use]
pub fn sgr_mouse_click(col: u16, row: u16) -> Vec<u8> {
    let (x, y) = one_based(col, row);
    format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").into_bytes()
}

/// Encodes an SGR 1006 left mouse double-click at zero-based `(col, row)`.
#[must_use]
pub fn sgr_mouse_double_click(col: u16, row: u16) -> Vec<u8> {
    let single = sgr_mouse_click(col, row);
    let mut out = Vec::with_capacity(single.len() * 2);
    out.extend_from_slice(&single);
    out.extend_from_slice(&single);
    out
}

/// Encodes an SGR 1006 left-button drag from `(start_col, start_row)` to `(end_col, end_row)`.
#[must_use]
pub fn sgr_mouse_drag(start_col: u16, start_row: u16, end_col: u16, end_row: u16) -> Vec<u8> {
    let (sx, sy) = one_based(start_col, start_row);
    let (ex, ey) = one_based(end_col, end_row);
    format!("\x1b[<0;{sx};{sy}M\x1b[<32;{ex};{ey}M\x1b[<0;{ex};{ey}m").into_bytes()
}

/// Encodes an SGR 1006 no-button pointer move with the Alt modifier at zero-based `(col, row)`.
#[must_use]
pub fn sgr_mouse_alt_move(col: u16, row: u16) -> Vec<u8> {
    let (x, y) = one_based(col, row);
    format!("\x1b[<43;{x};{y}M").into_bytes()
}

/// Encodes an SGR 1006 left click with the Alt modifier at zero-based `(col, row)`.
#[must_use]
pub fn sgr_mouse_alt_click(col: u16, row: u16) -> Vec<u8> {
    let (x, y) = one_based(col, row);
    format!("\x1b[<8;{x};{y}M\x1b[<8;{x};{y}m").into_bytes()
}

/// Encodes an SGR 1006 mouse wheel scroll-up event at zero-based `(col, row)`.
#[must_use]
pub fn sgr_mouse_scroll_up(col: u16, row: u16) -> Vec<u8> {
    let (x, y) = one_based(col, row);
    format!("\x1b[<64;{x};{y}M").into_bytes()
}

/// Encodes an SGR 1006 mouse wheel scroll-down event at zero-based `(col, row)`.
#[must_use]
pub fn sgr_mouse_scroll_down(col: u16, row: u16) -> Vec<u8> {
    let (x, y) = one_based(col, row);
    format!("\x1b[<65;{x};{y}M").into_bytes()
}

const fn one_based(col: u16, row: u16) -> (u32, u32) {
    (col as u32 + 1, row as u32 + 1)
}
