# Headless Terminal & TUI Testing Harness

Latte Lens houses the shared Latte Co headless terminal testing crate (`crates/latte-term-test`) alongside its existing production-binary PTY E2E suite (`scripts/e2e/`). Production-binary PTY testing is the primary contract; failure snapshots, documentation screenshots, and asciicast recordings are deterministic byproducts of the same harness.

## 1. Shared Rust Crate (`crates/latte-term-test`)

`latte-term-test` is a lightweight workspace member crate (`#![forbid(unsafe_code)]`, MSRV `1.88`) designed to be consumed as a `[dev-dependencies]` Git dependency by `latte-code` and `continue`, and as a local path dev-dependency by `latte-lens`:

| Consumer | Cargo `[dev-dependencies]` Entry | Capabilities Pulled |
| --- | --- | --- |
| `latte-lens` | `latte-term-test = { path = "crates/latte-term-test" }` | Full core + Unix `local-pty` (`PtySession`, zero production deps) |
| `latte-code` | `latte-term-test = { git = "https://github.com/latte-co/latte-lens", rev = "<sha>" }` | Full core + Unix `local-pty` (pure Rust, `vt100 0.18` + `nix 0.30`) |
| `continue-server` | `latte-term-test = { git = "https://github.com/latte-co/latte-lens", rev = "<sha>", default-features = false }` | Cross-platform core only (`vt100` + `serde`/`serde_json`); feeds `TerminalOutput` RPC streams into `TerminalScreen` |

### Crate Modules

- `screen`: `TerminalEmulator` & `TerminalScreen` (`vt100::Screen`), `CellStyle`, `TerminalColor`, `find_styled`, `vertical_rule_columns`, `styled_runs`, `assert_no_canvas_background`, `frame_dump`.
- `modes`: `TerminalModes` paired lifecycle ledger for DEC private modes (`?1049`, `?1000`, `?1002`, `?1003`, `?1006`, `?2004`) and Kitty keyboard enhancement stacks (`CSI >...u` / `CSI <...u`), persisting across `resize` and capturing `last_alt_screen` before `?1049l`.
- `input`: Deterministic legacy & Kitty CSI-u key encoders, bracketed paste, and SGR 1006 mouse helpers.
- `pty` (`#[cfg(all(unix, feature = "local-pty"))]`: `PtySession`): Real POSIX PTY with host `/dev/tty` detachment (`setsid`), `Condvar` continuous drain, `resize` + `SIGWINCH`, and whole-process-group `SIGTERM` → `SIGKILL` → `ESRCH` cleanup.
- `evidence`: Bounded `schema_version = 2` JSON receipts (`CleanupReceipt`, `CaseEvidence`) and `write_failure_triage` / `maybe_write_failure_svg`.
- `visual`: Zero-dependency TrueColor SVG renderer, standard asciicast v2 (`.cast`) serializer, shared Latte Co presets (`LatteDark`, `LatteTui`, `ContinueDark`), and opt-in Retina 2x PNG export via isolated Headless Chrome.

Run the shared crate tests and Rust production-binary PTY smoke:

```sh
make test-term-harness
```

## 2. Transition Bridge (`scripts/e2e/`)

While the 35 existing production PTY scenarios in `scripts/e2e/` transition incrementally onto `latte-term-test`, the Python harness implements the exact same Layer 1–4 contract (`schema_version = 2`, TrueColor SGR, paired DEC/Kitty mode ledger, whole-process-group `killpg`, automatic `<case>-failure.svg`, and opt-in exports):

```sh
make e2e-self-test
make e2e
make agent-e2e-tui
```

Opt-in visual exports can be generated directly from any scenario or `--case`:

```sh
python3 scripts/e2e_tui.py target/debug/latte-lens \
  --scenario tab-shell \
  --theme-preset latte-dark \
  --export-svg target/e2e-visual/svg \
  --export-png target/e2e-visual/png \
  --record-cast target/e2e-visual/cast
```

Supported presets across both Rust (`ThemePreset`) and Python (`--theme-preset`):

- `latte-dark` (default): `#1e1e1e` / `#d4d4d4` (`src/theme.rs`)
- `latte-tui`: `#181818` / `#ececec` (`latte-design/TUI-DESIGN.md`)
- `continue-dark`: `#161514` / `#f2f0ec` (Continue desktop terminal)
