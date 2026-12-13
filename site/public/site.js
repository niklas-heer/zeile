const byId = id => document.getElementById(id);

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
      if (!matchMedia('(prefers-reduced-motion: reduce)').matches) {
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
  show(location.hash === '#morrow' ? choices.length - 1 : 0);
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
