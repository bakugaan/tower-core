/* tower-core resolver (ADR 0011 ladder, ADR 0016 step 3): UI element → wiki entry key {key, rec: {ek, id}|null}.
   ONE ladder for the wiki click verb (MOD + middle click) and, later, the pipette's Q:
   data-wiki › data-act › data-q › relation chip › data-f / .pk[data-fk] (+ the row or detail record) › data-href.
   wikiTrace(el) wraps it for the click verb, which must always land somewhere: the element itself (a selector
   path to quote in a prompt), the frame area it sits in (main header, sub header, …: the glossary's names) and
   the page around it (a module page, the entity view), each with the wiki keys that explain it, best first.
   Served by the app server as /resolve.js, loaded after app.js / views.js (uses their globals S, ENT, zw at call
   time) and before wiki.js. Exposed as the globals wikiRef / wikiTrace / recOf / qRef and window.zwResolve.
   No inline JS (CSP). */
'use strict';

/** A `data-q` payload (JSON {kind, entity, field, module, id}) → {key, rec} or null (not JSON / unknown kind). */
function qRef(s) {
  let p;
  try { p = JSON.parse(s); } catch { return null; }
  if (!p || typeof p !== 'object') return null;
  if (p.kind === 'record' && p.entity) return { key: `entity:${p.entity}`, rec: p.id ? { ek: p.entity, id: +p.id } : null };
  if (p.kind === 'action' && p.module && p.id) return { key: `action:${p.module}.${p.id}`, rec: null };
  if (p.kind === 'field' && p.entity && p.field) return { key: `field:${p.entity}.${p.field}`, rec: p.id ? { ek: p.entity, id: +p.id } : null };
  return null;
}
/** UI element → {key, rec: {ek, id}|null} or null. One ladder for the click verb and (later) the pipette's Q. */
function wikiRef(el) {
  if (!el || !el.closest) return null;
  const w = el.closest('[data-wiki]');
  if (w) return { key: w.dataset.wiki, rec: recOf(w.dataset.wikiRec) };
  const a = el.closest('[data-act]');
  if (a) return { key: `action:${a.dataset.act}`, rec: null };
  const q = el.closest('[data-q]');
  if (q) {
    const r = qRef(q.dataset.q);
    if (r) return r;
  }
  const chip = el.closest('.chip.rel[data-e][data-id]');
  if (chip) return { key: `entity:${chip.dataset.e}`, rec: { ek: chip.dataset.e, id: +chip.dataset.id } };
  const fe = el.closest('.pk[data-fk], [data-f]');
  if (fe) {
    const fk = fe.dataset.fk || fe.dataset.f;
    const det = fe.closest('#detail');
    if (det && S.detail) return { key: `field:${S.detail.entity}.${fk}`, rec: { ek: S.detail.entity, id: S.detail.id } };
    const tbl = fe.closest('[data-ent]');
    if (tbl && ENT(tbl.dataset.ent)) {
      const row = fe.closest('.r[data-id]');
      return { key: `field:${tbl.dataset.ent}.${fk}`, rec: row ? { ek: tbl.dataset.ent, id: +row.dataset.id } : null };
    }
  }
  const hr = el.closest('[data-href]');
  if (hr) {
    const href = hr.dataset.href || '';
    if (href.startsWith('#')) {
      const p = new URLSearchParams(href.slice(1));
      if (p.get('wiki')) return { key: p.get('wiki'), rec: recOf(p.get('rec')) };
      const ek = p.get('re') || p.get('e');
      if (ek && ENT(ek)) return { key: `entity:${ek}`, rec: p.get('row') ? { ek, id: +p.get('row') } : null };
    }
  }
  if (el.closest('#detail') && S.detail) return { key: `entity:${S.detail.entity}`, rec: { ek: S.detail.entity, id: S.detail.id } };
  return null;
}
function recOf(s) { const m = /^([a-z_]+):(\d+)$/.exec(s || ''); return m ? { ek: m[1], id: +m[2] } : null; }

/* ── the trace: what was clicked, in which area, on which page ───────────────── */
/** The app frame's areas, innermost first: [selector, name, wiki keys that explain it (best first)]. Names and
 *  term keys are the glossary's (glossary.md › UI); `page` = the area shows the current page (module page or view). */
const TRACE_AREAS = [
  ['#qs', 'Quick search', ['ui:search']],
  ['#qbar', 'Quick bar', ['ui:quickbar', 'term:quickbar']],
  ['#qghost', 'Pipette', ['ui:pipette']],
  ['#corner', 'Corner panel', ['adr:0030']],
  ['#detail', 'Detail page', ['term:detail-page', 'ui:detail']],
  ['#side', 'Main header', ['term:main-header']],
  ['#wtabs', 'Tab header', ['term:tab-header', 'ui:worktabs']],
  ['#top', 'Page header', ['term:page-header', 'ui:breadcrumbs'], 'page'],
  ['#bar', 'Sub header', ['term:sub-header'], 'page'],
  ['#selbar', 'Selection bar', ['term:rowaction'], 'page'],
  ['#view', 'Page body', [], 'page'],
];
/** Attributes that identify an element, in the order one is picked for its selector step. */
const TRACE_ATTRS = ['data-wiki', 'data-act', 'data-f', 'data-fk', 'data-e', 'data-id', 'data-gauge', 'data-k', 'data-href', 'name', 'role', 'aria-label', 'type'];
const TRACE_STATE = /^(on|open|sel|selected|hover|active|focus|zw-flash|deep|drag|over|busy|dirty)$/;
/** One selector step: tag#id, else tag.class.class[first identifying attribute]. */
function traceStep(el) {
  const tag = el.tagName.toLowerCase();
  if (el.id) return `${tag}#${el.id}`;
  const cls = [...el.classList].filter(c => !TRACE_STATE.test(c)).slice(0, 2);
  let s = tag + (cls.length ? '.' + cls.join('.') : '');
  for (const a of TRACE_ATTRS) {
    const v = el.getAttribute(a);
    if (v != null && v !== '' && v.length <= 48) { s += `[${a}="${v}"]`; break; }
  }
  return s;
}
/** The element a click means: a part of an inline SVG stands for its icon's holder; a span inside a button or
 *  a link for that control (when it is at most three levels up). */
function traceTarget(el) {
  const svg = el.closest('svg');
  if (svg?.parentElement) el = svg.parentElement;
  const c = el.closest('button, a, input, select, textarea, label, [data-href], [data-act], [data-f], [data-fk], [data-wiki], [data-gauge]');
  for (let n = el, d = 0; n && d <= 3; n = n.parentElement, d++) if (n === c) return c;
  return el;
}
/** The page the frame shows now: {name, hash, keys} (module page › entity view; Start / History / documents). */
function tracePage() {
  const hash = location.hash || '';
  if (S.start) return { name: 'Start page', hash, keys: ['ui:start'] };
  if (S.hist) return { name: 'History', hash, keys: ['ui:undo'] };
  if (S.doc) return { name: 'Document', hash, keys: [] };
  if (S.review && zw.pages[S.page]) {
    if (S.page === 'wiki') return { name: 'Wiki', hash, page: 'wiki', keys: ['ui:wiki'] };   // the wiki page (ADR 0045 §6)
    const pg = zw.pages[S.page];
    return { name: pg.title || S.page, hash, page: S.page, keys: [`module:${pg.module || S.page}`] };
  }
  if (S.entity && ENT(S.entity)) return { name: ENT(S.entity).label || S.entity, hash, keys: [`entity:${S.entity}`, 'term:entity-view', 'ui:views'] };
  return null;
}
/** A CSS selector for an element, anchored at the nearest ancestor with an id: `#view div.qw-blk > div.qw-sum >
 *  div.qw-sum1` — the last four steps as a child chain, the anchor joined by a descendant space when steps between
 *  them are left out. Valid CSS: `document.querySelector()` finds the element (or its twins in a list). */
function traceSelector(el) {
  const steps = [];
  let n = el;
  for (; n && n.nodeType === 1 && n !== document.body && !n.id; n = n.parentElement) steps.unshift(traceStep(n));
  const anchor = n && n.nodeType === 1 && n !== document.body ? traceStep(n) : '';
  if (steps.length <= 4) return [anchor, ...steps].filter(Boolean).join(' > ') || el.tagName.toLowerCase();
  return [anchor, steps.slice(-4).join(' > ')].filter(Boolean).join(' ');
}
/** Everything the click verb knows about an element: {ref (the ladder's answer or null), el: {sel, tag, text,
 *  data}, area: {name, sel, keys, page} | null, page: {name, hash, keys, page?} | null}. */
function wikiTrace(target) {
  const el = traceTarget(target);
  const raw = el.getAttribute('aria-label') || el.getAttribute('title') || el.innerText || el.value || el.getAttribute('placeholder') || '';
  const text = String(raw).replace(/\s+/g, ' ').trim();
  const data = {};
  for (const a of el.attributes) if (a.name.startsWith('data-') && a.value.length <= 80) data[a.name] = a.value;
  const ar = TRACE_AREAS.find(([sel]) => el.closest(sel));
  return {
    ref: wikiRef(target),
    el: { sel: traceSelector(el), tag: el.tagName.toLowerCase(), text: text.length > 80 ? text.slice(0, 79) + '…' : text, data },
    area: ar ? { sel: ar[0], name: ar[1], keys: ar[2], page: ar[3] === 'page' } : null,
    page: tracePage(),
  };
}

window.zwResolve = { ref: wikiRef, trace: wikiTrace, recOf, q: qRef };
