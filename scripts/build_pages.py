#!/usr/bin/env python3
"""Zero-dependency static site generator for the Latte Lens GitHub Pages site.

Assembles the handcrafted landing page (`site/`), media assets (`docs/assets/`),
and rendered HTML documentation pages from `docs/**/*.md` into a standalone
directory ready for local preview or GitHub Pages deployment.
"""

from __future__ import annotations

import argparse
import html
import json
import os
import posixpath
import re
import shutil
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

REPO_BLOB_BASE = "https://github.com/latte-co/latte-lens/blob/main"
REPO_URL = "https://github.com/latte-co/latte-lens"

# Ordered navigation groups matching docs/README.md.
NAV_GROUPS: tuple[tuple[str, tuple[tuple[str, str], ...]], ...] = (
    (
        "Guides",
        (
            ("usage.md", "User Guide"),
            ("README.md", "Documentation Index"),
        ),
    ),
    (
        "Design",
        (
            ("design/send-to-agent.md", "Send Selection to Agent"),
            ("design/code-navigation.md", "Code Navigation"),
            ("design/tab-shell.md", "Tab Shell"),
            ("design/edit-mode.md", "Edit Mode"),
            ("design/preview-providers.md", "Preview Providers"),
            ("design/common-file-previews.md", "Common File Previews"),
            ("design/external-file-open.md", "External File Open"),
            ("design/ipc-and-single-file.md", "IPC & Single-File Mode"),
            ("design/headless-api.md", "Headless Workspace API"),
            ("design/configuration-and-themes.md", "Configuration & Themes"),
            ("design/keyboard-shortcuts.md", "Keyboard Shortcuts"),
        ),
    ),
    (
        "Testing",
        (
            ("testing/test-gates.md", "Project Test Gates"),
            ("testing/headless-terminal-harness.md", "Headless Terminal Harness"),
        ),
    ),
    (
        "Engineering",
        (
            ("engineering/search-performance.md", "Search Performance"),
        ),
    ),
)


@dataclass(frozen=True)
class Heading:
    level: int
    slug: str
    text: str


@dataclass(frozen=True)
class DocPage:
    source_rel: str
    out_rel_dir: str
    section: str
    nav_title: str
    title: str
    body_html: str
    headings: tuple[Heading, ...]
    plain_text: str


def read_package_version(repo_root: Path) -> str:
    cargo_toml = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', cargo_toml)
    if not match:
        raise ValueError("Unable to find package version in Cargo.toml")
    return match.group(1)


def doc_output_rel_dir(doc_rel: str) -> str:
    """Map a path relative to `docs/` to its output directory relative to site root."""
    if doc_rel == "README.md":
        return "docs"
    stem = doc_rel[:-3] if doc_rel.endswith(".md") else doc_rel
    return f"docs/{stem}"


def relative_url(from_dir: str, to_dir: str, fragment: str = "") -> str:
    """Compute a clean relative URL between two directories under site root."""
    from_norm = from_dir.strip("/") or "."
    to_norm = to_dir.strip("/") or "."
    rel = posixpath.relpath(to_norm, start=from_norm)
    if rel == ".":
        url = "./"
    else:
        url = f"{rel}/"
    return f"{url}{fragment}" if fragment else url


def relative_file_url(from_dir: str, target_file: str) -> str:
    from_norm = from_dir.strip("/") or "."
    rel = posixpath.relpath(target_file.strip("/"), start=from_norm)
    if not rel.startswith("."):
        return f"./{rel}"
    return rel


def slugify(text: str, used: dict[str, int]) -> str:
    cleaned = re.sub(r"`([^`]*)`", r"\1", text)
    cleaned = re.sub(r"<[^>]+>", "", cleaned)
    base = re.sub(r"[^a-z0-9]+", "-", cleaned.lower()).strip("-") or "section"
    count = used.get(base, 0)
    used[base] = count + 1
    return base if count == 0 else f"{base}-{count}"


def strip_markdown_inline(text: str) -> str:
    text = re.sub(r"!\[([^\]]*)\]\([^)]+\)", r"\1", text)
    text = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", text)
    text = re.sub(r"`([^`]+)`", r"\1", text)
    text = re.sub(r"[*_~]+", "", text)
    return re.sub(r"\s+", " ", text).strip()


class MarkdownRenderer:
    """Focused CommonMark/GFM subset renderer using only Python's standard library."""

    def __init__(self, doc_rel: str, known_docs: set[str], out_dir: str) -> None:
        self.doc_rel = doc_rel
        self.doc_dir = posixpath.dirname(doc_rel)
        self.known_docs = known_docs
        self.out_dir = out_dir
        self.headings: list[Heading] = []
        self._used_slugs: dict[str, int] = {}

    def rewrite_href(self, raw_href: str) -> str:
        href = raw_href.strip()
        if not href or href.startswith(("#", "http://", "https://", "mailto:")):
            return href

        path_part, sep, frag = href.partition("#")
        fragment = f"#{frag}" if sep else ""
        if not path_part:
            return fragment

        resolved_in_docs = posixpath.normpath(posixpath.join(self.doc_dir, path_part))
        if resolved_in_docs in self.known_docs:
            return relative_url(self.out_dir, doc_output_rel_dir(resolved_in_docs), fragment)

        if resolved_in_docs.startswith("assets/"):
            return relative_file_url(self.out_dir, resolved_in_docs)

        # Links escaping `docs/` (e.g. `../AGENTS.md`, `../README.md`, `../LICENSE`) resolve
        # cleanly to the canonical GitHub blob view on `main`.
        repo_rel = posixpath.normpath(posixpath.join("docs", resolved_in_docs))
        if not repo_rel.startswith(".."):
            return f"{REPO_BLOB_BASE}/{repo_rel}{fragment}"
        return href

    def render_inline(self, text: str) -> str:
        placeholders: list[str] = []
        working = self._render_inline_pass(text, placeholders)
        # Restore stashed fragments from the outer pass (handles nested links with code spans).
        for _ in range(4):
            if "\x00PH" not in working:
                break
            working = re.sub(
                r"\x00PH(\d+)\x00",
                lambda m: placeholders[int(m.group(1))],
                working,
            )
        return working

    def _render_inline_pass(self, text: str, placeholders: list[str]) -> str:
        def stash(fragment_html: str) -> str:
            token = f"\x00PH{len(placeholders)}\x00"
            placeholders.append(fragment_html)
            return token

        # Protect inline code spans first so inner syntax is never re-parsed.
        def replace_code(match: re.Match[str]) -> str:
            content = html.escape(match.group(1))
            return stash(f"<code>{content}</code>")

        working = re.sub(r"`([^`]+)`", replace_code, text)

        # Images: ![alt](src)
        def replace_image(match: re.Match[str]) -> str:
            alt = html.escape(match.group(1), quote=True)
            src = html.escape(self.rewrite_href(match.group(2)), quote=True)
            return stash(f'<img src="{src}" alt="{alt}" loading="lazy" />')

        working = re.sub(r"!\[([^\]]*)\]\(([^)]+)\)", replace_image, working)

        # Links: [label](href)
        def replace_link(match: re.Match[str]) -> str:
            label = self._render_inline_pass(match.group(1), placeholders)
            href = self.rewrite_href(match.group(2))
            external = href.startswith(("http://", "https://"))
            attrs = ' target="_blank" rel="noreferrer"' if external else ""
            return stash(f'<a href="{html.escape(href, quote=True)}"{attrs}>{label}</a>')

        working = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", replace_link, working)

        # Escape remaining HTML characters before emphasis formatting.
        working = html.escape(working)

        # Bold, strikethrough, italic
        working = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", working)
        working = re.sub(r"~~([^~]+)~~", r"<del>\1</del>", working)
        working = re.sub(r"(?<!\*)\*([^*]+)\*(?!\*)", r"<em>\1</em>", working)
        return working

    @staticmethod
    def _is_table_separator(line: str) -> bool:
        stripped = line.strip().strip("|")
        if not stripped:
            return False
        cells = [cell.strip() for cell in stripped.split("|")]
        return all(bool(re.fullmatch(r":?-{3,}:?", cell)) for cell in cells)

    @staticmethod
    def _split_table_row(line: str) -> list[str]:
        raw = line.strip()
        if raw.startswith("|"):
            raw = raw[1:]
        if raw.endswith("|"):
            raw = raw[:-1]
        # Respect escaped pipes `\|` inside cells.
        parts = re.split(r"(?<!\\)\|", raw)
        return [part.replace(r"\|", "|").strip() for part in parts]

    @staticmethod
    def _is_block_starter(line: str) -> bool:
        stripped = line.strip()
        if not stripped:
            return True
        if re.match(r"^(```|~~~)", stripped):
            return True
        if re.match(r"^#{1,6}\s+", stripped):
            return True
        if re.match(r"^([-*_])\1{2,}$", stripped):
            return True
        if stripped.startswith(">"):
            return True
        if re.match(r"^(\s*)([-*+]|\d+\.)\s+", line):
            return True
        return False

    def render(self, markdown_text: str) -> str:
        lines = markdown_text.replace("\r\n", "\n").split("\n")
        return "\n".join(self._render_blocks(lines))

    def _render_blocks(self, lines: list[str]) -> list[str]:
        out: list[str] = []
        idx = 0
        total = len(lines)

        while idx < total:
            line = lines[idx]
            stripped = line.strip()

            if not stripped:
                idx += 1
                continue

            # Fenced code block (``` or ~~~)
            fence_match = re.match(r"^(`{3,}|~{3,})(.*)$", stripped)
            if fence_match:
                fence_char = fence_match.group(1)[0]
                fence_len = len(fence_match.group(1))
                lang = fence_match.group(2).strip().split()[0] if fence_match.group(2).strip() else ""
                idx += 1
                code_lines: list[str] = []
                close_pattern = re.compile(rf"^{re.escape(fence_char)}{{{fence_len},}}\s*$")
                while idx < total and not close_pattern.match(lines[idx].strip()):
                    code_lines.append(lines[idx])
                    idx += 1
                if idx < total:
                    idx += 1
                escaped_code = html.escape("\n".join(code_lines))
                label = html.escape(lang or "text")
                out.append(
                    '<div class="code-block-wrap">'
                    f'<div class="code-block-header"><span>{label}</span>'
                    '<button type="button" class="copy-btn" data-copy-code>Copy</button></div>'
                    f'<pre><code class="language-{label}">{escaped_code}</code></pre>'
                    "</div>"
                )
                continue

            # ATX heading
            heading_match = re.match(r"^(#{1,6})\s+(.*?)\s*#*$", stripped)
            if heading_match:
                level = len(heading_match.group(1))
                raw_title = heading_match.group(2).strip()
                plain_title = strip_markdown_inline(raw_title)
                slug = slugify(plain_title, self._used_slugs)
                self.headings.append(Heading(level=level, slug=slug, text=plain_title))
                rendered = self.render_inline(raw_title)
                if level == 1:
                    out.append(f'<h1 id="{slug}">{rendered}</h1>')
                else:
                    out.append(
                        f'<h{level} id="{slug}">{rendered}'
                        f'<a class="heading-anchor" href="#{slug}" aria-label="Link to {html.escape(plain_title, quote=True)}">#</a>'
                        f"</h{level}>"
                    )
                idx += 1
                continue

            # Horizontal rule
            if re.match(r"^([-*_])(\s*\1){2,}$", stripped):
                out.append("<hr />")
                idx += 1
                continue

            # Blockquote
            if stripped.startswith(">"):
                quote_lines: list[str] = []
                while idx < total and lines[idx].strip().startswith(">"):
                    q = lines[idx].strip()[1:]
                    quote_lines.append(q[1:] if q.startswith(" ") else q)
                    idx += 1
                inner = "\n".join(self._render_blocks(quote_lines))
                out.append(f"<blockquote>{inner}</blockquote>")
                continue

            # GFM Table
            if "|" in line and idx + 1 < total and self._is_table_separator(lines[idx + 1]):
                headers = self._split_table_row(line)
                idx += 2
                rows: list[list[str]] = []
                while idx < total and lines[idx].strip() and "|" in lines[idx]:
                    rows.append(self._split_table_row(lines[idx]))
                    idx += 1
                thead = "".join(f"<th>{self.render_inline(cell)}</th>" for cell in headers)
                tbody_rows: list[str] = []
                for row in rows:
                    padded = row + [""] * max(0, len(headers) - len(row))
                    cells = "".join(f"<td>{self.render_inline(cell)}</td>" for cell in padded[: len(headers)])
                    tbody_rows.append(f"<tr>{cells}</tr>")
                out.append(
                    '<div class="table-scroll"><table>'
                    f"<thead><tr>{thead}</tr></thead>"
                    f'<tbody>{"".join(tbody_rows)}</tbody>'
                    "</table></div>"
                )
                continue

            # Lists (unordered or ordered, supporting one level of nested sub-items)
            list_match = re.match(r"^(\s*)([-*+]|\d+\.)\s+(.*)$", line)
            if list_match:
                list_html, idx = self._consume_list(lines, idx)
                out.append(list_html)
                continue

            # Paragraph
            para_lines: list[str] = [stripped]
            idx += 1
            while idx < total:
                nxt = lines[idx]
                if not nxt.strip():
                    break
                if "|" in nxt and idx + 1 < total and self._is_table_separator(lines[idx + 1]):
                    break
                if self._is_block_starter(nxt):
                    break
                para_lines.append(nxt.strip())
                idx += 1
            out.append(f'<p>{self.render_inline(" ".join(para_lines))}</p>')

        return out

    def _consume_list(self, lines: list[str], start: int) -> tuple[str, int]:
        first_match = re.match(r"^(\s*)([-*+]|\d+\.)\s+(.*)$", lines[start])
        assert first_match is not None
        base_indent = len(first_match.group(1))
        ordered = first_match.group(2).endswith(".")
        tag = "ol" if ordered else "ul"

        items: list[str] = []
        idx = start
        total = len(lines)

        while idx < total:
            line = lines[idx]
            if not line.strip():
                # Peek ahead: continue list only if next non-empty line is another item at same indent.
                look = idx + 1
                while look < total and not lines[look].strip():
                    look += 1
                if look < total:
                    peek = re.match(r"^(\s*)([-*+]|\d+\.)\s+", lines[look])
                    if peek and len(peek.group(1)) == base_indent and peek.group(2).endswith(".") == ordered:
                        idx = look
                        continue
                break

            match = re.match(r"^(\s*)([-*+]|\d+\.)\s+(.*)$", line)
            if not match:
                break
            indent = len(match.group(1))
            is_ordered = match.group(2).endswith(".")
            if indent < base_indent or (indent == base_indent and is_ordered != ordered):
                break
            if indent > base_indent:
                nested_html, idx = self._consume_list(lines, idx)
                if items:
                    items[-1] = items[-1][:-5] + nested_html + "</li>"
                continue

            item_parts = [match.group(3).strip()]
            idx += 1
            nested_blocks: list[str] = []
            while idx < total:
                nxt = lines[idx]
                if not nxt.strip():
                    break
                nxt_list = re.match(r"^(\s*)([-*+]|\d+\.)\s+", nxt)
                if nxt_list:
                    nxt_indent = len(nxt_list.group(1))
                    if nxt_indent > base_indent:
                        sub_html, idx = self._consume_list(lines, idx)
                        nested_blocks.append(sub_html)
                        continue
                    break
                if nxt.startswith(" " * (base_indent + 2)) and not re.match(r"^\s*(```|~~~)", nxt):
                    item_parts.append(nxt.strip())
                    idx += 1
                    continue
                break

            rendered = self.render_inline(" ".join(item_parts))
            items.append(f'<li>{rendered}{"".join(nested_blocks)}</li>')

        return f'<{tag}>{"".join(items)}</{tag}>', idx


def discover_docs(docs_root: Path) -> list[tuple[str, str, str]]:
    """Return ordered `(doc_rel, section, nav_title)` records covering every `docs/**/*.md`."""
    discovered: list[tuple[str, str, str]] = []
    seen: set[str] = set()

    for section, entries in NAV_GROUPS:
        for rel, label in entries:
            if (docs_root / rel).is_file():
                discovered.append((rel, section, label))
                seen.add(rel)

    # Include any newly added docs automatically so nothing is silently omitted.
    for md_path in sorted(docs_root.rglob("*.md")):
        rel = md_path.relative_to(docs_root).as_posix()
        if rel not in seen:
            section = rel.split("/", 1)[0].capitalize() if "/" in rel else "Guides"
            label = md_path.stem.replace("-", " ").title()
            discovered.append((rel, section, label))
            seen.add(rel)

    return discovered


def render_doc_shell(
    page: DocPage,
    all_pages: list[DocPage],
    version: str,
    prev_page: DocPage | None,
    next_page: DocPage | None,
) -> str:
    site_root = relative_url(page.out_rel_dir, ".")

    # Build grouped sidebar
    groups_map: dict[str, list[DocPage]] = {}
    for entry in all_pages:
        groups_map.setdefault(entry.section, []).append(entry)

    sidebar_sections: list[str] = []
    for section_name, pages_in_group in groups_map.items():
        links: list[str] = []
        for entry in pages_in_group:
            href = relative_url(page.out_rel_dir, entry.out_rel_dir)
            active = " is-active" if entry.source_rel == page.source_rel else ""
            links.append(
                f'<li><a class="sidebar-link{active}" href="{html.escape(href, quote=True)}">'
                f"{html.escape(entry.nav_title)}</a></li>"
            )
        sidebar_sections.append(
            '<div class="sidebar-group">'
            f'<h4 class="sidebar-group-title">{html.escape(section_name)}</h4>'
            f'<ul class="sidebar-list">{"".join(links)}</ul>'
            "</div>"
        )

    toc_items = [
        f'<li><a class="depth-{h.level}" href="#{h.slug}">{html.escape(h.text)}</a></li>'
        for h in page.headings
        if h.level in (2, 3)
    ]
    toc_html = (
        '<aside class="docs-toc" aria-label="On this page">'
        '<h4 class="toc-title">On this page</h4>'
        f'<ul class="toc-list">{"".join(toc_items)}</ul>'
        "</aside>"
        if toc_items
        else ""
    )

    pager_parts: list[str] = []
    if prev_page:
        prev_href = relative_url(page.out_rel_dir, prev_page.out_rel_dir)
        pager_parts.append(
            f'<a class="pager-link" href="{html.escape(prev_href, quote=True)}">'
            '<span class="pager-dir">← Previous</span>'
            f'<span class="pager-title">{html.escape(prev_page.nav_title)}</span>'
            "</a>"
        )
    if next_page:
        next_href = relative_url(page.out_rel_dir, next_page.out_rel_dir)
        pager_parts.append(
            f'<a class="pager-link is-next" href="{html.escape(next_href, quote=True)}">'
            '<span class="pager-dir">Next →</span>'
            f'<span class="pager-title">{html.escape(next_page.nav_title)}</span>'
            "</a>"
        )
    pager_html = f'<nav class="doc-pager" aria-label="Pagination">{"".join(pager_parts)}</nav>' if pager_parts else ""

    source_github_url = f"{REPO_BLOB_BASE}/docs/{page.source_rel}"
    docs_index_href = relative_url(page.out_rel_dir, "docs")
    usage_href = relative_url(page.out_rel_dir, "docs/usage")

    return f"""<!doctype html>
<html lang="en" data-theme="light">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>{html.escape(page.title)} — Latte Lens Docs</title>
    <meta name="description" content="{html.escape(page.plain_text[:160], quote=True)}" />
    <link rel="icon" type="image/svg+xml" href="{site_root}assets/logo.svg" />
    <link rel="stylesheet" href="{site_root}styles.css" />
    <script>
      (() => {{
        const saved = localStorage.getItem('latte-lens-theme-v2');
        if (saved === 'light' || saved === 'dark') {{
          document.documentElement.setAttribute('data-theme', saved);
        }}
      }})();
    </script>
  </head>
  <body data-site-root="{site_root}">
    <header class="site-header">
      <div class="site-header-inner">
        <div style="display:flex;align-items:center;gap:10px;">
          <button
            type="button"
            id="sidebar-toggle"
            class="icon-btn mobile-menu-btn"
            aria-expanded="false"
            aria-controls="docs-sidebar"
          >Menu</button>
          <a class="brand-link" href="{site_root}">
            <img class="brand-mark" src="{site_root}assets/logo.svg" alt="Latte Lens logo" width="22" height="22" />
            <span>latte-lens</span>
            <span class="version-tag">v{html.escape(version)}</span>
          </a>
        </div>

        <nav class="site-nav" aria-label="Primary navigation">
          <a class="nav-link" href="{site_root}">Home</a>
          <a class="nav-link is-active" href="{usage_href}">Docs</a>
          <a class="nav-link" href="{REPO_URL}/releases/tag/v{html.escape(version)}" target="_blank" rel="noreferrer">Releases</a>
          <a class="nav-link" href="{REPO_URL}" target="_blank" rel="noreferrer">GitHub</a>
        </nav>

        <div class="header-actions">
          <button type="button" class="icon-btn" data-search-open aria-label="Search documentation">
            <span>Search</span>
            <kbd>⌘K</kbd>
          </button>
          <button type="button" id="theme-toggle" class="icon-btn" aria-label="Switch theme">
            <span data-theme-label>Dark</span>
          </button>
        </div>
      </div>
    </header>

    <div class="docs-layout">
      <aside id="docs-sidebar" class="docs-sidebar" aria-label="Documentation navigation">
        {"".join(sidebar_sections)}
      </aside>

      <main class="docs-main">
        <div class="docs-breadcrumb">
          <a href="{site_root}">Latte Lens</a>
          <span>/</span>
          <a href="{docs_index_href}">Docs</a>
          <span>/</span>
          <span>{html.escape(page.section)}</span>
        </div>

        <article class="doc-prose">
          {page.body_html}
        </article>

        {pager_html}
      </main>

      {toc_html}
    </div>

    <footer class="site-footer">
      <div class="footer-inner">
        <span>Latte Lens v{html.escape(version)} · Apache License 2.0</span>
        <div class="footer-links">
          <a href="{source_github_url}" target="_blank" rel="noreferrer">View Markdown on GitHub</a>
          <a href="{docs_index_href}">Docs Index</a>
          <a href="{REPO_URL}" target="_blank" rel="noreferrer">Repository</a>
        </div>
      </div>
    </footer>

    <div id="search-modal" class="modal-backdrop" aria-hidden="true" role="dialog" aria-label="Search documentation">
      <div class="search-dialog">
        <div class="search-input-row">
          <input
            id="search-input"
            class="search-input"
            type="search"
            placeholder="Search Latte Lens docs…"
            autocomplete="off"
          />
          <kbd style="font-size: 11px; color: var(--fg-muted); border: 1px solid var(--border); padding: 2px 6px; border-radius: 4px;">Esc</kbd>
        </div>
        <div id="search-results" class="search-results"></div>
      </div>
    </div>

    <script src="{site_root}app.js"></script>
  </body>
</html>
"""


def verify_internal_links(out_dir: Path) -> list[str]:
    """Validate every relative href/src across all generated HTML pages."""
    errors: list[str] = []
    attr_re = re.compile(r'(?:href|src)="([^"]+)"')
    for html_file in sorted(out_dir.rglob("*.html")):
        content = html_file.read_text(encoding="utf-8")
        for target in attr_re.findall(content):
            if target.startswith(("http://", "https://", "mailto:", "#")):
                continue
            path_part = target.split("#", 1)[0]
            if not path_part:
                continue
            resolved = (html_file.parent / path_part).resolve()
            if resolved.is_dir():
                resolved = resolved / "index.html"
            if not resolved.is_file():
                rel_page = html_file.relative_to(out_dir).as_posix()
                errors.append(f"{rel_page}: broken relative target {target!r}")
    return errors


def build_site(repo_root: Path, out_dir: Path) -> list[DocPage]:
    version = read_package_version(repo_root)
    site_src = repo_root / "site"
    docs_root = repo_root / "docs"

    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    # Copy static site assets & hydrate index.html
    for filename in ("styles.css", "app.js"):
        shutil.copy2(site_src / filename, out_dir / filename)

    assets_out = out_dir / "assets"
    assets_out.mkdir(parents=True, exist_ok=True)
    for asset_dir in (site_src / "assets", docs_root / "assets"):
        if asset_dir.is_dir():
            for item in sorted(asset_dir.rglob("*")):
                if item.is_file():
                    dest = assets_out / item.relative_to(asset_dir)
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(item, dest)

    landing_html = (site_src / "index.html").read_text(encoding="utf-8")
    landing_html = landing_html.replace("{{VERSION}}", version)
    (out_dir / "index.html").write_text(landing_html, encoding="utf-8")
    (out_dir / ".nojekyll").write_text("", encoding="utf-8")

    # Parse & render all docs
    doc_entries = discover_docs(docs_root)
    known_docs = {rel for rel, _, _ in doc_entries}
    pages: list[DocPage] = []

    for doc_rel, section, nav_title in doc_entries:
        raw_md = (docs_root / doc_rel).read_text(encoding="utf-8")
        out_rel_dir = doc_output_rel_dir(doc_rel)
        renderer = MarkdownRenderer(doc_rel=doc_rel, known_docs=known_docs, out_dir=out_rel_dir)
        body_html = renderer.render(raw_md)
        title = next((h.text for h in renderer.headings if h.level == 1), nav_title)
        plain = re.sub(r"<[^>]+>", " ", body_html)
        plain = html.unescape(re.sub(r"\s+", " ", plain)).strip()
        pages.append(
            DocPage(
                source_rel=doc_rel,
                out_rel_dir=out_rel_dir,
                section=section,
                nav_title=nav_title,
                title=title,
                body_html=body_html,
                headings=tuple(renderer.headings),
                plain_text=plain,
            )
        )

    for idx, page in enumerate(pages):
        prev_page = pages[idx - 1] if idx > 0 else None
        next_page = pages[idx + 1] if idx + 1 < len(pages) else None
        target_dir = out_dir / page.out_rel_dir
        target_dir.mkdir(parents=True, exist_ok=True)
        rendered = render_doc_shell(page, pages, version, prev_page, next_page)
        (target_dir / "index.html").write_text(rendered, encoding="utf-8")

    search_entries = [
        {
            "title": page.title,
            "section": page.section,
            "path": f"{page.out_rel_dir}/",
            "headings": [h.text for h in page.headings if h.level in (2, 3)],
            "snippet": page.plain_text[:220],
            "body": page.plain_text[:4000],
        }
        for page in pages
    ]
    (out_dir / "search-index.json").write_text(
        json.dumps(search_entries, ensure_ascii=False, separators=(",", ":")),
        encoding="utf-8",
    )
    return pages


def parse_args(argv: Iterable[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Build the Latte Lens GitHub Pages static site.")
    parser.add_argument(
        "--out",
        default="target/pages",
        help="Output directory for the generated site (default: target/pages)",
    )
    parser.add_argument(
        "--check-links",
        action="store_true",
        help="Fail with nonzero exit code if any relative href/src in generated HTML is broken.",
    )
    return parser.parse_args(list(argv) if argv is not None else None)


def main(argv: Iterable[str] | None = None) -> int:
    args = parse_args(argv)
    repo_root = Path(__file__).resolve().parent.parent
    out_dir = Path(args.out)
    if not out_dir.is_absolute():
        out_dir = repo_root / out_dir

    pages = build_site(repo_root, out_dir)
    if args.check_links:
        errors = verify_internal_links(out_dir)
        if errors:
            for error in errors:
                print(f"ERROR: {error}", file=sys.stderr)
            return 1
    print(f"Built Latte Lens Pages site ({len(pages)} docs + landing page) -> {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
