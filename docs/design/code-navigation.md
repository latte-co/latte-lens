# Code Navigation Design

Status: Implemented. Structure snapshots, cross-platform LSP process boundaries, the protocol actor, atomic `App` navigation, the canonical keymap, Alt hover/click, the preview + grouped-list results popup, and history navigation have all landed; real language servers, Windows process-tree cleanup, and PTY end-to-end behavior are continuously verified by the delivery gates in §13.

This document defines read-only code navigation in Latte Lens. The goal is not to rewrite a language analyzer inside the terminal, but to discover and trust language servers via built-in default commands (or explicit user-level overrides) and reuse LSP semantic results; when no trusted language server is available, Definition, References, and Implementations display an explicit status message and stay in place. Tree-sitter and `pulldown-cmark` handle only folding and local document symbols and do not perform semantic code analysis.

The initial scope covers: Go to Definition, Find References, Go to Implementations, Document Symbols, multi-result selection, Back, and Forward. Rename, refactoring, editing, completion, Hover, diagnostics UI, Code Actions, Workspace Symbols, and SCIP are out of scope.

## 1. Non-Negotiable Product Boundaries

1. Latte Lens never downloads, installs, or upgrades language servers.
2. Built-in default language-server commands (`rust-analyzer`, `typescript-language-server --stdio`, `pyright-langserver --stdio`, `gopls serve`) are resolved from `PATH` on demand and must pass full executable trust validation. User-level configuration at `~/.latte/latte-lens.jsonc` (or `LATTELENS_CONFIG`) can override a command or disable a language family or the feature globally; workspace-level configs and workspace-contained executables are always rejected.
3. Trusted language servers are spawned lazily only after the user triggers semantic navigation; merely opening a workspace never starts an external process.
4. Never treat a "unique identically named symbol in the workspace" as a semantic definition. Workspace Symbol is not Definition, and code Definition has no AST fallback.
5. Folding and local document structure continue to be produced by the existing Tree-sitter / `pulldown-cmark` parsers without waiting on LSP.
6. Semantic navigation applies only to built-in `text` Preview; Diff, Info, and third-party `PreviewProvider` implementations do not participate.
7. Only `file:` URIs that pass no-follow regular-file validation are accepted: either inside the opened workspace root, or external dependency sources inside a verified package root (`go.mod`, `Cargo.toml`, `package.json`, `pyproject.toml`, or `setup.py`) opened read-only as `Dependency Source` without expanding Tree/Git or LSP workspace scope (see §5 and §9.3). Arbitrary out-of-workspace files and symlinks/reparse points remain rejected.
8. Rendering functions never read files, search `PATH`, spawn processes, or wait on locks or protocol responses.
9. An LSP server is an external process trusted by the user. Latte Lens rejects server-initiated edit requests, but cannot guarantee at the application layer that an arbitrary language server will not modify files itself; therefore executable command configuration is never read from inside a repository, and commands are never executed indirectly through a shell, `.cmd`, or `.bat`.
10. The existing public `PreviewProvider` contract remains unchanged.

## 2. Current Implementation Baseline

Implementation must plug into the following real seams rather than building a parallel synchronous UI path:

- [`src/main.rs`](../../src/main.rs): `Cli` handles workspace/file paths, `--attach`, and subcommands (`hook`, `hooks`, `ps`), and launches the TUI via `App::with_options` after loading user configuration.
- [`src/app.rs`](../../src/app.rs): `App::handle_key` handles global popups and modals (new-tab menu, tab palette, send-to-agent, navigation picker, preview find, edit mode, search) first, then global tab/view shortcuts, and finally `handle_tree_key` and `handle_content_key`. `FocusPane::Content` is the scope for editor and semantic navigation shortcuts.
- `App` manages Preview requests with `RequestGeneration` and merges `WorkerRuntime::take_completions` in `poll_background`; `apply_content_completion` is the single reducer for content identity, folds, search targets, and scroll position.
- [`src/runtime.rs`](../../src/runtime.rs): `WorkerRuntime` runs on a single `latte-lens-io` thread, `RequestSlot` retains the latest request, and `RequestGeneration::accept` rejects stale completions. Long-lived LSP sessions must not occupy this serial file/Git/Preview worker.
- `ContentIdentity` distinguishes normalized workspace-relative paths from dependency-relative paths under a validated package root; `ContentSnapshot` already carries `identity`, `fold_source`, and `fold_regions`. Navigation document identity extends this foundation and must never fall back to a UI label or bare filename.
- [`src/folding.rs`](../../src/folding.rs) already parses Rust, TypeScript/TSX, JavaScript/JSX, Python, and Go with Tree-sitter, and Markdown with `pulldown-cmark`. `fold_regions` enforces node, event, and region caps and runs on the background Preview path.
- `ContentVisualRow` projects original logical lines to wrapped/folded visual rows. `content_visual_rows`, `reveal_folded_line`, and `scroll_to_logical_line` guarantee positioning by original line and byte after expanding hidden lines; navigation must reuse them.
- Search uses an independent `SearchState`, centered popup, `ListState`, restore snapshot, and generation; Preview Find uses `PreviewFindState` and calls `reveal_folded_line` on matches. The navigation results picker reuses their layout and input conventions without being stuffed into Search query/session state.
- [`src/ui.rs`](../../src/ui.rs): `draw` renders the base layout first, then dims the underlay and draws the popup when Search is active; `draw_footer` defines explicit priorities for quit confirmation, errors, loading, clipboard, and help.
- `begin_content_selection` / `content_point_bounds` already map mouse columns to original `ContentPoint { line, byte }`; the precise navigation caret reuses the same mapping.
- [`tests/app_tui_integration.rs`](../../tests/app_tui_integration.rs) uses Ratatui `TestBackend` to verify focus, hitboxes, wrapping, folding, search, and copy behavior.
- [`scripts/e2e/fixtures.py`](../../scripts/e2e/fixtures.py) isolates `HOME`/`XDG`/Git configuration, [`scripts/e2e/scenarios.py`](../../scripts/e2e/scenarios.py) drives the production binary, and `ReadOnlyOracle` verifies that neither the repository nor host configuration was altered.

## 3. Overall Architecture

```text
App / input reducer
  │ NavigationRequest(generation, document_version, operation, origin)
  ▼
NavigationRuntime manager thread
  ├─ provider policy + resolved executable trust boundary
  └─ LspSession[(server_root, language_family)]
       ├─ independent bounded stdin writer thread
       ├─ framed stdout reader thread
       └─ bounded stderr drainer thread
  │ NavigationCompletion(generation, document_version, result/state)
  ▼
App::poll_background
  ├─ stale rejection
  ├─ zero / one / many result reduction
  ├─ same-file reveal or cross-file Preview request
  └─ history commit only after target Preview succeeds
```

Add `NavigationRuntime` rather than wiring LSP into the existing `WorkerRuntime`. Language servers speak a long-lived bidirectional protocol; their initialization, notifications, and stdout reads must not block Refresh, directory loading, or Preview. `NavigationRuntime` communicates with `App` exclusively through bounded channels, and the UI drains completions non-blockingly on each `poll_background` pass.

Exactly one LSP session is reused per `(server_root, language_family)` within a Latte Lens process. There is no fixed cap on total session count: the same language family in different nested repositories/server roots starts and retains independent sessions without rejecting or evicting other keys. Per-session and runtime-wide payload budgets, bounded channels, and request limits still apply independently.

## 4. Internal Model

All types below are crate-private; the public API is not expanded beyond the configuration/options entry point.

```rust
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct SourcePosition {
    /// 0-based logical line in the normalized Preview text.
    line: usize,
    /// 0-based UTF-8 byte offset within that logical line.
    byte: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SourceRange {
    start: SourcePosition,
    end: SourcePosition, // end-exclusive
}

#[derive(Clone, Debug)]
struct NavigationDocument {
    identity: ContentIdentity,
    absolute_path: PathBuf,
    disk_raw_len: u64,
    server_root: PathBuf,
    language: LanguageDescriptor,
    version: DocumentVersion,
    text: Arc<str>,
    line_index: Arc<LineIndex>,
    structure: Arc<StructureSnapshot>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DocumentVersion(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NavigationOperation {
    Definition,
    References,
    Implementations,
    DocumentSymbols,
}

#[derive(Clone, Debug)]
struct NavigationInvocation {
    generation: u64,
    operation: NavigationOperation,
    source_identity: ContentIdentity,
    source_version: DocumentVersion,
    origin: SourcePosition,
    origin_token: SourceRange,
    restore: NavigationRestore,
    history_intent: HistoryIntent,
}

#[derive(Clone, Debug)]
struct NavigationProtocolRequest {
    key: NavigationRequestKey,
    operation: NavigationOperation,
    origin: SourcePosition,
    document: Arc<NavigationDocument>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum NavigationTargetRange {
    Source(SourceRange),
    Utf16(lsp_types::Range),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NavigationTarget {
    document: ContentIdentity,
    range: NavigationTargetRange,
}

#[derive(Clone, Debug)]
enum NavigationResult {
    Locations { items: Vec<NavigationTarget> },
    Symbols { items: Vec<StructureSymbol> },
    Unavailable { reason: UnavailableReason },
    Failed { message: String },
    Cancelled,
}
```

`NavigationInvocation` is owned by `App` end-to-end from key press through results popup, staging, and history commit; the runtime receives only `NavigationProtocolRequest` and returns a request key and result without holding UI restore state, results popups, or history. A completion must match the invocation generation, source `ContentIdentity`, and `DocumentVersion`. File switching, refresh, issuing another navigation command, closing the popup, and quitting all invalidate prior generations; `$/cancelRequest` never replaces reducer stale checks.

LSP locations use the `Utf16` variant, while local Document Symbols use the `Source` variant. This enum flows unchanged through results, the results popup, pending transitions, and history; only the target full Preview's `LineIndex` may accurately normalize `Utf16` into `Source`, and UTF-16 character offsets must never be treated as bytes ahead of time.

### 4.1 Structure Snapshot and Fold Decoupling

The existing `fold_regions` pass is generalized into a single parse on the background Preview path producing three independent projections; foreground key and mouse reducers only consume snapshots and never re-parse:

```rust
struct StructureSnapshot {
    source: StructureSource,
    folds: Vec<FoldRegion>,
    symbols: Vec<StructureSymbol>,
    symbols_complete: bool,
    recognizable_tokens: RecognizableTokenIndex,
}

#[derive(Clone, Debug)]
struct RecognizableTokenIndex {
    ranges: Vec<SourceRange>,
    complete: bool,
}

#[derive(Clone, Debug)]
struct StructureSymbol {
    id: SymbolId,
    name: String,
    kind: SymbolKind,
    range: SourceRange,
    selection_range: SourceRange,
    parent: Option<SymbolId>,
    detail: Option<String>,
    container: Option<String>,
}
```

`FoldRegion` and `FoldAnchor` preserve their existing semantics; symbols do not reuse fold anchors, and changes in symbol ordering or naming must not clear fold state. The existing fold pipeline's parsing, budgets, normalization, and all-or-nothing return semantics remain intact: source code reuses the same Tree-sitter tree, but fold traversal and symbol traversal use independent `WorkBudget` instances; Markdown runs a separate bounded event pass for symbols. If symbol extraction fails, encounters an unrecognized name shape, exceeds caps, or exhausts its budget, it uniformly returns `symbols=[]` and `symbols_complete=false` — never returning partial symbols and never altering the folds that would otherwise be produced.

Folds retain the existing limits of 100,000 nodes, 50,000 Markdown events, and 4,096 regions with fail-closed behavior. Symbols are independently capped at 100,000 AST nodes or 50,000 Markdown events, at most 4,096 items, and a maximum nesting depth of 64. The recognizable-token pass also has a completely independent budget: at most 100,000 visited Tree-sitter nodes and at most 65,536 valid, non-empty, end-exclusive allowlisted named leaf ranges. A successful token index is sorted by `(start, end)`, deduplicated, and verified non-overlapping; a successful pass with zero tokens returns `ranges=[]` and `complete=true`. Any invalid candidate range, UTF-8/line-column conversion failure, range/count overflow, `ERROR`/`MISSING` allowlisted node, overlap, or traversal budget exhaustion fails whole as `ranges=[]` and `complete=false` without keeping a valid prefix. If Tree-sitter parsing itself fails, the token index is likewise empty and incomplete; after a successful parse, failure in any one of the three projections (fold, symbol, token) must never retroactively clear or alter the other two. Structure snapshots never contain reference edges, same-name indices, or Definition proofs.

#### 4.1.1 Exact Symbol Mapping

Every code symbol requires both the declaration node and its `name` field to be non-`ERROR`/non-`MISSING`, with valid non-empty UTF-8 name text; `range` is the declaration node's full end-exclusive byte range, and `selection_range` is the name node's full end-exclusive byte range. Single-line declarations also produce symbols. Anonymous functions, classes, arrow functions, lambdas, and `impl` blocks lacking the `name` field listed below never produce symbols; names must never be inferred from assignment left-hand sides, surrounding text, or sibling nodes.

| Language | Declaration node → `name` field | `SymbolKind` | Hierarchy |
| --- | --- | --- | --- |
| Rust | `function_item → name` | `Method` if an ancestor is `impl_item`/`trait_item`, otherwise `Function` | Nearest collected `trait_item`/`mod_item` |
| Rust | `struct_item`/`enum_item`/`union_item`/`trait_item`/`type_item → name` | `Type` | Nearest collected `mod_item` |
| Rust | `mod_item → name` | `Module` | Nearest collected `mod_item` |
| Rust | `impl_item` has no declaration `name` and is not collected; its fold stays as-is | — | Inner methods become root symbols when no collected parent exists |
| TypeScript | `function_declaration`/`generator_function_declaration → name` | `Function` | Nearest collected Module/Type |
| TypeScript | `method_definition`/`abstract_method_signature`/`method_signature → name` | `Method` | Nearest collected class/interface/module |
| TypeScript | `class_declaration`/`abstract_class_declaration`/`interface_declaration`/`enum_declaration`/`type_alias_declaration → name` | `Type` | Nearest collected Module/Type |
| TypeScript | `internal_module → name` | `Module` | Nearest collected Module; `ambient_declaration` lacks a uniform `name` field and is explicitly excluded |
| JavaScript | `function_declaration`/`generator_function_declaration → name` | `Function` | Nearest collected class/function |
| JavaScript | `method_definition → name` | `Method` | Nearest collected class |
| JavaScript | `class_declaration → name` | `Type` | Nearest collected class/function |
| Python | `function_definition → name` | `Method` when a direct/transparent descendant of the nearest collected class, otherwise `Function` | Nearest collected class/function; `decorated_definition` is transparent |
| Python | `class_definition → name` | `Type` | Nearest collected class/function |
| Go | `function_declaration → name` | `Function` | Root |
| Go | `method_declaration → name` | `Method` | Root; initial scope does not synthesize a parent from receiver text |
| Go | `type_spec → name` | `Type` | Root; folds still come from existing `type_declaration` |

The TypeScript table also applies to TSX; the JavaScript table also applies to JSX/MJS/CJS. Existing foldable constructs such as `function_expression`, `arrow_function`, `generator_function`, anonymous `class`, and Python lambdas remain foldable but do not enter Document Symbols. `parent` is always the nearest collected symbol among AST ancestors; crossing an uncollected anonymous node never manufactures a synthetic parent.

Markdown uses a dedicated heading stack: `Event::Start(Tag::Heading)` opens a candidate until the matching `TagEnd::Heading`; the name concatenates `Text` and `Code` events in order, maps `SoftBreak`/`HardBreak` to a single space, ignores all other inline events, and finally collapses whitespace and trims. Headings with empty resulting text are omitted. `selection_range` spans from the start of the first name-contributing `Text`/`Code` event to the end of the last; `range` matches the heading section's fold range — from the start of the heading line to immediately before the start of the next heading of equal or higher rank, or the end of the last line at EOF. `parent` is the nearest higher-rank heading on the heading-rank stack. Fenced code blocks produce folds only, never symbols.

If any declaration's byte range cannot convert cleanly to a `SourceRange`, parent depth exceeds 64, symbol count exceeds 4,096, or symbol traversal exhausts its budget, the file's symbols fail whole as empty with `symbols_complete=false`, while folds retain their independent result.

### 4.2 Navigation Caret

The existing `content_cursor_line` tracks only the logical line for folding/viewport control and is insufficient for emitting an LSP column. Add:

```rust
struct NavigationCaret {
    point: SourcePosition,
    preferred_display_column: usize,
}
```

- On successful Preview load, the caret starts at the first non-whitespace grapheme on line 0, or `(0, 0)` for an empty file.
- Regular mouse clicks update the caret via the existing `content_point_bounds`; drag-selection and copy semantics remain unchanged.
- `Alt`+click updates the caret first and then triggers Definition; `Alt`+hover updates only the independent hover highlight.
- Preview Find hits, Document Symbol selections, and navigation targets move the caret to `range.start`.
- `j`/`k` keep scrolling one visual row; `sync_content_cursor_to_scroll` also moves the caret to the first non-whitespace grapheme of the new top logical line without altering `←`/`→` pane focus semantics.
- The caret is not a text-editing cursor, accepts no character input, and does not display a persistent underline. Only an exact `Alt`+hover hit on a complete token renders an independent underline hint; semantic shortcuts query only the background-built `RecognizableTokenIndex`, and an incomplete index, whitespace, end-of-line, or miss displays a status message without sending an LSP request.
- Selection, copy, navigation hover, and navigation target highlight are four independent states; target highlight must never masquerade as selection, which would change `Ctrl+C`'s existing quit/copy branching.

## 5. UTF-8, UTF-16, and URIs

LSP's default position encoding is UTF-16. Client `initialize` declares only `utf-16`; if a server explicitly chooses UTF-8 or UTF-32, the session is marked incompatible rather than guessing a conversion.

`LineIndex` is constructed from the complete `NavigationDocument.text` sent to LSP:

- Split logical lines on `\n`; the `\r` of CRLF is excluded from addressable line content.
- Internal byte offsets must lie on a UTF-8 scalar boundary and must not exceed the end of the line's content.
- Internal → LSP: sum `chars().map(char::len_utf16)` over the line's byte prefix.
- LSP → internal: accumulate UTF-16 code units scalar by scalar; landing in the middle of a surrogate pair, past the end of a line, or past the line count returns an error rather than clamping.
- Combining marks contribute their own UTF-16 code units; terminal display width never enters protocol columns.
- Deterministic unit tests cover emoji, CJK characters, combining marks, CRLF, empty lines, end-of-line positions, and invalid half-surrogates.

Built-in text Preview builds a `NavigationDocument` only when neither `PREVIEW_MAX_BYTES` nor `PREVIEW_MAX_LINES` truncation was triggered. Background `execute_content` reconstructs the read-only document by joining Preview's full `lines` with `\n`; this normalizes line endings only, preserves line/column semantics for all four initial languages, and avoids re-reading disk on keypress as well as Preview/LSP content races. A truncated Preview displays `Navigation unavailable: preview is truncated.` and never masquerades truncated text as a full `didOpen`.

LSP URI conversion uses `url::Url::from_file_path` / `to_file_path` and then converts to/from `lsp_types::Uri`. Only `file:` URIs with no query or fragment are accepted. Before entering `App`, every server-returned location must convert to a platform path and follow one of two mutually exclusive paths:

1. **Workspace source**: passes `inspect_content_path(Some(app.root), path)` no-follow regular-file validation confirming it lies inside the user-selected `App::root`, then converts to a workspace-relative `ContentIdentity`.
2. **Dependency source**: when outside the workspace, walk upward from the file's parent directory by at most 32 levels; every traversed directory and the target file must pass no-follow regular-file validation bounded at the filesystem root, and one level must contain its own regular-file manifest: `go.mod`, `Cargo.toml`, `package.json`, `pyproject.toml`, or `setup.py`. That manifest directory becomes the controlled content root, converting the target to `ContentIdentity::Dependency { root, relative, server_root }`. `root` bounds Preview safety only while `server_root` remains the originating workspace/repository root; opening a dependency never expands the LSP session or Tree/Git workspace scope.

Non-`file:` URIs, out-of-workspace paths lacking a verified package root, symlinks/reparse points, directories, missing files, and unrepresentable Windows URIs are discarded and counted. If a non-empty response becomes empty after filtering, display `Navigation target is outside the opened workspace or unsafe.` with no AST fallback.

## 6. Languages, Workspace Root, and Server Configuration

### 6.1 Language Mapping

| Family | Extensions | LSP `languageId` | Built-in default command |
| --- | --- | --- | --- |
| Rust | `.rs` | `rust` | `rust-analyzer` |
| TypeScript / JavaScript | `.ts`/`.mts`/`.cts` → `typescript`; `.tsx` → `typescriptreact`; `.js`/`.mjs`/`.cjs` → `javascript`; `.jsx` → `javascriptreact` | Per left column | `typescript-language-server --stdio` |
| Python | `.py`/`.pyi` | `python` | `pyright-langserver --stdio` |
| Go | `.go` | `go` | `gopls serve` |

Markdown supports only local Document Symbols and never starts a Markdown LSP. Unrecognized extensions have no LSP in the initial scope and no code definition fallback.

### 6.2 Server Root

For a target file, select the deepest initialized repository from the latest `RepoGraph::repositories()` whose `worktree` lies inside `App::root` and contains the file. Fall back to `App::root` if no candidate matches. If the opened workspace is a subdirectory of an enclosing Git repository, never promote the outer worktree to LSP root, as doing so would expand the user-selected read boundary.

The session key is the normalized `(server_root, language_family)`. TypeScript and JavaScript files in the same nested repo share one `typescript` session; different nested repos do not share sessions. After a Refresh updates `RepoGraph`, existing sessions are not migrated; if a subsequent navigation computes a different key, a new session is opened while the old key's session remains reusable when hit again until process exit or session failure/cleanup.

### 6.3 Configuration Files and Precedence

Latte products store user-level configuration under `~/.latte`. Code navigation is enabled by default and discovers the built-in server command for each language on `PATH`; Latte Lens reads only user-level product configuration and never scans repository configuration:

- Default on Linux, macOS, and Windows: `~/.latte/latte-lens.jsonc` (`~` resolves from `%USERPROFILE%` on Windows and `$HOME` on other platforms).
- `LATTELENS_CONFIG`: overrides the path with another absolute product config path; relative paths are rejected.

If an explicit config path is missing or contains invalid JSONC, code navigation is disabled globally with a status message; a missing default file is not an error and uses built-in defaults. `code_navigation` is the feature configuration domain, and `language_server` is the implementation selected by `engine.type`. Fields override built-in defaults selectively: omitted fields inherit defaults, `enabled=false` disables, and an explicit `engine.command` replaces that language's default command. The schema is fixed as:

```jsonc
{
  "code_navigation": {
    "languages": {
      "rust": {
        "engine": {
          "type": "language_server",
          "command": ["/opt/bin/rust-analyzer"],
        },
      },
      "python": { "enabled": false },
    }
  }
}
```

- Reading the config file uses a no-follow/reparse-safe regular-file boundary independent of `App::root`: read at most 65,537 bytes and parse only on EOF with length ≤ 64 KiB. Contents must be strict UTF-8 without a BOM.
- The parser accepts JSONC line comments, block comments, and trailing commas, rejects duplicate keys at every object level, and enforces `deny_unknown_fields` on the top-level object, feature block, family map, language entries, and engine block. `engine.type` must be `language_server`. At most 4 language entries are allowed.
- `command[0]` must be 1..=4,096 bytes with no NUL; remaining argv entries are capped at 16 items, each ≤ 4,096 bytes, cumulative ≤ 16 KiB, all NUL-free. Any file-size, UTF-8, schema, duplicate-key, string, or array cap failure disables the entire configuration, produces a sanitized warning of at most 240 characters, and never enters `PATH` resolution.
- Feature-level `enabled=false` disables code navigation globally; family-level `enabled=false` disables only that family. Omitting the feature block, a family, `enabled`, or `engine` inherits built-in defaults (`rust-analyzer`, `typescript-language-server --stdio`, `pyright-langserver --stdio`, `gopls serve`).
- `command[0]` may only be an absolute path or a bare basename with no path separators. `./server`, `../server`, and all other relative paths are rejected to prevent executing repository files after setting the child `cwd` to `server_root`.
- Default and custom basenames are resolved by Latte Lens walking `PATH`: inspect only absolute `PATH` entries, ignore empty entries, `.`, and relative entries, and always resolve to an absolute executable. If a built-in default command is missing or fails validation, only that family becomes unavailable without affecting other families; an invalid explicit custom command still fails closed for the entire configuration.
- Absolute programs and resolved basenames go through the same trust validation: first canonicalize the user-configured or package-manager-installed entry, allowing the entry itself to be a symlink pointing to a host tool (or a canonicalizable link/reparse entry on Windows); broken links and cycles fail. Only the canonical target is stored in settings, so retargeting the original entry link later cannot alter the current authorization. Every path component of the canonical target is then checked with `symlink_metadata` to reject residual symlinks (and residual reparse points on Windows); the final target must be a regular file outside `App::root`. Unix records the canonical file's `(st_dev, st_ino, mode)`, and Windows records volume serial + file ID + regular/reparse attributes via a no-follow handle; this identity is used solely for change detection and does not claim handle-bound execution. Any executable located inside the workspace is rejected even if explicitly listed in user config, preventing opening a repository from executing repository contents.
- Unix/macOS additionally require at least one execute bit on the final file. On Windows, basename resolution tries only the exact name and `.exe` and never checks the current working directory; absolute paths accept only case-insensitive `.exe` and explicitly reject case-insensitive `.cmd`, `.bat`, `.com`, `.ps1`, and any shell/interpreter-associated file. Windows reparse-point checks use the existing `windows-sys` file attributes.
- `NavigationSettings` stores only the canonical absolute program path, bounded args, and initial identity — never the original entry link. **Every** spawn re-runs component-wise no-follow/reparse, regular-file, execute/native-`.exe`, workspace-exclusion, canonical-path, and identity checks in the same function immediately before invoking the process API; any mismatch returns `Configured language server changed since validation.` without spawning or auto-reauthorizing. Unix passes the absolute path directly to `Command::new`; Windows passes it as a non-null `CreateProcessW.lpApplicationName`. Both platforms encode arguments individually and never assemble a shell command string.
- This boundary defends against an **adversary inside the opened workspace**: repository contents cannot supply, replace, or redirect a language server via symlinks or reparse points. A narrow path-replacement window still exists between the final check and OS path-based image loading, because neither `execve` nor `CreateProcessW` offers a uniform "execute from already-validated handle" semantic usable here. Consequently, an actor capable of modifying a host executable or its parent directory outside the workspace that the user has trusted belongs to the host/toolchain trust boundary, outside the workspace-adversary guarantee. Implementation, README, and footer messages must never claim executable identity is atomically locked across spawns, nor characterize this limitation as Windows being unsupported.
- Initial scope does not accept custom environment variables, workspace-specific commands, `initializationOptions`, or arbitrary server commands in config. Child processes inherit the Latte Lens environment with `cwd` fixed to `server_root`.
- Passing trust validation only marks a server as launchable; actual spawning happens lazily on the first semantic navigation request.

To preserve embedding and test determinism, expose the additive constructor `App::with_options(path, registry, AppOptions)`:

```rust
pub struct AppOptions {
    pub navigation: NavigationSettings,
    pub navigation_config_warning: Option<String>,
    pub initial_file: Option<PathBuf>,
}

impl Default for AppOptions {
    fn default() -> Self {
        Self {
            navigation: NavigationSettings::disabled(),
            navigation_config_warning: None,
            initial_file: None,
        }
    }
}
```

Both `App::new` and `App::with_preview_registry` use `AppOptions::default()`, never read `HOME`, `USERPROFILE`, or `PATH`, and always default to navigation disabled. Production `main` canonicalizes the CLI workspace first, explicitly calls `load_user_configuration(&workspace_root)` to merge built-in defaults with user configuration, resolve basenames, and run trust validation, and then invokes public additive `App::with_options`. `App::with_options` accepts only already-resolved absolute trusted settings and runs a second `PATH`-free defensive check once the canonical App root is known. A missing default config yields discoverable default settings; an invalid config returns disabled settings plus a warning and must never prevent the TUI from starting. Tests and embedders explicitly inject `NavigationSettings::disabled()` or fake settings without touching host configuration. Existing constructors and the `PreviewProvider` signature remain unchanged.

## 7. Provider Precedence

### 7.1 Definition

The precedence order is fixed:

1. If no trusted engine is available for the family, display `Code navigation is unavailable for Rust: no language server was found.` (using the target language's display name) and stay in place.
2. If the configured session is in `Backoff`/`Failed`, or `initialize` did not declare Definition capability, display the exact status without sending a request or falling back.
3. If the configured session is `Starting`, retain only the latest generation and send `textDocument/definition` once `Ready`.
4. If LSP returns a valid `null`/empty result, display `No definition found.`; one valid result jumps directly, and multiple results open the results popup.
5. Out-of-workspace/unsafe results, protocol errors, timeouts, crashes, or malformed responses display the corresponding status and stay in place.

Tree-sitter, `pulldown-cmark`, Search, Document Symbols, and same-name workspace symbols are never Definition providers in any state. There is no `LocalDefinitionProof`, same-file name lookup, or pseudo-semantic index.

### 7.2 References and Implementations

Use only a resolved, `Ready` LSP session. When the server is unavailable, lacks the capability, or fails the request, stay in place and show status; never fall back to AST or workspace text search. Valid empty results show status; for References and Implementations, one or more results always open the results popup rather than auto-selecting a unique match.

### 7.3 Document Symbols

Document Symbols is local structural navigation rather than semantic definition:

1. When `StructureSnapshot.symbols_complete=true`, immediately use Tree-sitter / `pulldown-cmark` symbols.
2. When the language is unsupported locally or the structure budget was incomplete, and the family's LSP is `Ready` with `documentSymbol` support, query LSP.
3. When neither is available, show status.

Tree-sitter symbols take priority so `Ctrl+S` is never slowed by LSP startup; LSP `documentSymbol` serves as a fallback when local structural parsing is unavailable. Folds always consume `StructureSnapshot.folds` exclusively and never consume LSP symbol ranges.

## 8. LSP stdio Protocol

### 8.1 Framing and JSON-RPC

Use a small owned transport rather than introducing an async runtime or full editor framework:

- The stdout reader accepts exactly one ASCII case-insensitive `Content-Length: N\r\n` header, terminated by a blank `\r\n` line. After trimming, `N` must be an unsigned decimal integer in `1..=4 MiB`; missing, duplicate (even with the same value), negative, overflowing, or non-decimal values fail the session.
- Headers including the terminating blank line are capped at 8 KiB, and each JSON body is capped at 4 MiB. An optional `Content-Type` header may appear at most once; its media type must be ASCII case-insensitive `application/vscode-jsonrpc`, with either no charset or exactly one ASCII case-insensitive `charset=utf-8` / `charset=utf8` parameter. Duplicate `Content-Type`, duplicate charset, other charsets, extra parameters, or malformed parameters fail the session; other unknown headers are ignored.
- Handle partial frames, multiple frames, and split headers/bodies within a single read; never assume read boundaries match message boundaries.
- JSON-RPC IDs normalize strictly to `RpcId::Signed(i32) | RpcId::String(String)`. Inbound server requests accept only signed `i32` integers or strings; negative integers and string IDs are echoed verbatim in responses. Fractional numbers or out-of-range signed `i32` server-request IDs receive `-32600 Invalid Request` with `id:null`; `null` IDs are used only for Parse error / Invalid Request and can never match a pending client request.
- The client ID allocator starts at `0` and produces monotonic `0..=i32::MAX`, where `i32::MAX` may be allocated at most once. The next allocation produces `RequestIdExhausted`, fails pending requests, and triggers forced cleanup/restart; the new session/epoch resets the allocator to `0` without ever wrapping or reusing IDs in the old session. Transport events carry the session epoch; late responses from an older epoch are rejected and counted before matching so they can never collide with a reused ID in the new session. Cancelled or timed-out IDs in the current epoch are retained in a bounded retired-ID set of at most 64 entries so late responses match and remove a tombstone; inserting a 65th entry triggers a forced restart rather than allowing an unbounded stale-ID set to mask response errors.
- Every envelope must be a single JSON object with `jsonrpc == "2.0"`. Server requests must have a string `method` and a string/integer ID; notifications have no ID; responses must have a matching pending ID and contain exactly one of `result` or `error`. In the current epoch, any response with a fractional, out-of-range signed `i32`, or `null` ID, invalid shape, or unmatched ID is an invalid response that immediately fails the session; only responses unambiguously belonging to an older epoch are rejected as stale without tainting the new session.
- When a body is not valid JSON, make a best-effort write of `-32700 Parse error` with `id:null` and immediately fail the session. When a body is valid JSON with an invalid server-request or notification envelope, reply with `-32600 Invalid Request`, and fail the session after 3 consecutive invalid inbound envelopes. Any response violating the response contract above fails the session immediately — without three-strike tolerance and without replying with an error to a response. Known server requests with missing or malformed `params` receive `-32602 Invalid params` without panicking or executing a default action.
- Stdout must carry only LSP frames; non-protocol stdout is treated as malformed. Stderr is drained continuously by a dedicated thread keeping only the sanitized final 16 KiB per session so the child cannot deadlock on a full pipe.

Each child's stdin is uniquely owned by a dedicated bounded writer thread; the manager serializes complete frames and uses `try_send`, never writing or flushing on the manager thread. The writer uses `sync_channel(16)`, and all queued frames for the session are simultaneously constrained by a 1 MiB writer cap and the payload permits below. Permit failure on a single frame, a full channel, or any write/flush error sends back a bounded control event and triggers forced cleanup. After a successful write+flush, the writer releases its permit and sends an ack; the manager never blocks waiting synchronously for acks, so one stalled child stdin never blocks other sessions, timeouts, cancellation, or `App` input. Writer→manager control events use a per-session `sync_channel(16)`; a full event channel is treated as a stalled session consumer and triggers forced cleanup rather than unbounded ack buildup.

Every payload allocation simultaneously acquires a checked per-session **32 MiB** permit and a runtime-wide **192 MiB** global permit; any checked add/multiply overflow, capacity-growth failure, or permit-acquisition failure fails whole without delivering a prefix or `truncated=true`. Accounting covers: the frame being assembled by the stdout reader, up to 2 queued frames in the stdout channel, the manager's current frame, the JSON scratch **reservation**, the normalized result / `App` completion, queued writer frames, the 16 KiB stderr tail, the disk revalidation buffer, and `NavigationDocument`'s text/`LineIndex`/`RecognizableTokenIndex` allocations. `Arc`-shared data is charged once, and its permit owner must stay alive until the last owner drops.

The auditable worst-case concurrent payload formula for a single session is fixed at `R4 + Q8 + M4 + S4 + O1 + W1 + D3 + V0.501 + E0.016 = 25.517 MiB`:
- `R`/`Q`/`M`: 1 body being read by the reader (4 MiB), 2 bodies queued in the stdout channel (8 MiB), and 1 body being parsed by the manager (4 MiB).
- `S`: serde scratch reservation equal to the current body length, capped at 4 MiB.
- `O`: at most 1 MiB normalized result (the same allocation moves into the completion).
- `W`: 1 MiB combined writer queue cap.
- `D`: 3 MiB hard sub-cap for per-session retained navigation document state (512 KiB text, at most 2,001 line offsets, 65,536 `SourceRange` token capacity, and metadata).
- `V`: `PREVIEW_MAX_BYTES + 1` revalidation buffer (0.501 MiB).
- `E`: 16 KiB stderr tail (0.016 MiB).

The remaining ≥ 6.483 MiB is still governed by the same permits for frame headers, bounded `Vec`/`String` capacity, and fixed channel envelopes; it is not an unaccounted free zone. Total session count has no fixed cap, while the 192 MiB global permit bounds aggregate admitted payload across all sessions so no number of sessions can simultaneously hit the 32 MiB peak; admission failures return a small error and never deliver partial results. Locations are capped at 2,000, document symbols at 4,096, combined symbol `name`/`detail`/`container` text at 512 KiB, and a single normalized result at 1 MiB.

Permit tokens transfer with buffer/result ownership along reader → queue → manager → parser/result → completion/`App`; the previous owner must never keep a duplicate charge or an unaccounted clone, and drop/cancel/stale/failure releases the permit synchronously when its owner frees the allocation. Before invoking `serde_json`, run a zero-output-allocation `JsonPreflight`: a string- and escape-aware scan of a single top-level value that rejects nesting deeper than 128 and any JSON number token longer than 128 encoded bytes. Preflight is purely a resource guard and does not replace JSON grammar validation.

**Before** calling `serde_json::Deserializer::from_slice(manager_body)`, the parser must acquire a `ScratchPermit` of exactly `manager_body.len()` bytes and hold it until both `Deserialize` and `Deserializer::end()` return. `serde_json 1.0.150` privately owns `Deserializer.scratch: Vec<u8>`, which grows on escaped strings and certain numeric paths; a custom visitor cannot inject, cap, or inspect that `Vec`, so this design uses a body-length reservation as its worst-case scratch charge on bounded input and never claims that visitors control serde's internal allocation. Nor is allocator capacity rounding a strict RSS hard limit; 32 MiB / 192 MiB are Latte Lens's logical payload admission limits. README, status/footer text, and error messages must refer to this solely as the `navigation payload budget` — never as "process/session physical memory hard-capped at 32/192 MiB", an RSS ceiling, or an allocator hard cap. If acquiring the scratch permit fails, calling serde is forbidden. The envelope parser borrows the manager frame and uses bounded visitors to build bounded target types directly; visitors acquire output permits **before** copying decoded strings, `Vec`s, or maps, and building unrestricted `serde_json::Value` or unbounded containers is forbidden. An escaped string approaching 4 MiB either succeeds cleanly within its target field cap or fails whole; a number approaching 4 MiB is rejected in preflight by the 128-byte token cap.

Sessions are uniquely reused by normalized key with no fixed session-count limit; `App`→manager commands use `sync_channel(32)`; per-session pending JSON-RPC requests are capped at 64; `App` completions use a `VecDeque(16)`. A full stdout frame channel signals a stalled protocol consumer and fails the session immediately (never dropping frames). When the `App` command channel is full, only `NavigationRequest` may enter a single "latest wins" overflow slot replacing any older generation; Shutdown and Cancel use independent atomic wake flags and are never dropped. Before enqueuing a completion, evict the lowest-generation stale completion and release its permit; if the current generation still cannot satisfy both the 16-item cap and session/global permits, downgrade the full result to a small `Failed("navigation completion queue is full")` and `App` must clear loading. Attempting to insert a 65th entry into the pending map fails the current request and restarts the session. No overflow path may deliver partial results.

### 8.2 Initialization and Capabilities

Completed within 5 seconds of spawn:

1. `initialize`: include `processId`, `clientInfo = latte-lens`, `rootUri`, a single `workspaceFolders` entry, and declare only the capabilities needed for Definition, References, Implementation, DocumentSymbol, `workspaceFolders`, UTF-16, and cancellation, all with `dynamicRegistration=false`.
2. Verify that `InitializeResult.capabilities.position_encoding` is omitted or UTF-16.
3. Normalize capabilities:

```rust
struct NavigationCapabilities {
    definition: bool,
    references: bool,
    implementations: bool,
    document_symbols: bool,
    text_document_sync: TextSyncCapability,
}
```

4. Send the `initialized` notification, then send `didOpen` if required by the sync matrix, and finally send the user's request.

`ServerState` distinguishes every lifecycle phase explicitly:

```rust
enum ServerState {
    Disabled { reason: String },
    Unavailable { reason: String },
    Starting { since: Instant },
    Ready { capabilities: NavigationCapabilities },
    Backoff { attempt: u8, retry_at: Instant, error: String },
    Failed { error: String },
    StoppingShutdown,
    StoppingForced,
}
```

New user requests arriving during `Starting` supersede older pending requests; once `Ready`, only the latest generation is executed.

### 8.3 Document Sync

Latte Lens is a read-only viewer and never emits `didChange`:

- Normalize `TextDocumentSyncCapability` into independent `open_close: bool` and `change: None | Full | Incremental` values with no other defaults:

  | Server capability shape | `open_close` | `change` |
  | --- | --- | --- |
  | Missing capability or shorthand `None` | `false` | `None` |
  | Shorthand `Full` | `true` | `Full` |
  | Shorthand `Incremental` | `true` | `Incremental` |
  | Options object | `open_close.unwrap_or(false)` | `change.unwrap_or(None)` |

- Latte Lens never sends `didChange` in any matrix branch. When `open_close=false`, it also never sends `didOpen`/`didClose` and issues requests directly against the file URI; `change=None` and `open_close` remain two independent flags.
- When `open_close=true`, send a single `textDocument/didOpen` for the requested document using the full `NavigationDocument.text`. When switching documents or when `DocumentVersion` changes, send `didClose` for the old URI before sending `didOpen` for the new snapshot.
- Both `change=Full` and `change=Incremental` are compatible with read-only snapshots: Latte Lens performs no edits, so it never sends `didChange` and must not misclassify `Incremental` as incompatible.
- When `change=None` **or** `open_close=false`, before every `definition`/`references`/`implementation`/`documentSymbol` request, submit source-file revalidation via `try_send` to a disk-snapshot lane isolated from both the manager and Preview worker. That lane allows strictly 1 active + 1 queued job across the entire navigation runtime; never block waiting for the queue — fail locally with status and send no LSP request when full. Each job's deadline is `min(500 ms, request remaining deadline)`; deadline, cancel, and generation failures complete locally, and late results are discarded by job generation and must never trigger a delayed LSP request.
- Each disk-snapshot job reuses Preview's `inspect_content_path` no-follow/reparse-safe regular-file boundary, checks cancel, generation, and deadline before opening and before every ≤ 64 KiB read, reopens the same absolute path, reads at most `min(PREVIEW_MAX_BYTES + 1, NavigationDocument.disk_raw_len + 1)` bytes, and requires EOF, unchanged `disk_raw_len`, matching `ContentIdentity`, strict UTF-8, and staying within Preview's byte/line caps. It then applies the exact same BOM and CRLF/LF normalization as `execute_content` and compares byte-for-byte against `NavigationDocument.text`. Any mismatch returns `StaleDocument`, sends no LSP request, and displays `File changed on disk; refresh Preview.`. Tests must inject opener, reader, clock, and cancel hooks so active/queued limits, queue-full handling, the 500 ms cap, chunked cancellation, and late-result rejection are verified without real sleeps. When `open_close=true`, `change` supports `Full`/`Incremental`, and the exact snapshot has already been opened via `didOpen`, skip re-reading the current document; every returned target still undergoes URI and no-follow safety validation.
- The disk lane has exactly one long-lived thread and **never** spawns a replacement thread when an active read times out. A deadline only fails the request generation and prevents sending the LSP request; if the underlying regular file resides on a broken network/virtual filesystem and an OS `read` never returns, the lane is marked `WedgedRead`, drops its single queued job, and fails subsequent revalidation-requiring requests immediately with `File revalidation worker is unavailable.`. This bounds worst-case leakage to one blocked thread and one accounted 512 KiB + 1 byte buffer instead of accumulating threads per request.
- `NavigationRuntime::drop` sets lane cancellation, drops the queued sender, and waits at most 100 ms for `DiskLaneDone`. If an injected reader or OS read still has not returned, Rust/`std` provides no portable safe way to cancel an arbitrary blocking file read; drop detaches the `JoinHandle` rather than performing an unbounded join. That thread may hold only its file handle, accounted buffer, `Arc<AtomicBool>` cancel flag, and a one-shot sender whose receiver has been dropped — never `App`, a session, a process/job handle, runtime command/completion senders, or mutable workspace state. If the read eventually returns, it observes cancel, releases the file/buffer/permits, fails to send, and exits. Tests verify bounded drop using a never-returning injected reader and explicitly assert this as teardown degradation rather than a false "all threads joined" guarantee.
- `didOpen` versions use checked `i32`. Upon reaching `i32::MAX`, send `didClose` and perform an orderly session restart so the new session starts at `1`; never wrap or reuse an old session version.
- Never send truncated Preview contents to a server.

### 8.4 Requests and Responses

- Definition: `textDocument/definition` accepts `null`, `Location`, `Location[]`, or `LocationLink[]`; `LocationLink` prefers `targetSelectionRange`.
- References: `textDocument/references` sends `includeDeclaration=true` and accepts only `null` or `Location[]`; non-empty results always open the results popup.
- Implementations: `textDocument/implementation` accepts the exact same nullable shapes as Definition; non-empty results always open the results popup.
- Document Symbols: `textDocument/documentSymbol` accepts `null`, nested `DocumentSymbol[]`, or flat `SymbolInformation[]`. Both `null` and an empty array normalize to empty symbols; a non-empty array must commit to a single variant upfront and maintain it throughout rather than guessing per item.
- `DocumentSymbol[]` implicitly belongs to the currently requested document: flatten in depth-first preorder while preserving true nested `parent` links; `name.trim()` must be non-empty, and `detail` is display metadata only. Both `range` and `selectionRange` must convert cleanly from UTF-16 via the current `NavigationDocument.line_index` into end-exclusive `SourceRange`s with `selectionRange` contained inside `range`. Maximum nesting depth is 64; unknown or unmapped LSP `SymbolKind` values map to internal `Other` without inferring from names.
- `SymbolInformation[]` remains flat: every item has `parent=None`, and `containerName` is display metadata only (never synthesize a hierarchy). Every location URI, once normalized, must equal the currently requested document and pass the URI/no-follow safety boundary; name and UTF-16 range validation follow the same non-empty, bounds, and `Source` conversion rules as the nested variant. Any cross-file URI fails the entire symbol response.
- Each `name`, `detail`, or `container` is capped at 4 KiB, and all three combined are capped at 512 KiB. Mixed variants, invalid items, invalid/out-of-bounds ranges, failed selection containment, cross-file URIs, or exceeding depth/count/1 MiB byte caps fail the entire request without retaining a valid prefix or synthesizing parents.
- Results are safety-filtered first, then sorted by workspace-relative path (or safe display path), start line, start character, and end, and deduplicated. At most 2,000 locations or 4,096 symbols are accepted; exceeding any count or byte cap returns a small `Failed` result without setting a `truncated` flag or returning partial results.

Timeouts: 5 seconds for `initialize`, 3 seconds for normal navigation requests, and 1 second for `shutdown`. On a new request, `Esc`, content generation change, or `App` exit, send `$/cancelRequest` for any still-pending user request and immediately complete locally as `Cancelled` on the current generation; its epoch ID enters the bounded retired-ID set so a late response only matches the tombstone and is discarded, while any other unmatched response still fails the session as an invalid response. A navigation timeout likewise cancels first and returns `Failed` while allowing the session to continue; an `initialize` timeout immediately enters cleanup/backoff. Server `RequestCancelled` maps to `Cancelled`; other JSON-RPC errors preserve a sanitized message of at most 240 characters. Any stdin write or flush failure reported via a writer event immediately fails all pending requests and enters forced cleanup.

### 8.5 Server-to-Client Messages

Required replies to inbound server requests:

| Method | Response |
| --- | --- |
| `workspace/configuration` | Array of `null` matching `items` length |
| `workspace/workspaceFolders` | Single-element array with the current folder |
| `client/registerCapability` / `client/unregisterCapability` | `null`, without modifying static capabilities |
| `window/workDoneProgress/create` | `null` |
| `workspace/applyEdit` | `{ "applied": false, "failureReason": "Latte Lens is read-only" }` |
| `window/showMessageRequest` | `null` |
| Unknown request | JSON-RPC `-32601 Method not found` |

`window/logMessage` and `window/showMessage` may be routed to sanitized debug/status messages; `$/progress`, telemetry, and `textDocument/publishDiagnostics` are bounded-parsed and discarded. Initial scope renders no diagnostics and never executes `workspace/executeCommand`, `Command`, `CodeAction`, or edits.

### 8.6 Crashes, Backoff, and Cleanup

- Initialization or runtime exit fails active requests and enters exponential backoff: 1, 2, 4, 8, and 30 seconds.
- After 5 consecutive startup/crash failures, the session enters `Failed` and stops auto-restarting for the remainder of the process lifetime; status instructs the user to check configuration and restart Latte Lens. Staying stably `Ready` for 60 seconds resets the consecutive failure counter.
- Triggering navigation during backoff displays the remaining cooldown without rapid restart loops.

The spawner returns an `OwnedProcessTree` rather than a bare `Child`, and executes the final pre-spawn revalidation from §6.3 before entering platform-specific code.

#### 8.6.1 Unix/macOS Process Group

- Spawn with the canonical absolute program path, per-item args, `current_dir(server_root)`, piped stdio, and `std::os::unix::process::CommandExt::process_group(0)`. After spawning, verify `getpgid(pid) == pid`; otherwise terminate and reap the direct child before returning. Parent pipe ends retain `CLOEXEC`; neither a shell nor a user `pre_exec` closure is used.
- Forced cleanup sends `kill(-pgid, SIGTERM)` while the direct child is still unreaped, escalates to `kill(-pgid, SIGKILL)` after 250 ms if the process group still exists, waits/reaps the direct child, and confirms `kill(-pgid, 0) == ESRCH` before declaring the group empty. Descendants inherit the process group, enabling tree-first cleanup even if the direct child exits early while a descendant still holds pipes open. If an explicitly trusted server deliberately escapes via `setsid`/`setpgid`, that lies outside the trusted-server boundary, and documentation must never claim to constrain malicious servers.

#### 8.6.2 Windows x86_64 Direct `CreateProcessW`

Windows x86_64 within the existing release matrix must be fully implemented with no "Windows unavailable" branch; the baseline is Windows 10 / Windows Server 2016 and newer. Use `windows-sys = 0.61.2` with features `Win32_Foundation`, `Win32_Storage_FileSystem`, `Win32_Security`, `Win32_System_Environment`, `Win32_System_IO`, `Win32_System_JobObjects`, `Win32_System_Memory`, `Win32_System_Pipes`, and `Win32_System_Threading`.

The spawn sequence is fixed as follows; failure at any step runs reverse RAII cleanup so no half-initialized handles escape:

1. Call `CreatePipe` three times with inheritable `SECURITY_ATTRIBUTES`; immediately call `SetHandleInformation(HANDLE_FLAG_INHERIT, 0)` on the parent stdin-write, stdout-read, and stderr-read handles while keeping child stdin-read, stdout-write, and stderr-write inheritable.
2. Call `InitializeProcThreadAttributeList(null, 2, 0, &size)` to query buffer size, allocate with `GetProcessHeap` + `HeapAlloc(HEAP_ZERO_MEMORY)`, and re-initialize with the same attribute count `2`. The two attributes are `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (populated with the exact three child handles) and `PROC_THREAD_ATTRIBUTE_JOB_LIST` (populated with the Job created in step 6). Both the handle array and Job handle storage remain alive past `CreateProcessW` return, and every path calls `DeleteProcThreadAttributeList` followed by `HeapFree`.
3. Configure `STARTUPINFOEXW.StartupInfo.cb = size_of::<STARTUPINFOEXW>()`, `dwFlags = STARTF_USESTDHANDLES`, child stdio handles, and a zeroed `PROCESS_INFORMATION`.
4. Pass the final validated absolute `.exe` as `lpApplicationName` and build a mutable NUL-terminated UTF-16 command line. Always double-quote `argv0` and every argument: `n` backslashes preceding a quote become `2n+1` backslashes plus the quote, `n` backslashes before the closing quote become `2n` backslashes, all other characters pass through verbatim, and arguments are separated by a single space. Reject any embedded NUL or total length exceeding 32,767 UTF-16 units including the terminating NUL. This fixes the CRT/`CommandLineToArgvW` argv contract and does not pretend to accommodate non-standard servers with bespoke raw command-line parsers.
5. Pass the block from `GetEnvironmentStringsW` verbatim as `lpEnvironment` and unconditionally call `FreeEnvironmentStringsW` after create returns. Use creation flags `CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED | CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT`, `cwd` set to absolute `server_root`, null security attributes, and `bInheritHandles=TRUE`; the handle list isolates any unrelated inheritable handles from concurrent spawns.
6. Before `CreateProcessW`, call `CreateJobObjectW(null, null)` and `SetInformationJobObject(JobObjectExtendedLimitInformation)` with `JOBOBJECT_EXTENDED_LIMIT_INFORMATION.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Passing this Job via `PROC_THREAD_ATTRIBUTE_JOB_LIST` (attribute count 2) places the child inside the Job before `CreateProcessW` returns, eliminating any window where a suspended child exists outside owner containment. Immediately upon `CreateProcessW` success, construct the process/job owner, close the parent's copies of child pipe ends, and destroy the attribute list while the child remains suspended.
7. Only after owner construction call `ResumeThread`, close the primary thread handle, and move process/job and parent pipe ends into their owners. On `ResumeThread == u32::MAX` or any other post-create failure, preserve the original error first; return a clean failure only when **all three** hold: `TerminateJobObject` succeeds, `WaitForSingleObject(process, ...) == WAIT_OBJECT_0`, and `ActiveProcesses == 0`. If any of the three fails, return the original error, the secondary cleanup error, and the structured owner still retaining the process/job handles so the manager quarantines it under its known `SessionKey`; never silently drop handles or overwrite the original error with a cleanup error.

If Latte Lens itself runs inside a supervisor Job, do not request breakaway; Windows 8+ nested jobs permit creation-time membership in Latte Lens's empty child Job. If an outer job policy rejects `CreateProcessW`'s Job list, no child is created and the spawn fails safely before resume with the original creation error — rather than disabling the Windows implementation. Never set `BREAKAWAY_OK` or `SILENT_BREAKAWAY_OK`, so normal descendants remain inside the Job and inherit stdout/stderr child handles per the server's spawn rules.

Forced cleanup calls `TerminateJobObject`, reaps the direct child with a bounded `WaitForSingleObject(process, ...)`, and verifies `QueryInformationJobObject(JobObjectBasicAccountingInformation).ActiveProcesses == 0` to confirm the tree is empty; timeouts stay in cleanup/fatal state and are never disguised as `Backoff`. Finally close the process and Job handles, with `KILL_ON_JOB_CLOSE` as a second safeguard. Read `GetExitCodeProcess` only after the process handle is signaled.

#### 8.6.3 Pipe Threads

- Before exiting, each stdin writer, stdout reader, and stderr drainer closes its sole pipe handle and sends `IoThreadDone(kind, session_epoch)` over a dedicated bounded lifecycle channel. The manager joins a thread handle only after receiving the matching `(kind, session_epoch)` `IoThreadDone`; a deadline alone must never trigger an unconditional join. The lifecycle channel reserves capacity for all three terminal events and is never shared with the droppable/fillable writer ack channel.
- Stdout EOF prior to orderly `StoppingShutdown` is treated as a crash: fail pending requests, close the bounded writer sender, set cancel, and enter forced cleanup. Stderr EOF records only its `IoThreadDone` and does not independently advance session state. Mid-header/body EOF, stdin write/flush failures, and malformed frames follow the same forced-cleanup transition.
- Only `Ready → StoppingShutdown` uses orderly cleanup: the manager non-blockingly sends `shutdown` to all active `Ready` sessions, polls for responses under a single shared absolute 750 ms deadline, sends `exit` to responders, closes all writer senders at phase end, and polls all owners under a shared 750 ms clean tree-exit deadline. Deadlines are never restarted per session, and pipe threads are never blind-joined on deadline expiry.
- `Starting`, initialization failure, `Backoff`/`Failed` transitions, crashes, malformed frames, `RequestIdExhausted`, and writer queue/permit/write/flush failures all take `StoppingForced` and never send `shutdown`/`exit`: close the bounded writer sender and set cancel, terminate the **entire process tree** via `OwnedProcessTree`, confirm tree termination and reap the direct child, and only then wait for pipe EOF/`IoThreadDone` and join each finished thread individually. Never wait for EOF before terminating the tree, never kill only the direct child, and never blind-join after a shared deadline.
- All initialization timeouts, protocol errors, and reader/writer/stderr/lifecycle failures observed within a single manager tick are retired from the active session map at once: each session's pending, deferred, and disk-revalidation-waiting requests complete once, and each process owner and original error enters a keyed failure batch. At tick end, the entire batch executes one phased cleanup; only verified cleanups advance their keys' backoff at the shared completion timestamp, while unverified owners move exclusively to permanent quarantine and must never also be recorded as successful cleanup/backoff. Between retirement and batch completion, same-key requests return a restarting failure so no replacement spawns while the old owner still exists. If shutdown and failure arrive in the same tick, merge failed and still-active owners into one shutdown cleanup batch instead of cleaning up per session before drop cleanup.
- Release `OwnedProcessTree` and transition to `Backoff` or `Failed` only after the process tree is terminated, the direct child is reaped, all three pipe owners have reported `IoThreadDone`, and all three handles have been joined; neither state may ever retain live descendants, child handles, pipes, or I/O threads. Tree termination or reap failure stays in the cleanup state and reports a fatal lifecycle error rather than masquerading as `Backoff`.
- `NavigationRuntime::drop` executes a single manager-driven phased batch across any number of sessions without spawning per-session cleanup threads: shared 750 ms shutdown-response and 750 ms clean tree-exit phases; broadcast forced cleanup (on Unix, shared 250 ms TERM escalating to KILL, then shared 1 s kill/reap; on Windows, terminate Jobs and poll non-blockingly across the same shared phases); then shared 750 ms I/O completion/join and 250 ms finished-handle settle. The total wait window is ~3.75 s plus `O(N)` non-blocking passes and poll jitter, never multiplying by session count. On every platform, join only threads that have both reported a matching `IoThreadDone` and satisfy `is_finished`; never blind-join on a deadline. Real integration tests must achieve complete EOF/done/join for standard non-escaping process-group/job descendants; a malicious trusted server that intentionally escapes containment reports fatal teardown degradation rather than offering a hard guarantee that arbitrary servers can never leave a thread behind.

## 9. Interaction Design

### 9.1 Keyboard Shortcuts

Latte Lens groups canonical shortcuts by scope rather than importing an entire desktop IDE keymap:

| Scope | Rule | Current examples |
| --- | --- | --- |
| Global commands | `Ctrl` + mnemonic letter | `Ctrl+P` ⌘P tab/file palette, `/` file search, `Ctrl+F` find in content, `Ctrl+T` / `Ctrl+Shift+F` workspace text search |
| Pane / tree / viewport | Unmodified arrows or single TUI keys | `↑`/`↓`/`←`/`→`, `j`/`k`, `h`/`l`, `Tab`, `Enter` |
| Current view actions | Unmodified lowercase single keys | `p` Preview, `d` Diff, `r` Refresh, `q` Quit |
| Code semantic commands | `Ctrl` + mnemonic letter | `Ctrl+D` Definition, `Ctrl+R` References, `Ctrl+O` Implementations, `Ctrl+S` Document Symbols |
| History navigation | `Alt` + arrow keys | `Alt+Left` Back, `Alt+Right` Forward |
| Mouse semantic hints | `Alt` + mouse | `Alt+Moved` underlines navigable token, `Alt+Left-Click` Definition |

Code semantic commands are active only with `FocusPane::Content`, `ContentMode::Preview`, and no active Search, Find, or navigation results popup:

| Input | Behavior |
| --- | --- |
| `Char('d' \| 'D')` with modifiers == `CONTROL` | Request Definition |
| `Char('r' \| 'R')` with modifiers == `CONTROL` | Query References; non-empty results always open the results popup |
| `Char('o' \| 'O')` with modifiers == `CONTROL` | Query Implementations; non-empty results always open the results popup (`O` for Open implementations) |
| `Char('s' \| 'S')` with modifiers == `CONTROL` | Open Document Symbols results popup |
| `Left` / `Right` with modifiers == `ALT` | Back / Forward |
| `Moved` with modifiers == `ALT` | Underline the full token only on an exact hit of a navigable token |
| Left click with modifiers == `ALT` | Request Definition at the exact mouse point |
| Any extra `ALT`/`SUPER`/`CONTROL`/`SHIFT` combination | Ignore without fuzzy matching; plain hover/click retains existing behavior |

Uppercase `D`/`R`/`I` are not used as canonical bindings because they require `Shift`; two-key chords like `g d` or `Ctrl+K` are avoided; macOS top-row function keys and `Command`/`Super` (unreliably forwarded by most terminals) are not required. Because `Ctrl+I` collides with `Tab` in traditional terminals, Implementations uses the cleanly distinguishable `Ctrl+O`. `Ctrl+D` no longer doubles as content page-down; paging remains on `PageDown`, `PageUp`, and the mouse wheel. Code, README controls, and footer hints expose only this table as the primary interface and do not advertise IDE compatibility aliases.

If focus is outside Preview, semantic shortcuts do not switch panes and instead display `Focus Preview to navigate.`. In Diff mode, no request is ever sent. While navigation is loading, the UI continues handling scrolling, focus changes, and refresh; issuing another navigation request cancels the prior one. `Esc` cancels only the active semantic request or closes the results popup and never triggers application exit directly.

The three semantic operations create a `NavigationInvocation` only when the caret or mouse byte hits a "smallest named leaf, end-exclusive range" recorded in the background `StructureSnapshot`; they never snap from whitespace, end-of-line, or a token's end byte to an adjacent token. The initial allowlist is fixed as:

| Family | Tree-sitter leaf kinds |
| --- | --- |
| Rust | `identifier`, `type_identifier`, `field_identifier` |
| TypeScript / JavaScript | `identifier`, `property_identifier`, `private_property_identifier`, `type_identifier`, `shorthand_property_identifier`, `shorthand_property_identifier_pattern` |
| Python | `identifier` |
| Go | `identifier`, `field_identifier`, `type_identifier`, `package_identifier` |

All semantic shortcuts and `Alt` hover/click lookups must use `partition_point` / binary search over the sorted, deduplicated, non-overlapping ranges: locate the last candidate with `range.start <= caret` and treat it as a hit iff `range.start <= caret < range.end`. Foreground Tree-sitter re-parsing, linear AST/range scans, and snapping to adjacent tokens are forbidden. When `complete=false`, display `Navigation token index is incomplete; refresh Preview.`; when a complete index has no hit (including valid zero-token files, Markdown, whitespace, end-of-line, and token-end positions), display `No navigable token at caret.`. Neither case creates an invocation, starts a session, or sends an LSP request. This allowlist determines only whether the user targeted a source token — it produces no definition edge, same-name lookup, or AST semantic fallback. `Ctrl+S` Document Symbols does not require a token under the caret. `Alt` hover/click uses the exact mouse source byte under the same end-exclusive rule.

At the top of `handle_key`, `Esc` consumes strictly one state in fixed order: navigation results popup → Preview Find/Search (preserving their existing close/restore behavior) → current-generation pending navigation cancel/restore → existing double-`Esc` quit confirmation. All other keys continue to be consumed first by active Find/Search.

`EnableMouseCapture` must keep any-event tracking enabled. `MouseEventKind::Moved` sets the independent `navigation_hover_highlight` only when modifiers are exactly `ALT`, the pointer lies on a real (non-synthetic) Preview text row, and it hits a complete token index; moving onto whitespace, end-of-line, a synthetic row, a popup, or another pane, or receiving any subsequent non-`Alt` mouse or key event clears it. The hover highlight covers the entire end-exclusive token range with underline styling only, without mutating the caret, selection, viewport, or history, and without issuing an LSP request.

Mouse-down handling processes popups and Find first, then verifies the click lies inside `content_inner`. Preview fold-gutter hit-testing must run before modified clicks; even with `Alt` held, clicking `▾`/`▸` only toggles folding. Outside the gutter on a real Preview text row, an exact `ALT` left-click updates the caret, clears any zero-length selection, and triggers Definition without entering `begin_content_selection`; all other left-clicks fall through to the existing selection/drag path.

### 9.2 Zero, One, Many, and the Results Popup

- Definition: 0 results shows status; 1 result jumps directly; multiple results open the results popup.
- References: 0 results shows status; 1 or more results always open the results popup so querying references never unexpectedly moves the user away from their current location.
- Implementations: 0 results shows status; 1 or more results always open the results popup (`Ctrl+O` queries implementations rather than silently jumping to a single match).
- Document Symbols: non-empty results always open the results popup preserving parent-child indentation; 0 results shows status.

The results popup reuses the Search popup's dimmed underlay and mouse hitbox infrastructure with independent state. Titles are fixed to `Definitions (N)`, `References (N)`, `Implementations (N)`, or `Document Symbols (N)`. Semantic results are grouped by safe display path: workspace files display their workspace-relative path, while dependency files display `dependency/<package-root>/<relative-path>` so identically named packages never collide. Each file group row shows the filename, relative directory, and match count; expanded location rows show 1-based line/column and a single-line summary. Results are sorted by display path and then protocol range, and duplicates are removed before computing the total count:

```rust
struct NavigationPickerState {
    title: String,
    invocation: NavigationInvocation,
    groups: Vec<NavigationResultGroup>,
    visible_rows: Vec<NavigationResultRow>,
    list_state: ListState,
    preview_generation: u64,
    preview: Option<NavigationResultPreview>,
    return_focus: FocusPane,
}
```

Every location formats coordinates as `path:(start.line + 1):(start UTF-16 character + 1)` with 1-based line and column numbers. `NavigationTargetRange::Utf16` uses the protocol character directly; `Source` must convert its byte offset back to UTF-16 via that target document's loaded `LineIndex` before constructing the result row, never showing UTF-8 byte offsets or terminal display widths. When LSP supplies container/name metadata, include it in the summary; all code previews must load through the existing safe, bounded background Preview path with zero synchronous foreground disk reads.

When the terminal content area is wide enough to allocate at least 48 columns to the preview and at least 32 columns to the result list, the popup renders a side-by-side split view: a read-only code preview around the selected location with target highlighting on the left, and the file-grouped result list on the right. On narrower terminals, it degrades to a single-column result list rather than squeezing an unreadable preview. `↑`/`↓`/`PageUp`/`PageDown` update only the selection and, on wide screens, asynchronously refresh the left preview using an independent cancellable generation without replacing the main Content pane or altering tree state, caret, viewport, or history. `Enter` or single-clicking a specific location accepts that target and runs atomic navigation; `Esc` closes the popup while keeping the pre-query position intact. Group rows only expand or collapse and are not acceptable navigation targets.

### 9.3 Target Reveal and History

```rust
struct NavigationHistoryEntry {
    target: NavigationTarget,
    viewport: ContentViewportRestore,
}

struct NavigationHistory {
    back: VecDeque<NavigationHistoryEntry>,
    forward: VecDeque<NavigationHistoryEntry>,
    pending: Option<PendingHistoryTransition>,
}

struct PendingHistoryTransition {
    invocation: NavigationInvocation,
    staged_content_generation: Option<u64>,
    direction: HistoryDirection,
    target: NavigationTarget,
    proposed_back: VecDeque<NavigationHistoryEntry>,
    proposed_forward: VecDeque<NavigationHistoryEntry>,
}
```

`NavigationRestore` belongs to the `App`-owned `NavigationInvocation` and is captured immediately upon command invocation rather than after the LSP response arrives. It captures: tree scope, `TreeState` selection/offset, All Files / Git Changes identity, pending tree path, and focus; content lines, highlights, mode, provider, identity, navigation document, logical viewport, horizontal scroll, selection, clipboard status, Preview Find state, and diff annotations; fold source, regions, collapsed set, content cursor, `NavigationCaret`, target highlight, and content success/loading state; navigation status and back/forward stacks. The logical viewport records the exact top `ContentVisualRow` tuple `(line_index, byte_range.start, synthetic, effective_scroll)`; the history origin stores the invocation-time caret range and viewport rather than whatever position the user may have scrolled to while awaiting the response.

Back and forward stacks hold at most 128 entries each. When accepting a target:

1. Both the results popup and pending transition hold the complete `App`-owned invocation along with "commit-only-on-success" proposed back/forward stacks; live stacks are not mutated yet. Result items, pending targets, and history entries carry `NavigationTargetRange`; after successful commit, the new history entry stores the `Source` variant.
2. Same-file jump: invoke `reveal_folded_line` and `scroll_to_logical_line(line, byte)`, set the caret and independent navigation highlight, and replace stacks only after verifying generation in the same reducer turn — otherwise restore atomically from `NavigationRestore`.
3. Cross-file jumps must not call the ordinary `request_content` that immediately invokes `reset_content`. Add `ContentPurpose::NavigationPreview` and `NavigationStage` to `ContentRequest`: the former uses an independent latest-wins generation to update only the popup's left preview, and the latter stages the completion in the pending transaction; neither mutates the active tree, content, or folds prior to acceptance.
4. When a staged snapshot succeeds, validate navigation/content generation, URI safety, untruncated `NavigationDocument`, and the UTF-16 range; only if all checks pass, commit target content, fold reveal, caret/highlight, viewport, and proposed history together in one reducer turn. Workspace targets also execute `apply_tree_scope(AllFiles)`, update tree identity, and trigger ancestor reveal; dependency targets show the `Dependency Source` title and `Dependency · <package>/<relative>` label while strictly preserving the existing Tree/Git scope, selection, and expansion without issuing directory requests.
5. Any Preview error, cancel, timeout, invalid/out-of-bounds range, safety rejection, or stale completion still owned by the current transaction clears the results popup/pending state/status and atomically restores all state from `NavigationRestore`, leaving no partial Loading text, tree selection, fold, or stack changes behind.
6. If a completion is stale because a newer navigation generation has taken over, simply discard the stale completion without overwriting the new transaction with the old restore; creating the new transaction is responsible for cancelling/restoring the prior one first.

A target workspace file may not yet be loaded in a shallow tree; after a successful commit, reuse `reveal_all_files_selection`'s ancestor expansion and directory requests so the final directory completion aligns tree selection with the target. Tree expansion is never modified before staging succeeds.

Back and Forward reuse the exact same pending transition: proposed stacks encode the post-success pop/push while live stacks stay untouched until commit. If a target was deleted or fails safety validation, restore the invocation snapshot without popping the stack. A new normal jump clears the forward stack only after committing successfully.

Target ranges render with `HighlightKind::NavigationTarget`, persist until the next regular click, content request, or navigation request, and are never written into `content_selection`; copying continues to operate on original source bytes. Fold reveal removes only ancestor anchors containing the target line and preserves unrelated nested folds. Under soft wrapping, `ContentVisualRow` maps to the visual row containing the target byte while preserving original logical line numbers.

### 9.4 Footer Status

Add an independent `NavigationStatus { level, message, expires_at }` rather than reusing `last_error`. Footer priority order (matching `draw_footer` in `src/ui.rs` and [keyboard-shortcuts.md](./keyboard-shortcuts.md) §4.6):

1. Active modal/overlay footers (early returns): Send-to-agent picker, navigation picker, preview find, edit mode, and search popup.
2. Quit confirmation.
3. `last_error`.
4. Initial scan / Refresh / Directory / Content loading.
5. Navigation status (`navigation_status`: Starting / Requesting / result / error).
6. Configuration warning (`navigation_config_warning`).
7. Mid-drag send-armed banner.
8. Clipboard status.
9. Repository partial/error status.
10. Default context-aware help.

Fixed message examples:

- `Starting rust-analyzer…`
- `Finding definition…`
- `Code navigation is unavailable for Rust: no language server was found.`
- `rust-analyzer does not provide implementations.`
- `No definition found.`
- `Navigation target is outside the opened workspace or unsafe.`
- `Navigation unavailable: preview is truncated.`
- `rust-analyzer timed out while finding references.`
- `rust-analyzer stopped unexpectedly; retrying in 4s.`

Success/info messages expire after 4 seconds; Unavailable/Failed messages expire after 8 seconds. Any new navigation request clears the previous status immediately. Before rendering, strip C0 control characters and ANSI escape sequences and truncate to the footer width.

## 10. Dependencies and MSRV

Use `std` threads, channels, and processes plus a small framing transport rather than pulling in Tokio, `tower-lsp`, or `async-lsp`. The direct navigation dependencies in `Cargo.toml` are:

```toml
lsp-types = "=0.97.0"
serde = { version = "=1.0.228", features = ["derive"] }
serde_json = { version = "=1.0.150", features = ["raw_value"] }
url = "2.5.9"
```

(`Cargo.toml` currently uses `url = "2.5.9"`, upgraded from the initial `2.5.8` probe on Rust 1.88.)

The Windows target dependency pins `windows-sys` and enables the nine Win32 feature modules required for direct process creation, handles, pipes, environment blocks, and Job Objects:

```toml
[target.'cfg(windows)'.dependencies]
windows-sys = { version = "=0.61.2", features = [
  "Win32_Foundation", "Win32_Storage_FileSystem", "Win32_Security",
  "Win32_System_Environment", "Win32_System_IO", "Win32_System_JobObjects",
  "Win32_System_Memory", "Win32_System_Pipes", "Win32_System_Threading",
] }
```

`lsp-types` supplies only protocol data types and no process lifecycle logic; `url` handles cross-platform file URIs. The dependency set (initially probed with `url = "=2.5.8"`) passed both native `cargo +1.88.0 check --locked` and `cargo +1.88.0 check --locked --target x86_64-pc-windows-gnu` in a standalone probe crate, where the Windows probe actually imported the `CreateProcessW`, pipe, attribute-list, Job Object, environment, and wait/terminate APIs and constants listed here rather than only resolving the manifest. This preserves `rust-version = 1.88` and Rust 2024 edition. `Cargo.lock` pins transitive versions and must keep passing native and Windows 1.88 checks; if dependency resolution ever pulls in a transitive crate requiring newer than Rust 1.88, downgrade it rather than raising the MSRV.

## 11. File and Interface Changes

Implement along the following module boundaries to keep protocol logic out of `App`:

| File | Changes |
| --- | --- |
| `Cargo.toml` / `Cargo.lock` | Add the four direct dependencies above (`lsp-types`, `serde`, `serde_json`, `url`), pin `windows-sys 0.61.2` with its nine required Windows features |
| `src/navigation.rs` | Invocation and `Source`/`Utf16` target types, `LineIndex`, language mapping, strictly bounded trusted config, provider policy, history, result items, `NavigationDocument` payload permit ownership |
| `src/lsp.rs` | 4 MiB framing, JSON preflight + body-sized scratch permit, `RpcId`, bounded visitors, 32 MiB/session + 192 MiB/global permits, sync/disk lane, stdin writer, session actor, URI boundary |
| `src/lsp_process.rs` | `OwnedProcessTree` trait and shared state, `IoThreadDone` protocol, `cfg` dispatch to Unix/Windows backends |
| `src/lsp_process_unix.rs` | `CommandExt::process_group(0)`, group-first `SIGTERM`/`SIGKILL`, direct-child reap |
| `src/lsp_process_windows.rs` | Direct `CreateProcessW`, `STARTUPINFOEXW` handle list + creation-time Job list, pipes/Unicode env/quoting, suspended owner → resume, retained-owner failure cleanup |
| `src/folding.rs` | Independent symbol and `RecognizableTokenIndex` passes while preserving existing fold/anchor budgets and three-way all-or-nothing isolation |
| `src/runtime.rs` | Add background-produced crate-private navigation document/structure/token index to `ContentSnapshot`; add non-destructive `NavigationStage` purpose; compute bounded `server_root` |
| `src/app.rs` | `App`-owned `NavigationInvocation`, generations, token `partition_point`, caret, results popup, status, full restore/staged history, exact key/mouse/`Esc` reducer; zero foreground parsing |
| `src/ui.rs` | Results popup, hover/target overlays, footer status, and hitboxes; zero I/O |
| `src/main.rs` | Load user LSP configuration and pass `AppOptions` into `App::with_options` |
| `src/lib.rs` | Register modules; expose only the constructor options/settings types publicly and keep everything else crate-private |
| `tests/app_tui_integration.rs` | Reducer/`TestBackend` coverage; feature-gated Rust helper through production spawner for definition + atomic target commit + orderly shutdown journey |
| `tests/support/lsp_test_helper.rs` | Standalone feature-gated Rust stdio helper binary providing framed LSP, PTY LSP, and inherited-pipe descendant roles; excluded from release packages |
| `tests/lsp_process_integration.rs` | Unix process-group and Windows Job Object production forced-cleanup tests with a pipe-holding Rust helper descendant; no PTY dependency |
| `scripts/e2e/fixtures.py` / `scenarios.py` | Hermetic configuration and production binary + Rust helper code-navigation journeys |
| `README.md` / `docs/README.md` | Document shortcuts, user configuration, external-process trust boundaries, and index this design document |
| `.github/workflows/ci-pr.yml` | Run real Windows lifecycle tests on Windows stable; add Windows 1.88 all-target check and wire it into the final gate |

Existing `PreviewContent`, `PreviewProvider::preview`, `PreviewRegistry`, and `App::with_preview_registry` keep all fields and signatures unchanged. `AppOptions` is purely additive.

## 12. Implementation Order

1. Add dependencies and unit tests in `navigation.rs` for positions, UTF-8/UTF-16 conversion, language/config/URI boundaries, and payload permit ownership.
2. Generalize `folding.rs` into independent fold, symbol, and recognizable-token projections, implement every language mapping from §4.1.1, prove all three budgets and all-or-nothing outcomes are mutually isolated, and publish the complete index alongside Preview in `runtime.rs`.
3. Implement JSON preflight, body-sized serde scratch reservations, borrowed frame/envelope parsing, `RpcId::Signed(i32)` allocator/epoch tracking, 32 MiB/session and 192 MiB/global accounting, the LSP state machine, the bounded stdin writer, and injectable transports; drive all timeout/backoff tests with explicit `now` timestamps rather than real sleeps.
4. Implement the exact document-sync matrix and isolated 1-active + 1-queued disk-snapshot lane; verify the 500 ms cap, deadlines, and generation checks with injected opener/reader/clock/cancel hooks before connecting LSP request dispatch.
5. Implement production `OwnedProcessTree`: Unix process groups and Windows direct `CreateProcessW` with handle + creation-time Job lists, Unicode env, quoting, and suspended owner → resume; complete parent pipe ownership, bounded writer, stdout/stderr draining, `IoThreadDone`, and tree-first forced cleanup on both platforms.
6. Construct complete, untruncated, budget-accounted `NavigationDocument` snapshots in `runtime.rs` and compute the deepest safe repository root.
7. Wire `App` generation tracking, provider policy, and token `partition_point`; land same-file direct reveal first, then cross-file `NavigationStage`, full restore, and atomic commit-on-success history.
8. Wire the results popup, caret, mouse hover/click, canonical shortcuts, and footer status; verify Search/Find precedence and zero foreground parsing or I/O.
9. Add `TestBackend`, concurrent permit exhaustion, mock-LSP integration, and real inherited-pipe descendant cleanup tests, followed by production PTY journeys.
10. Update `README.md` and `docs/README.md`, then run the full delivery gates and MSRV checks.

At no stage may rendering paths perform synchronous process spawning or disk I/O to preview UI early.

## 13. Testing and Delivery Gates

### 13.1 Deterministic Unit Tests

- `LineIndex`: ASCII, CJK, emoji surrogate pairs, combining marks, CRLF, empty lines, end-of-line positions, invalid UTF-16 columns, and invalid UTF-8 byte boundaries.
- Framing / JSON-RPC: split and coalesced frames, header casing, missing/duplicate/invalid `Content-Length`, `Content-Type` with omitted charset, single case-insensitive `charset=utf-8`/`charset=utf8`, duplicate/other/malformed charset, 8 KiB / 4 MiB boundaries; `RpcId::Signed(i32)` negative/zero/max and string server IDs, fractional/out-of-range signed `i32` server requests → `-32600 id:null`, invalid responses → session fail, `i32::MAX` allocated once and next allocation triggering `RequestIdExhausted` forced restart/reset to 0, old-epoch response rejection, 65th retired-ID forced restart, invalid params/JSON/EOF/write/flush failures; stdout cap 2, writer cap 16 / 1 MiB, completion cap 16, result 1 MiB cap, pending overflow, and latest-wins coalescing all verified fail-whole with zero partial items.
- Payload accounting: cover every term of `R4 + Q8 + M4 + S4 + O1 + W1 + D3 + V0.501 + E0.016 MiB`, verify scratch permit acquisition before serde and retention through `end()`, ownership transfer and release, checked arithmetic overflow, visitors never claiming control of serde scratch and never building unrestricted `Value`, near-4 MiB escaped strings succeeding or failing whole within output caps without exceeding budget, near-4 MiB long integers/floats failing in the 128-byte number preflight, and multi-session exhaustion of 32 MiB/session and 192 MiB/global limits failing whole and recovering after release.
- Config / trust: 64 KiB vs 64 KiB + 1 byte, strict UTF-8 / BOM rejection, duplicate and unknown fields at every nesting level, entry/arg/string count and byte caps, per-platform user config paths, missing vs invalid configs, built-in defaults, per-field overrides, global/family disable, missing default command disabling only one family, absolute programs, custom basename `PATH` resolution, relative `PATH` entries ignored, package-manager entry symlink canonical pinning, broken/cyclic links, workspace-contained canonical targets rejected, Unix execute bit, Windows `.exe` acceptance and `.cmd`/`.bat`/`.com`/`.ps1` rejection, pre-spawn unchanged vs changed identity checks, and ensuring docs/messages never claim atomic post-check pinning outside the workspace.
- URI: spaces and Unicode, percent-encoding, Windows drive and UNC paths (`cfg(windows)`), non-`file:` schemes, queries/fragments, symlinks/reparse points inside and outside the workspace, missing targets; external package sources under verified `go.mod`/`Cargo.toml`/`package.json`/`pyproject.toml`/`setup.py` roots accepted with preserved dependency root, while arbitrary external files lacking such a no-follow package root are rejected.
- Structure: every declaration/`name` field in §4.1.1, anonymous exclusions, Markdown heading name/rank hierarchy, full/selection ranges; symbol overflow/failure returning empty without altering fold output or budget; all four families' token allowlists (explicitly including TS/JS `shorthand_property_identifier` and `shorthand_property_identifier_pattern`), 100,000 visited-node / 65,536 range limits, sorting/deduplication/non-overlap, zero-token complete success, invalid/overflow/exhaustion returning empty & incomplete, and proving failure isolation across fold, symbol, and token projections.
- LSP symbols: nested preorder/parent/detail, flat `SymbolInformation` without synthetic hierarchy, unknown kind → `Other`, empty/`null`, mixed variants, selection containment, cross-file rejection, depth/count/string/result byte caps, with any invalid item failing whole.
- Policy: full `ServerState` × operation matrix; no jump on any of the three semantic operations when no server is available, and zero AST/same-name fallback on any outcome.
- Sync: exact `open_close`/`change` matrix across missing capability, shorthand `None`/`Full`/`Incremental`, and options object, verifying `didChange` is never sent; injected no-follow disk revalidation for `change=None` / `open_close=false` covering identical, grown, shrunk, identity-changed, line-ending-normalized, and stale files, 1-active + 1-queued capacity, `try_send` queue-full, `min(500 ms, request deadline)`, cancel/generation/deadline checks before open and before every 64 KiB read, local timeout suppressing LSP dispatch, and late completion discard; never-returning injected read wedging the lane permanently without spawning a second thread, and runtime drop detaching within 100 ms with the worker holding no runtime/session/`App`/process references.
- Lifecycle: version / `RequestIdExhausted`, all three timeout classes, cancel/stale epoch, blocked stdin not stalling other sessions, stdout/stderr EOF, crash/backoff, single-server reuse per key, > 8 distinct keys and same-family different-root isolation, `Ready`-only `shutdown`/`exit` vs `Starting`/failure forced cleanup; 12 distinct-root real process trees receiving I/O failures in the same manager tick concurrently with shutdown completing in one shared deadline batch with pending/deferred/disk-waiting completions, backoff, and stats recorded exactly once each; Unix `process_group(0)`/`getpgid`/group-first TERM-KILL, Windows UTF-16 quoting/environment, `STARTUPINFOEXW` `HANDLE_LIST` + creation-time `JOB_LIST`, suspended owner → resume, parent pipe non-inheritance, inside-outer-job success and `CreateProcessW` policy-rejection-before-resume, original-error preservation at every Win32 failure point, keyed retained-owner quarantine when cleanup cannot be verified, tree-first termination, direct-child reaping, joining only after each `IoThreadDone`, `Backoff`/`Failed` gates, and runtime drop concurrency rules. Real helper descendants inheriting stdout/stderr and holding pipes open after the direct child exits must prove full tree termination, EOF/done/join completion, and zero leftover processes, with unconditional deadline joins forbidden.
- History: invocation-time viewport/caret capture, `NavigationStage`, atomic restore across every failure/cancel/stale/safety path, `App`-owned invocations in results popup and pending transitions, deferred `Source`/`Utf16` conversion, commit-only-on-success back/forward, clearing forward on new jumps, and the 128-entry cap.

### 13.2 Mock-LSP Integration

An abstract `LspTransportFactory` lets Rust tests inject an in-memory transport covering the full actor and reducer without spawning processes. Across POSIX and Windows, the standalone Rust test helper (`tests/support/lsp_test_helper.rs`, built under feature `navigation-test-support`) additionally verifies real `Content-Length` stdio framing:

- `initialize` → `initialized` → `didOpen` → `definition`;
- `Location`, `Location[]`, and `LocationLink[]`;
- multi-result `references` and missing `implementation` capability;
- nested `DocumentSymbol`, flat `SymbolInformation`, negative/string server-request ID replies, and ignored diagnostics;
- UTF-16 emoji targets, safe out-of-workspace package sources opening as `Dependency Source`, and arbitrary external targets filtered out;
- delayed stale responses, `$/cancelRequest`, malformed/oversized frames, stdin stalls, stderr floods, and crash/backoff;
- all four sync capability shapes plus injected disk-lane queue/deadline/cancel/late-result cases;
- concurrent permit exhaustion, ownership transfer/release, and old-epoch responses after `RequestIdExhausted` restart;
- process-tree exit after `shutdown`/`exit` with no pipe deadlock, plus `tests/lsp_process_integration.rs` using a real inherited-pipe descendant to verify that direct-child exit alone cannot prematurely complete cleanup.

On Windows, in addition to framing, state-machine, and in-memory tests, two independent real-process tests must exercise the production `CreateProcessW` spawner without relying on Python or PTY:

1. `tests/app_tui_integration.rs::windows_production_spawner_runs_framed_definition_journey` configures the standalone Rust helper binary (built only under feature `navigation-test-support`) in its `framed-lsp` role as the LSP server. The production spawner creates real anonymous stdin/stdout/stderr pipes and the helper speaks strict `Content-Length` frames (forbidding the in-memory `LspTransportFactory`). The helper asserts receiving `initialize` (root URI, workspace folder, UTF-16 capability) → `initialized` → `didOpen` (exact file URI, `languageId`, checked version `1`, full text with emoji/CJK) → `textDocument/definition` (exact UTF-16 line/character), returning capabilities and a Definition `Location` pointing to a second safe workspace file. The `App` test verifies original content/tree/history remain untouched before the response, and after the response verifies in a single reducer commit that target `ContentIdentity`, UTF-16→byte caret/range, fold reveal, viewport/tree selection, and history all apply atomically with no observable half-completed cross-file transition. On dropping `App`, the helper must receive `shutdown`, reply `result:null`, and receive `exit`, writing its strict protocol trace and clean exit marker to a test temp directory outside the workspace; after a bounded wait, the test asserts orderly teardown, pipe EOF, all three `IoThreadDone` events, and zero leftover processes.
2. `tests/lsp_process_integration.rs::windows_job_cleanup_terminates_pipe_holding_descendant` runs the helper binary's `descendant` role through the production spawner: the direct child spawns a descendant and exits abnormally while the descendant continues holding stdout/stderr open. Configured in the `windows` (`Windows tests and package`) job of `.github/workflows/ci-pr.yml`, native PR CI execution proves production forced cleanup terminates the descendant via `TerminateJobObject`, observes both pipe EOFs and all three `IoThreadDone` events, reaps the direct child, closes all Job/process/pipe handles, and leaves zero leftover PIDs. A private Win32 function table in `src/lsp_process_windows.rs` provides native fault injection for create/resume/terminate/wait/query; unit tests cover creation-time Job/`CreateProcessW` rejection, verified clean termination after resume failure, retained-owner quarantine on terminate failure or wait timeout, and preserving the original error against secondary cleanup errors. Any fault-injection test that creates a real test process explicitly switches back to production APIs for cleanup; native Windows passage must still be proven by PR CI.

The helper binary is isolated from release builds via Cargo `required-features = ["navigation-test-support"]` and never enters release packages; only the test helper writes traces to a temporary test directory outside the workspace, while Latte Lens's production runtime remains strictly read-only. Unix runs the same descendant helper to verify process-group cleanup, and the macOS/Linux production PTY journeys remain blocking without being removed, replaced, or downgraded by the Windows Rust helper.

In `.github/workflows/ci-pr.yml`, the `windows-latest` stable job explicitly runs five `--ignored` real-process tests individually before full `cargo test --all-targets --all-features --locked`:

```pwsh
cargo test --locked --features navigation-test-support --test app_tui_integration `
  windows_production_spawner_runs_framed_definition_journey -- --ignored --exact --nocapture
cargo test --locked --features navigation-test-support --test lsp_process_integration `
  windows_job_cleanup_terminates_pipe_holding_descendant -- --ignored --exact --nocapture
cargo test --locked --features navigation-test-support --test lsp_process_integration `
  windows_ready_session_cleanup_terminates_exit_first_descendant -- --ignored --exact --nocapture
cargo test --locked --features navigation-test-support --test lsp_process_integration `
  windows_incompatible_position_encoding_forces_terminal_cleanup -- --ignored --exact --nocapture
cargo test --locked --features navigation-test-support --test lsp_process_integration `
  repeated_real_crashes_back_off_and_fifth_failure_stops_spawning -- --ignored --exact --nocapture
```

Failure of any of these tests blocks the Windows job, and `cargo test --all-targets --all-features --locked` must pass afterward. An additional `windows-msrv` job (`windows-latest` + toolchain `1.88.0`) runs `cargo check --all-targets --all-features --locked` and is wired into final `gate.needs`/result verification; Linux 1.88 probes cannot substitute for this `cfg(windows)` compile gate. macOS and Linux continue running production PTY tests in the existing matrix, while Windows completes platform acceptance via real Rust process integration and release/package jobs without treating the lack of POSIX PTY as missing Windows functionality.

### 13.3 Ratatui TestBackend

- Exact modifier matrix for canonical `Ctrl+D`/`R`/`O`/`S`, `Alt+Left`/`Right`, ignoring extra modifiers, and verifying `Ctrl+D` no longer pages down; fold-gutter precedence over `Alt`+click, and `Alt`+click precedence over selection.
- `Alt+Moved` underlines only complete, real, navigable tokens; leaving the token, the next event after releasing `Alt`, synthetic rows, popups, whitespace, end-of-line, and incomplete indices clear hover and send no LSP request.
- All four families' `RecognizableTokenIndex` allowlists; `partition_point`-only lookup verifying start hits, end-exclusive bounds, no snapping on whitespace/EOL/token-end, status without invocation/LSP on incomplete or miss, and zero foreground parsing on key/mouse events; results popup formatting 1-based line and UTF-16 column (never byte offset or display width for emoji/CJK/combining marks).
- `Esc` order: results popup → Find/Search → pending cancel → quit confirmation, plus Starting/loading/failure/footer transitions.
- Definition one-direct / many-popup; References and Implementations one-or-many-always-popup; file-group counts/collapsing, wide-screen preview+list vs narrow-screen list-only, async preview stale rejection, and keyboard/single-click/`Enter`/`Esc` focus restore.
- Target reveal expands ancestor folds while keeping unrelated nested folds collapsed; wrapped lines scroll to the visual row containing the target byte.
- Caret and target highlight do not alter line numbers, selection, or copied source text.
- Same-file and staged cross-file back/forward; complete tree/content/caret/viewport/history restoration on Preview failure, cancel, stale completion, invalid target, or truncation.
- Stale navigation/content completions rejected across refreshes, file switches, and rapid back-to-back semantic shortcuts.
- `App::new` and `App::with_preview_registry` never read `HOME`/`PATH` and default to disabled; deterministic injection of production options and fake settings.

### 13.4 Production PTY

Inside the existing hermetic sandbox, create two Rust files, a mock `rust-analyzer.exe` / native executable, and override the Rust default command via user-level `~/.latte/latte-lens.jsonc`. Include a separate unconfigured scenario with `PATH` pointing to an empty sandbox `bin` directory to confirm default discovery fails cleanly. Journeys must cover at least:

1. Opening the caller Preview and pressing `Ctrl+D` for a unique direct Definition jump; returning, hovering with `Alt` to verify token underlining, and `Alt`+clicking to reach the same Definition.
2. Observing `Starting rust-analyzer…` and landing on the definition target.
3. Verifying that both `Ctrl+R` and `Ctrl+O` open the results popup even for a single match; grouping multiple results by file, updating the left preview, navigating only on `Enter` or clicking a concrete location; opening a safe external package source as temporary `Dependency Source` without expanding Tree/Git scope and returning to the workspace target with `Alt+Left`; rejecting external paths lacking a verified package root.
4. Opening Document Symbols via `Ctrl+S` and navigating Back/Forward with `Alt+Left`/`Alt+Right`.
5. Displaying `Code navigation is unavailable for Rust: no language server was found.` with zero spawns when no server is available; rejecting workspace-contained canonical executables, broken/cyclic links, and Windows shell-backed commands; resolving and pinning external package-manager entry symlinks to their canonical targets; confirming the TUI remains scrollable and cleanly exitable.
6. `ReadOnlyOracle` proving Git status, Git metadata, and host configuration remain untouched; draining the PTY through child exit with zero leftover mock-server processes.

### 13.5 Delivery Commands

```sh
cargo +1.88.0 check --locked
make ci
make coverage
```

`make ci` remains the primary delivery gate, and `make coverage` must maintain the 85% production E2E line floor; new production logic for navigation, framing, UTF conversion, and policy must not rely solely on PTY coverage. Run `make package-smoke` as well if package contents change (this design itself requires no release-package layout changes). Beyond local macOS/Linux checks, PR blocking Windows stable test/release/package jobs and the Windows 1.88 compile check must pass to satisfy full cross-platform delivery.

## 14. Design Basis

- Canonical shortcuts are defined by Latte Lens's TUI scopes rather than adopting any single desktop IDE's keymap, avoiding macOS top-row function keys, `Command`/`Super` forwarding, and two-key chords. The "preview + grouped results" layout draws inspiration from peek-results patterns in mature code browsers, while zero/one/many behavior, history commit semantics, narrow-screen degradation, and safe file-reading boundaries are governed exclusively by §9.
- Repository ground truth: [`Cargo.toml`](../../Cargo.toml) pins Rust 2024 / MSRV 1.88, Preview/Tree-sitter, and `windows-sys`; [`.github/workflows/ci-pr.yml`](../../.github/workflows/ci-pr.yml) provides Linux 1.88, macOS/Linux PTY, and Windows stable test/package jobs; [`src/runtime.rs`](../../src/runtime.rs) defines the 512 KiB / 2,000-line Preview caps.
- Microsoft [`CreateProcessW`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessw) specifies mutable command lines, Unicode environment blocks, `STARTUPINFOEXW`, handle lists, and handle ownership; [`UpdateProcThreadAttribute`](https://learn.microsoft.com/en-us/windows/desktop/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute) specifies inheritable-handle requirements for `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`; [`PROC_THREAD_ATTRIBUTE_JOB_LIST`](https://learn.microsoft.com/en-us/windows/win32/procthread/proc-thread-attribute-list) and [Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects) specify creation-time/nested jobs, descendant inheritance, and terminate/`KILL_ON_JOB_CLOSE` semantics; [`CommandLineToArgvW`](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-commandlinetoargvw) specifies backslash/quote escaping rules.
- LSP message shapes, positions, and sync semantics follow [Language Server Protocol 3.17](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/). [`serde_json 1.0.150` source](https://docs.rs/serde_json/1.0.150/src/serde_json/de.rs.html#33) shows that `Deserializer` privately owns its scratch buffer, which is why this design uses an external body-length reservation instead of claiming visitor control over internal allocations. The generated `node-types.json` files of pinned `tree-sitter-typescript 0.23.2` and `tree-sitter-javascript 0.25.0` both include `shorthand_property_identifier` and `shorthand_property_identifier_pattern`.
- Standalone Rust 1.88 probe verification on 2026-07-15 passed both native and `x86_64-pc-windows-gnu` checks while actually importing the `windows-sys` APIs and features listed here; ongoing compliance is continuously proven by the repository lockfile and Windows CI.

## 15. Explicit Non-Goals

- Do not auto-install language servers or prompt for one-click installation.
- Do not scan arbitrary executables or guess servers; resolve only the built-in default commands (or explicit user-level overrides) from `PATH` under full executable trust validation, and spawn them lazily only on the first semantic navigation request for that language.
- Do not scan `.vscode`, package scripts, workspace files, or repository configuration to obtain executable commands.
- Do not infer definitions from identically named workspace symbols.
- Do not add any AST fallback for Definition, References, or Implementations.
- Do not send LSP positions from Diff views; diff lines are not working-tree source coordinates.
- Do not open arbitrary out-of-workspace files lacking a verified package root (`go.mod`, `Cargo.toml`, `package.json`, `pyproject.toml`, `setup.py`), never follow symlinks or reparse points, and never expand Tree/Git or LSP scope when opening a read-only `Dependency Source`.
- Do not implement rename, formatting, code actions, completion, hover, signature help, or a diagnostics UI.
- Do not send `didChange`, accept workspace edits, or execute server `Command`s.
- Do not introduce SCIP/LSIF indices or background-scan the whole workspace to build a custom semantic index.

Code navigation is considered complete only when all boundaries above, generation/stale proofs, UTF-16 conversions, mock-server tests, `TestBackend` tests, PTY journeys, and full cross-platform delivery gates pass together.
