# Search Performance Verification

Workspace text search lazily builds two bounded candidate inventories only after the first text query. A successful workspace **Refresh** invalidates those inventories without immediately rebuilding them; they are reconstructed on demand on the next text query. Subsequent queries reuse the active inventory so repeated searches do not re-walk the workspace.

Text search results reflect the workspace snapshot from the most recent successful **Refresh**. Changes made afterward appear only after another Refresh; the text-search title displays `last Refresh`.

File search and text search each maintain an independent in-memory popup session. Hiding the popup or opening a result preserves that mode's query, results, selected item, and list scroll position for the next open. `Ctrl+U` and the clickable `Clear` control explicitly reset the current search. A successful Refresh invalidates saved results; reopening a non-empty saved text query re-runs it against the new snapshot and restores the previous selection when its identity still exists.

To collect reproducible local timing numbers across 2,000 small source files, run:

```sh
cargo test search_inventory_timing --lib -- --ignored --nocapture
```

The test compares ten equivalent "candidate discovery + match" traversals against ten warm inventory-only matches on the same fixture. Timings are informational only—disk caches, filesystems, and host CPU concurrency vary across machines. Functional assertions in `src/search.rs` cover deterministic ranking, result caps, ignore-rule consistency, cancellation, and re-indexing.
