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

    byId('mr-row-file').textContent = '"' + state.row.file + '"';
    byId('mr-row-line').textContent = '"L' + state.row.line + '"';
    byId('mr-row-idx').textContent = String(state.row.line - 1);
    byId('mr-row-path').textContent = '"' + state.row.path + '"';
    for (const row of rows) {
      const active = row.dataset.rowPath === state.row.path && Number(row.dataset.rowLine) === state.row.line;
      row.setAttribute('aria-pressed', String(active));
    }

    let count = 2;
    if (state.meter) count += 1;
    if (state.spark) count += 1;
    if (state.list) count += 1;
    const roots = Array.from({length: count}, (_, i) => i);
    byId('mr-roots').textContent = '[' + roots.join(', ') + ']';
    byId('pv-stat').textContent = count + ' nodes · ' + state.layout + ' layout';

    const capNav = byId('pv-cap-nav');
    const capMode = byId('pv-cap-mode');
    capNav.hidden = !state.list;
    capMode.textContent = state.list ? 'Read + navigate' : 'Read only (update is pure)';
    capMode.classList.toggle('write', state.list);

    const status = byId('pv-status');
    if (!state.list) {
      status.textContent = 'No navigation permission needed';
    } else if (state.lastAction) {
      status.textContent = state.lastAction;
    } else {
      status.textContent = 'Click a warning row to inspect its jump action';
    }

    renumber();

    if (changed === 'title') flash(titleTokens);
    if (changed === 'face') flash(faceTokens);
    if (changed === 'layout') flash([byId('mr-layout')]);
    if (changed === 'meter') flash([...document.querySelectorAll('[data-mr-val], [data-mr-pct]')]);
    if (changed === 'nodes') flash([byId('mr-roots')]);
    if (changed === 'row') flash([byId('mr-row-file'), byId('mr-row-line'), byId('mr-row-idx'), byId('mr-row-path')]);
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
    if (!state.list) state.lastAction = '';
    render('nodes');
  };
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
    byId('zoom').href = '/assets/v08/' + selected.dataset.shot + '.webp';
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
  const morrowIndex = choices.findIndex(button => button.id === 'morrow');
  show(location.hash === '#morrow' && morrowIndex >= 0 ? morrowIndex : 0);
}

function guides() {
  const query = byId('search');
  const links = [...document.querySelectorAll('aside nav a')];
  const sections = links.map(link => byId(link.hash.slice(1)));
  query.hidden = false;
  query.oninput = () => {
    const terms = query.value.toLowerCase().trim().split(/\s+/);
    links.forEach((link, index) => {
      const text = sections[index].textContent.toLowerCase();
      link.hidden = !terms.every(term => text.includes(term));
    });
    byId('empty').hidden = links.some(link => !link.hidden);
  };
  query.onkeydown = event => {
    if (event.key === 'Enter') links.find(link => !link.hidden)?.click();
  };
  document.addEventListener('keydown', event => {
    if (event.key === '/' && !event.ctrlKey && !event.metaKey && event.target !== query) {
      event.preventDefault();
      query.focus();
      query.select();
    }
  });
  let active;
  function highlight() {
    const index = sections.findLastIndex(section => section.getBoundingClientRect().top <= 90);
    if (active === index) return;
    links[active]?.removeAttribute('aria-current');
    links[index]?.setAttribute('aria-current', 'location');
    active = index;
  }
  window.addEventListener('scroll', highlight, {passive: true});
  highlight();
}

if (byId('studio')) pluginStudio();
if (byId('limit')) liveExample();
if (byId('shot')) gallery();
if (byId('search')) guides();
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
