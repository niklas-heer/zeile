/* Zeile Gallery filters and interactive demos */

(() => {
  const byId = id => document.getElementById(id);
  const reducedMotion = () => typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;

  function flashNodes(nodes) {
    if (reducedMotion()) return;
    for (const node of nodes) {
      if (!node || typeof node.animate !== 'function') continue;
      node.animate([{ backgroundColor: '#ffba6244' }, { backgroundColor: 'transparent' }], 420);
    }
  }

  /* 1. Try-Before-Install Sandbox Tabs */
  let activateSandboxTab = () => {};

  function initSandboxTabs() {
    const tabs = [...document.querySelectorAll('[data-sandbox-tab]')];
    const panels = [...document.querySelectorAll('[data-sandbox-panel]')];
    if (!tabs.length) return;

    function select(name, focusTab) {
      for (const tab of tabs) {
        const active = tab.dataset.sandboxTab === name;
        tab.setAttribute('aria-selected', String(active));
        tab.tabIndex = active ? 0 : -1;
        if (active && focusTab) tab.focus();
      }
      for (const panel of panels) {
        panel.hidden = panel.dataset.sandboxPanel !== name;
      }
    }

    tabs.forEach((tab, index) => {
      tab.addEventListener('click', () => select(tab.dataset.sandboxTab, false));
      tab.addEventListener('keydown', event => {
        if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft') return;
        event.preventDefault();
        const delta = event.key === 'ArrowRight' ? 1 : -1;
        const next = tabs[(index + delta + tabs.length) % tabs.length];
        select(next.dataset.sandboxTab, true);
      });
    });

    activateSandboxTab = name => select(name, false);
    select(tabs[0].dataset.sandboxTab, false);
  }

  /* 2. Demo 1: Task Board (Markdown projection) */
  function initTaskBoardDemo() {
    const todoCol = byId('tb-col-todo');
    const doingCol = byId('tb-col-doing');
    const doneCol = byId('tb-col-done');
    const sourceEl = byId('tb-source');
    const undoBtn = byId('tb-undo');
    const hideDone = byId('tb-hide-done');
    const addForm = byId('tb-add-form');
    const addInput = byId('tb-add-input');
    const statusEl = byId('tb-status');
    if (!todoCol || !sourceEl) return;

    const tasks = [
      { id: 1, section: 'Docs', text: 'Write the guide', tag: '#docs', state: 'done' },
      { id: 2, section: 'Docs', text: 'Record the demo', tag: '#video', state: 'todo' },
      { id: 3, section: 'Core', text: 'Port the parser', tag: '#core', state: 'doing' },
      { id: 4, section: 'Core', text: 'Check bundle checksums', tag: '#core', state: 'todo' },
    ];
    let nextId = 5;
    const history = [];

    const markerOf = state => (state === 'done' ? '[x]' : state === 'doing' ? '[/]' : '[ ]');
    const nextState = state => (state === 'todo' ? 'doing' : state === 'doing' ? 'done' : 'todo');
    const stateLabel = state => (state === 'done' ? 'Done' : state === 'doing' ? 'In progress' : 'To do');

    function cloneTasks() {
      return tasks.map(t => ({ ...t }));
    }

    function render(changedId, msg) {
      todoCol.textContent = '';
      doingCol.textContent = '';
      doneCol.textContent = '';

      const counts = { todo: 0, doing: 0, done: 0 };
      const shouldHideDone = hideDone && hideDone.checked;

      for (const task of tasks) {
        counts[task.state] += 1;
        if (shouldHideDone && task.state === 'done') continue;
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'tb-card';
        btn.dataset.state = task.state;
        btn.dataset.taskId = String(task.id);

        const title = document.createElement('strong');
        title.textContent = task.text;
        const meta = document.createElement('span');
        meta.textContent = task.section + (task.tag ? ' · ' + task.tag : '') + ' · click to move';
        btn.append(title, meta);

        btn.addEventListener('click', () => {
          history.push(cloneTasks());
          const prev = task.state;
          task.state = nextState(prev);
          render(
            task.id,
            'Updated "' + task.text + '" from ' + markerOf(prev) + ' to ' + markerOf(task.state) + ' in tasks.md.'
          );
        });

        if (task.state === 'todo') todoCol.append(btn);
        else if (task.state === 'doing') doingCol.append(btn);
        else doneCol.append(btn);
      }

      byId('tb-count-todo').textContent = String(counts.todo);
      byId('tb-count-doing').textContent = String(counts.doing);
      byId('tb-count-done').textContent = String(counts.done);
      byId('tb-summary').textContent = counts.done + '/' + tasks.length + ' tasks done';

      sourceEl.textContent = '';
      let lineNum = 1;
      let lastSection = '';
      const flashTargets = [];

      for (const task of tasks) {
        if (task.section !== lastSection) {
          if (lastSection !== '') {
            const blank = document.createElement('code');
            blank.className = 'tb-src-line';
            const gutter = document.createElement('i');
            gutter.textContent = String(lineNum++);
            blank.append(gutter);
            sourceEl.append(blank);
          }
          const headingLine = document.createElement('code');
          headingLine.className = 'tb-src-line';
          const gutter = document.createElement('i');
          gutter.textContent = String(lineNum++);
          const h = document.createElement('span');
          h.className = 'tb-heading';
          h.textContent = '## ' + task.section;
          headingLine.append(gutter, h);
          sourceEl.append(headingLine);
          lastSection = task.section;
        }
        const row = document.createElement('code');
        row.className = 'tb-src-line';
        const gutter = document.createElement('i');
        gutter.textContent = String(lineNum++);
        const dash = document.createTextNode('- ');
        const mark = document.createElement('b');
        mark.textContent = markerOf(task.state);
        const body = document.createTextNode(' ' + task.text + (task.tag ? ' ' : ''));
        row.append(gutter, dash, mark, body);
        if (task.tag) {
          const tagSpan = document.createElement('span');
          tagSpan.className = 'tb-tag';
          tagSpan.textContent = task.tag;
          row.append(tagSpan);
        }
        if (task.id === changedId) flashTargets.push(row);
        sourceEl.append(row);
      }

      if (undoBtn) undoBtn.disabled = history.length === 0;
      if (statusEl && msg) statusEl.textContent = msg;
      if (flashTargets.length) flashNodes(flashTargets);
    }

    if (undoBtn) {
      undoBtn.addEventListener('click', () => {
        const prev = history.pop();
        if (!prev) return;
        tasks.length = 0;
        tasks.push(...prev);
        render(-1, 'Undid last edit. Board and tasks.md share one undo history.');
      });
    }

    if (hideDone) {
      hideDone.addEventListener('change', () => {
        render(-1, hideDone.checked ? 'Hiding done cards in the board view. tasks.md is unchanged.' : 'Showing all columns.');
      });
    }

    if (addForm && addInput) {
      addForm.addEventListener('submit', event => {
        event.preventDefault();
        const raw = addInput.value.trim();
        if (!raw) return;
        history.push(cloneTasks());
        const item = { id: nextId++, section: 'Core', text: raw.slice(0, 48), tag: '#new', state: 'todo' };
        tasks.push(item);
        addInput.value = '';
        render(item.id, 'Appended "- [ ] ' + item.text + ' #new" to tasks.md (' + stateLabel('todo') + ').');
      });
    }

    render(-1, 'Click any card to move it across columns and watch tasks.md update.');
  }

  /* 3. Demo 2: Theme Palette Lab */
  let pickThemePreview = () => {};

  function initThemeLab() {
    const stage = byId('theme-stage');
    const pills = [...document.querySelectorAll('[data-theme-choice]')];
    if (!stage || !pills.length) return;

    const THEMES = {
      'zeile-dark': {
        label: 'Zeile Dark',
        origin: 'Built into Zeile 0.10.0',
        tests: 'Built-in palette',
        install: 'theme: "zeile-dark",',
        swatches: ['#0f1117', '#141720', '#283552', '#e4e8f1', '#7aa2f7', '#9ece6a', '#e0af68', '#bb9af7'],
      },
      'zeile-light': {
        label: 'Zeile Light',
        origin: 'Built into Zeile 0.10.0',
        tests: 'Built-in palette',
        install: 'theme: "zeile-light",',
        swatches: ['#fbfbfd', '#f2f4f8', '#d3e1fa', '#1f2330', '#2e5bd8', '#2d7a3e', '#9a6700', '#6f42c1'],
      },
      'amber-slate': {
        label: 'Amber Slate',
        origin: 'Repo preset: presets/theme_amber_slate.mr (copy to ~/.config/zeile/themes/amber-slate.mr)',
        tests: '9 Morrow tests passing (3 property tests)',
        install: 'theme: "amber-slate",',
        swatches: ['#14181d', '#181c21', '#4a3a1e', '#dde3ea', '#f5a623', '#8fbf7f', '#e8c46a', '#b79ae0'],
      },
      'amber-studio': {
        label: 'Amber Studio',
        origin: 'Repo preset: presets/theme_example.mr (copy to ~/.config/zeile/themes/amber-studio.mr)',
        tests: '4 Morrow tests passing',
        install: 'theme: "amber-studio",',
        swatches: ['#16130f', '#1a1611', '#4a3520', '#f2e6d4', '#ffb454', '#b8cc52', '#ffd580', '#d4a6f5'],
      },
      'catppuccin-mocha': {
        label: 'Catppuccin Mocha',
        origin: 'Built into Zeile 0.10.0 (4 Catppuccin variants)',
        tests: 'Built-in palette',
        install: 'theme: "catppuccin-mocha",',
        swatches: ['#1e1e2e', '#181825', '#45475a', '#cdd6f4', '#89b4fa', '#a6e3a1', '#f9e2af', '#cba6f7'],
      },
      'tokyo-night': {
        label: 'Tokyo Night',
        origin: 'Built into Zeile 0.10.0 (3 Tokyo Night variants)',
        tests: 'Built-in palette',
        install: 'theme: "tokyo-night",',
        swatches: ['#1a1b26', '#16161e', '#33467c', '#c0caf5', '#7aa2f7', '#9ece6a', '#e0af68', '#bb9af7'],
      },
      'kanagawa-wave': {
        label: 'Kanagawa Wave',
        origin: 'Built into Zeile 0.10.0 (3 Kanagawa variants)',
        tests: 'Built-in palette',
        install: 'theme: "kanagawa-wave",',
        swatches: ['#1f1f28', '#16161d', '#2d4f67', '#dcd7ba', '#7e9cd8', '#98bb6c', '#e6c384', '#957fb8'],
      },
      'gruvbox-dark': {
        label: 'Gruvbox Dark',
        origin: 'Built into Zeile 0.10.0 (3 Gruvbox variants)',
        tests: 'Built-in palette',
        install: 'theme: "gruvbox-dark",',
        swatches: ['#282828', '#1d2021', '#504945', '#ebdbb2', '#fe8019', '#b8bb26', '#fabd2f', '#d3869b'],
      },
      'rose-pine': {
        label: 'Rosé Pine',
        origin: 'Built into Zeile 0.10.0 (3 Rosé Pine variants)',
        tests: 'Built-in palette',
        install: 'theme: "rose-pine",',
        swatches: ['#191724', '#1f1d2e', '#403d52', '#e0def4', '#ebbcba', '#9ccfd8', '#f6c177', '#c4a7e7'],
      },
      'studio-neon': {
        label: 'Studio Neon (main-only)',
        origin: 'main-only preset: presets/environments/studio/themes/studio-neon.mr',
        tests: 'Pure Morrow ThemeDef',
        install: 'theme: "studio-neon",',
        swatches: ['#14111f', '#181428', '#3a2a5c', '#ece6ff', '#ff5fd2', '#7dffa8', '#ffe066', '#b38cff'],
      },
      'paper-ink': {
        label: 'Paper Ink (main-only)',
        origin: 'main-only preset: presets/environments/writer/themes/paper-ink.mr',
        tests: 'Pure Morrow ThemeDef',
        install: 'theme: "paper-ink",',
        swatches: ['#f7f3ea', '#efe9dc', '#e3d9c3', '#2f2a24', '#9a4f2c', '#5f7d3a', '#a07a1c', '#7a4f86'],
      },
    };

    const hexIds = ['th-bg', 'th-panel', 'th-sel', 'th-fg', 'th-accent', 'th-green', 'th-yellow', 'th-purple'];

    function selectTheme(id) {
      const info = THEMES[id] || THEMES['amber-slate'];
      stage.dataset.themePreview = id;
      for (const pill of pills) {
        pill.setAttribute('aria-pressed', String(pill.dataset.themeChoice === id));
      }
      byId('theme-bar-name').textContent = info.label;
      byId('theme-status-origin').textContent = info.origin;
      byId('theme-status-tests').textContent = info.tests;
      byId('theme-config-code').textContent =
        'import editor\n\npub pure fn config() -> editor.EditorConfig {\n    editor.EditorConfig(\n        ' +
        info.install +
        '\n    )\n}';
      hexIds.forEach((elId, idx) => {
        const el = byId(elId);
        if (el) el.textContent = info.swatches[idx];
      });
    }

    pills.forEach(pill => {
      pill.addEventListener('click', () => selectTheme(pill.dataset.themeChoice));
    });

    pickThemePreview = selectTheme;
    selectTheme('amber-slate');
  }

  /* 4. Demo 3: Window Layout Preview */
  function initLayoutLab() {
    const win = byId('layout-window');
    const codeEl = byId('layout-code');
    const toolbarEl = byId('lw-toolbar');
    const sidebarTitle = byId('lw-sidebar-title');
    const sidebarItems = byId('lw-sidebar-items');
    if (!win || !codeEl) return;

    const state = {
      sidebar: 'Left',
      toolbar: 'Bottom',
      status: 'Top',
      tabs: 'Bottom',
      panel: 'outline',
    };

    const PANEL_ITEMS = {
      outline: ['{} Entry · L8', 'fn parse · L32', 'fn parse_line · L45'],
      diagnostics: ['warning: unused var · L49', '0 errors · 1 warning'],
      files: ['src/config.rs', 'src/lib.rs', 'Cargo.toml'],
      git_status: ['M src/config.rs', 'A tests/layout.rs', 'main · +4 ~1'],
    };

    const buttons = [...document.querySelectorAll('[data-layout-key]')];

    function render() {
      win.dataset.sidebar = state.sidebar;
      win.dataset.toolbar = state.toolbar;
      win.dataset.status = state.status;
      win.dataset.tabs = state.tabs;
      if (toolbarEl) toolbarEl.dataset.hidden = String(state.toolbar === 'Hidden');

      if (sidebarTitle) sidebarTitle.textContent = state.panel;
      if (sidebarItems) {
        sidebarItems.textContent = '';
        for (const row of PANEL_ITEMS[state.panel] || []) {
          const span = document.createElement('span');
          span.textContent = row;
          sidebarItems.append(span);
        }
      }

      for (const btn of buttons) {
        const active = state[btn.dataset.layoutKey] === btn.dataset.layoutVal;
        btn.setAttribute('aria-pressed', String(active));
      }

      codeEl.textContent =
        'import editor\n\n' +
        'pub pure fn config() -> editor.EditorConfig {\n' +
        '    editor.EditorConfig(\n' +
        '        layout: editor.EditorLayout(\n' +
        '            sidebar: editor.SidebarSide::' + state.sidebar + ',\n' +
        '            status: editor.BarPosition::' + state.status + ',\n' +
        '            toolbar: editor.BarPosition::' + state.toolbar + ',\n' +
        '            tabs: editor.BarPosition::' + state.tabs + ',\n' +
        '            sidebar_width: 280,\n' +
        '            sidebar_panel: "' + state.panel + '",\n' +
        '        ),\n' +
        '    )\n' +
        '}';
    }

    buttons.forEach(btn => {
      btn.addEventListener('click', () => {
        state[btn.dataset.layoutKey] = btn.dataset.layoutVal;
        render();
      });
    });

    render();
  }

  /* 5. Demo 4: Vector Graphics (examples/drawing) */
  function initDrawingDemo() {
    const bars = [...document.querySelectorAll('[data-draw-stage]')];
    if (!bars.length) return;

    const STAGES = {
      Parse: { us: 42, note: 'Tokenizes source lines into display spans.' },
      Layout: { us: 68, note: 'Computes Rune box geometry and wrap points.' },
      Paint: { us: 54, note: 'Encodes vector paths and glyph instances.' },
      Present: { us: 26, note: 'Submits the frame to the GPU swapchain.' },
    };
    const total = 190;

    function selectStage(name) {
      const info = STAGES[name] || STAGES.Parse;
      for (const bar of bars) {
        bar.setAttribute('aria-pressed', String(bar.dataset.drawStage === name));
      }
      byId('draw-sel-name').textContent = name;
      byId('draw-sel-us').textContent = info.us + ' us';
      byId('draw-sel-share').textContent = Math.round((info.us / total) * 100) + '% of ' + total + ' us';
      byId('draw-status').textContent =
        'Selected: ' + name + ' (' + info.us + ' us) · ' + info.note + ' · 0 editor permissions needed.';
    }

    bars.forEach(bar => {
      bar.addEventListener('click', () => selectStage(bar.dataset.drawStage));
      bar.addEventListener('keydown', event => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault();
          selectStage(bar.dataset.drawStage);
        }
      });
    });

    selectStage('Parse');
  }

  /* 6. Catalog Search and Filters */
  function initCatalog() {
    const searchInput = byId('gallery-search');
    const clearBtn = byId('gallery-clear');
    const kbdHint = byId('gallery-kbd');
    const resetBtn = byId('gallery-reset');
    const emptyResetBtn = byId('gallery-empty-reset');
    const countEl = byId('gallery-count');
    const emptyEl = byId('gallery-empty');
    const cards = [...document.querySelectorAll('.gal-card')];
    const catButtons = [...document.querySelectorAll('[data-filter-category]')];
    const permButtons = [...document.querySelectorAll('[data-filter-perm]')];
    const sourceButtons = [...document.querySelectorAll('[data-filter-source]')];
    if (!cards.length) return;

    const cardIndex = cards.map(card => ({
      card,
      category: card.dataset.category || '',
      perm: card.dataset.perm || '',
      source: card.dataset.source || '',
      haystack: ((card.dataset.search || '') + ' ' + card.textContent).toLowerCase(),
    }));

    const state = {
      query: '',
      category: 'all',
      perm: 'all',
      source: 'all',
    };

    const params = new URLSearchParams(location.search);
    if (params.get('category')) state.category = params.get('category');
    if (params.get('q')) {
      state.query = params.get('q');
      if (searchInput) searchInput.value = state.query;
    }

    function matchesWithoutCategory(entry, terms) {
      if (state.perm !== 'all' && entry.perm !== state.perm) return false;
      if (state.source !== 'all' && entry.source !== state.source) return false;
      if (terms.length && !terms.every(term => entry.haystack.includes(term))) return false;
      return true;
    }

    function apply() {
      const terms = state.query.toLowerCase().trim().split(/\s+/).filter(Boolean);
      const catCounts = { all: 0, documents: 0, plugins: 0, workflows: 0, themes: 0, environments: 0 };
      let visible = 0;

      for (const entry of cardIndex) {
        const baseMatch = matchesWithoutCategory(entry, terms);
        if (baseMatch) {
          catCounts.all += 1;
          if (Object.prototype.hasOwnProperty.call(catCounts, entry.category)) {
            catCounts[entry.category] += 1;
          }
        }
        const shown = baseMatch && (state.category === 'all' || entry.category === state.category);
        entry.card.hidden = !shown;
        if (shown) visible += 1;
      }

      for (const btn of catButtons) {
        const key = btn.dataset.filterCategory;
        btn.setAttribute('aria-pressed', String(key === state.category));
        const badge = btn.querySelector('span');
        if (badge && Object.prototype.hasOwnProperty.call(catCounts, key)) {
          badge.textContent = String(catCounts[key]);
        }
      }
      for (const btn of permButtons) {
        btn.setAttribute('aria-pressed', String(btn.dataset.filterPerm === state.perm));
      }
      for (const btn of sourceButtons) {
        btn.setAttribute('aria-pressed', String(btn.dataset.filterSource === state.source));
      }

      const hasQuery = state.query.trim().length > 0;
      if (clearBtn) clearBtn.hidden = !hasQuery;
      if (kbdHint) kbdHint.hidden = hasQuery;

      const filtered = hasQuery || state.category !== 'all' || state.perm !== 'all' || state.source !== 'all';
      if (resetBtn) resetBtn.hidden = !filtered;
      if (countEl) countEl.textContent = 'Showing ' + visible + ' of ' + cards.length + ' entries';
      if (emptyEl) emptyEl.hidden = visible > 0;
    }

    function resetAll() {
      state.query = '';
      state.category = 'all';
      state.perm = 'all';
      state.source = 'all';
      if (searchInput) searchInput.value = '';
      apply();
    }

    if (searchInput) {
      searchInput.addEventListener('input', () => {
        state.query = searchInput.value;
        apply();
      });
      searchInput.addEventListener('keydown', event => {
        if (event.key === 'Escape') {
          if (searchInput.value) {
            state.query = '';
            searchInput.value = '';
            apply();
          } else {
            searchInput.blur();
          }
        }
      });
    }

    if (clearBtn) {
      clearBtn.addEventListener('click', () => {
        state.query = '';
        if (searchInput) {
          searchInput.value = '';
          searchInput.focus();
        }
        apply();
      });
    }

    if (resetBtn) resetBtn.addEventListener('click', resetAll);
    if (emptyResetBtn) emptyResetBtn.addEventListener('click', resetAll);

    catButtons.forEach(btn => {
      btn.addEventListener('click', () => {
        state.category = btn.dataset.filterCategory;
        apply();
      });
    });

    permButtons.forEach(btn => {
      btn.addEventListener('click', () => {
        state.perm = btn.dataset.filterPerm;
        apply();
      });
    });

    sourceButtons.forEach(btn => {
      btn.addEventListener('click', () => {
        state.source = btn.dataset.filterSource;
        apply();
      });
    });

    document.addEventListener('keydown', event => {
      if (event.key !== '/' || event.ctrlKey || event.metaKey || event.altKey) return;
      const tag = event.target && event.target.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
      if (!searchInput) return;
      event.preventDefault();
      searchInput.focus();
      searchInput.select();
    });

    for (const btn of document.querySelectorAll('[data-open-demo]')) {
      btn.addEventListener('click', () => {
        const demo = btn.dataset.openDemo;
        activateSandboxTab(demo);
        if (demo === 'theme' && btn.dataset.themePick) {
          pickThemePreview(btn.dataset.themePick);
        }
        const sandbox = byId('sandbox');
        if (sandbox && typeof sandbox.scrollIntoView === 'function') {
          sandbox.scrollIntoView({ behavior: reducedMotion() ? 'auto' : 'smooth', block: 'start' });
        }
      });
    }

    apply();
  }

  /* 7. Lightbox for Gallery Screenshots */
  function initLightbox() {
    const dialog = byId('gallery-lightbox');
    if (!dialog) return;
    const img = dialog.querySelector('img');
    const closeBtn = dialog.querySelector('button');

    for (const link of document.querySelectorAll('[data-lightbox]')) {
      link.addEventListener('click', event => {
        if (!dialog.showModal || event.ctrlKey || event.metaKey || event.shiftKey) return;
        event.preventDefault();
        const thumb = link.querySelector('img');
        img.src = link.getAttribute('href');
        img.alt = thumb ? thumb.alt : 'Zeile screenshot';
        dialog.showModal();
      });
    }

    if (closeBtn) closeBtn.addEventListener('click', () => dialog.close());
    dialog.addEventListener('click', event => {
      if (event.target !== img) dialog.close();
    });
  }

  initSandboxTabs();
  initTaskBoardDemo();
  initThemeLab();
  initLayoutLab();
  initDrawingDemo();
  initCatalog();
  initLightbox();
})();
