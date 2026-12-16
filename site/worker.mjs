import film from './film.js';

const events = new Set(['view', 'engage', 'save-plugin', 'docs', 'video', 'download', 'github']);

export default {
    async fetch(request, env) {
        const url = new URL(request.url);
        if (!url.pathname.startsWith('/_events/')) return film.fetch(request, env);
        const event = url.pathname.slice('/_events/'.length);
        if (!events.has(event) || url.search) return new Response(null, {status: 404});
        if (request.method !== 'POST') return new Response(null, {status: 405, headers: {Allow: 'POST'}});

        const h = request.headers;
        const skip = () => new Response(null, {status: 204});
        if (url.origin !== 'https://zeile.nheer.io' || h.get('Origin') !== url.origin ||
            h.get('Sec-Fetch-Site') !== 'same-origin' || h.get('X-Site-Event') !== '1' ||
            h.get('DNT') === '1' || h.get('Sec-GPC') === '1' ||
            /bot|crawler|spider|headless/i.test(h.get('User-Agent') ?? '') ||
            (request.body && h.get('Content-Length') !== '0')) return skip();

        try {
            // workerd can supply an empty stream for a zero-length POST.
            if (request.body && (await request.arrayBuffer()).byteLength) return skip();
            const {success} = await env.EVENT_LIMIT.limit({key: event});
            if (!success || await env.COUNTERS.record(event)) return skip();
        } catch {
            // The page never waits for a metric.
        }
        return new Response(null, {status: 503});
    },
};
