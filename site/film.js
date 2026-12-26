// Some Workers Assets responses ignore Range, which prevents seeking in Safari.
// The site Worker delegates film requests here. Stream it without buffering 24 MB.
// The asset binding can omit Content-Length even when the edge adds it later.
export const filmPath = '/assets/film-v1/why-i-built-zeile.mp4';
export const filmBytes = 24162217;
export const clipPath = '/assets/v17/live.mp4';
export const clipBytes = 1458115;
const videos = new Map([[filmPath, filmBytes], [clipPath, clipBytes]]);

export function byteRange(header, length) {
    const parts = /^bytes=(\d*)-(\d*)$/i.exec(header);
    if (!parts || (!parts[1] && !parts[2])) return null;
    const start = parts[1] ? Number(parts[1]) : Math.max(0, length - Number(parts[2]));
    const end = parts[1] && parts[2] ? Math.min(Number(parts[2]), length - 1) : length - 1;
    return start > end ? [] : [start, end];
}

export default {
    async fetch(request, env) {
        const response = await env.ASSETS.fetch(request);
        const bytes = videos.get(new URL(request.url).pathname);
        if (response.status !== 200 || !bytes) return response;
        const headers = new Headers(response.headers);
        headers.set('Accept-Ranges', 'bytes');
        const size = Number(headers.get('content-length') ?? bytes);
        const validator = request.headers.get('if-range');
        const range = byteRange(request.headers.get('range'), size);
        if (request.method !== 'GET' || !range || (validator && validator !== headers.get('etag'))) {
            return new Response(response.body, {headers});
        }
        if (!range.length) {
            await response.body.cancel();
            headers.set('Content-Range', `bytes */${size}`);
            headers.delete('Content-Length');
            return new Response(null, {status: 416, headers});
        }
        const [start, end] = range;
        headers.set('Content-Range', `bytes ${start}-${end}/${size}`);
        const {readable, writable} = new FixedLengthStream(end - start + 1);
        let offset = 0;
        const slice = new TransformStream({
            transform(chunk, controller) {
                const from = Math.max(start - offset, 0);
                const to = Math.min(end + 1 - offset, chunk.length);
                if (to > from) controller.enqueue(chunk.subarray(from, to));
                offset += chunk.length;
                if (offset > end) controller.terminate();
            },
        });
        response.body.pipeThrough(slice).pipeTo(writable).catch(() => {
            // The browser cancels the previous request when the viewer seeks.
        });
        return new Response(readable, {status: 206, headers});
    },
};
