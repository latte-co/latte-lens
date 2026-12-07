"""Tests for the zero-dependency GitHub Pages static site builder."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS.parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

import build_pages  # noqa: E402


class MarkdownRendererTests(unittest.TestCase):
    def test_renders_headings_code_tables_lists_and_rewrites_links(self) -> None:
        known = {"usage.md", "README.md", "design/send-to-agent.md"}
        renderer = build_pages.MarkdownRenderer(
            doc_rel="usage.md",
            known_docs=known,
            out_dir="docs/usage",
        )
        source = "\n".join(
            [
                "# Sample Guide",
                "",
                "See [Send to Agent](design/send-to-agent.md#1-background) and [AGENTS](../AGENTS.md).",
                "",
                "## Shortcuts",
                "",
                "| Key | Action |",
                "| --- | --- |",
                "| `Ctrl+E` | Send draft |",
                "",
                "- First item with **bold** and `code`",
                "  - Nested detail",
                "",
                "```bash",
                "latte-lens --attach src/main.rs",
                "```",
            ]
        )
        rendered = renderer.render(source)
        self.assertIn('<h1 id="sample-guide">Sample Guide</h1>', rendered)
        self.assertIn('href="../design/send-to-agent/#1-background"', rendered)
        self.assertIn(
            f'href="{build_pages.REPO_BLOB_BASE}/AGENTS.md"',
            rendered,
        )
        self.assertIn("<table>", rendered)
        self.assertIn("<code>Ctrl+E</code>", rendered)
        self.assertIn("<strong>bold</strong>", rendered)
        self.assertIn("<ul><li>Nested detail</li></ul>", rendered)
        self.assertIn('class="language-bash"', rendered)
        self.assertEqual([h.slug for h in renderer.headings], ["sample-guide", "shortcuts"])

    def test_escapes_html_and_preserves_code_literal(self) -> None:
        renderer = build_pages.MarkdownRenderer(
            doc_rel="usage.md",
            known_docs={"usage.md"},
            out_dir="docs/usage",
        )
        rendered = renderer.render("Use `<script>` and <b>raw</b> safely, and see [`AGENTS.md`](../AGENTS.md).")
        self.assertIn("<code>&lt;script&gt;</code>", rendered)
        self.assertIn("&lt;b&gt;raw&lt;/b&gt;", rendered)
        self.assertIn(f'<a href="{build_pages.REPO_BLOB_BASE}/AGENTS.md"', rendered)
        self.assertIn("<code>AGENTS.md</code></a>", rendered)
        self.assertNotIn("<script>", rendered)


class SiteBuildTests(unittest.TestCase):
    def test_builds_repository_site_with_zero_broken_internal_links(self) -> None:
        with tempfile.TemporaryDirectory(prefix="latte-lens-pages-test-") as tmp:
            out_dir = Path(tmp) / "site"
            pages = build_pages.build_site(REPO_ROOT, out_dir)
            self.assertGreaterEqual(len(pages), 15)

            errors = build_pages.verify_internal_links(out_dir)
            self.assertEqual(errors, [], f"broken internal links: {errors}")

            version = build_pages.read_package_version(REPO_ROOT)
            index_html = (out_dir / "index.html").read_text(encoding="utf-8")
            self.assertIn(f"v{version}", index_html)
            self.assertNotIn("{{VERSION}}", index_html)

            self.assertTrue((out_dir / ".nojekyll").is_file())
            self.assertTrue((out_dir / "styles.css").is_file())
            self.assertTrue((out_dir / "app.js").is_file())
            self.assertTrue((out_dir / "assets" / "logo.svg").is_file())
            for demo in ("demo-review.svg", "demo-files.svg", "demo-markdown.svg", "demo-edit.svg"):
                demo_path = out_dir / "assets" / "demos" / demo
                self.assertTrue(demo_path.is_file())
                svg_body = demo_path.read_text(encoding="utf-8")
                for marker in ("LOADING", "Loading ", "Scanning ", "Working"):
                    self.assertNotIn(
                        marker,
                        svg_body,
                        f"{demo} must not capture transitional state {marker!r}",
                    )
            self.assertTrue((out_dir / "assets" / "latte-lens-architecture.png").is_file())
            self.assertTrue((out_dir / "docs" / "usage" / "index.html").is_file())

            search_index = json.loads((out_dir / "search-index.json").read_text(encoding="utf-8"))
            self.assertEqual(len(search_index), len(pages))
            self.assertTrue(any(item["path"] == "docs/usage/" for item in search_index))


if __name__ == "__main__":
    unittest.main()
