/* tower-core resolver (ADR 0011 ladder, ADR 0016 step 3): UI element → wiki entry key {key, rec: {ek, id}|null}.
   ONE ladder for the wiki click verb (MOD + middle click) and, later, the pipette's Q:
   data-wiki › data-act › data-q › relation chip › data-f / .pk[data-fk] (+ the row or detail record) › data-href.
   Served by the app server as /resolve.js, loaded after app.js / views.js (uses their globals S, ENT at call
   time) and before wiki.js. Exposed as the globals wikiRef / recOf / qRef and window.zwResolve. No inline JS (CSP). */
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

window.zwResolve = { ref: wikiRef, recOf, q: qRef };
