// The changelog page. Its text comes from docs/releases, so it can't differ
// from the notes on GitHub. changelog.json adds the titles and pictures.
import {existsSync, readFileSync} from 'node:fs';
import {JSDOM} from 'jsdom';
import {marked} from 'marked';

export const changes = JSON.parse(readFileSync(new URL('./changelog.json', import.meta.url), 'utf8'));
// These stay open. Older notes start folded to keep the page short.
const open = 3;

export function changelog({tags, read, git, esc, header, footer, repo, site}) {
    const day = tag => {
        const saved = git('for-each-ref', '--format=%(creatordate:short)', 'refs/tags/'+tag).trim();
        const date = saved || new Date().toISOString().slice(0,10);
        const text = new Intl.DateTimeFormat('en-GB', {dateStyle:'long', timeZone:'UTC'}).format(new Date(date));
        return `<time datetime="${date}">${text}</time>`;
    };
    const release = tag => `${repo}/releases/tag/${tag}`;
    const full = [];
    const early = [];
    for (const [i,tag] of tags.entries()) {
        const change = changes[tag];
        const file = `docs/releases/${tag}.md`;
        if (!change?.title && !change?.line) throw Error(`Add a title for ${tag} to site/docs/changelog.json`);
        if (change.title && !existsSync(file)) throw Error('Missing '+file);
        if (!change.title) {
            early.push(`<li id="${tag}"><a href="${release(tag)}">${tag}</a><p>${esc(change.line)}</p></li>`);
            continue;
        }
        const {intro, notes} = split(read(file), tag, repo);
        const lead = change.summary ? `<p>${esc(change.summary)}</p>` : intro;
        if (!lead) throw Error(`Add a summary for ${tag} to site/docs/changelog.json`);
        const picture = change.image ? `<a class="shot" href="${change.image}"><img src="${change.image}" alt="${esc(change.alt)}" width="1920" height="1200"${i ? ' loading="lazy"' : ''}></a>` : '';
        const links = [
            `<a href="${release(tag)}">Download ${tag}</a>`,
            `<a href="/docs/${tag}/">Docs for ${tag}</a>`,
            ...(tags[i+1] ? [`<a href="${repo}/compare/${tags[i+1]}...${tag}">All commits</a>`] : []),
        ].join('');
        full.push({tag, html:`<article id="${tag}">
<div class="when"><a href="#${tag}">${tag}</a>${day(tag)}</div>
<h2>${esc(change.title)}</h2>
<div class="lead">${lead}</div>
${picture}
<details${i < open ? ' open' : ''}><summary>Release notes<span class="sr"> for ${tag}</span></summary>
<div class="notes">${notes}</div></details>
<div class="links">${links}</div>
</article>`});
    }
    const nav = full.map(({tag}) => `<a href="#${tag}">${tag}</a>`).join('');
    return `<!doctype html>
<html lang="en"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Changelog · Zeile</title>
<meta name="description" content="What changed in each version of Zeile, with pictures and links to the guides.">
<meta name="theme-color" content="#0c0e12">
<link rel="canonical" href="${site}/changelog/">
<meta property="og:title" content="Zeile changelog">
<meta property="og:image" content="${site}/assets/morrow/social.png">
<link rel="icon" href="/assets/brand/zeile.svg">
<link rel="stylesheet" href="/style.css"><link rel="stylesheet" href="/changelog.css"></head>
<body>
<a class="skip" href="#main">Skip to content</a>${header.replace(' aria-current="page"','')}
<main id="main" class="wrap changelog">
<div class="top"><h1>Changelog</h1>
<p>What changed in each version of Zeile. <a href="/docs/#installing">Install or update Zeile</a> to get the newest one.</p></div>
<nav aria-label="Versions">${nav}<a href="#earlier">Earlier</a></nav>
<div class="entries">
${full.map(e => e.html).join('\n')}
<section id="earlier"><h2>Earlier versions</h2><ul>
${early.join('\n')}
</ul></section>
</div></main>${footer}</body></html>`;
}

// Separate the text before the first heading. The install steps stay on the
// release page, next to the downloads they describe.
function split(raw, tag, repo) {
    const root = JSDOM.fragment('<div>'+marked.parse(raw)+'</div>').firstElementChild;
    root.querySelector('h1')?.remove();
    for (const element of root.querySelectorAll('script,style,iframe,object,form')) element.remove();
    for (const a of root.querySelectorAll('a[href]')) {
        const target = a.getAttribute('href').replace(/^https:\/\/zeile\.nheer\.(?:com|io)\//, '/');
        a.setAttribute('href', /^(\/|https:)/.test(target) ? target
            : new URL(target, `${repo}/blob/${tag}/docs/releases/`).href);
    }
    const parts = {intro:'', notes:''};
    let part = 'intro';
    for (const element of [...root.children]) {
        if (element.tagName === 'H2') part = /^Install or upgrade$/.test(element.textContent) ? '' : 'notes';
        if (!part) continue;
        const level = element.tagName.match(/^H([2-5])$/)?.[1];
        parts[part] += level ? `<h${+level+1}>${element.innerHTML}</h${+level+1}>` : element.outerHTML;
    }
    return parts;
}
