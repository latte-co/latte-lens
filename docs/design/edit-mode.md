# Opt-In Single-File Edit Mode

Status: Implemented (`src/edit.rs`, `src/app.rs`, `scripts/e2e/scenarios.py` `--scenario files --case edit-mode`).

Latte Lens is a read-only terminal repository viewer by default. **Edit mode** (`i` in a focused text source preview) is the sole intentional write path in the product: it lets users make quick edits to a single text file directly inside the preview pane and save atomically without leaving the terminal or touching Git state.

## 1. Product Boundary and Invariants

1. **Explicit opt-in only**: Navigation, previewing, diffing, searching, and refreshing never modify disk state. Entering edit mode requires an explicit `i` press on an eligible text source preview; saving requires an explicit `Ctrl+S` (or `Cmd+S` when forwarded).
2. **Single-file scope, zero Git mutation**: Edit mode writes only the single regular file currently opened for editing. It never runs `git add`, `git reset`, `git checkout`, or any other Git write command.
3. **Pure logic separated from UI**: `src/edit.rs` owns buffer mutations, undo/redo deltas, conflict detection, atomic writes, and word-boundary helpers with zero Ratatui rendering dependencies. `src/app.rs` owns modal input routing, visual-line caret motion, and mouse interaction.
4. **No send-to-agent from edit mode**: Unsaved edit buffers hold raw user edits rather than sanitized preview snapshots and are intentionally excluded from `Ctrl+E` Send Selection to Agent (see [Send Selection to Agent](./send-to-agent.md)).

## 2. Entry and Eligibility

Pressing `i` enters edit mode only when:

- The Content pane is focused in `Preview` mode;
- The active preview comes from the text source provider (for Markdown files, source view is the default; if the user toggled to rendered view via `m`, Lens prompts them to press `m` to return to source first; on an image fallback prompt, `i` retains its bounded TrueColor preview meaning).

On entry (`EditSession::begin`):

1. Latte Lens reads the complete target file from disk, validates UTF-8, detects its newline style (`LF` vs `CRLF`), and captures both `original_bytes` and Unix file mode (`original_mode`).
2. Any in-flight background content request for the active tab is invalidated.
3. The full file lines are swapped into `tab.content.lines`, while the prior preview lines, highlights, scroll offsets, collapsed folds, cursor line, selection, and navigation caret are saved inside `PreviewSnapshot`.
4. All folds are expanded and the caret is placed at column `0` of the first visible logical line.

## 3. Editing, Undo/Redo, and Syntax Re-Highlighting

- **Line-range deltas**: Every mutation pushes an `EditDelta` recording `line_range`, `old_lines`, `new_lines`, `caret_before`, and `caret_after`.
- **Coalescing**: Consecutive single-character edits on the same line within `COALESCE_WINDOW` (2 seconds) merge into a single undo step.
- **Bounded history**: The undo stack is capped at `MAX_UNDO_STACK = 1000` entries to avoid unbounded memory growth on long sessions. Any new edit clears the redo stack and marks the session dirty.
- **Debounced re-highlighting**: Edits schedule syntax re-highlighting after a 300 ms debounce. Large files exceeding `LARGE_FILE_LINES` (50,000 lines) or `LARGE_FILE_BYTES` (10 MiB) skip live re-highlighting to keep typing responsive.
- **Word selection**: Mouse double-click selects words using UAX#29 word boundaries (`unicode-segmentation`), preferring the right-hand word segment at boundaries.

## 4. Controls

While edit mode is active, `App::handle_edit_key` intercepts all key events so global view shortcuts and LSP navigation commands stay suspended until exit. See [Keyboard Shortcuts](./keyboard-shortcuts.md) §3.7 for the canonical binding table:

- **Typing & structure**: Printable characters, `Enter`, `Backspace`, `Delete`, `Tab` (indent), `Shift+Tab` (outdent), and bracketed paste.
- **Selection & clipboard**: `Ctrl+C` (copy), `Ctrl+X` (cut), `Ctrl+A` (select all), `Ctrl+F` (find in edit buffer).
- **Caret navigation**: Arrow keys, `Home`/`End`, `Ctrl+←`/`Ctrl+→` (word jump), `Ctrl+Home`/`Ctrl+End` (document start/end), each extendable with `Shift`, plus mouse click, drag, UAX#29 double-click, and wheel scrolling.
- **Undo / Redo / Save**: `Ctrl+Z`, `Ctrl+Y`, `Ctrl+S` (`Cmd+S` when forwarded).
- **Exit (`Esc`)**:
  - Clean & unsaved: exits immediately and restores `PreviewSnapshot`.
  - Clean & already saved: exits immediately and reloads the preview from disk so folds, highlights, and line numbers reflect the saved file.
  - Dirty (unsaved changes): sets `edit_escape_pending` and prompts `Unsaved changes · Esc again to discard · ^S save · any key to continue`. Pressing `Esc` a second time discards changes and restores `PreviewSnapshot`; pressing `Ctrl+S` saves; any other key returns to editing.

## 5. Conflict Detection and Atomic Save

`EditSession::save` protects against clobbering concurrent changes (for example, edits written by a running Code Agent while the file was open):

1. **Content-based conflict check**: Re-reads the target file on disk and compares its bytes against `original_bytes`. If the bytes differ, saving fails closed with an error (`<path> changed on disk since editing started; not saving`) and leaves both disk and buffer untouched.
2. **Atomic write (`atomic_write`)**:
   - Joins lines using the original `NewlineStyle` (`LF` or `CRLF`).
   - Creates a sibling temporary file `.latte-lens-<pid>-<counter>.tmp` in the target's parent directory.
   - Writes all bytes and calls `sync_all()` (`fsync`).
   - Restores `original_mode` permissions on Unix.
   - Atomically replaces the target via `fs::rename`, removing the temporary file if any step fails.
3. **Baseline update**: Updates `original_bytes` to the saved content, clears `dirty`, and marks `saved = true` without forcing an exit from edit mode.

## 6. Testing Coverage

- **Unit tests (`src/edit.rs`)**: Buffer insertion/deletion, newline preservation, undo/redo coalescing and stack bounds, indent/outdent, UAX#29 word boundaries, conflict detection rejection, atomic write, and Unix mode preservation.
- **App integration (`tests/app_tui_integration.rs`)**: Modal key isolation, dirty `Esc` confirmation, mouse selection, and reload-after-save behavior.
- **Production PTY E2E (`scripts/e2e/scenarios.py` `--scenario files --case edit-mode`, run via `make e2e-files`)**: End-to-end editing, saving, and verification against the production binary.
