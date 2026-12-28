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

test('public pages use the project domain and keep both registry hosts configured', () => {
    const routes = JSON.parse(read('wrangler.jsonc')).routes;
    for (const host of ['zeile.nheer.com','zeile.nheer.io'])
        assert.ok(routes.some(r => r.custom_domain && r.pattern === host));
    for (const path of ['', 'watch/', 'gallery/', 'changelog/', 'docs/', 'docs/v1.2.0/api/']) {
        const html = read('public/'+path+'index.html');
        assert.ok(html.includes('<link rel="canonical" href="https://zeile.nheer.io/'+path+'">'), path);
        assert.equal(html.includes('src="/metrics.js"'), path === '');
    }
    for (const file of ['robots.txt','sitemap.xml','docs/sitemap.xml']) {
        assert.match(read('public/'+file),/https:\/\/zeile\.nheer\.io\//);
        assert.ok(!read('public/'+file).includes('zeile.nheer.com'));
    }
});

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

test('the changelog lists every release and leaves install steps to the download page', () => {
    const page = new JSDOM(read('public/changelog/index.html')).window.document;
    const tags = readdirSync(new URL('../public/docs/',import.meta.url)).filter(s => /^v\d/.test(s));
    for (const tag of tags) assert(page.getElementById(tag), tag);
    const notes = readdirSync(new URL('../../docs/releases/',import.meta.url)).map(f => f.slice(0,-3));
    const entries = [...page.querySelectorAll('article')];
    assert.deepEqual(entries.map(e => e.id).sort(), notes.sort());
    assert.equal('/docs/'+entries[0].id+'/', base);
    for (const entry of entries) {
        assert(entry.querySelector('h2').textContent && entry.querySelector('.lead p'), entry.id);
        assert(entry.querySelector('.notes h3'), entry.id);
        assert.match(entry.querySelector('time').dateTime, /^\d{4}-\d\d-\d\d$/);
        assert.doesNotMatch(entry.textContent, /Install or upgrade|SHA256SUMS/);
    }
    assert(read('public/index.html').includes('href="/changelog/#'+entries[0].id+'"'));
});

test('the first published reference, shortcuts and lesson downloads stay reachable', () => {
    const archive = '/docs/v1.2.0/';
    const saved = JSON.parse(read('public'+archive+'search.json'));
    for (const path of ['api/host/#editor.fetch_https','keys/helix/','learn/','help/']) {
        assert(saved.some(item => item.href.startsWith(archive+path)), path);
        assert(read('public'+archive+path.split('#')[0]+'index.html').includes('Archived for v1.2.0'));
    }
    for (const name of ['counter','picker']) {
        assert.match(read('public'+archive+'learn/'+name+'.mr'), /import editor/);
    }
    assert(read('public'+base+'keys/helix/index.html').includes(archive+'keys/helix/'));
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
        url: 'https://zeile.nheer.io/watch/?t=160', runScripts: 'outside-only',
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

test('film byte ranges include the end byte and support open and suffix ranges', async () => {
    const {byteRange} = await import('../film.js');
    assert.deepEqual(byteRange('bytes=0-1', 100), [0, 1]);
    assert.deepEqual(byteRange('bytes=90-150', 100), [90, 99]);
    assert.deepEqual(byteRange('bytes=90-', 100), [90, 99]);
    assert.deepEqual(byteRange('bytes=-20', 100), [80, 99]);
    assert.deepEqual(byteRange('bytes=100-', 100), []);
    assert.deepEqual(byteRange('bytes=-0', 100), []);
    assert.equal(byteRange('bytes=1-2,5-9', 100), null);
    assert.equal(byteRange(null, 100), null);
});

test('video routes and fallback lengths match the deployed assets', async () => {
    const {clipPath, clipBytes, filmPath, filmBytes} = await import('../film.js');
    const {statSync} = await import('node:fs');
    for (const [path, bytes, page] of [[filmPath, filmBytes, 'watch/'], [clipPath, clipBytes, '']]) {
        assert.equal(statSync(new URL('../public'+path, import.meta.url)).size, bytes);
        assert.ok(read('wrangler.jsonc').includes(JSON.stringify(path)));
        assert.ok(read('public/'+page+'index.html').includes('src="'+path+'"'));
    }
});

test('the live clip plays only in view and never against the visitor', () => {
    const dom = new JSDOM(read('public/index.html'), {runScripts:'outside-only',url:'https://zeile.test/'});
    const w = dom.window;
    let seen, reduced = false;
    w.matchMedia = () => ({matches:reduced, addEventListener() {}});
    w.IntersectionObserver = class {
        constructor(callback) { seen = visible => callback([{isIntersecting:visible}]); }
        observe() {}
    };
    const calls = [];
    const clip = w.document.getElementById('live-clip');
    clip.play = async () => { calls.push('play'); };
    clip.pause = () => { calls.push('pause'); };
    w.eval(read('public/site.js'));
    seen(true);
    seen(false);
    assert.deepEqual(calls, ['play', 'pause']);
    reduced = true;
    seen(true);
    assert.deepEqual(calls, ['play', 'pause']);
    reduced = false;
    seen(true);
    // The visitor pauses it. Scrolling back must not start it again.
    clip.dispatchEvent(new w.Event('pause'));
    seen(false);
    seen(true);
    assert.equal(calls.filter(c => c === 'play').length, 2);
    dom.window.close();
});

test('film worker streams a requested slice across chunks without a size header', async t => {
    const {default: worker, filmPath, filmBytes} = await import('../film.js');
    // Workers use this stream to set Content-Length on the wire.
    t.after(() => { delete globalThis.FixedLengthStream; });
    globalThis.FixedLengthStream = class extends TransformStream {
        constructor(length) {
            assert.equal(length, 4);
            super();
        }
    };
    const env = {ASSETS: {fetch: () => new Response(new ReadableStream({
        start(controller) {
            for (const text of ['012', '345', '678', '9']) {
                controller.enqueue(new TextEncoder().encode(text));
            }
            controller.close();
        },
    }))}};
    const get = headers => worker.fetch(new Request('https://zeile.nheer.io'+filmPath, {headers}), env);
    const response = await get({Range: 'bytes=4-7'});
    assert.equal(response.status, 206);
    assert.equal(response.headers.get('Content-Range'), 'bytes 4-7/'+filmBytes);
    assert.equal(await response.text(), '4567');
    assert.equal((await get({Range: 'bytes='+filmBytes+'-'})).status, 416);
    const changed = await get({Range: 'bytes=4-7', 'If-Range': '"previous"'});
    assert.equal(changed.status, 200);
    assert.equal(await changed.text(), '0123456789');
});

test('Agent Studio usage stays local and reports missing measurements', async () => {
    const dom = new JSDOM(read('public/index.html'), {runScripts:'outside-only',url:'https://zeile.test/'});
    const w=dom.window;
    w.matchMedia=()=>({matches:true, addEventListener() {}});
    w.fetch=()=>assert.fail('The usage report must never make a request');
    w.eval(read('public/site.js'));
    const find=id=>w.document.getElementById(id);
    const rows=find('usage-rows');
    assert.equal(rows.rows.length,3);
    const file=find('usage-file');
    const load=async data=>{
        Object.defineProperty(file,'files',{value:[{size:1024,text:async()=>JSON.stringify(data)}],configurable:true});
        file.dispatchEvent(new w.Event('change'));
        await new Promise(resolve=>setImmediate(resolve));
    };
    const stats={turns:5,reported:2,input:null,output:42,timed_output:40,timed_ms:2000,first_ms:3000,first_count:4};
    await load({schema:'zeile-agent-usage-v1',providers:{pi:stats}});
    assert.equal(rows.rows.length,1);
    assert.deepEqual([...rows.rows[0].cells].map(c=>c.textContent),['pi','2 / 5','—','42','0.75 s','20.0 tok/s']);
    await load({schema:'zeile-agent-usage-v1',providers:{'<img>':stats}});
    assert.equal(rows.rows.length,0);
    find('usage-reset').click();
    assert.equal(rows.rows.length,3);
    dom.window.close();
});

test('homepage reports each fixed action once without user input or referrers', async () => {
    for (const privacy of [{}, {doNotTrack:'1'}, {globalPrivacyControl:true}, {webdriver:true}, {local:true}]) {
        const dom = new JSDOM(read('public/index.html'), {
            runScripts:'outside-only', pretendToBeVisual:true,
            url:privacy.local ? 'http://localhost/' : 'https://zeile.nheer.io/?private=1#studio',
        });
        const w = dom.window;
        for (const [k,v] of Object.entries(privacy)) Object.defineProperty(w.navigator,k,{value:v});
        const calls = [];
        w.fetch = async (path,options) => { calls.push([path,options]); throw Error('offline'); };
        w.document.addEventListener('click', e => e.preventDefault());
        w.eval(read('public/metrics.js'));
        const find = selector => w.document.querySelector(selector);
        find('#usage-file').dispatchEvent(new w.Event('input',{bubbles:true}));
        assert.equal(calls.length,Object.keys(privacy).length ? 0 : 1);
        find('#mr-title').value = 'private title';
        for (let i=0;i<2;i++) {
            find('#mr-title').dispatchEvent(new w.Event('input',{bubbles:true}));
            for (const selector of ['[data-layout="canvas"]','#mr-download','nav a[href="/docs/"]',
                'a[href="/watch/"]','.download-actions .btn','.github']) find(selector).click();
        }
        assert.deepEqual(calls.map(([path])=>path),Object.keys(privacy).length ? [] :
            ['view','engage','save-plugin','docs','video','download','github'].map(name=>'/_events/'+name));
        for (const [,options] of calls) {
            assert.equal(options.body,undefined);
            assert.equal(options.credentials,'omit');
            assert.equal(options.referrerPolicy,'no-referrer');
        }
        dom.window.close();
    }
});

test('only empty same-origin events reach Zeile counters', async () => {
    const {default:worker} = await import('../worker.mjs');
    const origin = 'https://zeile.nheer.io';
    const calls = [];
    const env = {
        EVENT_LIMIT:{limit:async()=>({success:true})},
        COUNTERS:{record:async event => {calls.push(event);return true;}},
    };
    const send = async (name, headers={}, options={}) => (await worker.fetch(
        new Request(origin+'/_events/'+name, {method:'POST',headers:{
            Origin:origin,'Sec-Fetch-Site':'same-origin','X-Site-Event':'1',...headers,
        },...options}),env)).status;
    for (const headers of [{DNT:'1'},{'Sec-GPC':'1'},{Origin:'https://example.org'},
        {'User-Agent':'HeadlessChrome'},{'X-Site-Event':'0'},{'Sec-Fetch-Site':'same-site'}])
        assert.equal(await send('view',headers),204);
    assert.equal(await send('engage',{}, {body:'text'}),204);
    assert.equal(await send('view?text=test'),404);
    assert.equal(await send('other'),404);
    assert.equal(await send('view',{}, {method:'GET'}),405);
    assert.deepEqual(calls,[]);
    const actions = ['view','engage','save-plugin','docs','video','download','github'];
    for (const event of actions) assert.equal(await send(event),204);
    env.EVENT_LIMIT.limit = async()=>({success:false});
    assert.equal(await send('view'),204);
    assert.deepEqual(calls,actions);
    env.EVENT_LIMIT.limit = async()=>{throw Error('offline');};
    assert.equal(await send('view'),503);
});
