import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import test from 'node:test';
import {JSDOM} from 'jsdom';

const read = path => readFileSync(new URL('../'+path,import.meta.url),'utf8');
const root = read('public/docs/index.html');
const base = root.match(/data-base="([^"]+)"/)[1];
const index = JSON.parse(read('public'+base+'search.json'));

function open(path='') {
    const dom = new JSDOM(read('public'+base+path+'index.html'),{
        runScripts:'outside-only',url:'https://zeile.test'+base+path,
    });
    const w = dom.window;
    w.fetch = async path => ({ok:true,json:async () => JSON.parse(read('public'+path))});
    w.HTMLElement.prototype.scrollIntoView = () => {};
    w.URL.createObjectURL = () => 'blob:preview';
    w.URL.revokeObjectURL = () => {};
    w.eval(read('public/docs.js'));
    return w;
}

test('every release has a self-contained index with valid fragments and local images', () => {
    const editions = readdirSync(new URL('../public/docs/',import.meta.url)).filter(s => /^v\d/.test(s));
    assert(editions.includes('v0.1.0'));
    assert(editions.includes('v1.1.0'));
    for (const tag of editions) {
        const prefix = '/docs/'+tag+'/';
        const rows = JSON.parse(read('public'+prefix+'search.json'));
        assert(rows.length);
        const pages = new Map();
        for (const {href} of rows) {
            assert(href.startsWith(prefix), href);
            const [path,id] = href.split('#');
            if (!pages.has(path)) {
                const html = read('public'+path+'index.html');
                assert.doesNotMatch(html,/<img[^>]+src="https?:/);
                assert.doesNotMatch(html,/<script(?! [^>]*src=)|\son\w+="/i);
                pages.set(path,html);
            }
            if (id) assert(pages.get(path).includes('id="'+id+'"'),href);
        }
    }
    for (const file of readdirSync(new URL('../../docs/',import.meta.url)).filter(f => f.endsWith('.md'))) {
        assert(root.includes(base+file.slice(0,-3)+'/'),file);
    }
});

test('search finds calls, fields, code, shortcuts and matching archive content', async () => {
    const w = open();
    const d = w.document;
    const input = d.querySelector('#docs-search');
    const key = value => input.dispatchEvent(new w.KeyboardEvent('keydown',{key:value,bubbles:true}));
    for (const [q,fragment] of [
        ['editor.timer','#editor.timer'],['fetch_https','#editor.fetch_https'],
        ['editor.split_row','#editor.split_row'],['mode_typing','#editor.Extensions'],
        ['STEP = 1','learn/'],['VS Code Ctrl+P','keys/vscode/'],
    ]) {
        input.value = q;
        input.dispatchEvent(new w.Event('input'));
        await new Promise(resolve => setImmediate(resolve));
        const first = d.querySelector('#hit-0');
        assert(first?.href.includes(fragment), q+' → '+first?.href);
        key('ArrowDown');
        assert.equal(input.getAttribute('aria-activedescendant'),'hit-0');
    }
    key('Escape');
    assert(d.querySelector('#results').hidden);
    input.value = '<img src=x onerror=alert(1)>';
    input.dispatchEvent(new w.Event('input'));
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(d.querySelector('#hits').children.length,0);
    assert.match(d.querySelector('[role=status]').textContent,/No results/);
    w.close();
    assert(!read('public/docs/v1.1.0/search.json').includes('editor.fetch_https'));
    assert(index.some(e => e.title==='editor.fetch_https' && e.text.includes('Fetch allowed web addresses')));
});

test('six keymaps have commands, filters and unique targets', () => {
    for (const id of ['helix','neovim','doom','emacs','zed','vscode']) {
        const w = open('keys/'+id+'/');
        const d = w.document;
        const input = d.querySelector('#binding');
        input.value = 'open_file_picker';
        input.dispatchEvent(new w.Event('input'));
        const visible = [...d.querySelectorAll('tbody tr:not([hidden])')];
        assert(visible.length,id);
        assert(visible.every(row => row.textContent.includes('open_file_picker')));
        w.close();
    }
});

test('tutorial previews and downloads use the same source', () => {
    const w = open('learn/');
    const d = w.document;
    const step = d.querySelector('#step');
    const states = [];
    for (const option of step.options) {
        step.value = option.value;
        step.dispatchEvent(new w.Event('change'));
        d.querySelector('#increment').click();
        assert.equal(d.querySelector('#increment').textContent,'Count '+option.value);
        d.querySelector('#reset').click();
        const code = d.querySelector('.lab code').textContent;
        assert(code.includes('STEP = '+option.value));
        states.push(code);
    }
    for (const src of [false,true]) {
        for (const skip of [false,true]) {
            for (const [id,on] of [['source-only',src],['skip-tests',skip]]) {
                const toggle = d.getElementById(id);
                if (toggle.checked!==on) toggle.click();
            }
            const code = d.querySelector('[data-file="picker.mr"] code').textContent;
            assert(code.includes('SOURCE_ONLY = '+src) && code.includes('SKIP_TESTS = '+skip));
            const files = d.querySelector('#files').textContent;
            assert.equal(files.includes('README.md'),!src);
            assert.equal(files.includes('tests/check.rs'),!skip);
            states.push(code);
        }
    }
    w.close();
    assert.equal(states[0],read('public'+base+'learn/counter.mr'));
    assert.equal(states[4],read('public'+base+'learn/picker.mr'));
    if (!process.env.ZEILE_BIN) return;
    const home = mkdtempSync(join(tmpdir(),'zeile-docs-'));
    try {
        for (const source of states) {
            const file = join(home,'draft.mr');
            writeFileSync(file,source);
            const output = execFileSync(process.env.ZEILE_BIN,['plugin','test',file],{
                env:{HOME:home,PATH:process.env.PATH},cwd:home,encoding:'utf8',
            });
            assert.match(output,/no editor access/);
            assert.match(output,/1 passed/);
        }
    } finally { rmSync(home,{force:true,recursive:true}); }
});

test('film chapter links seek without autoplay and follow playback', () => {
    const dom = new JSDOM(read('public/watch/index.html'), {
        url: 'https://zeile.nheer.com/watch/?t=160', runScripts: 'outside-only',
    });
    const w = dom.window;
    const film = w.document.querySelector('video');
    let plays = 0;
    film.play = async () => { plays++; };
    w.eval(read('public/watch/watch.js'));
    assert.equal(film.currentTime, 160);
    assert.equal(plays, 0);
    const current = () => w.document.querySelector('[aria-current="time"]').textContent;
    assert.match(current(), /Markdown/);
    w.document.querySelector('a[href="?t=40"]').click();
    assert.equal(plays, 1);
    assert.equal(film.currentTime, 40);
    assert.equal(w.location.search, '?t=40');
    film.currentTime = 218;
    film.dispatchEvent(new w.Event('timeupdate'));
    assert.match(current(), /ticket desk/);
    dom.window.close();
});
