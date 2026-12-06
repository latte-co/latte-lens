# Keyboard Shortcuts Specification

Status: Implemented. This document defines Latte Lens's shortcut design
principles, scope groupings, complete canonical keymap, and process for adding
new bindings. The canonical keymap is organized by scope rather than copied
wholesale from any desktop IDE; source code, `docs/usage.md` controls, and footer
help text must treat this document as the single source of truth.

## 1. Overview

Latte Lens groups keyboard shortcuts by **scope** rather than mixing keymaps
from multiple IDEs. Each scope represents one category of user intent with a
consistent modifier convention, reducing memory overhead and avoiding terminal
compatibility pitfalls.

Core principles:

1. **Scope first**: every binding belongs to a scope, and its modifier follows
   the scope's convention rather than feature priority.
2. **No wholesale IDE keymaps**: do not adopt entire VS Code, Vim, Emacs, or
   Helix keymaps; borrow only a small set of terminal-friendly conventions with
   clear mnemonics.
3. **Terminal-friendly**: do not depend on F-keys, Command/Super keys,
   two-key chords, or combinations that terminals fail to report reliably.
4. **Single source of truth**: source code, the `docs/usage.md` controls table, and
   footer help text must stay synchronized with this specification.

## 2. Scope Groupings and Modifier Conventions

| Scope | Modifier Convention | Intended Use | Current Examples |
| --- | --- | --- | --- |
| Global commands | `Ctrl` + mnemonic letter | Cross-pane, cross-view global actions | `Ctrl+P` tab palette, `Ctrl+N` new-tab menu, `Ctrl+F` find in content, `Ctrl+T` workspace search, `Ctrl+B` toggle Tree sidebar, `Ctrl+E` send selection to agent |
| Code semantic commands | `Ctrl` + mnemonic letter | Language-server semantic navigation | `Ctrl+D` Definition, `Ctrl+R` References, `Ctrl+O` Implementations, `Ctrl+S` Document Symbols |
| Pane / tree / viewport movement | Unmodified arrows or single TUI keys | Focus switching, scrolling, tree expand/collapse | `↑/↓/←/→`, `j/k`, `h/l`, `Tab`, `Enter`, `[/]`, `{/}` |
| Current view actions | Unmodified single letters | Switch view mode, open/refresh, copy paths | `p` Preview, `d` Diff, `m` Markdown render toggle, `o` external open, `r` Refresh, `q` Quit, `y/Y` copy path, `n/N` changed file, `x` ignore error |
| Navigation history | `Alt` + arrow keys | Step backward/forward through navigation history | `Alt+Left` Back, `Alt+Right` Forward |
| Mouse semantic hints & actions | `Alt` + mouse | Hover token highlight, jump to definition, and directory tab re-rooting | `Alt+Move` token underline, `Alt+left-click` Definition (Content) or re-root active Files tab (Tree directory) |
| Edit mode | Unmodified keys / `Ctrl` + mnemonic | Modal text editing in Preview (`i` to enter) | `i` enter edit mode, `Ctrl+S` save, `Ctrl+Z` undo, `Ctrl+Y` redo, `Esc` exit |

Both global commands and code semantic commands use `Ctrl` + mnemonic letter,
but they operate under distinct focus and view preconditions: global commands
are available regardless of pane focus, while code semantic commands apply only
when Content is focused in `ContentMode::Preview` with no Search, Find, or
navigation-results popup open.

## 3. Complete Shortcut Reference

### 3.1 Global Commands

| Key | Action |
| --- | --- |
| `Ctrl+P` | Open the `⌘P` tab palette (tab switching + file opening) |
| `Ctrl+N` | Open the `+` new-tab menu (`Files` / `Review` / `Search` / `Chat`) |
| `Ctrl+W` | Close the active tab (the last remaining tab cannot be closed) |
| `Ctrl+B` | Collapse or expand the Tree sidebar (VS Code convention, `B` = sidebar) |
| `/` | Open the file search popup |
| `Ctrl+F` | Find within the current Preview or Diff |
| `Ctrl+Shift+F` / `Ctrl+T` | Open the workspace text search popup (`Ctrl+T` supports terminals that cannot distinguish `Ctrl+Shift+F` from `Ctrl+F`) |
| `Ctrl+C` | Exit immediately when no content selection is active; copy the active selection otherwise |
| `Ctrl+Shift+C` | Copy the active content selection without quitting when nothing is selected |
| `Ctrl+E` | When Content Preview or Git Diff has a non-empty selection and a terminal workspace manager (such as Herdr) is available, open the "Send selection to agent" picker. Preview selections build a `path:line` anchor plus fenced code; Diff selections infer the file from the nearest `diff --git` header and preserve `+/-` patch lines inside a ```` ```diff ```` fence (falling back to plain text across multiple files). Both support typing a single-line `▎` annotation, toggling plain text via `Tab`, and staging into the target agent composer without submitting (alternatively, tap `Ctrl` while dragging a selection to arm, then release the mouse button to open the picker). Inside the picker: type directly to annotate, `↑/↓` select agent, `Tab` toggle template, `Enter` stage, `Esc` cancel |

### 3.2 Code Semantic Commands

| Key | Action |
| --- | --- |
| `Ctrl+D` | Request Definition; jumps directly on a single result or opens the navigation popup on multiple results |
| `Ctrl+R` | Query References; always opens the results popup when results exist |
| `Ctrl+O` | Query Implementations; always opens the results popup when results exist (`O` = Open implementations) |
| `Ctrl+S` | Open the Document Symbols results popup |

### 3.3 Pane / Tree / Viewport Movement

| Key | Action |
| --- | --- |
| `↑` / `↓` | Move selection in the focused tree or scroll focused content |
| `g` / `G` or `Home` / `End` | Jump to the first or last row in the focused tree, or top/bottom of focused content |
| `PageUp` / `PageDown` | Scroll focused content by one viewport page |
| `←` / `→` | Move focus between Tree and Content panes |
| `Shift+←` / `Shift+→` | Horizontally scroll Diff/Info (Preview wraps automatically) |
| `j` / `k` | Move selection in the focused tree or scroll focused content |
| `h` / `l` | Move focus between Tree and Content panes |
| `Tab` / `Shift+Tab` | Cycle through open tabs |
| `Enter` | Expand/collapse the selected repository or directory, open the selected file in Lens Preview, or focus Content for an agent session |
| `Backspace` | In a focused re-rooted `Files` tree, step up to the parent directory (within the workspace root) |
| `1`–`9` | Switch directly to the Nth open tab |
| `[` / `]` | Jump to the previous/next visible fold marker in focused Preview content |
| `Enter` / `Space` | Toggle the fold at the current marker in focused Preview content |
| `{` / `}` | Collapse or expand all folds in focused Preview content |

### 3.4 Current View Actions

| Key | Action |
| --- | --- |
| `p` | Show Preview in the Content pane |
| `d` | Show Diff in the Content pane |
| `m` | Toggle between numbered source view and rendered Markdown view in Markdown Preview; Markdown opens in source view by default and resets to source when switching files. Active only for `.md`/`.markdown` files; no-op elsewhere |
| `o` | Safely open the current file with the system default application (see [external-file-open.md](external-file-open.md)); press `o` again within 15 seconds to confirm unknown regular files |
| `r` | Refresh repository state |
| `Esc` | Close active popup/search, cancel pending navigation or image preview confirmation, or exit edit mode |
| `q` | Close active popup/search first; otherwise press twice within 1.5 seconds to quit |
| `y` | Copy the relative path of the selected item (link path for symlinks; trailing `/` for directories) |
| `Y` | Copy the real/absolute path of the selected item (resolved target for symlinks; trailing `/` for directories) |
| `n` | Jump to the next changed file in Diff |
| `N` | Jump to the previous changed file in Diff |
| `Space` | Mark the displayed file diff as reviewed; press again to clear |
| `x` | Ignore (or restore) discovery errors under the selected issue, repository, or directory group in the Review tree |

### 3.5 Navigation History

| Key | Action |
| --- | --- |
| `Alt+Left` | Go back to the previous successful navigation location |
| `Alt+Right` | Go forward to the next successful navigation location |

### 3.6 Mouse Semantic Hints and Actions

| Input | Action |
| --- | --- |
| `Alt` + mouse move (Content) | Underline the entire navigable token under the exact cursor position |
| `Alt` + left-click (Content) | Request Definition at the exact clicked point |
| `Alt` + left-click (Tree directory) | Re-root the active Files tab at the clicked directory |

### 3.7 Edit Mode

Edit mode is entered by pressing `i` while Content is focused in `Preview` mode
on a text provider. Once active, edit mode intercepts all keys and suspends
global and semantic shortcuts until edit mode exits.

| Key / Input | Action |
| --- | --- |
| `i` | Enter edit mode (text source Preview only; Markdown defaults to source view—if currently in rendered view, press `m` first as hinted in the footer; on image previews, `i` continues to confirm terminal rendering) |
| Printable characters | Insert at the caret (replaces any active selection) |
| `Enter` | Insert a newline |
| `Backspace` / `Delete` | Delete backward / forward |
| `Tab` / `Shift+Tab` | Indent / outdent current line or selected lines |
| `←` / `→` / `↑` / `↓` | Move caret (`Shift` extends selection) |
| `Ctrl+Left` / `Ctrl+Right` | Move caret by word (`Shift` extends selection) |
| `Home` / `End` | Move caret to start / end of line (`Shift` extends selection) |
| `Ctrl+Home` / `Ctrl+End` | Move caret to start / end of document (`Shift` extends selection) |
| `Ctrl+A` | Select all text in the edit buffer |
| `Ctrl+C` | Copy selection (`Cmd+C` also accepted when the terminal forwards SUPER) |
| `Ctrl+X` | Cut selection |
| `Ctrl+F` | Find within the edit buffer (reuses preview find over the live lines) |
| `Ctrl+Z` | Undo (consecutive single-character inserts within 2 s coalesce) |
| `Ctrl+Y` | Redo |
| `Ctrl+S` | Save atomically with conflict detection (stays in edit mode; overrides Document Symbols while editing; `Cmd+S` also accepted when SUPER is forwarded) |
| `Esc` | Exit edit mode (restoring preview snapshot if unmodified, or reloading preview from disk if saved). When the buffer is dirty, the first `Esc` prompts confirmation: press `Esc` again to discard changes and exit, press `Ctrl+S` to save without exiting, or press any other key to cancel the prompt and continue editing |
| Mouse single-click | Place caret |
| Mouse drag | Extend selection |
| Mouse double-click | Select word (UAX #29 word boundaries) |
| Mouse wheel | Scroll viewport |
| Paste | Multi-line insertion via bracketed paste |

## 4. Design Rules

### 4.1 `Ctrl` + Mnemonic Letter Rules

- Letters use English mnemonics: `D` = Definition, `R` = References,
  `O` = Open implementations, `S` = Document Symbols, `P` = Palette (tab
  switching + file open), `N` = New tab, `W` = Close tab (Window), `F` = Find,
  `T` = Text search, `B` = Sidebar (collapse/expand Tree), `E` = Send selection
  to agent.
- Accept both cases: `Char('d' | 'D')` with exact `CONTROL` modifiers triggers
  the same action. Users never need to hold `Shift`; `Ctrl+D` and
  `Ctrl+Shift+D` behave identically where distinguishable.
- Modifiers must equal `CONTROL` exactly; extra `ALT`, `SUPER`, or `SHIFT`
  combinations are ignored unless explicitly specified.

### 4.2 Unmodified Single-Letter Rules

- Lowercase letters execute standard actions: `p` = Preview, `d` = Diff,
  `m` = Markdown view toggle, `o` = Open externally, `r` = Refresh, `q` = Quit,
  `y` = copy relative path, `n` = next changed file, `x` = ignore selected
  discovery error.
- Uppercase letters execute enhanced or inverse actions: `Y` = copy
  real/absolute path, `N` = previous changed file.
- Unmodified single-letter bindings live strictly in the current-view scope and
  never collide with `Ctrl` + mnemonic commands.

### 4.3 Case-Variant Rules

- Case variants share one letter key, with lowercase for primary/forward and
  uppercase for inverse/enhanced: `n`/`N` (next/previous), `y`/`Y`
  (relative/absolute path).
- Variants must be semantically paired; never overload unrelated letters.
- `Ctrl` + mnemonic bindings are case-insensitive and therefore have no case
  variants (see §4.1).

### 4.4 Terminal Compatibility Principles

- `Ctrl+T` complements `Ctrl+Shift+F`: many terminals cannot distinguish
  `Ctrl+Shift+F` from `Ctrl+F`, so workspace text search provides `Ctrl+T`.
- `Ctrl+O` replaces `Ctrl+I`: legacy terminals encode `Ctrl+I` identically to
  `Tab`, so Implementations uses `Ctrl+O`.
- No mandatory F-keys: toggles such as `F2`/`F3`/`F4`/`F5` in search bars have
  equivalent click targets and are never keyboard-mandatory.
- No Command/Super dependency: macOS Command is inconsistently forwarded by
  terminals and is excluded from the canonical keymap.
- No two-key chords: avoid sequences such as `g d` or `Ctrl+K Ctrl+S`.

### 4.5 Legacy Alias Policy

- Unreleased features carry no backward-compatibility commitment for superseded
  aliases.
- Code, `docs/usage.md`, and footer help advertise only the canonical bindings from
  this document rather than IDE-compatibility aliases.
- Retired aliases (such as using `Ctrl+D` for page-down) do not retain fallback
  paths.

### 4.6 Footer Display Priority

Footer help text is chosen in strict priority order (`draw_footer` in `src/ui.rs`), with active modals returning early before status messages and default help:

1. Active modal/overlay footers (early returns in strict order):
   1. Send-to-agent picker (`send_to_agent`)
   2. Navigation results picker (`navigation_picker`)
   3. In-content Find bar (`preview_find`)
   4. Edit-mode help (`edit`)
   5. File / workspace text search popup (`search`)
2. Quit confirmation message (`quit_confirmation_message`)
3. Error message (`last_error`)
4. Loading status (initial scan / refreshing / directory loading / content loading)
5. Navigation status (`navigation_status`)
6. Configuration warning (`navigation_config_warning`)
7. Mid-drag send-armed banner (`content_selection_send_armed`)
8. Clipboard status (`clipboard_status`)
9. Repository graph truncation or error count
10. Normal context-aware help text (appending `^E send to agent` when a sendable selection exists and a provider is available)

Normal help text adapts its density to focused pane, viewport width, and current content mode:

| Condition | Display Strategy |
| --- | --- |
| Tree focused and width < 96 | Compact: move, `Tab`, `^C` quit, `Enter` preview, `o` open, `y` path, `x` ignore (Review only), `^B` tree, `q×2` |
| Tree focused and width >= 96 | Full: move, tabs (`Tab`/`^P`/`^N`/`^W`), `^C` quit, `Enter` preview, `o` open, `→`/`l` content, `y`/`Y` path, `x` ignore (Review only), `^B` tree, `q×2` |
| Content focused, width < 96, Preview | Compact: scroll, `^C` quit, folds, nav, symbols, find, `m` render toggle (Markdown only), `Tab`, `y`/`Y` path, `^B` tree, `q×2` |
| Content focused, width < 96, non-Preview | Compact: scroll, focus, drag copy, `^C` quit, `Tab`, refresh, `y`/`Y` path, `^B` tree, `q×2` |
| Content focused, width >= 96, Preview | Full: scroll, `^C` quit, folds, `Enter` toggle, nav, symbols, `Alt+click`, history, find, `m` render toggle (Markdown only), tabs, `y`/`Y` path, `^B` tree, `q×2` |
| Content focused, width >= 96, Diff | Full: scroll, focus, `Space` review, `n`/`N` files, find, tabs, preview/diff, refresh, `y`/`Y` path, `^B` tree, `q×2` |
| Content focused, width >= 96, other | Full: scroll, focus, drag copy, `^C` quit, `Shift+←→` scroll, tabs, preview/diff, refresh, `y`/`Y` path, `^B` tree, `q×2` |

The footer displays only shortcuts relevant to the current context rather than
the entire catalog; the full reference remains this document and the `docs/usage.md`
controls table.

## 5. Red Lines (Prohibited Patterns)

1. **Never overload `Ctrl+D` as page-down**: `Ctrl+D` is reserved exclusively
   for Definition; paging uses `PageDown`, `PageUp`, and the mouse wheel.
2. **Never add two-key chords**: do not introduce `g d`, `Ctrl+K`, or other
   multi-stroke sequences.
3. **Never rely on Command/Super as canonical**: macOS Command and Super keys
   are not reliably reported across terminals. Exception: when a terminal does
   forward `SUPER`, copy (`Ctrl+C`/`Cmd+C`), save (`Ctrl+S`/`Cmd+S`), and send
   selection (`Ctrl+E`/`Cmd+E`) accept the same-letter `Cmd` alias; `Ctrl`
   remains the canonical primary path on all three platforms, and docs/`README`
   do not promise `Cmd`.
4. **Never bind `Ctrl+I`**: legacy terminals encode `Ctrl+I` identically to
   `Tab`; Implementations uses `Ctrl+O`.
5. **Never bind conflicting actions in the same state**: any key bound in more
   than one scope must have strictly mutually exclusive focus/view
   preconditions.

## 6. Checklist for Adding Shortcuts

Before introducing a new shortcut, verify every item:

- [ ] Which scope does it belong to? (Global / Code semantic / Movement /
      Current view / History / Mouse semantic / Edit mode)
- [ ] Does the modifier match that scope's convention? (`Ctrl` for global and
      semantic, unmodified for movement, single letter for view actions, `Alt`
      + arrow for history, `Alt` + mouse for mouse actions)
- [ ] Is the binding free under the same focus and view preconditions?
- [ ] Are terminal compatibility hazards avoided? (No `Ctrl+I`, no
      `Ctrl+Shift+<letter>` without fallback, no mandatory F-keys, no canonical
      Command/Super, no two-key chords)
- [ ] If a case variant is needed, does lowercase represent primary/forward and
      uppercase represent enhanced/inverse (unmodified single letters only)?
- [ ] Is the `docs/usage.md` "TUI Controls" controls table updated?
- [ ] Are all width and mode branches of footer help text in `src/ui.rs`
      updated?
- [ ] Are source code, `docs/usage.md`, footer help, and this specification in
      complete agreement?

## 7. References

- Semantic navigation activation rules and interaction design:
  [`docs/design/code-navigation.md`](code-navigation.md), Section 9.1.
- Unified external file opening and tree activation contract:
  [`docs/design/external-file-open.md`](external-file-open.md).
- User-facing controls and mouse reference:
  [`docs/usage.md`](../usage.md), "TUI Controls" section.
- Footer help text construction:
  [`src/ui.rs`](../../src/ui.rs).
