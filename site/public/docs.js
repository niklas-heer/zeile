'use strict';
const byId = id => document.getElementById(id);
const base = document.body.dataset.base;
if (window.matchMedia?.('(max-width: 800px)').matches) document.querySelector('aside details')?.removeAttribute('open');
byId('edition').addEventListener('change', event => location.assign(event.target.value));

function normalize(text) {
  return text.toLowerCase().replace(/\b(ctrl|control)[+-]/g, 'c-')
    .replace(/\balt[+-]/g,'a-').replace(/\bshift[+-]/g,'s-').trim();
}

function search() {
  const form = byId('lookup');
  const input = byId('docs-search');
  const results = byId('results');
  const status = results.querySelector('p');
  const list = results.querySelector('div');
  let loading, selected = -1;
  form.hidden = false;
  function show(open) {
    results.hidden = !open;
    input.setAttribute('aria-expanded', String(open));
    input.removeAttribute('aria-activedescendant');
    selected = -1;
  }
  async function update() {
    const query = normalize(input.value);
    if (!query) return show(false);
    show(true);
    list.replaceChildren();
    status.textContent = 'Searching…';
    loading ??= fetch(base+'search.json').then(response => {
      if (!response.ok) throw Error(response.status);
      return response.json();
    }).then(entries => entries.map(e => ({...e, key:normalize(e.title), body:normalize(e.text)})));
    let entries;
    try {
      entries = await loading;
    } catch {
      loading = null;
      status.textContent = 'Search couldn’t load. Try again or browse the guides.';
      return;
    }
    if (query !== normalize(input.value) || results.hidden) return;
    const words = query.split(/\s+/);
    const matches = [];
    for (const e of entries) {
      const field = e.key+' '+e.body;
      if (!words.every(word => field.includes(word))) continue;
      const rank = e.key === query || e.key === 'editor.'+query ? 100 :
        e.key.startsWith(query) ? 80 : e.key.includes(query) ? 60 :
        words.every(w => e.key.includes(w)) ? 50 : e.body.includes(query) ? 30 : 10;
      const titleHits = words.filter(w => e.key.includes(w)).length;
      matches.push({e, rank:rank + Math.min(9,titleHits*3) + (e.key.startsWith('editor.') ? 2 : 0)});
    }
    matches.sort((a,b) => b.rank - a.rank);
    const top = matches.slice(0,30);
    status.textContent = !top.length ? 'No results. Try a command, field name or shorter phrase.' :
      top.length < matches.length ? 'Top 30 of '+matches.length+' results' :
      matches.length+(matches.length === 1 ? ' result' : ' results');
    for (const {e} of top) {
      const row = document.createElement('a');
      row.href = e.href;
      row.id = 'hit-'+list.childElementCount;
      row.setAttribute('role','option');
      const kind = document.createElement('small');
      kind.textContent = e.kind;
      const excerpt = document.createElement('span');
      const at = Math.max(0, e.body.indexOf(words.find(w => e.body.includes(w)) || '')-42);
      excerpt.textContent = (at ? '…' : '')+e.text.slice(at,at+130);
      row.append(kind, e.title, excerpt);
      list.append(row);
    }
    results.scrollTop = 0;
  }
  input.addEventListener('input',update);
  input.addEventListener('focus',update);
  input.addEventListener('keydown',event => {
    if (event.key === 'Escape') {
      event.preventDefault();
      show(false);
      input.blur();
    }
    const n = list.children.length;
    if (!n || results.hidden || !['ArrowUp','ArrowDown'].includes(event.key)) return;
    event.preventDefault();
    list.children[selected]?.removeAttribute('aria-selected');
    selected = event.key === 'ArrowDown' ? (selected+1)%n : selected<=0 ? n-1 : selected-1;
    const hit = list.children[selected];
    hit.setAttribute('aria-selected','true');
    input.setAttribute('aria-activedescendant',hit.id);
    hit.scrollIntoView({block:'nearest'});
  });
  form.addEventListener('submit', event => {
    event.preventDefault();
    if (!results.hidden) list.children[Math.max(0,selected)]?.click();
  });
  document.addEventListener('keydown',event => {
    if (event.key !== '/' || event.ctrlKey || event.metaKey || event.altKey ||
        event.target.closest('input,select,textarea')) return;
    event.preventDefault();
    input.focus();
    input.select();
  });
  document.addEventListener('click', event => {
    if (!form.contains(event.target) || event.target.closest('#results a')) show(false);
  });
  form.addEventListener('focusout',event => {
    if (event.relatedTarget && !form.contains(event.relatedTarget)) show(false);
  });
  input.value = new URLSearchParams(location.search).get('q') || '';
  if (input.value) input.focus();
}
search();

const filter = byId('binding');
if (filter) {
  const box = filter.closest('.binding-filter');
  box.hidden = false;
  function apply() {
    const terms = normalize(filter.value).split(/\s+/);
    let count = 0;
    for (const section of document.querySelectorAll('.bindings')) {
      const before = count;
      for (const row of section.querySelectorAll('tbody tr')) {
        const text = normalize(row.textContent);
        row.hidden = !terms.every(term => text.includes(term));
        if (!row.hidden) count++;
      }
      section.hidden = count === before;
    }
    box.querySelector('output').textContent = count+' matches';
  }
  filter.addEventListener('input',apply);
  window.addEventListener('hashchange',() => {
    if (filter.value) {
      filter.value = '';
      apply();
      document.querySelector('tr:target')?.scrollIntoView();
    }
  });
  apply();
}

for (const lab of document.querySelectorAll('.lab')) {
  const code = lab.querySelector('code');
  const template = code.textContent;
  const download = lab.querySelector('a[download]');
  lab.querySelector('.controls').hidden = false;
  let url;
  function render(source) {
    code.textContent = source;
    if (url) URL.revokeObjectURL(url);
    url = URL.createObjectURL(new Blob([source],{type:'text/plain;charset=utf-8'}));
    download.href = url;
  }
  if (lab.dataset.file === 'counter.mr') {
    const add = byId('increment');
    const step = byId('step');
    let count = 0;
    function set(n) {
      count = n;
      add.textContent = 'Count '+count;
    }
    add.onclick = () => set(count+Number(step.value));
    byId('reset').onclick = () => set(0);
    step.onchange = () => render(template.replace('STEP = 1','STEP = '+step.value));
  } else {
    const only = byId('source-only');
    const skip = byId('skip-tests');
    function paths() {
      const files = ['README.md','src/main.rs','tests/check.rs','plugins/outline.mr','tests/input.txt'];
      byId('files').textContent = files.filter(path => (!only.checked || /\.(rs|mr)$/.test(path)) &&
        (!skip.checked || !path.includes('tests/'))).join('\n');
      render(template.replace('SOURCE_ONLY = false','SOURCE_ONLY = '+only.checked)
        .replace('SKIP_TESTS = false','SKIP_TESTS = '+skip.checked));
    }
    only.onchange = skip.onchange = paths;
    paths();
  }
}

if (navigator.clipboard) {
  for (const block of document.querySelectorAll('pre')) {
    const code = block.querySelector('code');
    if (!code) continue;
    const copy = document.createElement('button');
    copy.textContent = 'Copy';
    copy.onclick = async () => {
      try {
        await navigator.clipboard.writeText(code.textContent);
        copy.textContent = 'Copied';
      } catch {
        copy.textContent = 'Select text to copy';
      }
      setTimeout(() => { copy.textContent = 'Copy'; },1800);
    };
    block.append(copy);
  }
}
