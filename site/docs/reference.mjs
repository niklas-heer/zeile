import {globSync} from 'node:fs';

const kinds = {host:'Host calls', functions:'Functions', records:'Records', enums:'Enums', values:'Types and constants'};
const samples = {
    timer:'editor.request_work(editor.timer("clock", 1000, 60))',
    fetch_https:'editor.fetch_https("news", "https://example.com/news.json")',
    split_row:'editor.split_row("desk", [list, detail])',
    read_workspace_file:'editor.read_workspace_file("readme", "README.md")',
};

// Show a real single-line use when possible, with a link to the full implementation.
function examples(read) {
    const uses = new Map();
    for (const file of globSync(['plugins/*.mr','examples/*/src/*.mr']).sort()) {
        if (file === 'plugins/editor.mr') continue;
        read(file).split('\n').forEach((raw,i) => {
            const line = raw.trim();
            if (line.startsWith('//') || line.length > 120 || !line.endsWith(')')) return;
            for (const match of line.matchAll(/\beditor\.(\w+)\(/g)) {
                if (!uses.has(match[1])) uses.set(match[1], {line,file,number:i+1});
            }
        });
    }
    return uses;
}

// For calls with no example in the distribution, show where the typed
// arguments go. Keep this distinct from a worked example with real values.
function callPattern(e) {
    if (!['functions','host'].includes(e.kind)) return '';
    const args = e.signature.match(/fn \w+\((.*?)\)\s*->/s)?.[1];
    if (args === undefined) throw Error('Cannot read '+e.name);
    const names = [...args.matchAll(/\b(\w+)\s*:(?!:)/g)].map(m => m[1]);
    return e.name+'('+names.join(', ')+')';
}

export function reference({data,base,blob,page,esc,link,read,code}) {
    const uses = examples(read);
    const entries = data.api.toSorted((a,b) => a.name.localeCompare(b.name,'en'));
    const address = e => 'api/'+e.kind+'/#'+e.name;
    const groups = Object.entries(kinds).map(([id,label]) => {
        const items = entries.filter(e => e.kind === id);
        const rows = [];
        const sections = items.map(e => {
            const name = e.name.slice(7);
            const access = e.access.map(a =>
                `<li><strong>${esc(a.title)}</strong> · ${esc(a.description)} (${link('api/host/#'+a.call,a.call)})</li>`).join('');
            const usage = uses.get(name);
            const snippet = samples[name] || usage?.line;
            const source = usage && !samples[name] ? `<a href="${blob}${usage.file}#L${usage.number}">${usage.file} ↗</a>` : '';
            const pattern = callPattern(e);
            const example = snippet ? `<p>Example ${source}</p>${code(snippet)}` :
                pattern ? '<p>Call pattern</p>'+code(pattern) : '';
            rows.push({title:e.name,kind:label,href:base+address(e),
                text:[e.signature,e.doc,snippet,pattern,...e.access.map(a => a.title+' '+a.description)].join(' ')});
            return `<section class="definition">
                <h2 id="${e.name}"><a href="#${e.name}">${e.name}</a></h2>
                ${e.doc ? '<p>'+esc(e.doc).replace(/`([^`]+)`/g,'<code>$1</code>')+'</p>' : ''}
                ${code(e.signature)}
                ${access ? '<h3>Permissions</h3><ul>'+access+'</ul>' : id==='functions' ? '<p>No editor calls.</p>' : ''}
                ${example}<a href="${blob}plugins/editor.mr#L${e.line}">editor.mr · line ${e.line} ↗</a>
            </section>`;
        }).join('');
        page('api/'+id+'/',label,`<h1>${label}</h1><p>${link('api/','All Morrow definitions')} · ${items.length} entries</p>${sections}`,
            'API', 'plugins/editor.mr',rows);
        return `<h2>${link('api/'+id+'/',label)}</h2><div class="symbols">${items.map(e => link(address(e),e.name)).join('')}</div>`;
    });
    page('api/', 'Morrow API', `<h1>Morrow API</h1>
        <p>Write <code>import editor</code> at the top of a Morrow file. Search for a name, field or permission to find its definition in the embedded interface.</p>
        <p>Zeile checks the calls your plugin can reach, including calls inside helpers. For example, ${link('api/functions/#editor.timer','editor.timer')} builds a request. Sending it through ${link('api/host/#editor.request_work','editor.request_work')} needs approval.</p>
        <p>Start with the ${link('learn/','counter tutorial')} or read about ${link('data-services/','file and HTTPS access')}.</p>${groups.join('')}`,
        'Reference','plugins/editor.mr');
    const choices = active => '<div class="topics">'+data.keymaps.map(k =>
        k.id===active ? '<strong>'+esc(k.label)+'</strong>' : link('keys/'+k.id+'/',k.label)).join('')+'</div>';
    const tips = `<p>Press the keys in order. A dash joins keys you hold together. <kbd>C</kbd> means Control, <kbd>S</kbd> means Shift and <kbd>ret</kbd> means Enter.</p>
        <p>Emacs and Doom use <kbd>M</kbd> for Alt and lowercase <kbd>s</kbd> for Super. The other presets use <kbd>A</kbd> for Alt and <kbd>M</kbd> for Super.</p>
        <p>Press <kbd>F6</kbd> to reach sidebar controls. See ${link('accessibility/','keyboard navigation')} for resizing and focus. Your <code>config.mr</code> can override the default keys.</p>`;
    page('keys/','Keyboard shortcuts',`<h1>Keyboard shortcuts</h1>
        <p>Pick the preset you chose on the Start Page. The tables show bindings by mode.</p>${choices()}${tips}
        ${data.keymaps.map(k=>`<h2>${link('keys/'+k.id+'/',k.label)}</h2><p>${esc(k.intro)} Starts in ${k.start} mode.</p>`).join('')}`,'Reference');
    for (const k of data.keymaps) {
        const path = 'keys/'+k.id+'/';
        const rows = [];
        const modes = new Set([k.start,...k.bindings.map(b => b[0])]);
        const tables = [...modes].map(mode => {
            const bindings = k.bindings.filter(b => b[0]===mode);
            const lines = bindings.map(([,chord,desc,cmd],n) => {
                const id = mode+'-'+n;
                rows.push({title:k.label+' · '+chord+' · '+desc,kind:'Shortcut',href:base+path+'#'+id,text:mode+' '+cmd});
                return `<tr id="${id}"><td><kbd>${esc(chord)}</kbd></td><td>${esc(desc)}<small>${esc(cmd)}</small></td></tr>`;
            });
            return `<section class="bindings"><h2>${mode}</h2><table><thead><tr><th>Keys</th><th>Command</th></tr></thead><tbody>${lines.join('')}</tbody></table></section>`;
        });
        page(path,k.label+' shortcuts',`<h1>${esc(k.label)} shortcuts</h1>${choices(k.id)}
            <p>${esc(k.intro)} Starts in ${k.start} mode.</p>${tips}
            <div class="binding-filter" hidden><label>Filter ${esc(k.label)} bindings <input type="search" id="binding" placeholder="Find keys or commands"></label> <output></output></div>
            ${tables.join('')}`,'Shortcuts',null,rows);
    }
}
