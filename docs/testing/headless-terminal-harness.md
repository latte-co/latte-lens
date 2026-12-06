# Headless Terminal & TUI Testing Harness

Latte Lens houses the shared Latte Co headless terminal testing crate (`crates/latte-term-test`) alongside its existing production-binary PTY E2E suite (`scripts/e2e/`). Production-binary PTY testing is the primary contract; failure snapshots, documentation screenshots, and asciicast recordings are deterministic byproducts of the same harness.

## 1. Shared Rust Crate (`crates/latte-term-test`)

`latte-term-test` is a lightweight workspace member crate (`#![forbid(unsafe_code)]`, MSRV `1.88`) designed to be consumed as a `[dev-dependencies]` Git dependency by `latte-code` and `continue`, and as a local path dev-dependency by `latte-lens`:

| Consumer | Cargo `[dev-dependencies]` Entry | Capabilities Pulled |
| --- | --- | --- |
| `latte-lens` | `latte-term-test = { path = "crates/latte-term-test" }` | Full core + Unix `local-pty` (`PtySession`, zero production deps) |
| `latte-code` | `latte-term-test = { git = "https://github.com/latte-co/latte-lens", rev = "<sha>" }` | Full core + Unix `local-pty` (pure Rust, `vt100 0.18` + `nix 0.30`) |
| `latte-work-server` | `latte-term-test = { git = "https://github.com/latte-co/latte-lens", rev = "<sha>", default-features = false }` | Cross-platform core only (`vt100` + `serde`/`serde_json`); feeds `TerminalOutput` RPC streams into `TerminalScreen` |

### Crate Modules

- `screen`: `TerminalEmulator` & `TerminalScreen` (`vt100::Screen`), `CellStyle`, `TerminalColor`, `find_styled`, `vertical_rule_columns`, `styled_runs`, `assert_no_canvas_background`, `frame_dump`.
- `modes`: `TerminalModes` paired lifecycle ledger for DEC private modes (`?1049`, `?1000`, `?1002`, `?1003`, `?1006`, `?1015`, `?2004`) and Kitty keyboard enhancement stacks (`CSI >...u` / `CSI <...u`), persisting across `resize` and capturing `last_alt_screen` before `?1049l`.
- `input`: Deterministic legacy & Kitty CSI-u key encoders, bracketed paste, and SGR 1006 mouse helpers.
- `pty` (`#[cfg(all(unix, feature = "local-pty"))]`): `PtySession`, a real POSIX PTY with host `/dev/tty` detachment, a stoppable `poll`-based continuous drain, `resize` + `SIGWINCH`, and whole-process-group `SIGTERM` → `SIGKILL` → `ESRCH` cleanup.
- `evidence`: Bounded `schema_version = 2` JSON receipts (`CleanupReceipt`, `CaseEvidence`) and `write_failure_triage` / `maybe_write_failure_svg`.
- `visual`: Zero-dependency TrueColor SVG renderer, standard asciicast v2 (`.cast`) serializer, shared Latte Co presets (`LatteDark`, `LatteTui`, `ContinueDark`), and opt-in Retina 2x PNG export via isolated Headless Chrome.

Run the shared crate tests and Rust production-binary PTY smoke:

```sh
make test-term-harness
```

### PTY Session Lifecycle

- **`/dev/tty` isolation (`PtyOptions { isolate_tty }`, default `true`).** Children inherit the caller's controlling terminal and Crossterm opens `/dev/tty` before stdout, so the harness detaches the *test process* from its controlling terminal once per process. This is process-wide and irreversible: terminal-generated signals such as Ctrl-C no longer reach the test binary. It is skipped when the process has no controlling terminal (CI, piped runs) and fails with an actionable error when the test binary is a process-group leader (run directly from an interactive shell, or under `cargo nextest`): run through `cargo test`, or pass `isolate_tty: false` when the product never opens `/dev/tty`. True child-side detachment would need `pre_exec` (`unsafe`), which the crate forbids.
- **Descriptor hygiene.** The PTY master and the spare slave descriptors are close-on-exec, so the spawned process tree inherits only its `stdin`, `stdout`, and `stderr`.
- **Bounded teardown.** `finish()` reaps the child's process group before joining the drain thread, and the drain thread is `poll`-based and stoppable, so teardown never blocks on a process that keeps the PTY slave open. `PtyExitReport.reached_eof` is `false` when a process outside the child's process group still held the slave when teardown gave up waiting: output captured after that point is lost, and that process keeps running.
- **Interrupts.** `send_sigint()` delivers `SIGINT` to the whole foreground process group (`killpg`).

### Terminal-Mode Ledger

The ledger scanner follows `vte` (the parser behind `vt100`): ESC inside CSI restarts a sequence, CAN/SUB aborts one, ESC terminates OSC/DCS strings, C0 controls inside CSI parameters are skipped, and `:` sub-parameters are ignored. `?1015` is tracked because Crossterm 0.29 toggles it in `EnableMouseCapture`. The Python harness mirrors both rules.

## 2. Transition Bridge (`scripts/e2e/`)

While the 35 existing production PTY scenarios in `scripts/e2e/` transition incrementally onto `latte-term-test`, the Python harness implements the same contract (`schema_version = 2`, TrueColor SGR, paired DEC/Kitty mode ledger, whole-process-group `killpg`, automatic `<case>-failure.svg`, and opt-in exports):

```sh
make e2e-self-test
make e2e
make agent-e2e-tui
```

Harness rules shared with the Rust driver:

- `close()` records the dedicated process group at launch and always reaps descendants, even after a clean leader exit; `process_group_reaped` reports the observed outcome.
- Visual-export time is excluded from the 240 s suite budget, and each exporter is isolated so a failing PNG export cannot skip the asciicast recording.
- Chrome is preflighted when PNG export is requested; `LATTE_TERM_CHROME_BIN` is honored alongside `LATTELENS_CHROME_BIN`.

Opt-in visual exports can be generated directly from any scenario or `--case` once the debug binary exists:

```sh
cargo build --locked
python3 scripts/e2e_tui.py target/debug/latte-lens \
  --scenario tab-shell \
  --theme-preset latte-dark \
  --export-svg target/e2e-visual/svg \
  --export-png target/e2e-visual/png \
  --record-cast target/e2e-visual/cast
```

Rust `export_screen_png` runs Headless Chrome with a bounded timeout, percent-encodes the `file://` URI, and always removes its temporary directory.

Supported presets across both Rust (`ThemePreset`) and Python (`--theme-preset`):

- `latte-dark` (default): `#1e1e1e` / `#d4d4d4` (`src/theme.rs`)
- `latte-tui`: `#181818` / `#ececec` (shared Latte TUI editorial palette)
- `continue-dark`: `#161514` / `#f2f0ec` (Continue desktop terminal)

## 3. CI and Build Wiring

- `make test` runs the workspace tests, the crate's `--no-default-features` tests, and the Rust production-binary PTY test (POSIX only). PTY failure SVGs are written to `target/e2e-artifacts/term-harness/` and uploaded by CI's `test` job.
- The Windows job runs the workspace tests, which includes the crate's cross-platform unit tests; `PtySession` tests stay POSIX-only.
- The workspace uses Cargo resolver 3, the edition 2024 default with MSRV-aware fallback.
- The crate counts toward the 93% UT coverage denominator and is excluded from the E2E (85%) and Agent (80%) denominators.
