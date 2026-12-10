(() => {
  'use strict';

  const STORAGE_KEY = 'latte-lens-theme-v2';
  const root = document.documentElement;

  function applyTheme(theme) {
    const resolved = theme === 'dark' ? 'dark' : 'light';
    root.setAttribute('data-theme', resolved);
    const toggle = document.getElementById('theme-toggle');
    if (toggle) {
      toggle.setAttribute('aria-label', resolved === 'dark' ? 'Switch to light theme' : 'Switch to dark theme');
      const label = toggle.querySelector('[data-theme-label]');
      if (label) {
        label.textContent = resolved === 'dark' ? 'Light' : 'Dark';
      }
    }
  }

  function initTheme() {
    const saved = localStorage.getItem(STORAGE_KEY);
    applyTheme(saved || 'light');
    const toggle = document.getElementById('theme-toggle');
    if (toggle) {
      toggle.addEventListener('click', () => {
        const next = root.getAttribute('data-theme') === 'dark' ? 'light' : 'dark';
        localStorage.setItem(STORAGE_KEY, next);
        applyTheme(next);
      });
    }
  }

  async function copyText(text, button) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const textarea = document.createElement('textarea');
      textarea.value = text;
      textarea.style.position = 'fixed';
      textarea.style.opacity = '0';
      document.body.appendChild(textarea);
      textarea.select();
      document.execCommand('copy');
      textarea.remove();
    }
    if (!button) return;
    const prev = button.textContent;
    button.textContent = 'Copied';
    button.classList.add('is-copied');
    window.setTimeout(() => {
      button.textContent = prev;
      button.classList.remove('is-copied');
    }, 1600);
  }

  function initInstallTabs() {
    const box = document.querySelector('[data-install-box]');
    if (!box) return;
    const tabs = Array.from(box.querySelectorAll('[data-install-tab]'));
    const codeEl = box.querySelector('[data-install-code]');
    const noteEl = box.querySelector('[data-install-note]');
    const copyBtn = box.querySelector('[data-install-copy]');
    let currentCommand = '';

    function selectTab(tab) {
      tabs.forEach((btn) => {
        const active = btn === tab;
        btn.classList.toggle('is-active', active);
        btn.setAttribute('aria-selected', String(active));
      });
      currentCommand = tab.getAttribute('data-cmd') || '';
      const prompt = tab.getAttribute('data-prompt') || '$';
      if (codeEl) {
        codeEl.innerHTML = '';
        const lines = currentCommand.split('\n');
        lines.forEach((line, idx) => {
          const promptSpan = document.createElement('span');
          promptSpan.className = 'prompt';
          promptSpan.textContent = prompt;
          codeEl.appendChild(promptSpan);
          codeEl.appendChild(document.createTextNode(line + (idx < lines.length - 1 ? '\n' : '')));
        });
      }
      if (noteEl) {
        noteEl.textContent = tab.getAttribute('data-note') || '';
      }
    }

    tabs.forEach((tab) => tab.addEventListener('click', () => selectTab(tab)));
    if (copyBtn) {
      copyBtn.addEventListener('click', () => copyText(currentCommand, copyBtn));
    }
    if (tabs[0]) selectTab(tabs[0]);
  }

  function initControlsTabs() {
    const shell = document.querySelector('[data-controls-shell]');
    if (!shell) return;
    const tabs = Array.from(shell.querySelectorAll('[data-controls-tab]'));
    const panels = Array.from(shell.querySelectorAll('[data-controls-panel]'));

    function selectPanel(id) {
      tabs.forEach((btn) => {
        const active = btn.getAttribute('data-controls-tab') === id;
        btn.classList.toggle('is-active', active);
        btn.setAttribute('aria-selected', String(active));
      });
      panels.forEach((panel) => {
        panel.hidden = panel.getAttribute('data-controls-panel') !== id;
      });
    }

    tabs.forEach((tab) => {
      tab.addEventListener('click', () => selectPanel(tab.getAttribute('data-controls-tab')));
    });
    if (tabs[0]) selectPanel(tabs[0].getAttribute('data-controls-tab'));
  }

  function initCodeCopyButtons() {
    document.querySelectorAll('[data-copy-code]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const block = btn.closest('.code-block-wrap')?.querySelector('pre code');
        if (block) {
          copyText(block.textContent || '', btn);
        }
      });
    });
  }

  function initLightbox() {
    const trigger = document.querySelector('[data-lightbox-trigger]');
    const modal = document.getElementById('arch-lightbox');
    if (!trigger || !modal) return;

    function open() {
      modal.classList.add('is-open');
      modal.setAttribute('aria-hidden', 'false');
    }

    function close() {
      modal.classList.remove('is-open');
      modal.setAttribute('aria-hidden', 'true');
    }

    trigger.addEventListener('click', open);
    modal.addEventListener('click', (event) => {
      if (event.target === modal) close();
    });
    document.addEventListener('keydown', (event) => {
      if (event.key === 'Escape' && modal.classList.contains('is-open')) {
        close();
      }
    });
  }

  function initMobileSidebar() {
    const btn = document.getElementById('sidebar-toggle');
    const sidebar = document.getElementById('docs-sidebar');
    if (!btn || !sidebar) return;

    btn.addEventListener('click', () => {
      const open = sidebar.classList.toggle('is-open');
      btn.setAttribute('aria-expanded', String(open));
    });

    document.addEventListener('click', (event) => {
      if (
        sidebar.classList.contains('is-open') &&
        !sidebar.contains(event.target) &&
        !btn.contains(event.target)
      ) {
        sidebar.classList.remove('is-open');
        btn.setAttribute('aria-expanded', 'false');
      }
    });
  }

  function initTocScrollSpy() {
    const tocLinks = Array.from(document.querySelectorAll('.toc-list a'));
    if (!tocLinks.length) return;
    const headings = tocLinks
      .map((link) => {
        const id = (link.getAttribute('href') || '').slice(1);
        return document.getElementById(id);
      })
      .filter(Boolean);

    if (!headings.length) return;

    function update() {
      let current = headings[0];
      for (const heading of headings) {
        if (heading.getBoundingClientRect().top <= 110) {
          current = heading;
        }
      }
      tocLinks.forEach((link) => {
        link.classList.toggle('is-active', link.getAttribute('href') === `#${current.id}`);
      });
    }

    window.addEventListener('scroll', update, { passive: true });
    update();
  }

  function initDocsSearch() {
    const modal = document.getElementById('search-modal');
    const input = document.getElementById('search-input');
    const resultsEl = document.getElementById('search-results');
    const triggers = document.querySelectorAll('[data-search-open]');
    if (!modal || !input || !resultsEl) return;

    const siteRoot = document.body.getAttribute('data-site-root') || './';
    let indexPromise = null;

    function loadIndex() {
      if (!indexPromise) {
        indexPromise = fetch(`${siteRoot}search-index.json`)
          .then((res) => (res.ok ? res.json() : []))
          .catch(() => []);
      }
      return indexPromise;
    }

    function renderResults(items, query) {
      resultsEl.innerHTML = '';
      if (!items.length) {
        const empty = document.createElement('div');
        empty.className = 'search-empty';
        empty.textContent = query
          ? `No documentation matches "${query}".`
          : 'Type to search guides, architecture specs, keyboard shortcuts, and test gates.';
        resultsEl.appendChild(empty);
        return;
      }

      items.slice(0, 12).forEach((item) => {
        const link = document.createElement('a');
        link.className = 'search-result-item';
        link.href = `${siteRoot}${item.path}`;

        const head = document.createElement('div');
        head.className = 'search-result-head';

        const title = document.createElement('span');
        title.className = 'search-result-title';
        title.textContent = item.title;

        const group = document.createElement('span');
        group.className = 'search-result-group';
        group.textContent = item.section;

        head.appendChild(title);
        head.appendChild(group);

        const snippet = document.createElement('div');
        snippet.className = 'search-result-snippet';
        snippet.textContent = item.snippet;

        link.appendChild(head);
        link.appendChild(snippet);
        resultsEl.appendChild(link);
      });
    }

    async function runSearch(rawQuery) {
      const query = rawQuery.trim().toLowerCase();
      const entries = await loadIndex();
      if (!query) {
        renderResults(entries.slice(0, 8), '');
        return;
      }
      const tokens = query.split(/\s+/).filter(Boolean);
      const scored = entries
        .map((entry) => {
          const titleLower = entry.title.toLowerCase();
          const headingsLower = (entry.headings || []).join(' ').toLowerCase();
          const bodyLower = (entry.body || '').toLowerCase();
          let score = 0;
          for (const token of tokens) {
            const inTitle = titleLower.includes(token);
            const inHeading = headingsLower.includes(token);
            const inBody = bodyLower.includes(token);
            if (!inTitle && !inHeading && !inBody) return null;
            if (inTitle) score += 10;
            if (inHeading) score += 5;
            if (inBody) score += 1;
          }
          return { entry, score };
        })
        .filter(Boolean)
        .sort((a, b) => b.score - a.score)
        .map((row) => row.entry);
      renderResults(scored, rawQuery.trim());
    }

    function open() {
      modal.classList.add('is-open');
      modal.setAttribute('aria-hidden', 'false');
      input.focus();
      input.select();
      runSearch(input.value);
    }

    function close() {
      modal.classList.remove('is-open');
      modal.setAttribute('aria-hidden', 'true');
    }

    triggers.forEach((btn) => btn.addEventListener('click', open));
    modal.addEventListener('click', (event) => {
      if (event.target === modal) close();
    });
    input.addEventListener('input', () => runSearch(input.value));
    document.addEventListener('keydown', (event) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        if (modal.classList.contains('is-open')) {
          close();
        } else {
          open();
        }
      } else if (event.key === 'Escape' && modal.classList.contains('is-open')) {
        close();
      }
    });
  }

  function initDemoCarousel() {
    const rootEl = document.querySelector('[data-demo-carousel]');
    if (!rootEl) return;
    const tabs = Array.from(rootEl.querySelectorAll('[data-demo-tab]'));
    const slides = Array.from(rootEl.querySelectorAll('[data-demo-slide]'));
    const captionEl = rootEl.querySelector('[data-demo-caption]');
    const toggleBtn = rootEl.querySelector('[data-demo-toggle]');
    if (!tabs.length || !slides.length) return;

    let current = 0;
    let paused = false;
    let hovered = false;
    const INTERVAL_MS = 5500;

    function show(index) {
      current = (index + slides.length) % slides.length;
      tabs.forEach((tab, idx) => {
        const active = idx === current;
        tab.classList.toggle('is-active', active);
        tab.setAttribute('aria-selected', String(active));
      });
      slides.forEach((slide, idx) => {
        slide.classList.toggle('is-active', idx === current);
      });
      if (captionEl) {
        captionEl.textContent = tabs[current].getAttribute('data-caption') || '';
      }
    }

    function updateToggleLabel() {
      if (!toggleBtn) return;
      toggleBtn.textContent = paused ? 'Play' : 'Pause';
      toggleBtn.setAttribute('aria-label', paused ? 'Resume slide rotation' : 'Pause slide rotation');
    }

    tabs.forEach((tab, idx) => {
      tab.addEventListener('click', () => {
        paused = true;
        updateToggleLabel();
        show(idx);
      });
    });

    if (toggleBtn) {
      toggleBtn.addEventListener('click', () => {
        paused = !paused;
        updateToggleLabel();
      });
    }

    rootEl.addEventListener('mouseenter', () => {
      hovered = true;
    });
    rootEl.addEventListener('mouseleave', () => {
      hovered = false;
    });

    const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (prefersReducedMotion) {
      paused = true;
      updateToggleLabel();
    }

    window.setInterval(() => {
      if (!paused && !hovered) {
        show(current + 1);
      }
    }, INTERVAL_MS);

    show(0);
  }

  initTheme();
  initInstallTabs();
  initDemoCarousel();
  initControlsTabs();
  initCodeCopyButtons();
  initLightbox();
  initMobileSidebar();
  initTocScrollSpy();
  initDocsSearch();
})();
