// Static documentation. Only the current checkout's compiler and keymaps run.
// Treat every previous tag as text, even when it contains its own build scripts.
import {execFileSync} from 'node:child_process';
import {existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {dirname, posix} from 'node:path';
import {fileURLToPath} from 'node:url';
import GithubSlugger from 'github-slugger';
import {JSDOM} from 'jsdom';
import {marked} from 'marked';
import {changelog, changes} from './changelog.mjs';
import {examples, reference} from './reference.mjs';
import {gzipSync, gunzipSync} from 'node:zlib';

process.chdir(fileURLToPath(new URL('../..', import.meta.url)));
const read = file => readFileSync(file, 'utf8');
const run = (bin, ...args) => execFileSync(bin, args, {encoding:'utf8', maxBuffer:8 << 20});
const git = (...args) => run('git', ...args);
const data = JSON.parse(run('cargo', 'run', '--quiet', '--locked', '-p', 'zeile-plugin-host',
    '--example', 'docs_reference'));
const stable = 'v' + data.version;
// Preserve the released reference without running an older compiler or using
// today's API to describe an older release.
const archive = tag => 'site/docs/archive/' + tag + '.json.gz';
const extra = {
    data, examples:[...examples(read)], counter:read('site/docs/counter.mr'),
    picker:read('plugins/zeile_files.mr'), lesson:read('site/docs/learn.html'), help:read('site/docs/help.html')
};
if (process.argv.includes('--archive')) {
    mkdirSync(dirname(archive(stable)), {recursive:true});
    writeFileSync(archive(stable), gzipSync(JSON.stringify(extra), {level:9}));
    console.log('Saved '+archive(stable));
    process.exit(0);
}
const repo = 'https://github.com/niklas-heer/zeile';
const site = 'https://zeile.nheer.io';
const template = read('site/docs/manual.html');
const header = template.match(/<header>.*?<\/header>/s)[0];
const footer = template.match(/<footer>.*?<\/footer>/s)[0];
const tags = git('tag', '--sort=-version:refname').trim().split('\n')
    .filter(tag => /^v\d+\.\d+\.\d+$/.test(tag) && tag !== stable);
if (!tags.includes('v1.0.0') || !tags.includes('v0.1.0')) {
    throw Error('Fetch the release history first with git fetch origin --tags');
}
const esc = s => String(s).replaceAll('&','&amp;').replaceAll('<','&lt;')
    .replaceAll('>','&gt;').replaceAll('"','&quot;');
const write = (url, text) => {
    const file = 'site/public' + url + (url.endsWith('/') ? 'index.html' : '');
    mkdirSync(dirname(file), {recursive:true});
    writeFileSync(file, text);
};
const groups = {
    'Start here': ['workshop','inspect','accessibility','compatibility'],
    'Set up your editor': ['environments','layout','chrome','languages','agent-studio','live'],
    'Write plugins': ['programming','modules','events','storage','data-services','sharing'],
    'Editing and languages': ['editing-layers','motions','syntax-queries','language-tools'],
    'Build interfaces': ['projections','documents','drawing','split-apps'],
    'Development': ['benchmarks'],
};
const sitemap = [];
const images = new Set();
function archivedImage(tag, path) {
    if (!/^assets\/[\w./-]+\.png$/.test(path)) throw Error('Unknown archive image: '+path);
    const hash = git('rev-parse', '--verify', tag+':'+path).trim();
    const url = '/docs/images/'+hash+'.png';
    if (!images.has(hash)) {
        write(url,execFileSync('git',['cat-file','blob',hash],{maxBuffer:8 << 20}));
        images.add(hash);
    }
    return url;
}
const versions = [stable, ...tags].map(tag => {
    const current = tag === stable;
    const files = current ? readdirSync('docs').map(f => 'docs/' + f)
        : git('ls-tree','-r','--name-only',tag,'docs','site/public/docs/index.html','site/docs/manual.html','README.md').split('\n');
    const load = path => current ? read(path) : git('show', tag + ':' + path);
    const guides = new Map();
    for (const file of files.filter(f => /^docs\/[^/]+\.md$/.test(f)).sort()) {
        const raw = load(file);
        guides.set(file.slice(5,-3), {title:raw.match(/^# (.+)$/m)?.[1] || file, raw});
    }
    const manual = current ? template : files.includes('site/docs/manual.html') ? load('site/docs/manual.html')
        : files.includes('site/public/docs/index.html') ? load('site/public/docs/index.html') : null;
    const article = manual?.match(/<article[^>]*>(.*?)<\/article>/s)?.[1];
    const resources = current ? extra : existsSync(archive(tag))
        ? JSON.parse(gunzipSync(readFileSync(archive(tag)))) : null;
    if (resources && 'v'+resources.data.version !== tag) throw Error('Wrong reference for '+tag);
    return {tag, current, guides, article, load, resources, base:'/docs/' + tag + '/'};
});
rmSync('site/public/docs', {recursive:true, force:true});
for (const version of versions) build(version);
write('/changelog/', changelog({tags:versions.map(v => v.tag), read, git, esc, header, footer, repo, site}));
write('/docs/sitemap.xml', '<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n' +
    sitemap.map(path => `  <url><loc>${site}${path}</loc></url>`).join('\n') + '\n</urlset>\n');
console.log(`Built ${versions.length} editions, ${versions[0].guides.size} current guides, ${data.api.length} API entries and ${data.keymaps.length} keymaps.`);

function build({tag, current, guides, article, load, resources, base}) {
    const definitions = new Map(resources?.data.api.map(e => [e.name,e.kind]));
    const index = [];
    const tree = repo + '/tree/' + tag + '/';
    const blob = repo + '/blob/' + tag + '/';
    const link = (path, label) => `<a href="${base}${path}">${esc(label)}</a>`;
    const code = text => `<pre><code>${esc(text)}</code></pre>`;
    const found = new Set();
    function list(title, keys) {
        const items = keys.filter(k => guides.has(k)).map(k => {
            found.add(k);
            return link(k+'/',guides.get(k).title);
        });
        return items.length ? `<section><h3>${title}</h3>${items.join('')}</section>` : '';
    }
    const catalog = Object.entries(groups).map(([title,keys]) => list(title,keys)).join('') +
        list('More guides',[...guides.keys()].filter(k => !found.has(k)));
    const mainLinks = resources ? [['learn/','First plugin'],['api/','Morrow API'],['keys/','Keyboard shortcuts'],['help/','Troubleshooting']] : [];
    const navigation = [['','Overview'], ...mainLinks, ...(catalog ? [['#guides','All guides']] : [])];

    function page(path, title, body, kind, source, customIndex) {
        const url = base + path;
        const root = JSDOM.fragment('<article>' + body + '</article>').querySelector('article');
        const slugger = new GithubSlugger();
        for (const element of root.querySelectorAll('script,style,iframe,object,form')) element.remove();
        for (const a of root.querySelectorAll('a[href],img[src]')) {
            const attr = a.tagName === 'A' ? 'href' : 'src';
            let target = a.getAttribute(attr);
            // Guides from release tags still use the original hostname.
            target = target.replace(/^https:\/\/zeile\.nheer\.(?:com|io)\//, '/');
            if (target.startsWith(blob+'docs/')) target = '/'+target.slice(blob.length);
            if (target.startsWith('/docs/#')) target = base + target.slice(6);
            if (!target.startsWith('#') && !target.startsWith('/') && !target.startsWith('https://')) {
                const relative = posix.resolve('/', dirname(source || 'README.md'),target).slice(1);
                target = (relative.startsWith('site/public/assets/') ? '/'+relative.slice(12)
                    : attr === 'src' ? archivedImage(tag,relative)
                    : (relative.split('/').at(-1).includes('.') ? blob : tree)+relative);
                if (relative.startsWith('docs/')) target = '/'+relative;
            }
            const doc = target.match(/^\/docs\/([^/#]+)\.md(#.*)?$/);
            if (doc && guides.has(doc[1])) target = base+doc[1]+'/'+(doc[2]||'');
            else if (/^\/docs\/.+\.md(#|$)/.test(target)) target = blob+target.slice(1);
            if (attr === 'src') a.setAttribute('loading','lazy');
            a.setAttribute(attr,target);
        }
        const headings = [...root.querySelectorAll('h2,h3')];
        for (const h of headings) {
            if (!h.id) h.id = slugger.slug(h.textContent) || 'section';
            if (h.parentElement.tagName === 'SECTION' && h.parentElement.id && h.parentElement.id === h.id) h.removeAttribute('id');
        }
        const anchor = h => h.id || h.parentElement.id;
        const toc = headings.filter(h => h.tagName === 'H2').map(h =>
            `<a href="#${esc(anchor(h))}">${esc(h.textContent)}</a>`).join('');
        for (const table of root.querySelectorAll('table')) {
            const box = root.ownerDocument.createElement('div');
            box.className = 'table-wrap';
            table.replaceWith(box);
            box.append(table);
        }
        if (resources) {
            for (const inline of root.querySelectorAll('code')) {
                if (inline.closest('pre,a')) continue;
                const name = inline.textContent.replace(/\(\)$/,'');
                const group = definitions.get(name);
                if (!group) continue;
                const a = root.ownerDocument.createElement('a');
                a.href = base+'api/'+group+'/#'+name;
                inline.replaceWith(a);
                a.append(inline);
            }
        }
        const summary = root.querySelector('p')?.textContent.trim().slice(0,170) || title;
        if (customIndex) index.push(...customIndex);
        else {
            // Search a heading together with its paragraphs, examples and table rows.
            let entry = {title,kind,href:url,text:''};
            index.push(entry);
            for (const el of root.querySelectorAll('h2,h3,p,pre,li,td,summary,output')) {
                if (/^H/.test(el.tagName)) {
                    entry = {title:el.textContent,kind,href:url+'#'+anchor(el),text:title};
                    index.push(entry);
                } else entry.text += ' '+el.textContent.replace(/\s+/g,' ');
            }
        }
        const options = versions.map(v => {
            const match = v.tag === tag || v.guides.has(path.slice(0,-1))
                || (v.resources && /^(learn|api|keys|help)\//.test(path));
            return `<option value="${v.base}${match ? path : ''}"${v.tag === tag ? ' selected' : ''}>${v.tag}${v.current?' latest':''}</option>`;
        }).join('');
        const nav = navigation.map(([p,t]) => `<a href="${base}${p}"${path===p?' aria-current="page"':''}>${t}</a>`).join('');
        const canonical = current && !path ? '/docs/' : url;
        const html = `<!doctype html>
<html lang="en"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>${esc(title)} · Zeile ${tag}</title>
<meta name="description" content="${esc(summary)}">
<link rel="canonical" href="${site}${canonical}">
${current ? '' : '<meta name="robots" content="noindex,follow">'}
<meta property="og:image" content="${site}/assets/morrow/social.png">
<link rel="icon" href="/assets/brand/zeile.svg">
<link rel="stylesheet" href="/style.css"><link rel="stylesheet" href="/docs.css">
<script defer src="/docs.js"></script></head>
<body class="documentation" data-base="${base}">
<a class="skip" href="#main">Skip to content</a>${header}
<div class="docs-tools"><div class="book">
<select aria-label="Documentation version" id="edition">${options}</select>
<form role="search" id="lookup" hidden><input type="search" role="combobox" aria-autocomplete="list" id="docs-search" autocomplete="off"
placeholder="Search docs…" aria-label="Search this version" aria-controls="hits" aria-expanded="false">
<kbd>/</kbd><div id="results" hidden><p role="status"></p><div id="hits" role="listbox" aria-label="Search results"></div></div></form>
</div></div>
<main id="main" class="book">
<aside><nav aria-label="Documentation">${nav}</nav>
${toc ? '<details open><summary>On this page</summary><nav aria-label="On this page">'+toc+'</nav></details>' : ''}</aside>
<div class="reader">
${current ? '' : `<div class="archive">Archived for ${tag}. <a href="/docs/">Read the latest docs</a></div>`}
<div class="crumbs">${link('','Docs')} / ${esc(kind)} ${source ? `<a href="${blob}${source}">Source ↗</a>` : ''}</div>
${root.outerHTML}
<div class="endlinks">${link('','Docs home')}<a href="/changelog/#${changes[tag].title ? tag : 'earlier'}">What changed in ${tag}</a></div>
</div></main>${footer}</body></html>`;
        write(url,html);
        if (current && !path) write('/docs/',html);
        if (current && path) sitemap.push(url);
    }
    const cards = mainLinks.map(([p,t],i) =>
        `<a href="${base}${p}"><strong>${t} →</strong>${['Build a working counter','Browse calls and permissions','Find a key in six presets','Fix common problems'][i]}</a>`).join('');
    const topics = [...(article || '').matchAll(/<section id="([^"]+)">\s*<h2>(.*?)<\/h2>/gs)]
        .map(([,id,t]) => `<a href="#${id}">${t}</a>`).join('');
    const contents = `<h1>Zeile documentation</h1>
<p>${current ? '<a href="/watch/">Watch Why I built Zeile</a> (4:35), follow the <a href="#installing">install steps</a> or <a href="#tour">try the editor</a>. The examples use the Helix keymap unless a guide says otherwise.' : 'You’re reading the manual for Zeile '+tag+'.'}</p>
${cards ? '<div class="tiles">'+cards+'</div>' : ''}
${topics ? '<div class="topics">'+topics+'</div>' : ''}
${catalog ? '<h2 id="guides">All guides</h2><div class="catalog">'+catalog+'</div>' : ''}`;
    if (article) {
        page('', 'Documentation',contents+article.slice(article.indexOf('<section')), 'Manual');
    } else {
        page('', 'Release guide',marked.parse(load('README.md')), 'Release', 'README.md');
    }
    for (const [key,{title,raw}] of guides) {
        page(key+'/',title,marked.parse(raw),'Guide','docs/'+key+'.md');
    }
    if (resources) {
        const {data,counter,picker} = resources;
        reference({data,base,blob,page,esc,link,uses:new Map(resources.examples),code});
        write(base+'learn/counter.mr',counter);
        write(base+'learn/picker.mr',picker);
        const lesson = resources.lesson.replaceAll('@base/',base)
            .replace('@counter',code(counter)).replace('@picker',code(picker));
        page('learn/', 'Build your first plugin',lesson,'Tutorial');
        page('help/','Troubleshooting',resources.help.replaceAll('@base/',base),'Help');
    }
    write(base+'search.json',JSON.stringify(index));
}
