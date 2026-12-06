# Configuration, Themes, and Persisted State

Status: Implemented (`src/navigation.rs`, `src/theme.rs`, `src/config.rs`).

Latte Lens strictly separates **user-authored configuration** (read once at startup from `~/.latte/latte-lens.jsonc`) from **mutable runtime state** (written automatically to `~/.latte/lens/state/`). Repository-local configuration files are never read, preventing untrusted repositories from supplying executable commands or theme paths.

## 1. User Configuration (`latte-lens.jsonc`)

### File Resolution

- **Default path** (Linux, macOS, and Windows): `~/.latte/latte-lens.jsonc` (`$HOME` on Unix, `%USERPROFILE%` on Windows).
- **Explicit override**: `LATTELENS_CONFIG=/absolute/path/to/config.jsonc` (relative paths are rejected).
- **Missing vs invalid**: A missing default config file is normal and applies built-in defaults. A missing explicit `LATTELENS_CONFIG` path or invalid JSONC produces a sanitized startup warning and degrades safely (disabling navigation or falling back to a detected built-in theme) without blocking the TUI.
- **Safety limits**: Config files are read through a non-following regular-file boundary, capped at 64 KiB, must be strict UTF-8 without a BOM, accept JSONC `//` / `/* */` comments and trailing commas, and reject duplicate keys. Top-level `latte-lens.jsonc` and `code_navigation.*` objects deny unknown fields, while `appearance` and external theme files ignore unknown fields for forward compatibility.

### Schema Overview

```jsonc
{
  "code_navigation": {
    "enabled": true,
    "languages": {
      "rust": {
        "engine": {
          "type": "language_server",
          "command": ["/absolute/path/to/rust-analyzer"]
        }
      },
      "python": { "enabled": false }
    }
  },
  "appearance": {
    "prefer": "dark",
    "dark": "themes/my-dark.jsonc",
    "light": "latte-light"
  }
}
```

- `code_navigation` is optional and overrides built-in language-server defaults field-by-field (`rust-analyzer`, `typescript-language-server --stdio`, `pyright-langserver --stdio`, `gopls serve`). See [Code Navigation](./code-navigation.md) §6.3 for the full executable trust policy.
- `appearance` is loaded independently of `code_navigation`: a theme error does not disable navigation, and a navigation error does not drop the theme.

## 2. Foreground-Only Theme System (`src/theme.rs`)

Latte Lens never paints a global or panel canvas background—it renders with foreground colors, text modifiers (`DIM`, `BOLD`, `REVERSED`), and plain Unicode/ASCII glyphs so it inherits the host terminal's background cleanly (including embedded terminals). Localized background exceptions are limited to explicitly confirmed TrueColor `ImagePixel` half-block cells (`i` fallback on headless images), selected navigation picker rows, hovered tree rows (`surface_hover`), and active `NavigationTarget` spans.

### Color Fidelity Detection

Environment variables are read once during startup (`detect`):

1. `NO_COLOR` (non-empty) → `ColorMode::None`: every token resolves to `Color::Reset` while modifiers and glyphs preserve focus, selection, and diff polarity.
2. `COLORTERM` (`truecolor` or `24bit`) → `ColorMode::TrueColor` (`Color::Rgb`).
3. `TERM` containing `256color` → `ColorMode::Ansi256` (`Color::Indexed`).
4. Otherwise → `ColorMode::Ansi16` (16 named ANSI colors).

Each `RawColor` carries deterministic representations for `hex`, `idx256`, and `ansi16`, degrading cleanly across terminals.

### Flavor Selection and External Theme Files

Built-in presets are `latte-dark` (Mocha flavor) and `latte-light` (Latte flavor). Flavor selection priority:

1. `appearance.prefer` (`"dark"` or `"light"`) in `latte-lens.jsonc`, when explicitly set.
2. `LATTE_LENS_THEME` (`dark` or `light`), when `appearance.prefer` is omitted, `"auto"`, or unrecognized.
3. Trailing background field in `COLORFGBG` (high values select `latte-light`; otherwise `latte-dark`).

Relative theme file paths in `appearance.dark` / `appearance.light` resolve relative to the directory containing `latte-lens.jsonc`. External JSONC theme files may inherit a preset or another file via `extends` and override palette names, semantic tokens (`$name` palette references or hex colors), coarse file categories, and exact file extensions (exact extensions take precedence over categories; directories and symlinks keep their own cues):

```jsonc
{
  "extends": "latte-dark",
  "palette": {
    "blue": "#61afef"
  },
  "semantic": {
    "dir": "$blue",
    "tree_accent": "$blue"
  },
  "files": {
    "categories": {
      "config": "#00ffff",
      "doc": "$subtext0",
      "media": "$mauve",
      "binary": "$peach",
      "executable": "$green",
      "plain": "$text"
    },
    "extensions": {
      "rs": "#ff8800",
      ".jsonc": "$teal"
    }
  }
}
```

Rendering code never touches the filesystem or environment; it performs pure lookups against `Theme::current()`.

## 3. Persisted Runtime State (`src/config.rs` & `src/agent/`)

State root resolution order (all paths must be absolute):

1. `LATTE_LENS_STATE_DIR`
2. `$LATTE_HOME/lens/state`
3. `~/.latte/lens/state` (`$HOME` on Unix, `%USERPROFILE%` on Windows)

| Path under State Root | Owner | Purpose |
| --- | --- | --- |
| `layout.json` | `src/config.rs` | Persists split-pane layout (`tree_side`: `"right"` default or `"left"`, `tree_hidden`: `bool` toggled by `Ctrl+B`). Corrupt or missing files silently fall back to defaults. |
| `ignored-error-paths.json` | `src/config.rs` | Stores canonicalized paths dismissed via `x` in the Review tree (prefix-matched so dismissing a repository or directory hides descendant discovery errors). |
| `session-index/` | `src/agent/metadata.rs` | Bounded, privacy-scrubbed Code Agent session metadata beacons (4 KiB/session, owner-only permissions). |
| `hook-backups/` | `src/agent/hook_setup.rs` | Up to 5 recent transactional backups and restore manifests for `latte-lens hooks restore`. |

Ephemeral IPC sockets and live receiver manifests do **not** live under the state root; they live in the runtime directory (`LATTE_LENS_RUNTIME_DIR` → `$XDG_RUNTIME_DIR/latte-lens` → `$TMPDIR/latte-lens-<uid>`).
