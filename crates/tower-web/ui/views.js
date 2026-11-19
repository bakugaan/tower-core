/* zwerk view settings — the ⚙ panel at the right end of #top (Notion's "Ansichtseinstellungen").
   Loaded after app.js and uses its globals (h, S, M, api, pop, load, render, …). Every change edits
   S.cfg live and the view saves itself (debounced vsSave; app.js autoSave does the same for table edits). */
'use strict';
let vsPage = null;
const NCOLORS = [['default', 'Standard'], ['gray', 'Grau'], ['brown', 'Braun'], ['orange', 'Orange'], ['yellow', 'Gelb'], ['green', 'Grün'], ['blue', 'Blau'], ['purple', 'Lila'], ['pink', 'Pink'], ['red', 'Rot']];
const LAYOUTS = [['table', 'Tabelle', '▦'], ['gallery', 'Galerie', '▣'], ['list', 'Liste', '☰'], ['board', 'Board', '▥']];
const DATEK = new Set(['date', 'created', 'edited']);
const GROUPABLE = f => ['select', 'status', 'date', 'created', 'edited', 'checkbox', 'relation', 'text', 'number', 'money'].includes(f.kind) && !f.rel?.many;
const BOARDABLE = f => ['select', 'status'].includes(f.kind);

function viewSettings(anchor) {
  if (openPop?.dataset.kind === 'vs') { closePop(); return; }
  if (!curView()) return;
  vsPage = null;
  const p = pop(anchor, drawVS);
  p.dataset.kind = 'vs'; p.classList.add('vs');
  const r = anchor.getBoundingClientRect();
  p.style.left = Math.max(4, Math.min(r.right - p.offsetWidth, innerWidth - p.offsetWidth - 4)) + 'px';
}
const vsOpen = () => openPop?.dataset.kind === 'vs' ? openPop : null;
/** A setting changed: re-query (or just re-render for client-only settings), redraw, and persist the view
 *  (debounced) — panel changes save themselves like Notion's; before 0.6.5 they were lost on refresh unless
 *  "Ansicht speichern" was clicked. */
function vsApply(reload = true) {
  dirty = true; renderBarKeepPop();
  clearTimeout(vsApply.t); vsApply.t = setTimeout(vsSave, 400);
  const pr = reload ? load() : (S.data && render(), null);
  if (vsOpen()) drawVS(vsOpen());
  pr?.then(() => { const p = vsOpen(); if (p && !p.contains(document.activeElement)) drawVS(p); });
}
async function vsSave() {
  const v = curView(); if (!v || !dirty) return;
  const cfg = structuredClone(S.cfg), type = S.vtype;
  const ok = await api(`/api/views/${v.id}`, { method: 'PUT', body: { config: cfg, type } }).then(() => true).catch(fail);
  const now = curView();   // the 'views' SSE event may have replaced M.views meanwhile
  if (!ok || now?.id !== v.id) return;
  now.config = cfg; now.type = type;
  if (JSON.stringify(S.cfg) === JSON.stringify(cfg) && S.vtype === type) {
    dirty = false; renderBarKeepPop(); renderTabs();
    if (autoSave.msg) { toast(autoSave.msg); autoSave.msg = null; }
  }
}
function setOpt(k, v) { if (v) S.cfg[k] = v; else delete S.cfg[k]; }
const vsH = t => h('div', { class: 'h' }, t);
function vsToggle(label, on, set, reload = true) {
  return h('label', { class: 'vs-tog' }, h('span', { class: 'grow' }, label), h('input', { type: 'checkbox', class: 'check', checked: on, onchange: e => { set(e.target.checked); vsApply(reload); } }));
}
function vsSelect(opts, cur, set, reload = true) {
  return h('select', { class: 'inp vs-sel', onchange: e => { set(e.target.value); vsApply(reload); } }, opts.map(([v, l]) => h('option', { value: v, selected: String(cur) === String(v) }, l)));
}
function vsChoice(opts, cur, set, reload = true) {
  return h('div', { class: 'vs-choice' }, opts.map(([v, l]) => h('div', { class: `colrow ${cur === v ? 'on' : ''}`, 'data-v': v, onclick: () => { set(v); vsApply(reload); } }, h('span', { class: 'rad' }, cur === v ? '●' : '○'), l)));
}

function drawVS(p) {
  p.innerHTML = '';
  const page = VS_PAGES[vsPage];
  if (!page) { vsMain(p); return; }
  p.append(h('div', { class: 'vs-head' }, h('button', { class: 'btn sm vs-back', title: 'Zurück', onclick: () => { vsPage = null; drawVS(p); } }, '←'), h('b', {}, page[0])));
  const body = h('div', { class: 'vs-body' }); page[1](body); p.append(body);
}
function groupSummary() {
  if (S.vtype === 'board') return FLD(S.entity, S.cfg.board_by)?.label || '';
  return S.cfg.group ? FLD(S.entity, S.cfg.group.field)?.label || '' : '';
}
function vsMain(p) {
  const v = curView(); const cfg = S.cfg;
  p.append(h('div', { class: 'vs-head' }, h('b', {}, 'Ansichtseinstellungen')));
  p.append(h('input', { class: 'inp vs-name', value: v.name, title: 'Name der Ansicht', onchange: async ev => {
    const name = ev.target.value.trim(); if (!name || name === v.name) return;
    const r = await api(`/api/views/${v.id}`, { method: 'PUT', body: { name } }).catch(fail);
    if (r) { v.name = name; renderTabs(); }
  } }));
  const item = (key, icon, label, val) => h('div', { class: 'vs-item', 'data-page': key, onclick: () => { vsPage = key; drawVS(p); } },
    h('span', { class: 'ic' }, icon), h('span', { class: 'grow' }, label), h('span', { class: 'muted val' }, val ?? ''), h('span', { class: 'muted' }, '›'));
  const act = (cls, icon, label, fn) => h('div', { class: `vs-item ${cls}`, onclick: fn }, h('span', { class: 'ic' }, icon), h('span', { class: 'grow' }, label));
  const nF = countFilters(cfg.filter), nC = cfg.colors?.length || 0;
  p.append(
    item('layout', VICON[S.vtype] || '▦', 'Layout', (LAYOUTS.find(l => l[0] === S.vtype) || [0, 'Diagramm'])[1]),
    item('props', '☷', 'Eigenschaften', `${visibleCols().length} sichtbar`),
    item('filter', '⚲', 'Filter', nF ? `${nF}` : ''),
    item('sort', '⇅', 'Sortierung', cfg.sorts?.length ? `${cfg.sorts.length}` : ''),
    item('group', '▤', 'Gruppierung', groupSummary()),
    item('sub', '▥', 'Untergruppierung', cfg.sub_group ? FLD(S.entity, cfg.sub_group.field)?.label : ''),
    item('color', '◐', 'Bedingte Farbe', nC ? `${nC} Regel${nC > 1 ? 'n' : ''}` : ''),
    item('views', '☰', 'Alle Ansichten', `${viewsOf(S.entity).length}`),
    h('div', { class: 'sep' }),
    act('pin', isPinned(S.viewId) ? '★' : '☆', isPinned(S.viewId) ? 'Von Startseite entfernen' : 'Auf Startseite', () => { closePop(); const v = curView(); if (v) togglePin(v); }),
    act('dup', '⧉', 'Ansicht duplizieren', dupView),
    act('link', '🔗', 'Link zur Ansicht kopieren', copyViewLink),
    act('del danger', '🗑', 'Ansicht löschen', deleteView));
}

/* ── pages ───────────────────────────────────────────────────────────── */
function vsLayout(b) {
  const cfg = S.cfg, ek = S.entity;
  b.append(h('div', { class: 'vs-layouts' }, LAYOUTS.map(([k, l, ic]) => h('button', { class: `btn ${S.vtype === k ? 'on' : ''}`, 'data-layout': k, onclick: () => setLayout(k) }, h('span', { class: 'big' }, ic), l))));
  if (S.vtype === 'chart') b.append(h('div', { class: 'muted small' }, 'Diagramm aus Notion – wird als Tabelle angezeigt.'));
  if (['table', 'chart'].includes(S.vtype)) {
    const wrapped = f => !!cfg.wrap || (cfg.wrap_cols || []).includes(f.key);
    const cols = visibleCols();
    b.append(vsH('Text umbrechen'), h('div', { class: 'rowf' },
      h('button', { class: 'btn sm', onclick: () => { cfg.wrap = true; delete cfg.wrap_cols; vsApply(false); } }, 'Alle'),
      h('button', { class: 'btn sm', onclick: () => { cfg.wrap = false; delete cfg.wrap_cols; vsApply(false); } }, 'Keine')));
    for (const f of cols) b.append(vsToggle(f.label, wrapped(f), on => {
      // legacy `wrap: true` = every column; touching one column turns it into the per-column list
      const s = new Set(cfg.wrap ? cols.map(c => c.key) : cfg.wrap_cols || []);
      on ? s.add(f.key) : s.delete(f.key);
      cfg.wrap = false; if (s.size) cfg.wrap_cols = [...s]; else delete cfg.wrap_cols;
    }, false));
    b.append(vsH('Fixierte Spalten'), vsSelect([[0, 'Keine'], [1, '1 Spalte'], [2, '2 Spalten'], [3, '3 Spalten']], cfg.frozen ?? 1, v => { cfg.frozen = +v; }, false));
  }
  if (['gallery', 'board'].includes(S.vtype)) {
    b.append(vsH('Kartenvorschau'), vsSelect([['none', 'Keine'], ['cover', 'Titelbild'], ['content', 'Seiteninhalt']], previewMode(ek), v => { cfg.preview = v; }));
    b.append(vsH('Kartengröße'), h('div', { class: 'vs-seg' }, [['small', 'Klein'], ['medium', 'Mittel'], ['large', 'Groß']].map(([v, l]) => h('button', { class: `btn sm ${(cfg.card_size || 'medium') === v ? 'on' : ''}`, 'data-size': v, onclick: () => { cfg.card_size = v; vsApply(false); } }, l))));
    b.append(vsToggle('Bild einpassen', cfg.fit_image !== false, on => { if (on) delete S.cfg.fit_image; else S.cfg.fit_image = false; }, false));
  }
  if (S.vtype === 'board') b.append(vsH('Gruppieren nach'), vsSelect(ENT(ek).fields.filter(BOARDABLE).map(f => [f.key, f.label]), cfg.board_by, v => { cfg.board_by = v; delete cfg.hidden_groups; delete cfg.board_order; }));
  b.append(vsH('Seiten öffnen in'), vsChoice([['side', 'Seitenvorschau rechts'], ['center', 'Vorschau mittig'], ['full', 'Ganze Seite']], openMode(), v => { cfg.open_in = v; }, false));
}
function setLayout(k) {
  const cfg = S.cfg;
  S.vtype = k;
  if (k === 'board' && !cfg.board_by) cfg.board_by = ENT(S.entity).fields.find(BOARDABLE)?.key;
  if (k !== 'table' && !cfg.cover && FLD(S.entity, 'cover')) cfg.cover = 'cover';
  vsApply();
}
function vsProps(b) { b.append(h('div', { class: 'muted small' }, 'Haken = sichtbar. Ziehen oder ↑ ändert die Reihenfolge.'), colEditor(vsApply)); }
function vsFilter(b) { ensureFilterRoot(); b.append(h('div', { class: 'muted small' }, 'Gruppen lassen sich bis zu 3 Ebenen tief verschachteln.'), filterEditor(S.cfg.filter, vsApply)); }
function vsSort(b) { b.append(sortEditor(vsApply)); }

/** Keys present in the loaded rows (prop 'g' = group, 's' = sub-group), option order first. */
function keysFor(g, prop) {
  const seen = new Map();
  for (const k of groupOptionKeys(g)) seen.set(gkey(k), k);
  for (const r of S.data?.rows || []) { const k = r[prop] ?? null; if (!seen.has(gkey(k))) seen.set(gkey(k), k); }
  if (!seen.has('null')) seen.set('null', null);
  return [...seen.values()];
}
function groupVisList(keys, ck, label) {
  const cfg = S.cfg; const hid = new Set((cfg[ck] || []).map(gkey));
  const all = [...keys]; for (const k of cfg[ck] || []) if (!all.some(x => gkey(x) === gkey(k))) all.push(k);
  const box = h('div', { class: 'vs-groups' });
  box.append(h('div', { class: 'rowf' },
    h('button', { class: 'btn sm', onclick: () => { delete cfg[ck]; vsApply(false); } }, 'Alle einblenden'),
    h('button', { class: 'btn sm', onclick: () => { cfg[ck] = all; vsApply(false); } }, 'Alle ausblenden')));
  for (const k of all.slice(0, 300)) box.append(h('label', { class: 'colrow' },
    h('input', { type: 'checkbox', class: 'check', checked: !hid.has(gkey(k)), onchange: e => {
      const cur = (cfg[ck] || []).filter(x => gkey(x) !== gkey(k)); if (!e.target.checked) cur.push(k);
      if (cur.length) cfg[ck] = cur; else delete cfg[ck];
      vsApply(false);
    } }), h('span', { class: 'grow' }, label(k))));
  return box;
}
function dateAndDir(b, g, hiddenKey) {
  const f = FLD(S.entity, g.field);
  if (DATEK.has(f?.kind)) b.append(vsH('Datum gruppieren nach'), vsSelect([['day', 'Tag'], ['month', 'Monat'], ['year', 'Jahr']], ['day', 'year'].includes(g.by) ? g.by : 'month', v => { g.by = v; delete S.cfg[hiddenKey]; S.collapsed.clear(); }));
  b.append(vsH('Reihenfolge der Gruppen'), vsSelect([['asc', 'aufsteigend'], ['desc', 'absteigend']], g.dir === 'desc' ? 'desc' : 'asc', v => { g.dir = v === 'desc' ? 'desc' : null; }));
}
function vsGroup(b) {
  const cfg = S.cfg, ek = S.entity;
  if (S.vtype === 'board') {
    const bf = FLD(ek, cfg.board_by);
    b.append(vsH('Gruppieren nach'), vsSelect(ENT(ek).fields.filter(BOARDABLE).map(f => [f.key, f.label]), cfg.board_by, v => { cfg.board_by = v; delete cfg.hidden_groups; delete cfg.board_order; }));
    b.append(vsToggle('Leere Gruppen ausblenden', cfg.board_hide_empty ?? false, on => { cfg.board_hide_empty = on; }, false));
    b.append(vsToggle('Spalten einfärben', !!cfg.color_groups, on => setOpt('color_groups', on), false));
    if (bf) b.append(vsH('Sichtbare Gruppen'), groupVisList([null, ...OPTS(ek, bf.key).map(o => o.name)], 'hidden_groups', k => k == null ? h('span', { class: 'muted' }, `Ohne ${bf.label}`) : chip(ek, bf.key, k)));
    return;
  }
  const fields = ENT(ek).fields.filter(GROUPABLE);
  b.append(vsH('Gruppieren nach'), vsSelect([['', 'Keine'], ...fields.map(f => [f.key, f.label])], cfg.group?.field || '', v => {
    cfg.group = v ? { field: v, by: null, dir: null } : null;
    delete cfg.hidden_groups; delete cfg.show_empty_groups;
    if (!v || cfg.sub_group?.field === v) { delete cfg.sub_group; delete cfg.hidden_sub_groups; }
    S.collapsed.clear();
  }));
  const g = cfg.group; if (!g || !FLD(ek, g.field)) return;
  dateAndDir(b, g, 'hidden_groups');
  if (groupOptionKeys(g).length) b.append(vsToggle('Leere Gruppen ausblenden', !cfg.show_empty_groups, on => setOpt('show_empty_groups', !on), false));
  b.append(vsH('Sichtbare Gruppen'), groupVisList(keysFor(g, 'g'), 'hidden_groups', k => groupLabel(k)));
}
function vsSub(b) {
  const cfg = S.cfg, ek = S.entity; const board = S.vtype === 'board';
  if (!board && !cfg.group) { b.append(h('div', { class: 'muted small' }, 'Zuerst unter „Gruppierung“ eine Gruppe wählen.')); return; }
  b.append(h('div', { class: 'muted small' }, board ? 'Teilt das Board in Zeilen (Swimlanes).' : 'Zweite Ebene innerhalb jeder Gruppe; einzeln einklappbar.'));
  const main = board ? cfg.board_by : cfg.group.field;
  const fields = ENT(ek).fields.filter(GROUPABLE).filter(f => f.key !== main);
  b.append(vsH('Untergruppieren nach'), vsSelect([['', 'Keine'], ...fields.map(f => [f.key, f.label])], cfg.sub_group?.field || '', v => {
    if (v) cfg.sub_group = { field: v, by: null, dir: null }; else delete cfg.sub_group;
    delete cfg.hidden_sub_groups; S.collapsed.clear();
  }));
  const g = cfg.sub_group; if (!g || !FLD(ek, g.field)) return;
  dateAndDir(b, g, 'hidden_sub_groups');
  b.append(vsH('Sichtbare Untergruppen'), groupVisList(keysFor(g, 's'), 'hidden_sub_groups', k => groupLabel(k, true)));
}
function vsColor(b) {
  const cfg = S.cfg; const rules = cfg.colors || [];
  b.append(h('div', { class: 'muted small' }, 'Färbt Zeilen (Tabelle, Liste) und Karten (Galerie, Board). Die erste zutreffende Regel gilt.'));
  rules.forEach((r, i) => {
    if (!r.filter?.items) r.filter = { op: 'and', items: r.filter ? [r.filter] : [] };
    b.append(h('div', { class: `vs-rule o-${r.color} tint` },
      h('div', { class: 'rowf' }, h('b', {}, `Regel ${i + 1}`), h('span', { class: 'grow' }),
        h('select', { class: 'inp', title: 'Farbe', onchange: e => { r.color = e.target.value; vsApply(); } }, NCOLORS.map(([c, l]) => h('option', { value: c, selected: r.color === c }, l))),
        i > 0 ? h('button', { class: 'btn sm', title: 'nach oben', onclick: () => { [rules[i - 1], rules[i]] = [rules[i], rules[i - 1]]; vsApply(); } }, '↑') : null,
        h('button', { class: 'btn sm', title: 'Regel löschen', onclick: () => { rules.splice(i, 1); if (!rules.length) delete cfg.colors; vsApply(); } }, '✕')),
      filterEditor(r.filter, vsApply)));
  });
  b.append(h('button', { class: 'btn sm', 'data-act': 'add-rule', onclick: () => {
    const f0 = ENT(S.entity).fields.find(f => f.kind !== 'image');
    (cfg.colors ||= []).push({ color: 'red', filter: { op: 'and', items: [{ field: f0.key, cmp: cmpsFor(f0)[0][0], value: null }] } });
    vsApply();
  } }, '+ Farbregel'));
}
const VS_PAGES = {
  layout: ['Layout', vsLayout], props: ['Eigenschaften', vsProps], filter: ['Filter', vsFilter], sort: ['Sortierung', vsSort],
  group: ['Gruppierung', vsGroup], sub: ['Untergruppierung', vsSub], color: ['Bedingte Farbe', vsColor],
  views: ['Alle Ansichten', vsViews],
};

/** Every view of this database: drag or ↑/↓ to reorder, ✕ to delete (one undo step each). */
function vsViews(b) {
  b.append(h('div', { class: 'muted small' }, 'Ziehen oder ↑/↓ ändert die Reihenfolge der Tabs. Klick öffnet die Ansicht.'));
  const vs = viewsOf(S.entity); const ids = vs.map(v => v.id);
  const move = (i, d) => { if (!sameScope(vs[i], vs[i + d])) return; const a = [...ids]; [a[i], a[i + d]] = [a[i + d], a[i]]; orderViews(a); };
  let dragI = null;
  vs.forEach((v, i) => {
    const row = h('div', { class: `colrow vrow ${v.id === S.viewId ? 'on' : ''} ${v.owner ? 'priv' : ''}`, draggable: 'true', 'data-id': v.id },
      h('span', { class: 'grip muted' }, '⋮⋮'), h('span', { class: 'muted' }, VICON[v.type] || '▦'),
      h('span', { class: 'grow vlink', title: v.note || v.name, onclick: () => { selectEntity(S.entity, v.id); } }, v.name),
      v.owner ? h('span', { class: 'muted small', title: 'Nur für dich sichtbar' }, 'Nur für mich') : null, scopeTag(v),
      i > 0 && sameScope(v, vs[i - 1]) ? h('button', { class: 'btn sm', title: 'nach oben', onclick: () => move(i, -1) }, '↑') : null,
      i < vs.length - 1 && sameScope(v, vs[i + 1]) ? h('button', { class: 'btn sm', title: 'nach unten', onclick: () => move(i, 1) }, '↓') : null,
      v.owner || sharedCount(S.entity) > 1 ? h('button', { class: 'btn sm danger', title: 'Ansicht löschen', onclick: () => deleteView(v) }, '✕') : null);
    labelDrag(row, () => { dragI = i; });
    row.addEventListener('dragend', () => { dragI = null; b.querySelectorAll('.dropat').forEach(x => x.classList.remove('dropat')); });
    row.addEventListener('dragenter', e => { if (dragI != null) e.preventDefault(); });
    row.addEventListener('dragover', e => { if (dragI != null && dragI !== i && sameScope(vs[dragI], v)) { e.preventDefault(); row.classList.add('dropat'); } });
    row.addEventListener('dragleave', () => row.classList.remove('dropat'));
    row.addEventListener('drop', e => { e.preventDefault(); row.classList.remove('dropat'); if (dragI == null || dragI === i || !sameScope(vs[dragI], v)) return; const a = [...ids]; a.splice(i, 0, ...a.splice(dragI, 1)); dragI = null; orderViews(a); });
    b.append(row);
  });
  b.append(h('button', { class: 'btn', style: 'margin-top:8px', onclick: () => { closePop(); newView(); } }, '+ Neue Ansicht'));
}

/* ── view actions ────────────────────────────────────────────────────── */
async function dupView() {
  const v = curView(); if (!v) return;
  closePop();
  const a = await askView('Ansicht duplizieren', `${v.name} (Kopie)`, !!v.owner); if (!a) return;
  const r = await api('/api/views', { body: { entity: S.entity, name: a.name, private: a.private, type: S.vtype, config: S.cfg } }).catch(fail);
  if (!r) return; M = await api('/api/meta'); selectEntity(S.entity, r.id); toast('Ansicht dupliziert');
}
function viewLink() { return `${location.origin}/#e=${S.entity}&v=${S.viewId}`; }
function copyViewLink() {
  const url = viewLink();
  const manual = () => prompt('Link zur Ansicht:', url);
  if (navigator.clipboard?.writeText) navigator.clipboard.writeText(url).then(() => toast('Link zur Ansicht kopiert'), manual);
  else manual();
}
async function deleteView(target) {
  const v = target?.id ? target : curView(); if (!v) return;
  if (!v.owner && sharedCount(S.entity) <= 1) { toast('Die letzte Ansicht kann nicht gelöscht werden', 'err'); return; }
  if (!await ask(`Ansicht „${v.name}“ löschen?`, 'Löschen')) return;
  const r = await api(`/api/views/${v.id}`, { method: 'DELETE' }).catch(fail); if (!r) return;
  const wasCurrent = v.id === S.viewId;
  if (wasCurrent) { closePop(); localStorage.removeItem(`zw-view-${S.entity}`); }
  M.views = M.views.filter(x => x.id !== v.id);
  if (wasCurrent) selectEntity(S.entity); else { renderTabs(); const p = vsOpen(); if (p) drawVS(p); }
  pushUndo(r.batch, `Ansicht „${v.name}“ gelöscht`);
}
