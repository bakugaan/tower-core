/* Kernel tooltip (ADR 0020): ONE styled element replacing the native HTML title tooltip everywhere, in both
   apps. One delegated title hijack turns every existing title= call site into a styled tooltip at once — none is
   rewritten (app code re-sets .title at runtime, so the hijack repeats on every hover). Spec shape:
   {kind:'action'|'object', head, key?, kbd?, src?, body?, sections?: [{icon?, head, rows: [[label, value], …]}],
    last?: {head, actor, cls, date}}
   (key = the door — entity key / module page id — whose icon the head wears, through app.js icoEl. bg: a
   background anchor — it yields to any record element under the cursor, so it names the space where there is
   no entity. at_cursor: show by the pointer position instead of above the anchor box.)
   Resolution order (ADR 0020 §3): explicit spec (el.__tip via h(…, {tip: {…}}), or data-tip-head/-kbd/-src/
   -body/-kind/-sections attributes) → nav route (§3a: an element whose data-q is {k:'module', id} asks
   zw.pages[id].tip, then zw.modules[id].tip, as tip(el, {id, token}); tipTtl on the same object = cache ms,
   0 = refetch on every show) → module provider hook zw.registerModule({…, tip: el => spec | Promise}) →
   kernel providers keyed on the element's data-q token → the hijacked legacy title string. Record provider
   (§3, live since kernel 0.8.0): a {k:'record', e, id} token whose entity declares `tip_fields` (schema in
   /api/meta, read via zw.entity) asks GET /api/rows/<e>/<id>/tip → head = record title, body = the first text
   field, one section of rows = the rest, closing line = who last changed the lane field (`last`); inside the
   current view the view's tooltip field (`?body=`) and board lane (`?track=`) shape it; an entity with empty
   tip_fields gets no record tooltip unless the view names a field (the old
   fallback is unchanged). Its answer is cached for the page's life with NO expiry; zw.tip.forget(e, id) —
   called by app.js on every SSE row event — drops it when that record changes. Kernel vocabulary only: entity / wiki / token. Plain ES, no deps, CSP-safe
   (no inline handlers). Loaded after /keys.js (uses zw.keys.display) and before /app.js. */
'use strict';
(() => {
  const SHOW = 250;            // ms resting on an anchor before the first tooltip shows
  const GRACE = 400;           // ms after a tooltip was visible in which the next one shows instantly
  const GAP = 6, EDGE = 8;     // px: gap to the anchor; clamp margin on all four viewport edges

  let tip = null, anchor = null, pending = null, timer = 0, lastShown = 0, seq = 0, ariaSet = false;
  const cache = new Map();     // resolved provider specs {v, exp}, keyed by the element's data-q token
  const get = (el, a) => el.getAttribute(a);
  let epoch = 0;               // bumped by forget(): an answer fetched before a forget is never cached
  let px = -1, py = -1, curSpec = null;   // last pointer position (client px) + the rendered spec — at_cursor placement

  function ensure() {          // the ONE singleton, created lazily on first show
    if (tip) return tip;
    tip = document.createElement('div');
    tip.id = 'zwtip';
    tip.setAttribute('role', 'tooltip');
    tip.hidden = true;
    document.body.append(tip);
    return tip;
  }

  /* ── title hijack ─────────────────────────────────────────────────────────────────────────────────── */
  // Moved on EVERY hover, not one-shot: i18n refresh and busy/pop code set .title again at runtime.
  function hijack(el) {
    const tt = get(el, 'title');
    if (tt != null) { el.dataset.tip = tt; el.removeAttribute('title'); }
    return el;
  }
  // A nav item carries no title, only its data-q token: it becomes an anchor when its module has a tip
  // provider (§3a) — items without one stay exactly as before (no anchor, no tooltip).
  const anchorOf = e => {
    if (!e.target || !e.target.closest) return null;
    const el = e.target.closest('[title],[data-tip]');
    const q = e.target.closest('[data-q]');
    if (q && (!el || el.contains(q)) && navProvider(q)) { if (el === q) hijack(q); return q; }
    const r = recordAnchor(e.target);   // the nearest record element (a value cell's row, a chip) with tip fields
    if (r && (!el || el.contains(r))) { if (el === r) hijack(r); return r; }
    // a background tip (spec bg — the board column naming its own background) yields to ANY record element
    // under the cursor: it speaks only where there is no entity, even when that entity has no record tooltip
    if (el && el.__tip && el.__tip.bg && e.target.closest('[data-q]')) return null;
    return el ? hijack(el) : null;
  };

  /* A trailing (Strg+R), (⌘+W) or (⌘[) is a shortcut → split into the kbd chip. A parenthetical with no
     modifier/key shape stays in the head text. */
  const TRAIL = /^(.*)\(\s*([^()]+?)\s*\)\s*$/;
  const SHORTCUT = /^(?:[\u2318\u2303\u21E7\u2325][+-]?[\u2318\u2303\u21E7\u2325A-Za-z0-9[\]\\;,'`./ \u2190\u2192\u2191\u2193=+-]+|(?:Strg|Ctrl|Alt|Shift|Cmd|Win|Meta)(?:\s*[+-]\s*[\u2318\u2303\u21E7\u2325A-Za-z0-9[\]\\;,'`./ \u2190\u2192\u2191\u2193=+-]+)+)$/i;
  function legacySpec(s) {
    const m = String(s).match(TRAIL);
    const kbd = m && SHORTCUT.test(m[2]) ? m[2] : null;
    return { kind: 'action', head: (kbd ? m[1] : String(s)).trim(), ...(kbd ? { kbd } : {}) };
  }

  /* kbd: either a display string, or a binding id — dotted and spaceless → rendered via the shortcut
     registry (⌘K on Mac, Strg+K / Ctrl+K per UI language), so label and key never drift. */
  const DOTTED = /^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_-]+)+$/;
  function kbdText(k) {
    if (k == null || k === '') return null;
    const s = String(k);
    if (!/\s/.test(s) && DOTTED.test(s) && window.zw && window.zw.keys) { const d = window.zw.keys.display(s); return d || s; }
    return s;
  }

  /* ── spec resolution ──────────────────────────────────────────────────────────────────────────────── */
  function attrSpec(el) {
    const d = el.dataset;
    if (d.tipHead == null && d.tipKbd == null && d.tipSrc == null && d.tipBody == null && d.tipSections == null) return null;
    let sections;
    if (d.tipSections) { try { sections = JSON.parse(d.tipSections); } catch { sections = undefined; } }
    return { kind: d.tipKind || 'action', head: d.tipHead || '', kbd: d.tipKbd, src: d.tipSrc, body: d.tipBody, sections };
  }
  function moduleTip(el) {   // first registered module whose tip hook answers for this element wins
    const ms = (window.zw && window.zw.modules) || {};
    for (const m of Object.values(ms)) {
      if (typeof m.tip !== 'function') continue;
      let s; try { s = m.tip(el); } catch { continue; }   // a throwing hook falls through, never breaks hover
      if (s != null && s !== false) return s;
    }
    return null;
  }
  function tokenOf(el) {   // the ONE data-q parser of this file → token object | null
    const raw = get(el, 'data-q');
    if (raw == null) return null;
    try { return JSON.parse(raw) || null; } catch { return null; }
  }
  // §3a nav route: {k:'module', id} → the nav route for that token. Every module token is a route: the
  // kernel card (§3d) answers even when no page/module object carries its own tip; o = null then.
  function navProvider(el) {
    const tok = tokenOf(el);
    if (!tok || tok.k !== 'module' || tok.id == null) return null;
    const z = window.zw || {};
    const o = [z.pages && z.pages[tok.id], z.modules && z.modules[tok.id]].find(o => o && typeof o.tip === 'function');
    return o ? { o, tok } : { o: null, tok };
  }
  // The current view's tooltip setting (views.js, cfg.tip_field): a record of the view's own entity asks with
  // body = that field ('' = Off; absent in the view = no parameter, the entity's tip_fields rule) and track =
  // the board's lane field (the closing "who moved it" line). S is app.js state, a global at hover time
  // (guarded: this file loads before app.js; a TDZ read is caught). null = not the view's entity.
  function viewTip(tok) {
    try {
      if (typeof S === 'undefined' || !S.cfg || !tok || tok.k !== 'record' || tok.e !== S.entity) return null;
      return { body: S.cfg.tip_field, track: S.cfg.board_by || null };
    } catch { return null; }
  }
  const tipQuery = v => {
    const p = [];
    if (v && v.body != null) p.push('body=' + encodeURIComponent(v.body));
    if (v && v.track) p.push('track=' + encodeURIComponent(v.track));
    return p.length ? '?' + p.join('&') : '';
  };
  // the schema entity of a record token when it declares tip fields or the view names a tooltip field, else null
  function tipEntity(tok) {
    if (!tok || tok.k !== 'record' || tok.e == null || tok.id == null) return null;
    const z = window.zw || {};
    const e = typeof z.entity === 'function' ? z.entity(tok.e) : null;
    if (!e) return null;
    const v = viewTip(tok);
    return (Array.isArray(e.tip_fields) && e.tip_fields.length) || (v && v.body) ? e : null;
  }
  // walk up from the hovered node to the nearest data-q element carrying a record token with tip fields; the
  // open record page's own header/body (.dh/.db) are not anchors (the record is on screen already)
  function recordAnchor(node) {
    for (let q = node.closest('[data-q]'); q; q = q.parentElement && q.parentElement.closest('[data-q]')) {
      const tok = tokenOf(q);
      if (tok && tok.k === 'record') return tipEntity(tok) && !q.matches('.dh,.db') ? q : null;
    }
    return null;
  }
  const plain = (f, v) => {   // a value as the record page reads it (app.js formatter when loaded)
    // checkbox: the tooltip WANTS a reading, so '✓ <label>' like the board group header (app.js);
    // app.js copyText is not reused — it is the CLIPBOARD formatter and copies nothing for a tick box.
    if (f && f.kind === 'checkbox') return v ? '✓ ' + f.label : '';
    const z = window.zw || {};
    if (typeof z.plainValue === 'function') { try { return z.plainValue(f, v); } catch { /* fall through */ } }
    return Array.isArray(v) ? v.map(x => (x && typeof x === 'object' ? x.t ?? '' : x)).join(', ') : String(v);
  };
  const blank = v => v == null || v === '' || v === false || (Array.isArray(v) && !v.length);
  // the closing line from the answer's `last` (newest change of the tracked field): label → value · actor · dd.mm.,
  // the actor tinted like the record history (app.js actorCls: me / the other human / a machine)
  function lastLine(last, e) {
    if (!last || !last.actor) return null;
    const f = (e.fields || []).find(x => x.key === last.field) || { kind: 'text', label: last.label };
    const ts = String(last.ts || ''), date = ts.length >= 10 ? `${ts.slice(8, 10)}.${ts.slice(5, 7)}.` : '';
    let cls = 'by-machine';
    try { if (typeof actorCls === 'function') cls = actorCls(last.actor); } catch { /* app.js not loaded */ }
    return { head: `${last.label} → ${blank(last.value) ? '—' : plain(f, last.value)}`, actor: String(last.actor), cls, date };
  }
  // Kernel providers, keyed on the element's data-q token (ADR 0020 §3): the record provider (entity + id →
  // title, body and rows from the entity's tip_fields / the view's tooltip field, closing last-change line) and
  // the wiki provider.
  function entityTip(tok) {
    const e = tipEntity(tok);
    if (!e) return null;
    return fetch(`/api/rows/${encodeURIComponent(tok.e)}/${encodeURIComponent(tok.id)}/tip${tipQuery(viewTip(tok))}`, { credentials: 'same-origin' })
      .then(r => (r.ok ? r.json() : Promise.reject(new Error(String(r.status)))))
      .then(d => {
        const fs = (d.fields || []).filter(x => !blank(x.value));
        const bi = fs.findIndex(x => x.kind === 'text');
        const fld = x => (e.fields || []).find(f => f.key === x.key) || x;
        const rows = fs.filter((_, i) => i !== bi).map(x => [x.label, plain(fld(x), x.value)]).filter(r => r[1] !== '');
        const spec = { kind: 'object', head: d.t || tok.t || '' };
        if (bi >= 0) spec.body = String(fs[bi].value);
        if (rows.length) spec.sections = [{ rows }];
        const last = lastLine(d.last, e);
        if (last) spec.last = last;
        return spec;
      });
  }
  // §3d module card (kernel nav hover): a {k:'module', id} token (nav item, corner tool) asks
  // GET /api/wiki/lead/<id> → head = the door's name, body = the first sentence of the module's lead in the docs
  // dir (modules/<id>.md, read server-side at runtime like all wiki prose; a doc edit shows without deploy).
  // The head wears the door's icon through `key` (app.js icoEl — the same image or glyph as the nav item).
  // Plain fetch, never api(): a hover must not fire a login redirect; 404/any error = no card (the caller
  // falls back to the heading). Cached per token for the page's life — the module wiki is the live view.
  function wikiTip(tok) {
    if ((tok.k !== 'module' && tok.k !== 'wiki') || tok.id == null) return null;
    const lang = window.zw?.wiki?.state?.lang === 'de' ? 'de' : 'en';
    return fetch(`/api/wiki/lead/${encodeURIComponent(tok.id)}?lang=${lang}`, { credentials: 'same-origin' })
      .then(r => (r.ok ? r.json() : null))
      .then(d => {
        if (!d || !d.body) return null;
        return { kind: 'object', key: String(tok.id).replace(/^(entity|module):/, ''), head: String(d.head || tok.t || ''), body: String(d.body) };
      })
      .catch(() => null);
  }
  function kernelTip(el) {
    const tok = tokenOf(el);
    if (!tok) return null;
    return tok.k === 'module' || tok.k === 'wiki' ? wikiTip(tok) : entityTip(tok);
  }
  // a resolved provider spec is cached (a second hover is instant) for ttl ms — unset = for the page's life,
  // 0 = never (the caller skips this); an empty answer is not cached
  function cacheProvider(s, key, ttl) {
    const ep = epoch;
    const put = v => { if (!emptySpec(v) && ep === epoch) cache.set(key, { v, exp: ttl > 0 ? Date.now() + ttl : Infinity }); };
    if (s && typeof s.then === 'function') s.then(put, () => {});
    else put(s);
  }
  // what shows when no provider answers (or one throws / rejects / answers empty): the hijacked title, else
  // a heading from data-title — never an empty box
  function fallbackSpec(el) {
    const legacy = el.dataset.tip;
    if (legacy != null && String(legacy) !== '') return legacySpec(legacy);
    const np = navProvider(el), t = np && get(el, 'data-title');   // nav items only: elsewhere v0.5.0 behaviour is kept
    return t ? { kind: 'action', head: t, key: np.tok.id } : null;
  }
  function resolve(el) {   // → spec | Promise<spec> | null, in the ADR 0020 order
    if (el.__tip) return el.__tip;
    const a = attrSpec(el); if (a) return a;
    const key0 = get(el, 'data-q');
    // the view's tooltip field / lane field change what a record answers: cache that answer under its own key
    // (token + NUL + the tip query; a data-q token never holds a NUL)
    const q = key0 != null ? tipQuery(viewTip(tokenOf(el))) : '';
    const key = q ? key0 + '\0' + q : key0;
    if (key != null && cache.has(key)) {
      const c = cache.get(key);
      if (c.exp > Date.now()) return c.v;
      cache.delete(key);
    }
    let s = null, ttl;
    const np = navProvider(el);
    if (np) {
      if (np.o) {
        ttl = np.o.tipTtl;
        try { s = np.o.tip(el, { id: np.tok.id, token: np.tok }); } catch { s = null; }
        // §3d: the module's own card keeps everything it says — the kernel lead fills only what it leaves
        // open (head = the door's name with its icon, body = the explanation, lead above the module's own body).
        if (s != null && s !== false) s = Promise.all([Promise.resolve(s), wikiTip(np.tok)]).then(([t, card]) => mergeLead(t, card));
      }
      if (s == null || s === false) s = wikiTip(np.tok);   // §3d default card for a nav without own tip
    }
    if (s == null || s === false) { ttl = undefined; s = moduleTip(el); }
    if (s == null || s === false) s = kernelTip(el);
    if (s != null && s !== false) { if (key != null && ttl !== 0) cacheProvider(s, key, ttl); return s; }
    return fallbackSpec(el);
  }
  function mergeLead(t, card) {   // §3d: module spec wins over the lead card, both bodies survive
    if (!card || t == null || t === false) return t;
    if (typeof t !== 'object') return card;
    const m = Object.assign({}, card, t);
    if (t.body && card.body) m.body = String(card.body) + '\n' + String(t.body);
    return m;
  }

  /* ── renderer ─────────────────────────────────────────────────────────────────────────────────────── */
  const mk = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.append(document.createTextNode(String(text)));
    return e;
  };
  const lines = (box, body) => { for (const l of String(body).split('\n')) box.append(mk('div', 'zwtip-b', l)); return box; };
  const row = (l, v) => { const r = mk('div', 'zwtip-row'); r.append(mk('span', 'zwtip-l', l ?? ''), mk('span', 'zwtip-v', v ?? '')); return r; };
  // the head text, after the door's icon when the spec names one (app.js icoEl; absent on pages without app.js)
  const headEl = (tag, cls, spec) => {
    const e = mk(tag, cls, spec.head ?? '');
    if (spec.key != null && typeof icoEl === 'function') e.prepend(icoEl(String(spec.key), undefined, 'dico'));
    return e;
  };
  function render(spec) {
    curSpec = spec;   // position() reads at_cursor from the spec being drawn
    ensure();
    tip.textContent = '';
    const kind = spec.kind === 'object' ? 'object' : 'action';
    tip.setAttribute('data-kind', kind);
    if (kind === 'object') {   // tt1: pale title bar, mono source line, body, icon-headed sections
      if (spec.head != null && spec.head !== '') tip.append(headEl('div', 'zwtip-t', spec));
      if (spec.src != null && spec.src !== '') tip.append(mk('div', 'zwtip-src', spec.src));
      if (spec.body != null && spec.body !== '') tip.append(lines(mk('div', 'zwtip-body'), spec.body));
      for (const s of spec.sections || []) {
        const sec = mk('div', 'zwtip-sec'), sh = mk('div', 'zwtip-sh');
        if (s.icon != null && s.icon !== '') sh.append(mk('span', 'zwtip-si', s.icon));
        if (s.head != null && s.head !== '') sh.append(document.createTextNode(String(s.head)));
        sec.append(sh);
        for (const r of s.rows || []) sec.append(row(r[0], r[1]));
        tip.append(sec);
      }
      if (spec.last) {          // closing line: label → value · actor · date (record provider)
        const l = mk('div', 'zwtip-last', `${spec.last.head} · `);
        l.append(mk('span', spec.last.cls || 'by-machine', spec.last.actor), document.createTextNode(spec.last.date ? ` · ${spec.last.date}` : ''));
        tip.append(l);
      }
    } else {                   // tt2: dark header (heading + kbd chip), divider, body
      const hd = mk('div', 'zwtip-h');
      hd.append(headEl('span', 'zwtip-hh', spec));
      const kb = kbdText(spec.kbd);
      if (kb) hd.append(mk('kbd', 'zwtip-k', kb));
      tip.append(hd);
      if (spec.body != null && spec.body !== '') tip.append(lines(mk('div', 'zwtip-body'), spec.body));
    }
  }
  const emptySpec = s => s == null || typeof s !== 'object' || !(String(s.head ?? '') !== '' || String(s.body ?? '') !== '' || (s.sections || []).length);

  /* ── show / hide ──────────────────────────────────────────────────────────────────────────────────── */
  const FOCUSABLE = /^(A|BUTTON|INPUT|SELECT|TEXTAREA|SUMMARY)$/;
  function position() {   // at_cursor specs sit by the pointer; others prefer ABOVE the anchor (Factorio style), flip below when out of room, clamp to the viewport
    const w = tip.offsetWidth, h = tip.offsetHeight;
    let top, left;
    if (curSpec && curSpec.at_cursor && px >= 0) {
      left = px + 14; top = py + 18;                             // below-right of the cursor
      if (left + w > innerWidth - EDGE) left = px - 14 - w;      // flip left at the right edge
      if (top + h > innerHeight - EDGE) top = py - 18 - h;       // flip above at the bottom edge
      left = Math.max(EDGE, left); top = Math.max(EDGE, top);
    } else {
      const r = anchor.getBoundingClientRect();
      top = r.top - GAP - h;
      if (top < EDGE) { const below = r.bottom + GAP; top = below + h > innerHeight - EDGE ? Math.max(EDGE, innerHeight - EDGE - h) : below; }
      left = r.left + r.width / 2 - w / 2;
      left = Math.min(Math.max(left, EDGE), Math.max(EDGE, innerWidth - w - EDGE));
    }
    tip.style.left = left + 'px';
    tip.style.top = top + 'px';
  }
  function paint() {   // re-measure on show only
    lastShown = Date.now();
    tip.hidden = false;
    position();
    if (!ariaSet && (FOCUSABLE.test(anchor.tagName) || anchor.hasAttribute('tabindex') || get(anchor, 'role') === 'button') && !get(anchor, 'aria-describedby')) {
      anchor.setAttribute('aria-describedby', 'zwtip');   // a pre-existing one is left alone and never removed
      ariaSet = true;
    }
  }
  function show(el) {
    pending = null;
    const raw = resolve(el);
    if (raw != null && typeof raw.then === 'function') {   // async: head now, body when it resolves
      const s = ++seq;
      const tok = tokenOf(el);
      const prov = fallbackSpec(el) || (tok && tok.k === 'record' && tok.t ? { kind: 'object', head: String(tok.t) } : { kind: 'action', head: (el.textContent || '').trim().slice(0, 120) });
      if (!prov.head) return;
      anchor = el; render(prov); paint();
      const fall = () => { const f = fallbackSpec(el); if (f) { render(f); paint(); } else hide(); };
      raw.then(v => {
        if (s !== seq || anchor !== el) return;   // stale: the pointer left, or a new anchor took its place
        if (emptySpec(v)) { fall(); return; }
        render(v); paint();
      }, () => { if (s === seq && anchor === el) fall(); });
      return;
    }
    const spec = raw == null || emptySpec(raw) ? fallbackSpec(el) : raw;
    if (spec == null || emptySpec(spec)) return;   // nothing renders for an empty spec — no empty box
    ++seq;
    anchor = el; render(spec); paint();
  }
  function hide() {
    if (ariaSet && anchor) { anchor.removeAttribute('aria-describedby'); ariaSet = false; }
    if (tip) tip.hidden = true;
    clearTimeout(timer); timer = 0; pending = null;
    anchor = null;
  }
  function schedule(el) {   // one timer; cleared on any pointer move to a different anchor
    clearTimeout(timer); timer = 0;
    pending = el;
    if (Date.now() - lastShown < GRACE) { show(el); return; }   // inside the grace window: instantly
    timer = setTimeout(() => show(el), SHOW);
  }
  // the pipette owns the cursor while armed (quickbar.js): body.q-armed + #qghost — no tooltip then
  const armed = () => document.body.classList.contains('q-armed') || !!document.getElementById('qghost');

  // the pointer position feeds at_cursor specs: recorded on every move and on entry (touch taps have no move)
  document.addEventListener('pointermove', e => { px = e.clientX; py = e.clientY; }, { passive: true });
  document.addEventListener('pointerover', e => {
    px = e.clientX; py = e.clientY;
    const el = anchorOf(e);
    if (!el) { if (anchor) hide(); return; }
    if (el === anchor || el === pending) return;   // still moving inside the same anchor
    if (armed()) { hide(); return; }
    hide();
    schedule(el);
  });
  document.addEventListener('pointerout', e => {
    const a = anchorOf(e);
    if (a !== anchor && a !== pending) return;   // not leaving the showing or waiting anchor
    if (e.relatedTarget && (anchor || pending) && (anchor || pending).contains(e.relatedTarget)) return;   // move inside it
    hide();   // also cancels a timer that had not fired yet — the tooltip must not pop up after the pointer left
  });
  document.addEventListener('focusin', e => {   // :focus-visible anchors show it too — instantly, keyboard intent
    const el = anchorOf(e);
    if (!el || armed()) return;
    let fv = true; try { fv = el.matches(':focus-visible'); } catch { /* shim/no support: show anyway */ }
    if (!fv) return;
    if (el === anchor) return;
    clearTimeout(timer); timer = 0;
    hide();
    show(el);
  });
  // Record-change invalidation (no TTL): drop every cached answer whose token names this record — the same record
  // appears under several tokens (card with cover, chip without), so match on the parsed {e, id}; the view-setting
  // variants (NUL + tip query suffix) carry the same token and go with it.
  function forget(e, id) {
    epoch++;
    for (const k of [...cache.keys()]) {
      let t; try { t = JSON.parse(k.split('\0')[0]); } catch { continue; }
      if (t && t.k === 'record' && String(t.e) === String(e) && String(t.id) === String(id)) cache.delete(k);
    }
  }
  (window.zw ||= {}).tip = { forget };
  document.addEventListener('scroll', hide, { capture: true, passive: true });
  document.addEventListener('mousedown', hide);
  document.addEventListener('dragstart', hide);
  window.addEventListener('blur', hide);
  // capture so Escape wins over open dialogs; also re-checks the pipette (Q arms while the pointer rests)
  document.addEventListener('keydown', e => { if (e.key === 'Escape' || armed()) hide(); }, { capture: true });
})();
