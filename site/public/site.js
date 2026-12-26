const byId = id => document.getElementById(id);
const reducedMotion = () => matchMedia('(prefers-reduced-motion: reduce)').matches;

function flash(nodes) {
  if (reducedMotion()) return;
  for (const node of nodes) {
    if (!node || node.hidden) continue;
    node.animate([{background: '#ffba6255'}, {background: 'transparent'}], 450);
  }
}

function escapeMorrow(text) {
  return text.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
}

function pluginStudio() {
  const titleInput = byId('mr-title');
  const meterOn = byId('mr-meter-on');
  const meterVal = byId('mr-meter-val');
  const meterOut = byId('mr-meter-out');
  const meterRangeWrap = meterVal.closest('.chip-range');
  const sparkOn = byId('mr-spark-on');
  const listOn = byId('mr-list-on');
  const preview = byId('mr-preview');
  const codeBox = byId('mr-code');
  const expandBtn = byId('mr-expand');
  const heroBtn = byId('pv-hero');
  const statusBtn = byId('pv-status-item');
  const faceButtons = [...document.querySelectorAll('[data-face]')];
  const layoutButtons = [...document.querySelectorAll('[data-layout]')];
  const rows = [...document.querySelectorAll('.pv-row')];
  const allCodeLines = [...codeBox.querySelectorAll('.mr-line')];

  const state = {
    title: 'Ship Check',
    face: 'Accent',
    layout: 'sidebar',
    meter: true,
    meterValue: 84,
    spark: true,
    list: true,
    errorsOnly: false,
    row: {file: 'retry.rs', path: 'src/retry.rs', line: 14},
    lastAction: '',
  };

  function renumber() {
    let n = 1;
    for (const line of allCodeLines) {
      if (line.hidden) continue;
      const gutter = line.querySelector('i');
      if (gutter) gutter.textContent = String(n);
      n += 1;
    }
  }

  function render(changed) {
    const cleanTitle = state.title.trim() || 'Ship Check';
    const quotedTitle = '"' + escapeMorrow(cleanTitle) + '"';
    const titleTokens = document.querySelectorAll('[data-mr-title]');
    for (const el of titleTokens) el.textContent = quotedTitle;
    byId('pv-tab').textContent = cleanTitle;
    byId('pv-header-title').textContent = cleanTitle;
    byId('pv-hero-title').textContent = cleanTitle;

    const faceTokens = document.querySelectorAll('[data-mr-face]');
    for (const el of faceTokens) el.textContent = state.face;
    for (const btn of faceButtons) btn.setAttribute('aria-pressed', String(btn.dataset.face === state.face));
    preview.dataset.tone = state.face;
    byId('pv-tone-badge').textContent = state.face;

    for (const btn of layoutButtons) btn.setAttribute('aria-pressed', String(btn.dataset.layout === state.layout));
    preview.dataset.layout = state.layout;
    byId('mr-layout').textContent = '"' + state.layout + '"';
    byId('pv-layout-tag').textContent = state.layout + ' · Rune UI';

    for (const line of document.querySelectorAll('[data-node-lines="meter"]')) line.hidden = !state.meter;
    for (const line of document.querySelectorAll('[data-node-lines="spark"]')) line.hidden = !state.spark;
    for (const line of document.querySelectorAll('[data-node-lines="list"]')) line.hidden = !state.list;
    for (const line of document.querySelectorAll('[data-update="jump"]')) line.hidden = !state.list;
    for (const line of document.querySelectorAll('[data-update="pure"]')) line.hidden = state.list;

    byId('pv-meter').hidden = !state.meter;
    byId('pv-spark').hidden = !state.spark;
    byId('pv-list').hidden = !state.list;

    meterVal.disabled = !state.meter;
    meterRangeWrap.classList.toggle('disabled', !state.meter);
    const pct = state.meterValue + '%';
    meterOut.textContent = pct;
    byId('pv-meter-label').textContent = pct;
    byId('pv-meter-bar').value = state.meterValue;
    for (const el of document.querySelectorAll('[data-mr-val]')) el.textContent = String(state.meterValue);
    for (const el of document.querySelectorAll('[data-mr-pct]')) el.textContent = '"' + pct + '"';

    const visibleRows = [];
    for (const row of rows) {
      const hidden = state.errorsOnly && row.dataset.severity !== 'error';
      row.hidden = hidden;
      if (!hidden) visibleRows.push(row);
    }
    if (visibleRows.length && !visibleRows.some(r => r.dataset.rowPath === state.row.path && Number(r.dataset.rowLine) === state.row.line)) {
      const first = visibleRows[0];
      state.row = {file: first.dataset.rowFile, path: first.dataset.rowPath, line: Number(first.dataset.rowLine)};
    }
    for (const row of rows) {
      const active = !row.hidden && row.dataset.rowPath === state.row.path && Number(row.dataset.rowLine) === state.row.line;
      row.setAttribute('aria-pressed', String(active));
    }

    const shownCount = visibleRows.length;
    const summary = shownCount + (state.errorsOnly ? (shownCount === 1 ? ' error' : ' errors') : (shownCount === 1 ? ' issue' : ' issues'));
    const modeLabel = state.errorsOnly ? 'Errors only' : 'All';
    byId('pv-hero-detail').textContent = summary + ' · ' + modeLabel;
    byId('pv-filter-tag').textContent = state.errorsOnly ? 'HeroCard · errors only' : 'HeroCard · toggle';
    byId('pv-list-count').textContent = String(shownCount);
    byId('pv-status-label').textContent = cleanTitle + ' · ' + summary;
    if (heroBtn) heroBtn.setAttribute('aria-pressed', String(state.errorsOnly));
    if (statusBtn) statusBtn.setAttribute('aria-pressed', String(state.errorsOnly));

    let count = 2;
    if (state.meter) count += 1;
    if (state.spark) count += 1;
    if (state.list) count += shownCount;
    byId('pv-stat').textContent = count + ' nodes · ' + state.layout + ' layout · live status';

    const capNav = byId('pv-cap-nav');
    const capMode = byId('pv-cap-mode');
    capNav.hidden = !state.list;
    capMode.textContent = state.list ? 'Read + navigate' : 'Read only (update is pure)';
    capMode.classList.toggle('write', state.list);

    const status = byId('pv-status');
    if (state.lastAction) {
      status.textContent = state.lastAction;
    } else if (!state.list) {
      status.textContent = 'No navigation permission needed · click status or card to toggle';
    } else {
      status.textContent = 'Click the status item, hero card or a diagnostic row to test update()';
    }

    renumber();

    if (changed === 'title') flash(titleTokens);
    if (changed === 'face') flash(faceTokens);
    if (changed === 'layout') flash([byId('mr-layout')]);
    if (changed === 'meter') flash([...document.querySelectorAll('[data-mr-val], [data-mr-pct]')]);
    if (changed === 'nodes') flash([...document.querySelectorAll('[data-update="jump"], [data-update="pure"]')]);
    if (changed === 'toggle') flash([...document.querySelectorAll('[data-toggle-lines], [data-surface-lines]')]);
    if (changed === 'row') flash([...document.querySelectorAll('[data-node-lines="list"]')]);
  }

  function runToggle() {
    state.errorsOnly = !state.errorsOnly;
    state.lastAction = 'update(): toggle -> errors_only = ' + state.errorsOnly;
    render('toggle');
  }

  byId('mr-download').onclick = () => {
    const source = allCodeLines.filter(line => !line.hidden)
      .map(line => line.textContent.slice(line.querySelector('i').textContent.length))
      .join('\n') + '\n';
    const link = document.createElement('a');
    link.href = URL.createObjectURL(new Blob([source], {type: 'text/plain;charset=utf-8'}));
    link.download = 'ship_check.mr';
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  };
  titleInput.oninput = () => {
    state.title = titleInput.value;
    render('title');
  };
  faceButtons.forEach(btn => {
    btn.onclick = () => {
      state.face = btn.dataset.face;
      render('face');
    };
  });
  layoutButtons.forEach(btn => {
    btn.onclick = () => {
      state.layout = btn.dataset.layout;
      render('layout');
    };
  });
  meterOn.onchange = () => {
    state.meter = meterOn.checked;
    render('nodes');
  };
  meterVal.oninput = () => {
    state.meterValue = Number(meterVal.value);
    render('meter');
  };
  sparkOn.onchange = () => {
    state.spark = sparkOn.checked;
    render('nodes');
  };
  listOn.onchange = () => {
    state.list = listOn.checked;
    if (!state.list && state.lastAction.includes('jump_to')) state.lastAction = '';
    render('nodes');
  };
  if (heroBtn) heroBtn.onclick = runToggle;
  if (statusBtn) statusBtn.onclick = runToggle;
  rows.forEach(row => {
    row.onclick = () => {
      const line = Number(row.dataset.rowLine);
      state.row = {file: row.dataset.rowFile, path: row.dataset.rowPath, line};
      state.lastAction = 'update(): editor.jump_to("' + state.row.path + '", ' + (line - 1) + ')';
      render('row');
    };
  });
  if (expandBtn) {
    expandBtn.onclick = () => {
      const expanded = codeBox.classList.toggle('expanded');
      expandBtn.setAttribute('aria-expanded', String(expanded));
      expandBtn.textContent = expanded ? 'Collapse' : 'Expand';
    };
  }
  render('');
}

function pulseDemo() {
  const days = [1, 1, 1, 0, 1, 0, 0];
  const names = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
  const history = [];
  const buttons = [...document.querySelectorAll('[data-pulse-day]')];
  const digits = [...document.querySelectorAll('[data-pulse-digit]')];
  const undoBtn = byId('pulse-undo');
  const countEl = byId('pulse-count');
  const msgEl = byId('pulse-msg');

  function render(changedIndex, message) {
    let done = 0;
    for (let i = 0; i < days.length; i += 1) {
      const on = days[i] === 1;
      if (on) done += 1;
      buttons[i].setAttribute('aria-pressed', String(on));
      digits[i].textContent = String(days[i]);
    }
    countEl.textContent = done + ' / 7 done';
    undoBtn.disabled = history.length === 0;
    if (message) msgEl.textContent = message;
    if (changedIndex >= 0) flash([digits[changedIndex]]);
  }

  buttons.forEach((btn, index) => {
    btn.onclick = () => {
      const prev = days[index];
      const next = prev ? 0 : 1;
      history.push({index, prev});
      days[index] = next;
      render(index, names[index] + ' changed from ' + prev + ' to ' + next + ' in week.pulse. Press Undo to restore it.');
    };
  });

  undoBtn.onclick = () => {
    const step = history.pop();
    if (!step) return;
    days[step.index] = step.prev;
    render(step.index, 'Undid ' + names[step.index] + ' edit (' + step.prev + ' restored in week.pulse).');
  };

  byId('pulse-demo').addEventListener('keydown', event => {
    if (event.key === 'u' && !event.ctrlKey && !event.metaKey && !event.altKey && !event.repeat) {
      undoBtn.click();
    }
  });
  render(-1, '');
}

function liveExample() {
  const number = byId('limit');
  function change(delta) {
    const value = Number(number.value) + delta;
    const edited = value !== 3;
    number.value = value;
    byId('minus').disabled = value <= 1;
    byId('plus').disabled = value >= 9;
    byId('dirty').hidden = !edited;
    byId('sync').textContent = edited ? 'Unsaved' : 'Linked';
    byId('sync').classList.toggle('changed', edited);
    for (const token of document.querySelectorAll('[data-limit]')) {
      token.textContent = value;
      if (!reducedMotion()) {
        token.animate([{background: '#ffba6277'}, {background: 'transparent'}], 550);
      }
    }
  }
  byId('minus').onclick = () => change(-1);
  byId('plus').onclick = () => change(1);
}

function gallery() {
  const choices = [...document.querySelectorAll('[data-shot]')];
  const dialog = byId('lightbox');
  const enlarged = dialog.querySelector('img');
  const pad = n => String(n).padStart(2, '0');
  let current = 0;
  function show(index) {
    current = (index + choices.length) % choices.length;
    const selected = choices[current];
    const label = selected.querySelector('b').textContent;
    choices.forEach(button => button.setAttribute('aria-pressed', button === selected));
    byId('description').textContent = selected.querySelector('span').textContent;
    byId('zoom').href = selected.dataset.image || '/assets/v08/' + selected.dataset.shot + '.webp';
    byId('shot').src = byId('zoom').href;
    byId('shot').alt = label + ' in Zeile';
    byId('guide').href = '/docs/#' + selected.dataset.guide;
    byId('guide').textContent = label + ' guide →';
    byId('position').textContent = pad(current + 1) + ' / ' + pad(choices.length);
    if (dialog.open) expand();
  }
  function expand() {
    enlarged.src = byId('shot').src;
    enlarged.alt = byId('shot').alt;
  }
  choices.forEach((button, index) => button.onclick = () => show(index));
  byId('prev').onclick = () => show(current - 1);
  byId('next').onclick = () => show(current + 1);
  byId('zoom').onclick = event => {
    if (!dialog.showModal || event.ctrlKey || event.metaKey || event.shiftKey) return;
    event.preventDefault();
    expand();
    dialog.showModal();
  };
  dialog.onclick = event => { if (event.target !== enlarged) dialog.close(); };
  for (const node of [document.querySelector('.gallery'), dialog]) {
    node.onkeydown = event => {
      if (!['ArrowLeft', 'ArrowRight'].includes(event.key)) return;
      event.preventDefault();
      show(current + (event.key === 'ArrowRight' ? 1 : -1));
      if (choices.includes(event.target)) choices[current].focus();
    };
  }
  function linkedShot() {
    return choices.findIndex(button => button.id && '#' + button.id === location.hash);
  }
  show(Math.max(0, linkedShot()));
  window.addEventListener('hashchange', () => {
    const index = linkedShot();
    if (index >= 0) show(index);
  });
}

if (byId('studio')) pluginStudio();
if (byId('pulse-demo')) pulseDemo();
if (byId('limit')) liveExample();
if (byId('shot')) gallery();
if (navigator.clipboard) {
  for (const block of document.querySelectorAll('pre')) {
    const button = document.createElement('button');
    button.textContent = 'Copy';
    button.onclick = async () => {
      try {
        await navigator.clipboard.writeText(block.querySelector('code').textContent);
        button.textContent = 'Copied';
      } catch {
        button.textContent = 'Copy failed';
      }
      setTimeout(() => button.textContent = 'Copy', 1800);
    };
    block.append(button);
  }
}

function usageReport() {
  const file = byId('usage-file');
  if (!file) return;
  const sample = {
    codex: {turns: 18, reported: 17, input: 51032, output: 9412, timed_output: 9412, timed_ms: 383000, first_count: 18, first_ms: 25200},
    claude: {turns: 10, reported: 10, input: 28400, output: 6120, timed_output: 6120, timed_ms: 183000, first_count: 10, first_ms: 19000},
    acp: {turns: 4, reported: 0, input: null, output: null, timed_output: 0, timed_ms: 0, first_count: 4, first_ms: 4420},
  };
  const display = (data, label) => {
    const rows = Object.entries(data);
    const valid = n => Number.isSafeInteger(n) && n >= 0;
    if (rows.length > 32 || rows.some(([name, row]) =>
      !/^[a-z0-9-]{1,32}$/.test(name) ||
      ![row.turns, row.reported, row.first_count, row.first_ms, row.timed_ms, row.timed_output].every(valid) ||
      ![row.input, row.output].every(n => n === null || valid(n)))) throw Error();
    const max = Math.max(1, ...rows.map(([, r]) => r.output ?? 0));
    const table = byId('usage-rows');
    table.replaceChildren();
    for (const [name, r] of rows) {
      const row = table.insertRow();
      const values = [name, r.reported + ' / ' + r.turns, r.input, r.output,
        r.first_count ? (r.first_ms / r.first_count / 1000).toFixed(2) + ' s' : null,
        r.timed_ms ? (1000 * r.timed_output / r.timed_ms).toFixed(1) + ' tok/s' : null];
      for (const value of values) row.insertCell().textContent = value?.toLocaleString() ?? '—';
      if (r.output !== null) {
        const bar = document.createElement('progress');
        bar.max = max;
        bar.value = r.output;
        bar.setAttribute('aria-label', name + ' output tokens');
        row.cells[3].append(bar);
      }
    }
    byId('usage-state').textContent = rows.length ? label : 'No saved turns yet.';
  };
  let revision = 0;
  file.addEventListener('change', async () => {
    const pick = file.files[0];
    if (!pick) return;
    const id = ++revision;
    try {
      if (pick.size > 65536) throw Error();
      const report = JSON.parse(await pick.text());
      if (id !== revision) return;
      if (report.schema !== 'zeile-agent-usage-v1') throw Error();
      display(report.providers, 'Your local report');
    } catch {
      if (id !== revision) return;
      byId('usage-rows').replaceChildren();
      byId('usage-state').textContent = 'Choose a JSON file exported with zeile agent stats --json.';
    }
  });
  byId('usage-reset').addEventListener('click', () => {
    revision++;
    file.value = '';
    display(sample, 'Sample data');
  });
  display(sample, 'Sample data');
}
usageReport();

/** Plays the muted clip while it is on screen, until the visitor pauses it. */
function liveClip() {
  const clip = byId('live-clip');
  if (!clip || typeof IntersectionObserver === 'undefined') return;
  let leaving = false;
  let paused = false;
  clip.addEventListener('pause', () => {
    if (!leaving && !clip.seeking) paused = true;
    leaving = false;
  });
  clip.addEventListener('play', () => { paused = false; });
  new IntersectionObserver(entries => {
    const entry = entries.at(-1);
    if (entry.isIntersecting) {
      if (!paused && !reducedMotion()) clip.play().catch(() => {});
    } else if (!clip.paused || !paused) {
      leaving = !clip.paused;
      clip.pause();
    }
  }, {threshold: .5}).observe(clip);
}
liveClip();
