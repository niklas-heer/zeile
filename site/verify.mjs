// Run after a deployment. Older editors cannot follow a registry redirect.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {clipBytes, clipPath, filmBytes, filmPath} from './film.js';

const current = 'https://zeile.nheer.io';
const previous = 'https://zeile.nheer.com';
const registry = readFileSync(new URL('./public/registry/v1.json', import.meta.url));
const get = (url, options) => fetch(url, {redirect:'manual', signal:AbortSignal.timeout(20000), ...options});

for (const host of [current, previous]) {
    const response = await get(host + '/registry/v1.json');
    assert.equal(response.status, 200, host);
    assert.ok(registry.equals(Buffer.from(await response.arrayBuffer())), 'Registry mismatch on ' + host);
}
for (const path of ['/', '/changelog/', '/docs/', '/docs/v1.2.0/api/', '/watch/?t=160', '/gallery/?q=a%20b&category=all']) {
    const old = await get(previous + path, {method:'HEAD'});
    assert.ok([302,308].includes(old.status), path);
    assert.equal(old.headers.get('location'), current + path);
    assert.equal((await get(current + path, {method:'HEAD'})).status, 200, path);
}
for (const [path, bytes] of [[filmPath, filmBytes], [clipPath, clipBytes]]) {
    const video = await get(current + path, {headers:{Range:'bytes=0-1'}});
    assert.equal(video.status, 206, path);
    assert.equal(video.headers.get('content-range'), 'bytes 0-1/' + bytes);
    assert.equal((await video.arrayBuffer()).byteLength, 2);
}
assert.equal((await get(current + '/missing-check/', {method:'HEAD'})).status, 404);
console.log('Verified both registries, old links, pages, video seeking and 404.');
