/* tower-web service worker (ADR 0048) — the kernel's only one, served as /sw.js with BUILD and SHELL filled in by
   the server (tower-web `sw_text`). Offline the app shows its last-known data, read-only.
   - zw-shell-<BUILD>: the page and every script / stylesheet / icon it loads, precached all-or-nothing, cache-first.
     A deploy changes BUILD → the browser installs this worker anew; it takes over at once and the page offers a
     reload (app.js, `controllerchange`), never forcing one.
   - zw-data: GET /api/* and the POSTs the page flags as reads (`x-zw-read: 1`, key = path + SHA-256 of the body),
     network-first and written through (2xx JSON, images and a module's own UI files — HTML / CSS / JavaScript
     fetched under /api/, e.g. a playground's assets — stamped `x-zw-at`). Unreachable server (network
     error, 502/503/504 — `tailscale serve` answers 502 when the backend is down) → the cached copy with
     `x-zw-offline: <at>`; nothing cached → 503 {offline: true}. `x-zw-swr: 1` (the page's boot reads) → the cached
     copy at once with `x-zw-stale: <at>`; the page revalidates it itself.
   - zw-img: /f/* cache-first (content-hash names, immutable), capped at IMG_MAX entries.
   Untouched: SSE (Accept: text/event-stream), login/logout, /login, /health, /d/* documents, every write. */
const BUILD = '{{BUILD}}';
const SHELL = ['{{SHELL}}'];
const SHELL_CACHE = `zw-shell-${BUILD}`, DATA = 'zw-data', IMG = 'zw-img', IMG_MAX = 3000;
const BYPASS = new Set(['/api/login', '/api/logout', '/login', '/health', '/sw.js']);
const OFFLINE_STATUS = new Set([502, 503, 504]);
let dropped = false;   // the page found no /sw.js on the server (a rollback): stop intercepting and writing caches
self.addEventListener('message', e => { if (e.data === 'drop') dropped = true; });

self.addEventListener('install', e => {
  e.waitUntil((async () => {
    const c = await caches.open(SHELL_CACHE);
    try {
      // an entry that fails or lands on the login page (expired session) fails the install: the old worker stays
      await Promise.all(SHELL.map(async u => {
        const r = await fetch(u, { cache: 'reload' });
        if (!r.ok || r.redirected) throw new Error(`precache ${u}: ${r.status}`);
        await c.put(u, r);
      }));
    } catch (err) { await caches.delete(SHELL_CACHE); throw err; }
    await self.skipWaiting();
  })());
});

self.addEventListener('activate', e => {
  e.waitUntil((async () => {
    for (const k of await caches.keys()) if (k.startsWith('zw-shell-') && k !== SHELL_CACHE) await caches.delete(k);
    await self.clients.claim();
  })());
});

self.addEventListener('fetch', e => {
  const req = e.request, url = new URL(req.url), p = url.pathname;
  if (dropped || url.origin !== location.origin || BYPASS.has(p) || p.startsWith('/d/')) return;
  if ((req.headers.get('accept') || '').includes('text/event-stream')) return;
  if (req.method === 'GET') {
    if (req.mode === 'navigate') { if (p === '/') e.respondWith(shell('/', req)); return; }
    if (p !== '/' && !url.search && SHELL.includes(p)) { e.respondWith(shell(p, req)); return; }
    if (p.startsWith('/f/')) { e.respondWith(image(e, req)); return; }
    if (p.startsWith('/api/')) e.respondWith(data(e, req, p + url.search));
    return;
  }
  if (req.method === 'POST' && req.headers.get('x-zw-read') === '1') e.respondWith(bodyHash(req).then(h => data(e, req, `${p}${url.search} ${h}`)));
});

async function shell(key, req) {
  return (await caches.match(key, { cacheName: SHELL_CACHE })) || fetch(req);
}

/** One read: network-first + write-through, or stale-first when the page asks (`x-zw-swr`). */
async function data(e, req, key) {
  const ck = `/__zw?k=${encodeURIComponent(key)}`;
  if (req.headers.get('x-zw-swr') === '1') {
    const hit = await caches.match(ck, { cacheName: DATA });
    if (hit) return copy(hit, 'x-zw-stale', hit.headers.get('x-zw-at') || '');
  }
  let r = null;
  try { r = await fetch(req); } catch { /* unreachable: fall back below */ }
  if (r && !OFFLINE_STATUS.has(r.status)) {
    if (keep(r, true)) e.waitUntil(store(DATA, ck, r.clone()));
    return r;
  }
  const hit = await caches.match(ck, { cacheName: DATA });
  if (hit) return copy(hit, 'x-zw-offline', hit.headers.get('x-zw-at') || '');
  return new Response(JSON.stringify({ error: 'offline', offline: true }), { status: 503, headers: { 'content-type': 'application/json' } });
}

let imgPuts = 0;
async function image(e, req) {
  const hit = await caches.match(req, { cacheName: IMG });
  if (hit) return hit;
  const r = await fetch(req);
  if (keep(r, false)) e.waitUntil(store(IMG, req, r.clone()).then(() => (++imgPuts % 50 ? null : trim())));
  return r;
}
async function trim() {
  const c = await caches.open(IMG), keys = await c.keys();   // insertion order: the oldest first
  for (const k of keys.slice(0, Math.max(0, keys.length - IMG_MAX))) await c.delete(k);
}

/** Cacheable: a plain same-origin 2xx (never a 401, a redirect to /login or an opaque answer) of an image, or for a
    data read also JSON or a UI file a module serves under /api/ (HTML / CSS / JavaScript), so a page that builds
    itself from such files opens offline too. */
const UI_FILE = /^(text\/(html|css|javascript)|application\/javascript)\b/;
function keep(r, data) {
  if (!r.ok || r.type !== 'basic' || r.redirected) return false;
  const ct = r.headers.get('content-type') || '';
  return ct.startsWith('image/') || (data && (ct.includes('json') || UI_FILE.test(ct)));
}

async function store(name, key, r) {
  const h = headers(r, 'x-zw-at', String(Date.now()));
  const body = await r.blob();
  if (dropped) return;
  await (await caches.open(name)).put(key, new Response(body, { status: r.status, statusText: r.statusText, headers: h }));
}

function copy(r, name, value) {
  return new Response(r.body, { status: r.status, statusText: r.statusText, headers: headers(r, name, value) });
}

/** The response's headers plus one; the body is already decoded, so its transfer encoding no longer applies. */
function headers(r, name, value) {
  const h = new Headers(r.headers);
  h.delete('content-encoding'); h.delete('content-length');
  h.set(name, value);
  return h;
}

async function bodyHash(req) {
  const d = new Uint8Array(await crypto.subtle.digest('SHA-256', await req.clone().arrayBuffer()));
  return Array.from(d, b => b.toString(16).padStart(2, '0')).join('');
}
