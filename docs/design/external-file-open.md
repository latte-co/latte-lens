# Unified File Activation and System Open V1 Design

Status: Implemented (with Tree activation refined so `Enter` and file double-click open Lens Preview while `o`, `[Open]`, and the tree context menu trigger external system open)
Original branch: `feat/file-preview-providers`
Original baseline: `main@bedf9e1`

## 1. Decision Summary

Latte Lens separates viewing a file into two distinct, predictable actions:

- **Internal Preview**: selecting or activating a file in the tree renders a
  bounded, read-only Lens preview in the Content pane.
- **Open Externally**: explicitly requesting system open hands a
  safety-classified regular file to the operating system's default application.

System opening is a unified App/Runtime action rather than a capability owned by
any individual `PreviewProvider`. Even though PDFs preview as extracted text
inside Lens, they share the same external-open pipeline as images, DOCX files,
source files, media, and other regular files. New preview providers never need
to reimplement shortcuts, mouse hitboxes, or platform openers.

The core user mental model (as shipped after the tree-activation refinement) is:

> Single-clicking or navigating selects a file for Lens Preview, and `Enter` or
> double-clicking a file opens/focuses it in Lens Preview; pressing `o`,
> clicking Content header `[Open]`, or choosing "Open externally" from the tree
> right-click context menu requests system open.

"Unified entry" does not mean "unconditional execution". Every external-open
entry flows through the same security state machine: verified passive files open
directly, unknown non-executable regular files require explicit confirmation,
and scripts, executables, launchers, and clear format mismatches are always
blocked.

## 2. Design Principles

1. **Decouple action from format**: external open depends on security
   classification and file identity, never on whether the Content pane currently
   uses an image or text renderer.
2. **Explicit invocation only**: moving selection, single-clicking, refreshing,
   or previewing inside Lens never launches a host application.
3. **Uniform entry points**: keyboard (`o`), header button (`[Open]`), and tree
   context menu ("Open externally") share the exact same safety gate without
   exceptions.
4. **Safe by default**: file extensions indicate only a claimed type; active
   file types and clear format mismatches offer no "open anyway" override.
5. **Capability-driven**: Linux desktop support is determined by desktop session
   and opener availability rather than OS name or `SSH_CONNECTION` heuristics.
6. **Bounded background execution**: classification, revalidation, and opener
   spawning never run inside input handlers or rendering; duplicate intents are
   deduplicated, and every probe has fixed byte and time limits.
7. **Honest security boundaries**: Lens blocks unsafe paths, active types, and
   disguised files, but it cannot sandbox the host's default application or
   eliminate every OS-level TOCTOU race after handing a path to another process.

## 3. User Interaction Contract

### 3.1 Primary Interaction Matrix

| Input | Regular File | Directory / Container Row | No Openable Target |
| --- | --- | --- | --- |
| Single-click tree row / arrow keys | Single-click selects and loads Lens Preview; arrow keys move selection | Single-click immediately expands/collapses; arrow keys move selection | No-op |
| Single-click disclosure glyph | Same as clicking file row | Same as clicking directory/container row | No-op |
| `Alt` + left-click tree row | Same as single-click | Re-roots the active Files tab at that directory | No-op |
| `Enter` (Tree focus) | Opens/loads the file in Lens Preview | Expands/collapses | No-op / short status |
| Double-click tree row | Opens/loads the file in Lens Preview | Equivalent to two single clicks; directories do not require double-click | No-op |
| Right-click tree row -> "Open externally" | Requests Open Externally | Not offered for directories/containers | Not offered |
| `o` | Requests Open Externally for the active target | Ignored | Shows short status |
| Content header `[Open]` | Requests Open Externally | Not shown | Not shown |

The active target for external open must be deterministic and explainable:

- **Tree focus**: targets the currently selected All Files or Git Changes file
  row; deleted changes, discovery issues, repository containers, directories,
  and submodule pointers are not openable targets.
- **Content focus**: targets the currently loaded `content_source_target`,
  including workspace files and supported dependency sources.
- **Active popups**: while Search, Find, Navigation, Palette, or Context Menu
  popups are open, they capture `Enter` and regular characters so typing never
  triggers an unintended external launch.

In Git Changes, selecting a changed file continues to load its internal diff;
`Enter` or double-clicking loads Lens Preview, `Right` / `l` focuses Content to
read the diff, and `o` / `[Open]` / right-click "Open externally" invokes the
system opener for existing files. When Content is focused, `Enter` continues to
toggle code folding and is never globally overridden.

### 3.2 Mouse Details

- Clicking anywhere on a directory or container row (including its disclosure
  glyph) immediately expands or collapses it without waiting for a double-click.
- `Alt+click` on a directory row re-roots the active Files tab at that directory
  (providing a mouse shortcut equivalent to the context menu's "Set tab root"
  action for terminals that intercept right-click).
- File double-click requires the same scope, the same stable row identity, the
  primary mouse button, and an interval of at most 400 ms; comparing screen row
  numbers alone is insufficient because expansion and asynchronous refreshes
  shift rows.
- The first click on a file selects it and the second click activates Lens
  Preview; neither `Enter` nor double-click triggers external open or confirms
  an unknown file type.
- Double-clicking inside the Content pane remains reserved for word selection
  and never triggers system open.
- Directory and container rows do not participate in file double-click tracking
  so directory interactions cannot leak into file activation state.

### 3.3 Discoverability

- Whenever an externally openable target is loaded, the right side of the
  Content header renders `o  [Open]` (narrowing to `[Open]` in tight widths),
  switching to `[Open anyway]` while an unknown-file confirmation is active.
- `[Open]` and `[Open anyway]` are real mouse hit regions, not passive text.
- Right-clicking a regular file row in the tree exposes `Open externally` in the
  anchored context menu alongside preview, tab-root, and path-copy actions.
- `Opened`, `Needs confirmation`, `Blocked`, `Unavailable`, and `Failed`
  outcomes surface through single-line status messages or bounded Info panels
  rather than log-only errors.

### 3.4 Unknown-Format Confirmation

When a file is proven to be a regular, non-executable file whose format is
unrecognized by the passive allowlist, the first external-open request enters
`AwaitingConfirmation`:

```text
<label> is <detected>; press o again or click Open anyway within 15s.
```

- Only pressing `o` again or clicking `[Open anyway]` confirms the launch;
  `Enter`, double-click, and key repeat can never confirm.
- The confirmation token is bound to the canonical target, `FileFingerprint`,
  and selection generation, and expires after 15 seconds.
- Any selection change, refresh, file modification, popup opening, or scope/tab
  switch immediately invalidates the token.
- Confirmation still runs a full revalidation before launch. Active file types
  and format mismatches have no confirmation path.

## 4. File Classification Policy

### 4.1 Result Types

The internal `ExternalOpenClassifier` returns a typed result so the UI never
infers security outcomes from error strings:

| Result | Behavior |
| --- | --- |
| `EligiblePassive` | Invokes the platform opener directly |
| `ConfirmationRequired` | Creates a short-lived confirmation token without launching |
| `BlockedActive` | Permanently blocked; reports active-type reason |
| `BlockedMismatch` | Permanently blocked; reports claimed vs. detected type |
| `BlockedUnsafePath` | Permanently blocked; reports path or object-type reason |
| `Unavailable` | File is eligible, but no desktop session or opener is available |

`EligiblePassive` means the file may be handed to the OS default viewer, not
that Lens has proved the file vulnerability-free. Valid PDFs, Office documents,
media, and archives are still parsed by the user's configured host application;
this trust boundary must remain explicit in UI messaging and documentation.

### 4.2 Direct-Open Passive Scope

| Category | Eligibility Check | Notes |
| --- | --- | --- |
| PNG / JPEG / GIF / WebP | Magic bytes, decoder header, and suffix agree | Preserves `i` terminal image fallback on opener failure |
| PDF | `%PDF-` at byte 0 with no structural mismatch detected | Internal preview still extracts all pages; no OCR |
| DOCX / XLSX / PPTX | ZIP offset 0, non-macro OOXML content type matching suffix | Does not require an internal XLSX/PPTX renderer |
| UTF-8 text / source | No NUL bytes, no executable bit, no shebang, suffix outside active blocklist | Scripts such as `.sh` remain blocked even as UTF-8 text |
| Common audio / video | Bounded magic agrees with passive media suffix | Mismatch requires confirmation or blocks; never guesses |
| Common archives | Bounded magic agrees with archive suffix | Handed to default app only; Lens never extracts |

Any other regular file that cannot be positively verified within the bounded
probe enters `ConfirmationRequired`. V1 intentionally avoids calling the system
`file` command or reading host MIME databases because availability, versions,
and rules vary across platforms; instead, the classifier uses a built-in,
deterministic signature and extension policy.

### 4.3 Permanently Blocked Active Types

Matching is case-insensitive and inspects extensions, Unix executable bits,
shebang headers, and common binary magic signatures:

- **Executables / installers**: `.exe`, `.com`, `.msi`, `.msix`, `.dll`, `.elf`,
  `.dylib`, `.so`, `.appimage`, Mach-O, PE
- **Shells / scripts**: `.sh`, `.bash`, `.zsh`, `.fish`, `.command`, `.bat`,
  `.cmd`, `.ps1`, `.vbs`, `.vbe`, `.js`, `.jse`, `.wsf`, `.wsh`, `.hta`, `.py`,
  `.rb`, `.pl`
- **Launchers / shortcuts**: `.desktop`, `.app`, `.lnk`, `.url`, `.scf`,
  `.workflow`
- **Macro-capable Office**: `.docm`, `.dotm`, `.xlsm`, `.xltm`, `.xlam`,
  `.pptm`, `.potm`, `.ppam`, `.sldm`
- **Disguised payloads**: any file carrying a script or executable signature
  behind a passive suffix

This list is a minimum security floor rather than an exhaustive catalog.
Platform-specific classifiers may add restrictions but must never relax the
shared baseline. V1 provides no "execute anyway" override; users can handle
active files outside Lens.

### 4.4 Content vs. Extension Mismatch

- For built-in recognized formats, detected type must match claimed type:
  `script.pdf`, `elf.png`, and `jpeg.docx` always resolve to `BlockedMismatch`.
- Verified passive files without an extension may open directly according to
  their detected type, with the status message reporting the detected type.
- Multi-suffix names are never judged by the final suffix alone; active
  signatures, executable bits, and shebangs take highest precedence.
- Polyglots take the strictest outcome: any detected active payload blocks.
- Viewer-level active constructs inside otherwise valid containers (such as PDF
  URI/JavaScript actions) force at least confirmation when detected by the
  bounded classifier; Lens executes no actions and does not claim to detect
  every host-viewer exploit payload.

### 4.5 Paths and Object Types

- Only regular files validated by the `content_safety` gate are accepted;
  directories, FIFOs, sockets, device nodes, and Windows reparse points never
  reach an opener.
- Repository and dependency reads preserve no-follow semantics; symlinks in Git
  Changes display link target text and cannot open their targets externally.
- All Files preserves its explicit follow-final-symlink workflow, but must
  canonicalize to a regular file target and reclassify/revalidate that target;
  the opener receives the canonical target path rather than the link alias.
- If the safety policy rejects the target, canonicalization fails, or the target
  changes during inspection, the request is blocked.
- Platform commands receive absolute paths as discrete argv arguments with `--`
  where supported, never concatenated shell strings.

## 5. State Machine

```text
Idle
  -- o / [Open] / context menu "Open externally" --> Classifying(generation, target)
       | unsafe/active/mismatch -------------------> Blocked(message) --> Idle
       | unknown regular --------------------------> AwaitingConfirmation(token)
       | eligible + no desktop --------------------> Unavailable(message) --> Idle
       | eligible ---------------------------------> Launching(fingerprint)
                                                        | opened --> Opened(status) --> Idle
                                                        | failed --> Failed(status) --> Idle

AwaitingConfirmation
  -- o / [Open anyway] + same identity --> Revalidate --> Launching
  -- Enter / double-click / repeat ------> keep prompt; never confirm
  -- selection/file/time changes --------> Idle
```

Invariants:

- The UI submits intent only; `Classifying`, `Revalidate`, and `Launching` all
  execute on the background runtime.
- Every request carries a generation; stale completions never overwrite newer
  selections or prompts.
- Duplicate launches for the same fingerprint are deduplicated while in flight
  and for 500 ms after success, preventing key repeat or rapid clicks from
  spawning multiple external windows.
- `Opened` reports only that the OS accepted the handoff, not that the external
  app finished rendering the file.
- Selecting a file or activating it into Lens Preview (`Enter` / double-click)
  never enters this state machine.

## 6. File Identity and TOCTOU

Classification captures a `FileFingerprint` from the safe handle:

- **Unix**: device, inode, file type, length, and mtime/ctime (at platform
  precision).
- **Windows**: volume serial number, file index, attributes, length, and
  last-write time, rejecting reparse points.
- **Other platforms**: conservative metadata fingerprint; when stable identity
  cannot be proven, fall back to confirmation or blocking.

Before invoking the opener, Lens reopens the target under the same safety policy
and compares `FileFingerprint`; any mismatch cancels the request and reports
that the file changed while opening. For formats requiring signature or
container inspection, revalidation re-reads the bounded probe rather than
relying on the extension.

Because platform openers ultimately open the file by path, another local process
could still swap the path after Lens finishes revalidation. V1 does not copy
files to temporary locations (which would mislead users about which file they
are viewing) and does not assume `/proc/self/fd` portability; this final window
is explicitly documented as non-atomic. Lens narrows and detects common races
and blocks active types, rather than claiming to sandbox host applications.

## 7. Cross-Platform Openers

| Platform | Adapter | Capability and Failure Semantics |
| --- | --- | --- |
| macOS | `open -- <absolute-path>` | Shell-free; briefly observes child for fast non-zero exit |
| Windows | `ShellExecuteW("open", path)` | Never uses `cmd /c start`; return value `<= 32` indicates failure |
| Linux desktop | `xdg-open <path>`; falls back to `gio open <path>` only on `NotFound` | Attempted only when `DISPLAY` or `WAYLAND_DISPLAY` is non-empty; non-zero exit does not retry another adapter |
| Other | None | Returns `Unavailable` and retains Lens internal preview |

On Linux, `SSH_CONNECTION` is diagnostic only: sessions with X11/Wayland
forwarding can still open files, whereas sessions without `DISPLAY` or
`WAYLAND_DISPLAY` do not invoke `xdg-open` even if installed (preventing text
browsers or hangs). macOS and Windows determine availability from actual launch
results.

Openers execute on the background worker. POSIX adapters observe the spawned
process for up to 1 second to catch immediate launch failures; after that window
the launch is treated as handed off and reaped by a dedicated reaper thread.
`stdin`, `stdout`, and `stderr` are redirected to null so child processes cannot
corrupt the TUI.

## 8. Headless Mode and Fallbacks

- When system opening is unavailable, the existing Lens internal preview remains
  intact.
- Verified images display an explicit prompt and render bounded TrueColor
  half-block pixels only after the user presses `i`.
- PDF, DOCX, and text files stay on their existing Content preview without
  ASCII art or automatic external converters.
- Files lacking an internal provider report that the system opener is
  unavailable and no internal preview exists, while keeping path copy (`y`/`Y`)
  available.
- Under `TERM=dumb`, terminal image fallback is also explicitly unavailable;
  grayscale ASCII is never presented as an accurate image preview.

## 9. Performance and Concurrency Budgets

- System open never performs full-page PDF extraction or full DOCX body
  rendering just to classify eligibility; the classifier reads only fixed probes
  and enforces entry, byte, and deadline caps on OOXML central directories and
  required content-type parts.
- Images read headers only; media and archives inspect only small signature
  windows; large unknown files are never read in full.
- Classification may reuse typed evidence from the current preview snapshot, but
  must still revalidate `FileFingerprint` before launch; rendered display text
  never serves as security evidence.
- `App` tracks an independent `external_open_requests` generation, and the
  worker queue keeps only the latest pending request.
- Concurrent intents for the same target coalesce, and selection changes cancel
  any pending confirmation.
- The UI thread performs zero metadata calls, canonicalization, file reads,
  process spawns, or waits.
- Every probe byte cap, entry cap, nesting depth, allocation cap, and wall-time
  limit is a constant backed by deterministic unit tests.
- Performance verification records cold classification, warm evidence reuse,
  bytes read, and wall time without brittle millisecond CI assertions.

## 10. Code Responsibilities

```text
src/app.rs
  Unified external-open intent (`o`, `[Open]`, context menu "Open externally"),
  Tree preview activation (`Enter`, double-click), `Alt+click` directory
  re-rooting, confirmation tokens, generations, and status feedback

src/ui.rs
  Tree directory/file hit regions, tree right-click context menu,
  Content header `[Open]` / `[Open anyway]` hit regions, and footer hints

src/runtime.rs
  ExternalOpenRequest queue, target resolution, background classification and
  revalidation, and stale-completion rejection

src/system_preview.rs
  ExternalOpenClassifier, FileFingerprint, active-type policy, and platform
  opener adapters

src/preview/*
  Bounded internal previews; may expose internal typed evidence, never launches
  host applications
```

Internal completions use a typed outcome enum; policy and revalidation
rejections surface through the outer `Result::Err` and render uniformly as
`System open blocked`:

```rust,ignore
enum ExternalOpenOutcome {
    Opened,
    ConfirmationRequired { fingerprint: FileFingerprint, detected: String },
    Unavailable { reason: String, image_fallback: bool },
    Failed { reason: String, image_fallback: bool },
}
```

Security decisions remain strongly typed enums; only the presentation layer
sanitizes and formats them into display strings. V1 intentionally avoids
changing the public `PreviewProvider` API so host-process launch authority is
never exposed to third-party providers.

## 11. Implementation Sequence

Wave 1 landed in the following order, followed by the tree-activation refinement:

1. Refactored the image-only `request_system_image_preview` queue into a unified
   External Open intent and typed outcome while preserving the `i` image
   fallback.
2. Implemented the classifier, active-type blocklist, passive format probes,
   `FileFingerprint`, and pre-launch revalidation.
3. Wired `o` so PDF, DOCX, text, and images share one runtime pipeline.
4. Established single-click directory expand/collapse and stable row-identity
   double-click tracking in the tree; refined tree `Enter` and file double-click
   to open Lens Preview while routing external system open exclusively through
   `o`, Content header `[Open]`, and the tree right-click context menu ("Open
   externally"), and added `Alt+click` on directories to re-root the active
   Files tab.
5. Added Content header `[Open]` / `[Open anyway]` hit regions and narrow-width
   labels.
6. Implemented macOS, Linux, and Windows adapters plus headless fallback paths.
7. Updated `README.md`, preview-provider docs, test gates, and production PTY
   E2E scenarios.
8. Ran `make fmt-check`, `make check`, `make lint`, `make test`, `make ci`, and
   `make coverage`.

## 12. Test Matrix

### Unit

- Classifier outcomes across all six variants: direct passive, confirmation
  required, active blocked, mismatch blocked, unsafe path blocked, unavailable.
- Active extensions (case-insensitive), multi-suffix names, shebangs, Unix
  executable bits, and PE/ELF/Mach-O magic bytes.
- Valid and disguised PDF/image/OOXML files, polyglots, macro content types, and
  corrupt or over-budget containers.
- Matching and mutated `FileFingerprint`s; confirmation token identity,
  15-second expiry, and invalidation.
- Linux desktop/headless detection, `NotFound` fallback from `xdg-open` to
  `gio open`, and non-fallback on non-zero exit.
- Shell-free argv handling, including filenames starting with `-` or containing
  spaces, quotes, or newlines.
- Request deduplication, stale generation rejection, and the 1-second fast-fail
  observation window.

### App / UI Integration

- Clicking anywhere on a tree directory/container row expands or collapses it;
  single-clicking a file row selects it; `Alt+click` on a directory re-roots the
  active Files tab.
- Tree `Enter` and file double-click open Lens Preview (never launching an
  external app), while `o`, Content header `[Open]`, and the tree right-click
  context menu ("Open externally") submit the unified external-open request.
- Content `Enter` continues to toggle folding, and popup `Enter` never triggers
  system open.
- Git Changes selection still loads diffs; `Enter` opens Lens Preview, and
  external open is enabled for existing files while disabled for deleted entries
  and submodule pointers.
- Unknown regular files cannot be confirmed via `Enter`, double-click, or key
  repeat; only a second `o` or `[Open anyway]` confirms.
- Header button hitboxes stay aligned across narrow widths, resizes, and
  scrolling.
- Selection changes, file changes, and timeout invalidate confirmation; repeated
  `o` / `[Open]` requests deduplicate cleanly.
- When the opener is unavailable, images offer explicit `i` fallback while PDF
  and DOCX retain internal previews without ASCII art.

### Production PTY / Platform

- Uses an isolated stub opener so tests never launch real host desktop apps.
- Covers PDF flow: select -> internal preview -> `o` / `[Open]` / context menu
  "Open externally" -> opened status.
- Covers tree activation flow: `Enter` and file double-click open Lens Preview
  without invoking the stub opener.
- Covers headless/failing image flow: metadata -> `o` -> prompt -> `i` / `Esc`.
- Covers unknown regular file: first `o` prompts, `Enter`/double-click does not
  confirm, second `o` or `[Open anyway]` confirms.
- Covers disguised scripts: blocked from all external-open entry points with
  stub opener invocation count remaining 0.
- Linux and macOS run PTY E2E; Windows runs adapter unit/integration tests,
  locked check, and package verification.

## 13. Non-Goals

- OCR, native paginated PDF/DOCX layout rendering, or Office editing.
- `Open With...` app pickers, recent-app lists, or file-association editors.
- Overrides to execute scripts, installers, app bundles, shortcuts, or macro
  documents.
- Sandboxing host default apps, malware scanning, or document exploit detection.
- Automatic probing for proprietary terminal image protocols (Kitty, Sixel,
  iTerm).
- Opening files via temporary copies, uploads, or network services.
- Separate external-open shortcuts inside Search popups.

## 14. Completion Criteria

V1 is complete only when all of the following hold:

- PDF, image, DOCX, and plain text files share the same App/Runtime
  external-open action via `o`, Content header `[Open]`, and the tree
  right-click context menu ("Open externally").
- Tree directory single-click expand/collapse, `Alt+click` directory re-rooting,
  and `Enter` / file double-click Lens Preview activation work with zero
  regression.
- Active types, disguised scripts, format mismatches, special files, and
  mutated files never reach a platform opener.
- Unknown regular files require explicit confirmation via a second `o` or
  `[Open anyway]` that cannot be bypassed by `Enter`, double-click, or key
  repeat.
- macOS, Windows, and Linux desktop/headless outcomes and errors are clearly
  visible in the UI.
- Classification and revalidation are bounded, background-executed,
  deduplicated, and guarded against stale completions.
- Documentation, unit tests, App integration tests, production PTY scenarios,
  and coverage gates are updated together.
- Unmodified aggregate gate failures and component-level passes are reported
  separately without rewriting isolated reruns as an all-green aggregate run.
- No commits, pushes, or pull requests are performed without explicit user
  authorization.
