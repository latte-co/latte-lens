# Preview Provider Extension

Latte Lens separates file selection and terminal rendering from format extraction.
`PreviewRegistry` requests preview content from registered `PreviewProvider`
implementations, while the Content pane handles scrolling, headings, and fallback
messages. The default registry includes the built-in text/source provider, the
built-in Markdown rendering provider, and a bounded `common-file` provider for
PNG, JPEG, GIF, WebP, PDF, and DOCX; callers can still register providers after
the built-ins to override any built-in format.

## Contract

Every `PreviewProvider` must uphold the following rules:

1. Return `Ok(None)` when a file is not supported.
2. Return `PreviewContent` when the file can be rendered for the terminal.
   `PreviewKind::Text` is the default; the built-in image provider uses typed
   `PreviewKind::Image(format)`, and `App` must never infer the preview kind
   from extensions or display text.
3. Respect both `request.max_bytes` and `request.max_lines`.
4. Set `truncated` whenever output is capped.
5. Optionally attach semantic `HighlightSpan` byte ranges via
   `PreviewContent::with_highlights`; the outer vector must match `lines`
   one-for-one (`highlights.len() == lines.len()`).
6. Never modify the selected file or its repository.
7. Read file bytes exclusively through `request.open_regular()`; never reopen
   `request.absolute_path` directly.
8. Only user-confirmed terminal image fallback sets
   `request.terminal_image_size()`. Third-party providers may ignore it, and
   must not use it to bypass byte, line, or allocation budgets.
9. `request.markdown_presentation()` selects the built-in Markdown presentation
   mode (`Source` or `Rendered`, defaulting to `Source`). Only the built-in
   `markdown` provider handles `Rendered` for `.md`/`.markdown` files;
   third-party providers should ignore this field.

`PreviewRegistry` queries providers in reverse registration order. Register
specialized providers after the built-ins so they take precedence for their
target formats.

The registry enforces two symlink policies controlled by `following_symlinks` on
the request:

- **Interactive All Files (`following_symlinks(true)`)**: treats the workspace
  as a filesystem view and follows symlinks. When the final component is a file
  symlink (or a regular file reached through a directory symlink, such as
  `linked-repo/src/main.rs`), the registry resolves to the target and dispatches
  it to providers as a regular file. When the final component is a directory
  symlink or special file, the registry still rejects it and leaves expansion or
  reporting to the caller. Directory symlinks appear as expandable directories
  in the file tree, but initial startup scans do not recurse into them (avoiding
  cycles) and load them lazily only when expanded.
- **Repository, dependency, and other reads (default no-follow)**: inspects
  every path component beneath the selected workspace with non-following
  metadata. When the final component is a symlink, the registry returns bounded
  target-path text directly under the `symlink` provider id without opening the
  target or dispatching to any provider; intermediate symlinks are rejected. Git
  Changes therefore renders tracked symlinks as their target paths and never
  reads target bytes.

Under both policies, FIFOs, sockets, device nodes, directories (on the no-follow
branch), and Windows reparse points are never dispatched to providers.

## In-memory syntax highlighting

`preview::highlight_preview_lines(display_path, lines)` highlights an already-read,
bounded line vector without opening `display_path` or any other file. The path is used
only for extension/token-based syntax detection and may be virtual. It returns `None`
when no syntax applies or a line exceeds the highlighter's byte cap; otherwise the
outer vector has exactly `lines.len()` entries and spans are byte ranges within each
line. Embedders that already read content through `PreviewRequest::open_regular()`
should use this helper instead of writing plaintext to a temporary file merely to
obtain highlights.

## Built-in Markdown Rendering Provider

The built-in `markdown` provider (`src/preview/markdown_render.rs`) is
registered last in `with_builtins()` and is therefore queried first. It accepts
a request only when `request.markdown_presentation() == Rendered` and the
lowercase file extension is `md` or `markdown`; in all other cases it returns
`Ok(None)` and falls through to `common-file` and the text provider. It shares
the exact same disk-reading path as the text provider (`open_regular()`, NUL and
invalid UTF-8 rejection, UTF-8 char-boundary truncation, and BOM stripping), but
sets `FoldSource::None`: rendered view produces no fold regions, semantic
navigation targets, or line numbers, and the UI draws it through the regular
text path with `show_line_numbers = false` and zero special-case dispatch.

- Consumes the event stream from the existing `pulldown-cmark` dependency
  (`Options::all()`) and emits logical lines with per-line `HighlightSpan`
  ranges. Headings, emphasis, strikethrough, inline code, fenced code blocks,
  links, blockquotes, list markers, thematic breaks, and raw HTML map to
  `HighlightKind::Md*` variants and `md_*` theme tokens, using foreground colors
  and text modifiers only (never painting backgrounds).
- Bounded and fail-closed: exceeding the event limit (50,000 events) or the
  cooperative 5-second deadline returns `Ok(None)`, silently falling back to the
  source view. Output also obeys `max_bytes` and `max_lines` and sets
  `truncated` (including when the input bytes were truncated).
- Span-alignment safe: all user text is split on `\n` and sanitized segment by
  segment for terminal control and bidi characters before byte ranges are
  recorded; `highlights.len()` always equals `lines.len()`.
- Offline and non-executing: links keep only their visible text (dropping URLs
  and titles), images render as `[image]` plus alt text, and block/inline HTML
  renders as sanitized text under `MdRaw`.
- `App` passes the selected mode on `ContentRequest.markdown_presentation` via
  the `m` toggle and default policy (Markdown files open in source view by
  default; switching files resets to source; `d`, `p`, and post-save reloads on
  the same file preserve the active presentation). Semantic navigation and
  cross-file text search explicitly request `Source`.

## Built-in Common-File Provider

The built-in `common-file` provider does not trust file extensions: it reads
magic bytes and current content from the safe handle returned by
`open_regular()`, letting the true format win. When the extension contradicts
the actual content, it reports a format mismatch instead of letting disguised
bytes fall back to the text provider. Binary input is capped at 32 MiB, and
output remains bounded by `request.max_bytes` and `request.max_lines`. All
metadata, extracted text, and parser errors pass through terminal control
character sanitization. Parsing runs on the existing background preview worker
and uses a small LRU cache keyed by a process-randomized content digest, output
limits, and optional terminal viewport.

- **Images**: by default reads only headers from the safe handle and outputs
  metadata. Pressing `o` revalidates the current file on the background worker
  and invokes the shell-free system default viewer. When no desktop session is
  available or the opener fails, Lens prompts first and renders bounded
  TrueColor half-block pixels sized to the Content pane only after the user
  explicitly presses `i`. GIF and WebP preview only the first frame.
- **PDF**: reports accurate total page count and metadata first, then extracts
  text across all pages in document order. Only safety or output budgets may
  stop extraction early, in which case output must report `Parsed X / N` and set
  `truncated`. Scanned PDFs explicitly indicate that OCR is not performed.
- **DOCX**: reads only `[Content_Types].xml`, core properties, and the main
  document XML to extract headings, paragraphs, lists, and tables. Embedded
  media are never extracted, external relationships are never accessed, and
  macro-enabled packages are rejected.

Independent ceilings govern image dimensions, pixel count, and decoder
allocation; PDF page count, object count, and stream decompression; ZIP entry
count and uncompressed size; and XML nesting depth and event count. PDF actions,
attachments, and URIs are never executed; DOCX macros, external relationships,
and `DOCTYPE`/entity declarations are never executed. Parsing never invokes a
shell, Office suite, browser, network call, or temporary extraction directory.
Opening files externally is an independent, explicit App/Runtime action rather
than a `PreviewProvider` authority: it applies to all classified regular files,
invokes platform openers with argument vectors on macOS/Linux and
`ShellExecuteW` on Windows without command-string concatenation, and allows
providers to supply internal typed evidence without ever launching host
applications themselves. For full parsing budgets and threat analysis, see
[Common-File Previews V1 Implementation Design](./common-file-previews.md). For
unified interaction rules, the active-type blocklist, unknown-file confirmation,
and cross-platform opener contracts, see
[Unified File Activation and System Open V1 Design](./external-file-open.md).

`PreviewRequest::open_regular` re-runs the path checks before opening the file:
no-follow requests open the final component with no-follow semantics, whereas
following requests first canonicalize a final file symlink to its target (which
contains no remaining symlink components, so `O_NOFOLLOW` still holds) and then
pass through the same gate. Both paths verify that the opened handle still
refers to a regular file, check canonical boundaries, use non-blocking open on
Unix so FIFOs cannot wedge a worker, and open the reparse point itself rather
than its target on Windows.

One compatibility boundary is intentionally preserved: an optional third-party
provider could ignore `open_regular()` and hand `absolute_path` to a library
that reopens the path. Special files are still blocked before dispatch, but
Latte Lens cannot close a race between dispatch and that provider's reopen, nor
cancel arbitrary blocking code inside it. Security-sensitive providers must
consume `PreviewFile` directly or provide an equivalent bounded I/O contract for
any subprocess or library they call. On platforms other than Unix and Windows,
the standard-library fallback performs metadata and canonical boundary checks
but cannot guarantee atomic no-follow opens or portable file identity
verification. Latte Lens release CI and packages currently cover Linux, macOS,
and Windows.

## Minimal Implementation

```rust
use anyhow::Result;
use latte_lens::preview::{
    PreviewContent, PreviewProvider, PreviewRegistry, PreviewRequest,
};

struct PdfPreviewProvider;

impl PreviewProvider for PdfPreviewProvider {
    fn id(&self) -> &'static str {
        "pdf"
    }

    fn preview(
        &self,
        request: &PreviewRequest<'_>,
    ) -> Result<Option<PreviewContent>> {
        let is_pdf = request
            .absolute_path
            .extension()
            .and_then(|extension| extension.to_str())
            == Some("pdf");
        if !is_pdf {
            return Ok(None);
        }

        // Replace this with a PDF library or bounded external adapter;
        // output must respect request.max_bytes and request.max_lines.
        let lines = vec![format!("PDF preview: {}", request.display_path.display())];
        Ok(Some(PreviewContent::new(lines)))
    }
}

let mut registry = PreviewRegistry::with_builtins();
registry.register(PdfPreviewProvider);
```

Pass the registry when constructing `App`:

```rust,ignore
let app = App::with_preview_registry(repository_path, registry)?;
```

To add a provider after `App` has already been constructed, call
`app.register_preview_provider(provider)`. The current selection refreshes on
the background worker: the request is queued immediately and applied
asynchronously.

## Custom Extension Strategies

- **PDF/Word**: override built-in text extraction with an alternative renderer
  subject to equivalent security auditing.
- **Images**: add OCR text extraction or a future Kitty/Sixel/iTerm capability
  adapter.
- **Archives**: list archive entries only; never extract them into the
  repository.

Plain text and semantic highlight ranges in the provider API are
terminal-agnostic. The built-in image fallback uses a dedicated `ImagePixel`
highlight whose RGB foreground/background applies only to the corresponding `▀`
glyph, while Ratatui styling remains strictly in the UI layer. Future extensions
can expand typed preview payloads to carry native images or structured pages
without breaking the `PreviewRegistry` or `App` integration points.

## Boundary with External Terminal & Agent Integrations

`PreviewProvider` is strictly a safe local file-content extension seam, not an
adapter for terminal workspace managers, event streams, or remote services. Do
not register a live or network-backed `PreviewProvider` to bypass the regular-
file contract documented here.

Any external artifact may enter the preview pipeline only after Lens resolves it
to a verified path inside the selected workspace and checks it through the
standard no-follow regular-file boundary. Opaque artifacts, URLs, remote
resources, terminal output, and transcripts must never reuse `PreviewRequest`,
`PreviewFile`, or the preview provider's file-safety authority.
