# Common-File Previews V1 Implementation Design

Status: Implemented (merged to `main`; unified external opening later landed per `external-file-open.md`)
Original branch: `feat/file-preview-providers`
Original baseline: `main@bedf9e1`

[Unified File Activation and System Open V1 Design](./external-file-open.md)
subsequently elevated the system-viewer entry point from image-only handling to
a unified App/Runtime action across all eligible regular files. This document
records the `common-file` provider baseline and the terminal image fallback;
unified external opening interaction rules and security contracts are defined in
`external-file-open.md`.

## 1. Background and Goals

Latte Lens separates file selection, content safety, format extraction, and
Content pane rendering via `PreviewRegistry` and `PreviewProvider`. Before V1,
the built-in implementation accepted only UTF-8 text, leaving binary images,
PDFs, and Word documents with an unsupported-file notice.

V1 introduces a built-in `CommonFilePreviewProvider` covering:

- **Images**: PNG, JPEG, GIF, WebP
- **Documents**: PDF, DOCX

PDF and DOCX render as bounded extracted text. Images display header metadata
and an explicit action hint by default; when the user explicitly presses `o`, a
desktop environment invokes the system default viewer. In headless environments
(or when the system opener fails), Lens does not silently degrade; it prompts
the user to press `i`, and only then generates TrueColor half-block pixels
scaled to the current Content pane dimensions. All parsing and terminal image
generation run on the background worker with generation-based stale-result
rejection.

V1 does not introduce proprietary terminal image protocols (Kitty, Sixel, or
iTerm), does not perform OCR, never builds shell command strings, and never
delegates parsing to network services. Native terminal image protocols can be
added later in a capability-detection layer without altering this confirmation
flow.

## 2. User-Visible Behavior

### 2.1 Images

- Selecting a PNG, JPEG, GIF, or WebP reads only the header of the actual file
  content and displays format, dimensions, color type, file size, and
  `Press o to open with the system default app.` without performing a full
  decode.
- Pressing `o` revalidates the file in the background through the safe handle,
  magic detection, and format checks before invoking the host system default
  viewer.
- macOS invokes `open -- <absolute-path>`, desktop Linux invokes
  `xdg-open <absolute-path>` (with `gio open` fallback on `NotFound`), and
  Windows calls `ShellExecuteW`; arguments are passed directly to the process or
  OS API without a shell.
- When Linux has no desktop session (`DISPLAY`/`WAYLAND_DISPLAY`), or when the
  opener is missing or fails, Lens does not auto-render pixels; it shows:
  `Press i to preview in this terminal using TrueColor half-block pixels. Rendering quality depends on the terminal. Press Esc to cancel.`
- Only when the user presses `i` in that prompt state does the background worker
  decode the first frame and downscale it proportionally to the current Content
  pane dimensions. Each `▀` cell encodes the top pixel as foreground color and
  the bottom pixel as background color.
- Pressing `Esc` cancels the terminal preview prompt and restores metadata;
  selecting another file, switching scope/tab, or opening search also cancels
  the prompt.
- GIF and WebP preview only the first frame; animation details are shown only
  when determinable via a bounded, low-cost scan.
- Line numbers, folding, and LSP navigation are disabled.

Terminal pixel rendering is never a silent substitute for the system viewer.
Because 24-bit color support cannot be guaranteed across all terminals, the
prompt explicitly notes that rendering quality depends on the terminal; under
`TERM=dumb`, terminal pixel rendering is rejected outright and metadata is
retained. V1 intentionally omits grayscale ASCII art because losing color and
detail does not constitute a faithful image preview.

### 2.2 PDF

- Reads the page tree first and displays the exact total page count along with
  sanitized Title, Author, Subject, and Keywords when safely available.
- Extracts text from all pages in document order for normal PDFs, without an
  artificial "preview first N pages only" product cap.
- Separates pages with `Page X / N`.
- Marks individual pages lacking a text layer with
  `[No extractable text on this page]`.
- When every page lacks a text layer, adds an explicit note that the document
  may be scanned and that V1 does not perform OCR.
- Mixed text/scanned PDFs preserve all extractable text while honestly marking
  empty pages.
- Encrypted or corrupt documents return a static error, over-budget documents
  return partial output, and documents with active content emit a security
  warning while extracting static text only without executing any action.

When a safety budget triggers, extraction may stop at page `X / N`, but it must
set `truncated` and state the reason; partial extraction must never masquerade
as a complete preview.

### 2.3 DOCX

- Reads standard OOXML DOCX containers.
- Extracts headings, paragraphs, lists, line breaks, and tables in document
  order.
- Separates table cells with ` | ` and formats list items with stable text
  prefixes.
- Displays safely extracted core properties: Title, Creator, Subject, Created,
  and Modified.
- Does not reproduce typography, page layout, embedded images, headers/footers,
  comments, or tracked changes.
- Explicitly rejects `.docm` files and macro-enabled content types; external
  relationships are never fetched or resolved.

### 2.4 Capability Detection and Interaction State Machine

Environment capability is detected dynamically rather than hardcoding
`Linux == headless` or `macOS/Windows == desktop`:

```text
image metadata
  -- o --> background revalidation
              | desktop opener succeeds --> keep metadata + transient success status
              | no desktop / opener failure --> explicit terminal-preview prompt
                                                   | i --> bounded TrueColor render
                                                   | Esc / selection change --> metadata/cancel
```

- Linux desktop capability requires a non-empty `DISPLAY` or `WAYLAND_DISPLAY`
  so SSH and container sessions do not cause `xdg-open` to spawn text browsers
  or hang; X11/Wayland forwarding still works naturally.
- macOS and Windows rely on the actual launch outcome of the OS API/binary; any
  launch error transitions into the same prompt state.
- `SSH_CONNECTION` is diagnostic only and never forces headless mode on its own,
  because remote sessions may have X11 forwarding enabled.
- Neither the opener nor image decoding runs in an input handler or render pass;
  both execute as bounded background requests.
- Only the newest external-open / terminal-preview generation is kept; stale
  completions never overwrite a newer selection.

## 3. Non-Goals

- OCR or scanned-page recognition.
- SVG, HEIC, TIFF, BMP, PPTX, XLSX, or ODT internal rendering.
- Native layout or paginated rendering for PDF/DOCX.
- Multi-frame GIF/WebP playback.
- Automatic probing or rendering for proprietary terminal image protocols
  (Kitty, Sixel, iTerm).
- Opening embedded attachments, URIs, external relationships, or remote
  resources.
- Auto-launching system apps, unconfirmed terminal degradation, scripting
  engines, external converters, or temporary extraction directories.
- Launching system applications from inside `CommonFilePreviewProvider` itself.
  Unified system opening is owned by the App/Runtime layer as specified in
  [Unified File Activation and System Open V1 Design](./external-file-open.md).

## 4. Threat Model

Input files, extensions, metadata, archive entries, XML nodes, PDF objects, and
extracted text are all untrusted. V1 must defend against the following classes:

| Threat | Mitigation |
| --- | --- |
| Script or executable disguised as `.pdf`/`.docx`/image | Extension represents only the claimed format; magic bytes and container structure must be verified. Unrecognized bytes return format mismatch and never reach an interpreter or text fallback. |
| Polyglot files | PDF must start with `%PDF-` at byte 0; DOCX ZIP archive offset must be 0; images must match an enabled decoder's magic bytes. |
| PDF JavaScript, Launch, URI, forms, attachments | `lopdf` reads only objects, page trees, metadata, and content streams; no actions are traversed or executed, and no attachments or URLs are opened. |
| DOCX macros, external links, XXE | Only non-macro DOCX content types are accepted; relationship targets are never read; `DOCTYPE` is rejected immediately; no entity resolver is enabled. |
| Zip Slip / temporary file overwrite | Never extracts to disk or creates output paths; entry names are matched strictly against known OOXML part paths. |
| ZIP/PDF/image decompression bombs | Decompression, dimension, object, entry, and allocation budgets are checked before expensive parsing and paired with library decompression caps. |
| Path swaps, symlinks, FIFOs, device nodes | The provider consumes only the handle from `PreviewRequest::open_regular()`; the registry's path-safety gate remains authoritative. |
| ANSI/OSC/terminal injection | All external strings pass through `sanitize_terminal_text`, replacing C0/C1, ESC, DEL, bidi controls, and invisible directional marks. |
| CPU/memory DoS | File size, pixels, pages, objects, entries, XML events, output bytes/lines, and cooperative deadlines all enforce hard budgets. |
| Stale or colliding cache entries | Cache keys combine a process-randomized SipHash, input length, format, path, and output limits; full previews hash current bytes, while metadata-only images hash the bounded header/probe bytes that determine output. |
| System opener command injection | Accepts only a `ContentTarget` bound to the current selection/preview; revalidates via safe handle and classifier on the background worker; passes absolute paths as argv arguments (or `ShellExecuteW`), never `sh -c`, `cmd /C start`, or concatenated command strings. |
| Opener TOCTOU | Resolves and launches immediately after revalidation, rejecting objects that became links/special files or changed format/fingerprint. Opening the original path in an external app still carries an OS-level final-path race window, so Lens never claims process-level sandboxing. |
| Terminal color bleed | RGB backgrounds apply only to explicitly confirmed image glyphs (`▀`), never to global or panel backgrounds; Ratatui redraws clean cells on navigation away. |

Parse errors must become bounded preview error lines; raw parser diagnostics,
control characters, or unbounded metadata must never be written directly to the
terminal.

## 5. Format Detection

The provider first reads up to a 1 KiB probe from the safe handle:

- **PDF**: starts with `%PDF-` at byte 0.
- **ZIP/DOCX**: standard ZIP local/empty/spanned magic with archive offset 0.
- **Images**: `image::guess_format` matches an enabled PNG, JPEG, GIF, or WebP
  decoder.

Detection follows a "content first, claimed format reports errors" policy:

1. When content matches a supported format, preview it according to actual
   content even if the extension is wrong, and display an extension-mismatch
   notice.
2. When the extension claims a supported format but the bytes are unrecognized,
   return `Format mismatch` without falling back to the text provider.
3. When both content and extension are unrecognized, return `Ok(None)` so later
   providers can handle the file.
4. A ZIP container is recognized as DOCX only after `[Content_Types].xml`,
   `word/document.xml`, and the main document content type pass validation;
   generic ZIP archives are outside V1 internal preview.

## 6. Budgets

Budgets are fixed safety constants rather than user settings. Any future
increase must be justified with benchmarks and adversarial fixtures.

| Budget | V1 Limit | Handling |
| --- | ---: | --- |
| Binary input | 32 MiB | Rejected before reading/allocating; reports actual size and cap |
| Probe | 1 KiB | Declined immediately when neither probe nor claimed format matches |
| Output | `request.max_bytes` / `max_lines` | Tracked uniformly by `BoundedPreview`; sets `truncated` |
| Cooperative parse deadline | 5 s | Checked between pages, entries, and XML event batches; yields partial output |
| Image width/height | 16,384 | Rejected from header dimensions before decoding |
| Image pixels | 24,000,000 | Checked multiplication; rejected above limit |
| Image decoder allocation | 128 MiB | Enforced via `image::Limits::max_alloc` |
| Terminal image viewport | Current Content pane, hard cap 160 × 80 cells | Each cell encodes 2 vertical pixels; caches final glyphs/highlights only, never raw `DynamicImage` |
| PDF pages | 10,000 safety ceiling | Rejected above ceiling; normal PDFs still extract all pages |
| PDF objects | 200,000 | Rejected after load, before page-by-page extraction |
| PDF stream decompression | 16 MiB per stream/page | Enforced via `LoadOptions::max_decompressed_size` + `extract_text_with_limit` |
| ZIP entries | 4,096 | Rejected after reading central directory |
| ZIP single entry | 16 MiB | Uncompressed size checked before reading |
| ZIP total uncompressed | 64 MiB | Checked sum verified before reading |
| XML depth | 128 | Tracked across start/end events |
| XML events | 1,000,000 | Deadline checked per batch |
| Preview cache | 8 entries / 2 MiB output | LRU; naturally replaced when the registry is swapped |

Because not every decoder strictly enforces `image::Limits::max_alloc`,
dimension, pixel-count, and input-size limits remain independent front-door
gates. The 5-second deadline is cooperative: Rust cannot safely kill a single
third-party parser call mid-flight, so Lens selects APIs with internal
decompression caps and bounds worst-case single-call input via structural
limits.

## 7. Dependencies and Compatibility

All parsing dependencies disable unnecessary default features to preserve MSRV
1.88 and cross-platform builds. Note that `default` in `Cargo.toml` also enables
`agent-observability` and the `tree-sitter-*` grammar features alongside
`rich-media` (see `Cargo.toml` for the complete manifest):

```toml
[features]
default = [
    "rich-media",
    "agent-observability",
    "tree-sitter-go",
    "tree-sitter-javascript",
    "tree-sitter-python",
    "tree-sitter-rust",
    "tree-sitter-typescript",
]
rich-media = ["dep:image", "dep:lopdf", "dep:quick-xml", "dep:zip"]

[dependencies]
image = { version = "0.25.10", optional = true, default-features = false, features = ["gif", "jpeg", "png", "webp"] }
lopdf = { version = "0.44.0", optional = true, default-features = false }
quick-xml = { version = "0.41.0", optional = true }
zip = { version = "=8.6.0", optional = true, default-features = false, features = ["deflate-flate2-zlib-rs"] }
```

Selection rationale:

- `image` targets Rust 1.88 and provides magic detection, header dimensions, and
  decoder allocation limits.
- `lopdf` targets Rust 1.88 and provides page trees, metadata, per-page text
  extraction, and load/content-stream decompression caps.
- `zip` 8.6.0 targets Rust 1.88 and exposes entry counts, compressed and
  uncompressed sizes, encryption flags, and archive offsets before
  decompression.
- `quick-xml` targets Rust 1.79, does not resolve external entities by default,
  and allows explicit rejection of `DOCTYPE`.

Unused codecs and thread pools are excluded: no AVIF/TIFF/EXR/rayon in `image`,
no default rayon/time/image in `lopdf`, and no encryption/bzip2/lzma/zstd in
`zip`.

System opening adds no extra crates: macOS and Linux use `std::process::Command`
argument APIs, and Windows calls `ShellExecuteW` via the pinned `windows-sys`
`Win32_UI_Shell` and `Win32_UI_WindowsAndMessaging` features. None of the three
paths perform shell parsing.

## 8. Code Layout

```text
src/preview.rs                  Public contract, registry, built-in registration
src/preview/common.rs           Probe, budgets, bounded output, terminal sanitization, LRU
src/preview/common_files.rs     CommonFilePreviewProvider and format dispatch
src/preview/image_preview.rs    Image metadata, limits, first frame, TrueColor half-block render
src/preview/pdf_preview.rs      PDF load limits, metadata, full-page text extraction
src/preview/docx_preview.rs     OOXML container validation, core properties, document XML
src/system_preview.rs           Desktop detection, external-open policy, macOS/Linux/Windows openers
src/runtime.rs                  External-open queue, terminal viewport requests, stale-result gate
src/app.rs                      `o` / prompt / `i` / `Esc` state machine
src/ui.rs                       Localized RGB half-block span rendering
```

`CommonFilePreviewProvider` is registered after the built-in text provider.
Because the registry searches in reverse order, the binary provider inspects
true format signatures first while ordinary UTF-8 text falls through cleanly to
the text provider.

Internal provider pipeline:

```text
open_regular -> probe/claimed format -> input-size gate -> bounded read
  -> keyed cache lookup -> format-specific parse -> sanitize/bounded output
  -> cache insert -> PreviewContent
```

`PreviewContent` and `Preview` carry typed `PreviewKind::Image` so `App` never
scrapes extensions or display text to decide image capabilities.
`PreviewRequest` accepts an optional, capped terminal image viewport. Custom
providers still default to `PreviewKind::Text`. `HighlightKind` adds an RGB
image-cell variant restricted to the built-in image provider. Format-specific
previews share the `common-file` provider id.

## 9. Performance and Caching

- Only the active selection triggers header/metadata reading; Lens never scans,
  pre-warms, or eagerly decodes binary files across the workspace.
- All I/O and parsing stay on the dedicated background preview worker; UI and
  rendering perform zero I/O.
- Image metadata reads headers only; full decoding occurs exclusively on
  user-confirmed terminal rendering, checking dimensions before bounded decoding
  and downscaling. GIF/WebP never iterate through all frames.
- External opening revalidates the current file on the background worker; event
  handlers only enqueue requests.
- After spawning a macOS/Linux opener, the worker observes it for up to 1 second
  to detect fast non-zero exits; longer-lived processes are treated as handed
  off and reaped by a dedicated reaper thread without blocking the UI.
- PDF active-content scanning and per-page text extraction share the cooperative
  budget; each page calls the decompression-limited extractor and checks output
  and deadline limits between pages.
- DOCX reuses the already-preflighted ZIP archive from detection for body
  extraction rather than reopening or re-inspecting the container, reading only
  `[Content_Types].xml`, `docProps/core.xml`, and `word/document.xml` without
  decompressing media.
- Full previews hash current bytes from the safe handle using process-randomized
  SipHash; metadata-only images cache bounded header results (with animation
  markers scanned within the first 64 KiB). Hits in the 8-entry / 2-MiB LRU
  bypass parsing and decoding. The cache stores only final bounded
  `PreviewContent`, never raw images, PDFs, or ZIP archives.
- Replacing the registry drops the old provider and its cache together. Output
  limits are part of the cache key.
- Output cache weight is conservatively estimated from UTF-8 line bytes and
  highlight span count.

Performance verification records cold parse, warm cache, input bytes, output
bytes, and wall time. Automated tests avoid brittle millisecond thresholds:
deterministic budget tests block unbounded work, while benchmarks track tuning
and regressions.

## 10. Error and Partial-Result Semantics

- **Unsupported**: both content and claimed format are unknown; returns
  `Ok(None)`.
- **Mismatch**: returns a `common-file` preview stating actual vs. claimed
  format and never displays disguised bytes.
- **Corrupt / encrypted / active / macro**: returns static error lines and never
  falls back to text.
- **Budget exceeded**: returns metadata plus the reason, with `truncated = true`.
- **External opener unavailable / failed**: surfaces a sanitized failure summary
  and, for verified images, enters the explicit terminal-preview prompt.
- **Terminal prompt**: decodes only on explicit `i`; `Esc` or any content
  identity change immediately invalidates it.
- **Terminal render over-budget / corrupt**: returns to metadata plus a bounded
  error and never falls back to ASCII art.
- **PDF per-page error**: marks the failing page and continues remaining pages;
  if the deadline or output budget trips, stops and reports `Parsed X / N pages`.
- **DOCX optional metadata errors**: do not block body extraction; main document
  or content-type failures block preview.
- All parser errors are sanitized and capped to a single 512-byte line.

## 11. Test Matrix

### Unit

- Magic and extension combinations: matching, wrong extension, disguised
  scripts, cross-renamed supported formats, polyglot prefixes.
- Sanitization: ESC, OSC, C0/C1, DEL, bidi isolate/override controls, oversized
  errors.
- Bounded output, cooperative deadline, checked arithmetic, cache hit/eviction,
  and limits isolation.
- Images: all four formats producing metadata without ASCII art, transparent
  top/bottom pixels, aspect-ratio scaling, viewport hard cap, oversized
  dimensions/pixels/allocations, corrupt data, first-frame selection.
- Opener: pure Linux desktop/headless detection, shell-free argv handling,
  rejection on pre-open format swap or disguised script, unavailable/failed
  outcomes; Windows/macOS `cfg` paths verified via locked checks.
- PDF: multi-page extraction, metadata, mixed blank pages, all-blank scanned
  warning, stream limits, object/page/output budgets, active actions.
- DOCX: headings/paragraphs/lists/tables/core properties, invalid content types,
  `.docm`, external relationships, `DOCTYPE`, encrypted entries, Zip Slip paths,
  entry/size/depth/event budgets.

Test fixtures are synthesized in tests using libraries or minimal deterministic
byte payloads; large binary samples are never committed.

### App Integration

- Built-in registry accepts PNG, PDF, and DOCX automatically.
- Binary mismatches do not fall through to the text provider.
- `content_provider == "common-file"` disables line numbers, folding, and
  semantic navigation.
- Image snapshots carry typed `PreviewKind::Image`; plain text, PDF, and DOCX do
  not receive image-only fallback behavior.
- Successful `o` retains metadata; headless/failure enters the prompt; `i`
  outside the prompt state does not decode; `Esc` restores metadata; `i` submits
  a background request sized to the current Content pane.
- `TestBackend` asserts RGB half-block foreground/background cells without
  bleeding colors into adjacent cells.
- Production PTY tests use an isolated failing stub opener to cover
  `metadata -> o -> prompt -> Esc / i` without launching any host desktop app.
- Rapid selection changes prevent stale previews from overwriting the active
  selection.
- All Files follow-final-symlink and Git Changes no-follow semantics remain
  unchanged.

### Gates

1. Format-specific unit tests
2. `make fmt-check`, `make check`, `make lint`, `make test`
3. `make ci`
4. `make coverage` (mandatory whenever testable production logic changes)

## 12. Documentation and Delivery Boundaries

- Keep `docs/design/preview-providers.md` aligned on built-in providers and
  input/output budget semantics.
- Keep `docs/testing/test-gates.md` aligned on blocking binary preview journeys.
- Keep `README.md` aligned on supported formats, limits, and safety behavior.
- Never commit, push, or open a PR without explicit user authorization.

V1 completion requires all six formats, full-page PDF semantics, security tests,
and performance budgets together. Whenever an aggregate gate (`make ci` or
`make coverage`) encounters an unrelated failure, first-run failures, isolated
reruns, and component-level results must be reported separately rather than
rewriting component passes as an all-green aggregate run.

## 13. Historical Validation Summary

The feature was originally validated on `feat/file-preview-providers` in July
2026 across two iterations before merging to `main`:

- **Superseded ASCII prototype**: an initial grayscale ASCII image preview
  passed `make ci` and coverage gates (`coverage-unit` 93.06%, `coverage-e2e`
  85.57%, `coverage-agent` 86.59%) but failed visual acceptance and was retired
  in favor of the explicit `i` TrueColor half-block fallback paired with the
  unified system opener.
- **Revised TrueColor + unified external-open validation**: passed formatting,
  locked default and `--no-default-features` checks, Clippy (`-D warnings`),
  full Rust unit and integration suites, script tests, 29 production PTY
  scenarios (using an isolated stub opener covering PDF `o`, clickable `[Open]`
  deduplication, unknown-file confirmation, `Enter` non-confirmation, blocked
  scripts with zero opener invocations, and image fallback `i`/`Esc`), Agent
  TUI, package-negative checks, and all three coverage floors (`coverage-unit`
  93.24% >= 93%, `coverage-e2e` 85.50% >= 85%, `coverage-agent` 86.47% >= 80%).
- **PR review hardening**: bounded animation-marker scans to the first 64 KiB,
  added metadata-only images to the LRU cache, reused the preflighted ZIP
  archive across DOCX detection and extraction, switched OOXML content-type
  inspection to the bounded XML parser, shared the cooperative budget with PDF
  active-object scanning, kept `.js` under the active-script blocklist with
  explicit tests, and added PTY coverage for verified passive DOCX opening after
  an initial Linux `coverage-e2e` run landed at 84.99% (without lowering floors
  or expanding ignore regexes).
- **Historical timing/concurrency flakes (reported honestly)**: earlier runs
  under parallel load surfaced transient failures outside the common-file
  parsers—an existing OpenCode live-event 2-second timeout, a FIFO 3-second
  wall-clock test, 5 ms live-ACK `Idle` flakes across Claude/Codex/OpenCode/
  TraeX, a single 1-second scheduling flake in `quickly_failing_opener`, and an
  initial unit-coverage dip to 92.55% prior to adding classifier branch tests.
  After review hardening landed, both an unmodified `make ci` and aggregated
  `make coverage` passed end to end; native Linux and Windows builds remained
  covered by platform CI beyond local deterministic adapter tests.
