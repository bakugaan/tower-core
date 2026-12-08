/* App Wiki (ADR 0014, Parts 1–2) — an in-app encyclopedia modelled on Factorio's Factoriopedia.
   Loaded after app.js / views.js and uses their globals (h, $, M, S, api, openIn, ENT, MOD, MAC, TAURI, addrOf,
   copyToClipboard, COPY_SVG, toast). No inline JS (CSP). Every fact comes from the server
   (GET /api/wiki/index, GET /api/wiki/{key}[?record=<id>]), which builds it from the registry + module walk.

   Open it: 📖 in the top bar · MOD + middle click (⌘ on the Mac, Strg elsewhere) on any element · Strg/⌘+K hit
   in the group "Wiki" · the address #wiki=<key>[&rec=<entity>:<id>] through openIn() (here / tab / window).
   Modal overlay by default; "Anheften" docks it as a right side panel that follows the open record.
   Own back/forward stack (◀ ▶, Alt+←/→, ⌘[ / ⌘] on the Mac, mouse back/forward) while the wiki has focus.

   The click verb never lands on an empty wiki: wikiTrace(el) (resolve.js) gives the ladder's key, else the page
   around the element (its module, its entity view), else its frame area (main header, sub header, …); the element
   itself rides along as the card on top of the page (selector path, text, area, page, "Copy for prompt"). Every
   page carries its place in the system (server `place`: layer › repo › crate › module + glossary names).

   wikiRef(el) / wikiTrace(el) — THE resolver from a UI element to an entry key — live in tower-core's ui/resolve.js
   (served as /resolve.js, loaded before this file; global `zwResolve`). */
'use strict';

/* chrome text: English by default, German with the personal pref wiki_lang = "de" (server text comes in ?lang=) */
const WK_DE = {
  'Search': 'Suche', 'Search the wiki': 'Wiki durchsuchen', 'Depth': 'Tiefe',
  'Depth: show architecture details (tables, sources, schemas)': 'Tiefe: Architektur-Details (Tabellen, Quellen, Schemas) zeigen',
  'Pin': 'Anheften', 'Unpin': 'Lösen', 'Pin: as a side panel, follows the open record': 'Anheften: als Seitenleiste, folgt dem geöffneten Datensatz',
  'Back': 'Zurück', 'Forward': 'Vor', 'Close (Esc)': 'Schließen (Esc)', 'Key facts': 'Kenndaten', 'hits': 'Treffer',
  'coming': 'folgt', 'Comes with the next stage.': 'Kommt mit der nächsten Ausbaustufe.',
  'Pick an entry on the left — or in {app}, ': 'Links ein Element wählen — oder in {app} auf etwas ', 'on something': '',
  'Everything here is generated from the code: data model, modules, actions, jobs, MCP tools.': 'Alles hier wird aus dem Code erzeugt: Datenmodell, Module, Aktionen, Jobs, MCP-Werkzeuge.',
  'No entry for': 'Kein Eintrag für', 'Opened from ': 'Geöffnet von ', 'To the record': 'Zum Datensatz', 'Version': 'Version', 'Copy': 'Kopieren',
  'Language: English / German (remembered per user)': 'Sprache: Englisch / Deutsch (je Benutzer gemerkt)',
  'Clicked': 'Geklickt', 'Copy for prompt': 'Für Prompt kopieren', 'Copy a reference to this element for a prompt': 'Verweis auf dieses Element für einen Prompt kopieren',
  'Reference copied': 'Verweis kopiert', 'in': 'in', 'page': 'Seite', 'Glossary': 'Glossar', 'Kind': 'Art', 'Element': 'Element',
  'No wiki entry explains this element yet.': 'Noch kein Wiki-Eintrag erklärt dieses Element.',
};
const WT_ = s => (WK.lang === 'de' && WK_DE[s] != null ? WK_DE[s] : s);
const WK = {
  el: null, open: false, pinned: false, deep: true, lang: 'en', idx: null, cats: [], cat: null, q: '',
  hist: [], at: -1, page: null, seq: 0, restoreHash: null,
};

/* resolver: wikiRef(el) / recOf(s) come from /resolve.js (tower-core, loaded before this file) */
const wikiAddr = (key, rec) => `#wiki=${key}` + (rec ? `&rec=${rec.ek}:${rec.id}` : '');
/** The entity a key belongs to (entity:/field:/rel:), for carrying the record along. */
const keyEntity = key => (/^(?:entity:([a-z_]+)$|(?:field|rel):([a-z_]+)\.)/.exec(key) || []).slice(1).find(Boolean) || null;

/* ── the click verb: MOD + middle click ──────────────────────────────── */
const wikiMod = e => MAC ? e.metaKey : e.ctrlKey;
document.addEventListener('mousedown', e => { if (e.button === 1 && wikiMod(e)) e.preventDefault(); }, true);   // no autoscroll / paste
document.addEventListener('auxclick', e => {
  if (e.button !== 1 || !wikiMod(e)) return;
  e.preventDefault(); e.stopImmediatePropagation();
  wikiExplain(e.target);
}, true);
const wikiHas = k => !!k && !!WK.idx?.some(e => e.key === k);
/** Explain an element (click verb, right-click „Im Wiki erklären“): the ladder's entry, else the page around it,
 *  else its frame area — and the element card on top. Nothing explains it → the element page (card only). */
async function wikiExplain(target) {
  const tr = wikiTrace(target);
  if (tr.ref) return wikiOpen(tr.ref.key, tr.ref.rec, true, tr);
  await wikiIndex().catch(() => {});
  return wikiOpen(traceKeys(tr).find(wikiHas) || '', null, true, tr);
}
/** Candidate keys of a trace, best first: in the page body or its headers the page (its module or entity) and
 *  then the area; in any other area the area alone. */
function traceKeys(tr) {
  const page = tr.area?.page && tr.page ? tr.page.keys.map(pageModule) : [];
  return [...page, ...(tr.area?.keys || [])];
}
/** `module:<page id>` → the module owning that page: as declared (zw.pages[id].module), else the longest module
 *  id the page id starts with (`mediaqueue` → `media`). */
function pageModule(k) {
  if (!k.startsWith('module:') || wikiHas(k)) return k;
  const id = k.slice(7);
  const m = (WK.idx || []).filter(e => e.key.startsWith('module:') && id.startsWith(e.key.slice(7))).sort((a, b) => b.key.length - a.key.length)[0];
  return m ? m.key : k;
}
/* plain click on a "→ Wiki" link (Alt-View) or a wiki slot outside the window */
document.addEventListener('click', e => {
  if (e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey) return;
  const a = e.target.closest('.xr-wiki[data-wiki]'); if (!a) return;
  e.preventDefault(); e.stopPropagation();
  wikiOpen(a.dataset.wiki, recOf(a.dataset.wikiRec));
}, true);

/* ── data ────────────────────────────────────────────────────────────── */
async function wikiIndex() {
  if (!WK.idx) {
    const r = await api(`/api/wiki/index?lang=${WK.lang}`);
    WK.idx = r.entries; WK.cats = r.categories;
    // first tab with entries leads (Anleitungen when the app docs have guides, else Daten)
    WK.cat ||= (WK.cats.find(c => WK.idx.some(e => e.category === c.id)) || { id: 'data' }).id;
  }
  return WK.idx;
}
/** Search the index (Strg/⌘+K group "Wiki" and the wiki's own search): names, keys, subgroups. */
async function wikiSearch(q, n = 8) {
  const ql = q.trim().toLowerCase(); if (ql.length < 2) return [];
  const idx = await wikiIndex().catch(() => []);
  const score = e => { const nm = e.name.toLowerCase(), k = e.key.toLowerCase(); return nm === ql ? 0 : nm.startsWith(ql) ? 1 : nm.includes(ql) ? 2 : k.includes(ql) ? 3 : e.subgroup.toLowerCase().includes(ql) ? 4 : 9; };
  return idx.map(e => [score(e), e]).filter(x => x[0] < 9).sort((a, b) => a[0] - b[0]).slice(0, n).map(x => x[1]);
}

/* ── window ──────────────────────────────────────────────────────────── */
function wikiBuild() {
  if (WK.el) return WK.el;
  WK.deep = M.me?.prefs?.wiki_depth ?? true;
  WK.lang = M.me?.prefs?.wiki_lang === 'de' ? 'de' : 'en';
  const search = h('input', { class: 'inp wk-q', placeholder: WT_('Search'), autocomplete: 'off', 'aria-label': WT_('Search the wiki') });
  search.addEventListener('input', () => { WK.q = search.value.trim(); wikiGrid(); });
  search.addEventListener('keydown', e => { if (e.key === 'Escape' && search.value) { e.stopPropagation(); search.value = ''; WK.q = ''; wikiGrid(); } });
  const bar = h('div', { class: 'wk-bar' },
    h('span', { class: 'wk-t' }, icoEl('wiki', undefined, 'dico'), 'Wiki'), search,
    h('button', { class: 'btn sm wk-deep', type: 'button', title: WT_('Depth: show architecture details (tables, sources, schemas)'), onclick: wikiToggleDeep }, WT_('Depth')),
    h('button', { class: 'btn sm wk-lang', type: 'button', title: WT_('Language: English / German (remembered per user)'), onclick: wikiToggleLang }, WK.lang.toUpperCase()),
    h('button', { class: 'btn sm wk-pin', type: 'button', title: WT_('Pin: as a side panel, follows the open record'), onclick: () => wikiPin(!WK.pinned) }, WT_('Pin')),
    h('button', { class: 'btn sm wk-back', type: 'button', title: `${WT_('Back')} (${MAC ? '⌘[ / ⌘⌥5' : 'Alt+←'})`, onclick: () => wikiStep(-1) }, '◀'),
    h('button', { class: 'btn sm wk-fwd', type: 'button', title: `${WT_('Forward')} (${MAC ? '⌘] / ⌘⌥6' : 'Alt+→'})`, onclick: () => wikiStep(1) }, '▶'),
    h('button', { class: 'btn sm wk-x', type: 'button', title: WT_('Close (Esc)'), onclick: wikiClose }, '✕'));
  const win = h('div', { class: 'wk', role: 'dialog', 'aria-label': 'Wiki', tabindex: '-1' }, bar,
    h('div', { class: 'wk-main' }, h('div', { class: 'wk-left' }, h('div', { class: 'wk-tabs' }), h('div', { class: 'wk-grid' })), h('div', { class: 'wk-page' })));
  const back = h('div', { id: 'wiki' }, win);
  back.addEventListener('mousedown', e => { if (e.target === back && S.win?.kind !== 'wiki') wikiClose(); });
  win.addEventListener('mouseup', e => { if (e.button === 3 || e.button === 4) { e.preventDefault(); wikiStep(e.button === 3 ? -1 : 1); } });
  win.addEventListener('click', e => {
    if (e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey) return;   // modifier clicks: tab / window via data-href
    const o = e.target.closest('.wk-open[data-open]');
    if (o && win.contains(o)) { e.preventDefault(); if (!wikiKeep()) wikiClose(); openIn(o.dataset.open, wikiHere()); return; }   // [[open:]] = Ausprobieren
    const s = e.target.closest('[data-wiki]'); if (!s || !win.contains(s)) return;
    e.preventDefault();
    wikiGo(s.dataset.wiki, recOf(s.dataset.wikiRec) || carryRec(s.dataset.wiki));
  });
  document.body.append(back);
  WK.el = back;
  wikiPaintBar();
  return back;
}
/** Moving to another page keeps the open record when it belongs to that page's entity. */
function carryRec(key) { const r = WK.page?.rec; return r && keyEntity(key) === r.ek ? r : null; }
function wikiPaintBar() {
  const w = WK.el; if (!w) return;
  $('.wk', w).classList.toggle('deep-on', WK.deep);
  $('.wk-deep', w).classList.toggle('on', WK.deep); $('.wk-deep', w).setAttribute('aria-pressed', String(WK.deep));
  $('.wk-pin', w).classList.toggle('on', WK.pinned); $('.wk-pin', w).textContent = WT_(WK.pinned ? 'Unpin' : 'Pin');
  $('.wk-lang', w).textContent = WK.lang.toUpperCase();
  $('.wk-back', w).disabled = WK.at <= 0;
  $('.wk-fwd', w).disabled = WK.at >= WK.hist.length - 1;
}
function wikiToggleDeep() {
  WK.deep = !WK.deep; wikiPaintBar();
  ((M.me ||= {}).prefs ||= {}).wiki_depth = WK.deep;
  api('/api/prefs/wiki_depth', { method: 'PUT', body: WK.deep }).catch(() => {});
}
/** EN ⇄ DE: personal pref wiki_lang; re-chrome the window and re-fetch index + current page in the new language. */
function wikiToggleLang() {
  WK.lang = WK.lang === 'de' ? 'en' : 'de';
  ((M.me ||= {}).prefs ||= {}).wiki_lang = WK.lang;
  api('/api/prefs/wiki_lang', { method: 'PUT', body: WK.lang }).catch(() => {});
  const wasOpen = WK.open, cur = WK.hist[WK.at];
  WK.el?.remove(); WK.el = null; WK.idx = null;
  if (!wasOpen) return;
  WK.open = false; wikiBuild(); WK.lang = M.me.prefs.wiki_lang;
  WK.el.classList.toggle('pinned', WK.pinned);
  if (cur) wikiOpen(cur.key, cur.rec, false, cur.trace); else wikiOpen(null);
}
function wikiPin(on) {
  WK.pinned = on;
  WK.el?.classList.toggle('pinned', on);
  document.body.classList.toggle('wiki-pinned', on && WK.open);
  wikiPaintBar();
  if (on && S.detail) wikiFollow(S.detail.entity, S.detail.id);
}

/** Open the wiki: `key` = an entry (null = the index on the last category; '' with a trace = the element page),
 *  `rec` = the record it was opened from, `trace` = the clicked element (wikiTrace) for the card on top. */
async function wikiOpen(key, rec = null, push = true, trace = null) {
  wikiBuild();
  if (!WK.open) {
    WK.open = true; WK.el.classList.add('open');
    document.body.classList.toggle('wiki-pinned', WK.pinned);
  }
  await wikiIndex().catch(e => toast('Wiki: ' + e.message, 'warn'));
  if (key || trace) await wikiGo(key || '', rec, push, trace);
  else { wikiTabs(); wikiGrid(); if (!WK.page) wikiEmpty(); }
  if (!WK.pinned) $('.wk', WK.el).focus({ preventScroll: true });
}
/** Wiki window (0.8.1, S.win.kind 'wiki', ADR 0029): the wiki IS the window — leaving it for a record/page never closes it. */
const wikiKeep = () => WK.pinned || S.win?.kind === 'wiki';
const wikiHere = () => S.win?.kind === 'wiki' ? 'window' : 'here';   // a wiki window opens records/pages in their own window
function wikiClose() {
  if (S.win?.kind === 'wiki') { closeRecWin(); return; }   // ✕ / Esc in a wiki window close the window
  if (!WK.open) return;
  WK.open = false; WK.el.classList.remove('open'); document.body.classList.remove('wiki-pinned');
  if (/(^#|&)wiki=/.test(location.hash)) history.replaceState(null, '', WK.restoreHash && !/wiki=/.test(WK.restoreHash) ? WK.restoreHash : baseHash());
  WK.restoreHash = null;
}
async function wikiGo(key, rec = null, push = true, trace = null) {
  if (push) {
    WK.hist = WK.hist.slice(0, WK.at + 1);
    const cur = WK.hist[WK.at];
    if (trace || !cur || cur.key !== key || cur.rec?.id !== rec?.id) { WK.hist.push({ key, rec, trace }); if (WK.hist.length > 100) WK.hist.shift(); }
    WK.at = WK.hist.length - 1;
  }
  const seq = ++WK.seq;
  if (!key) {   // nothing explains the element: its card is the page
    WK.page = { key: '', name: trace.el.text || trace.el.tag, icon: '⌖', kinds: [WT_('Element')], sections: [], none: true };
    wikiTabs(); wikiGrid(); wikiPage(WK.page, trace); wikiPaintBar();
    return;
  }
  const withRec = rec && keyEntity(key) === rec.ek;
  let p;
  try { p = await api(`/api/wiki/${encodeURIComponent(key)}?lang=${WK.lang}${withRec ? `&record=${rec.id}` : ''}`); }
  catch (e) { if (seq === WK.seq) wikiMissing(key, e); return; }
  if (seq !== WK.seq) return;
  p.rec = withRec && p.record ? rec : null;
  WK.page = p;
  if (S.win?.kind === 'wiki') document.title = `Wiki · ${p.name} · ${M.app?.name || ''}`;
  if (p.category && !WK.q) WK.cat = p.category;
  wikiTabs(); wikiGrid(); wikiPage(p, trace); wikiPaintBar();
}
function wikiStep(d) {
  const n = WK.at + d; if (n < 0 || n >= WK.hist.length) return;
  WK.at = n; const x = WK.hist[n]; wikiGo(x.key, x.rec, false, x.trace);
}
/** Pinned: the panel follows the record opened in the app (a field page stays a field page of the new record). */
function wikiFollow(ek, id) {
  if (!WK.open || !WK.pinned || !ENT(ek)) return;
  const cur = WK.page?.key || '';
  const key = keyEntity(cur) === ek && !cur.startsWith('rel:') ? cur : `entity:${ek}`;
  if (WK.page?.rec?.ek === ek && WK.page.rec.id === id && key === cur) return;
  wikiGo(key, { ek, id });
}

/* ── left: category tabs + slot grid (one row per subgroup) ──────────── */
function wikiTabs() {
  const t = $('.wk-tabs', WK.el); t.replaceChildren();
  for (const c of WK.cats) {
    const n = (WK.idx || []).filter(e => e.category === c.id).length;
    t.append(h('button', { class: `wk-tab ${c.id === WK.cat && !WK.q ? 'on' : ''}`, type: 'button', disabled: !n, title: n ? `${c.label} (${n})` : `${c.label} — ${WT_('coming')}`, onclick: () => { WK.cat = c.id; WK.q = ''; $('.wk-q', WK.el).value = ''; wikiTabs(); wikiGrid(); } }, c.label));
  }
}
function wikiGrid() {
  const g = $('.wk-grid', WK.el); g.replaceChildren();
  const list = WK.q ? null : (WK.idx || []).filter(e => e.category === WK.cat);
  if (WK.q) {
    const ql = WK.q.toLowerCase();
    const hits = (WK.idx || []).filter(e => e.name.toLowerCase().includes(ql) || e.key.toLowerCase().includes(ql));
    g.append(wikiRow(`${hits.length} ${WT_('hits')}`, hits.slice(0, 120)));
    $$('.wk-tab', WK.el).forEach(b => b.classList.remove('on'));
    return;
  }
  if (WK.cat === 'guides') {   // Anleitungen: a numbered list, read top to bottom (ADR 0014 §3a)
    g.append(h('ol', { class: 'wk-guides' }, list.map(e => h('li', {}, h('button', { class: `wk-slot wk-guide ${WK.page?.key === e.key ? 'on' : ''}`, type: 'button', 'data-wiki': e.key, 'data-href': wikiAddr(e.key), 'data-title': `Wiki: ${e.name}`, title: e.key }, h('span', { class: 'wk-nm' }, e.name))))));
    return;
  }
  const groups = new Map();
  for (const e of list) { if (!groups.has(e.subgroup)) groups.set(e.subgroup, []); groups.get(e.subgroup).push(e); }
  for (const [sg, es] of groups) g.append(wikiRow(sg, es));
  if (!list.length) g.append(h('div', { class: 'muted pad' }, WT_('Comes with the next stage.')));
}
/** The icon of a wiki entry: an entity's or module's entry wears that door's icon (app.js icoEl — the header bar's
 *  image when it has one, else the entry's own glyph); any other entry its own glyph. */
const wkIc = (ref, icon, cls) => { const k = wikiDoor(ref); return k ? icoEl(k, icon || undefined, cls) : h('span', { class: cls }, icon || ''); };
function wikiRow(label, es) {
  return h('div', { class: 'wk-row' }, h('div', { class: 'wk-sg' }, label),
    h('div', { class: 'wk-slots' }, es.map(e => h('button', { class: `wk-slot ${WK.page?.key === e.key ? 'on' : ''}`, type: 'button', 'data-wiki': e.key, 'data-href': wikiAddr(e.key), 'data-title': `Wiki: ${e.name}`, title: `${e.name}\n${e.key}` },
      wkIc(e.key, e.icon, 'wk-ic'), h('span', { class: 'wk-nm' }, e.name)))));
}

/* ── right: the page ─────────────────────────────────────────────────── */
function wikiEmpty() {
  $('.wk-page', WK.el).replaceChildren(h('div', { class: 'wk-empty' },
    icoEl('wiki', undefined, 'wk-big'), h('div', {}, WT_('Pick an entry on the left — or in {app}, ').replace('{app}', M?.app?.name || ''), h('b', {}, `${MOD}+${WK.lang === 'de' ? 'Mittelklick' : 'middle click'}`), WK.lang === 'de' ? '.' : ' on something.'),
    h('div', { class: 'muted' }, WT_('Everything here is generated from the code: data model, modules, actions, jobs, MCP tools.'))));
}
function wikiMissing(key, e) {
  $('.wk-page', WK.el).replaceChildren(h('div', { class: 'wk-empty' }, h('div', {}, `${WT_('No entry for')} ${key}`), h('div', { class: 'muted' }, String(e?.message || ''))));
}
function wikiSlot(it) {
  return h('div', { class: `wk-it slot ${it.deep ? 'deep' : ''}`, 'data-wiki': it.ref, 'data-href': wikiAddr(it.ref, carryRec(it.ref)), 'data-title': `Wiki: ${it.name}`, title: it.ref },
    wkIc(it.ref, it.icon || '•', 'wk-ic'), h('span', { class: 'wk-nm' }, it.name), it.note ? h('span', { class: 'wk-note' }, it.note) : null,
    it.value != null ? h('span', { class: 'wk-val', title: it.value }, it.value) : null);
}
function wikiItem(it) {
  if (it.ref) return wikiSlot(it);
  // prose (Hintergrund / Anleitung): HTML sanitised on the server (tower_core::wiki_docs::render — no raw HTML, no scripts)
  if (it.html != null) return h('div', { class: 'wk-it prose' }, h('div', { class: 'wk-prose', html: it.html }), it.name ? h('div', { class: 'wk-src deep mono' }, it.name) : null);
  if (it.code != null) {
    return h('div', { class: `wk-it code ${it.deep ? 'deep' : ''}` }, h('div', { class: 'wk-nm' }, it.name),
      h('div', { class: 'wk-code' }, h('pre', {}, it.code), h('button', { class: 'pcopy', type: 'button', title: WT_('Copy'), html: COPY_SVG, onclick: () => copyToClipboard(it.code) })));
  }
  return h('div', { class: `wk-it line ${it.deep ? 'deep' : ''}` }, h('span', { class: 'wk-nm' }, it.name), it.note ? h('span', { class: 'wk-note' }, it.note) : null);
}
/** A wiki link inside the page (a crumb, a glossary name, a card link): plain text when no such page exists. */
function wikiLink(k, label, cls = '', title = '') {
  if (!k || (WK.idx && !wikiHas(k))) return h('span', { class: cls, title: title || null }, label);
  return h('a', { class: `wk-ln ${cls}`, 'data-wiki': k, 'data-href': wikiAddr(k), href: wikiAddr(k), title: title || k }, label);
}
/** The card of the clicked element (wikiTrace): its own selector step + text, the full selector path, the area
 *  and page it sits in (as wiki links when they have a page) and "Copy for prompt". */
function wikiCard(tr, p) {
  const sel = tr.el.sel, last = sel.split(' > ').pop();
  const areaKey = (tr.area?.keys || []).find(wikiHas), pageKey = (tr.page?.keys || []).map(pageModule).find(wikiHas);
  const where = nn([
    tr.area ? wikiLink(areaKey, tr.area.name, 'wk-el-a', tr.area.sel) : null,
    tr.page && tr.area?.page ? h('span', { class: 'muted' }, ` · ${WT_('page')} `) : null,
    tr.page && tr.area?.page ? wikiLink(pageKey, tr.page.name, 'wk-el-a', tr.page.hash) : null,
  ]);
  return h('div', { class: 'wk-el' },
    h('div', { class: 'wk-el-h' }, h('span', { class: 'wk-el-t' }, WT_('Clicked')), h('code', { class: 'wk-el-s' }, last),
      tr.el.text ? h('span', { class: 'wk-el-x' }, `“${tr.el.text}”`) : null,
      h('button', { class: 'btn sm wk-el-copy', type: 'button', title: WT_('Copy a reference to this element for a prompt'), onclick: () => copyToClipboard(traceText(tr, p), WT_('Reference copied')) }, WT_('Copy for prompt'))),
    sel !== last ? h('div', { class: 'wk-el-p mono' }, sel) : null,
    where.length ? h('div', { class: 'wk-el-w' }, h('span', { class: 'muted' }, `${WT_('in')} `), ...where) : null,
    p.none ? h('div', { class: 'wk-el-w muted' }, WT_('No wiki entry explains this element yet.')) : null);
}
/** The element as plain text to paste into a prompt: app + address, selector + text, extra data-*, area/page,
 *  and the wiki entry it resolved to with its place in the system. */
function traceText(tr, p) {
  const L = [`${M.app?.name || ''} ${M.app_version || ''} · ${tr.page?.hash || location.hash || '#'}`.trim()];
  L.push(`element: ${tr.el.sel}${tr.el.text ? ` "${tr.el.text}"` : ''}`);
  const extra = Object.entries(tr.el.data).filter(([k, v]) => !tr.el.sel.includes(`[${k}="${v}"]`)).map(([k, v]) => `${k}="${v}"`);
  if (extra.length) L.push(`attributes: ${extra.join(' ')}`);
  const w = nn([tr.area && `${tr.area.name} (${tr.area.sel})`, tr.page && tr.area?.page && `page ${tr.page.name}`]);
  if (w.length) L.push(`area: ${w.join(' · ')}`);
  if (p?.key) L.push(`wiki: ${p.key} (${p.name})${p.place ? ` — ${p.place.crumbs.map(c => c.name).join(' › ')}` : ''}`);
  return L.join('\n');
}
/** Where the entry lives (server `place`): layer › repo › crate › module, how that layer relates to the rest, and
 *  what the glossary calls this thing (and its kind). */
function wikiPlace(pl) {
  const crumbs = pl.crumbs.flatMap((c, i) => [i ? h('span', { class: 'wk-sep' }, '›') : null, wikiLink(c.ref, [c.icon ? wkIc(c.ref, c.icon, 'dico') : null, c.name], 'wk-cr', c.title)]);
  return h('div', { class: `wk-place layer-${pl.layer}` },
    h('div', { class: 'wk-crumbs' }, ...nn(crumbs)),
    pl.note ? h('div', { class: 'wk-pnote' }, pl.note) : null,
    ...(pl.terms || []).map(t => h('div', { class: 'wk-term' }, h('span', { class: 'wk-tl' }, WT_(t.kind ? 'Kind' : 'Glossary')), wikiLink(t.ref, t.name, 'wk-tn'), t.note ? h('span', { class: 'wk-tx' }, ` — ${t.note}`) : null)));
}
function wikiPage(p, trace = null) {
  const box = $('.wk-page', WK.el);
  const rec = p.record;
  box.replaceChildren(...nn([   // replaceChildren (unlike h) would print a null as text
    trace ? wikiCard(trace, p) : null,
    h('div', { class: 'wk-head', 'data-q': p.none ? null : qPay(wikiPay(p.key, p.name)) }, wkIc(p.key, p.icon, 'wk-hic'), h('div', {},
      h('div', { class: 'wk-name' }, p.name, h('span', { class: 'wk-kinds' }, ` (${(p.kinds || []).join('/')})`)),
      h('div', { class: 'wk-key mono' }, p.none ? trace.el.tag : p.key))),
    p.place ? wikiPlace(p.place) : null,
    rec ? h('div', { class: 'wk-rec' }, WT_('Opened from '), h('span', { class: 'chip', 'data-href': addrOf(rec.entity, rec.id), 'data-title': rec.title || '', title: WT_('To the record'), onclick: () => { if (!wikiKeep()) wikiClose(); openIn(addrOf(rec.entity, rec.id), wikiHere()); } }, ENT(rec.entity) ? icoEl(rec.entity, undefined, 'dico') : null, rec.title || '#' + rec.id), h('span', { class: 'muted' }, ` · id ${rec.id} · ${WT_('Version')} ${rec.version}`)) : null,
    p.stats?.length ? h('div', { class: 'wk-stats' }, h('div', { class: 'wk-sh' }, WT_('Key facts')), h('dl', {}, p.stats.flatMap(s => [h('dt', { class: s.deep ? 'deep' : '' }, s.label), h('dd', { class: s.deep ? 'deep mono' : '' }, String(s.value))]))) : null,
    ...(p.sections || []).map(s => h('section', { class: `wk-sec wk-${s.id} ${s.items.every(i => i.deep) ? 'deep' : ''}` }, h('h3', {}, s.title), h('div', { class: 'wk-items' }, s.items.map(wikiItem))))]));
  box.scrollTop = 0;
  $$('.wk-slot', WK.el).forEach(b => b.classList.toggle('on', b.dataset.wiki === p.key));
  $('.wk-slot.on', WK.el)?.scrollIntoView({ block: 'nearest' });
}

/* ── keys: Esc, own history while the wiki has focus ─────────────────── */
document.addEventListener('keydown', e => {
  if (!WK.open) return;
  const inWiki = !WK.pinned || WK.el.contains(document.activeElement);
  if (!inWiki) return;
  // Mac: ⌘[ / ⌘] by character (US), by key position (BracketLeft/Right) or as ⌘⌥5 / ⌘⌥6 (German layout) — as app.js nav.*_mac
  const macDir = !e.metaKey ? 0 : (!e.altKey && e.key === '[') || e.code === 'BracketLeft' || (e.altKey && e.code === 'Digit5') ? -1
    : (!e.altKey && e.key === ']') || e.code === 'BracketRight' || (e.altKey && e.code === 'Digit6') ? 1 : 0;
  const dir = MAC ? macDir : !e.altKey ? 0 : e.key === 'ArrowLeft' ? -1 : e.key === 'ArrowRight' ? 1 : 0;
  if (dir) { e.preventDefault(); e.stopPropagation(); wikiStep(dir); return; }
  if (e.key === 'Escape' && !WK.pinned && !openPop) { e.preventDefault(); e.stopPropagation(); wikiClose(); }
}, true);

/* ── address #wiki=<key>[&rec=<ek>:<id>] ─────────────────────────────── */
function wikiFromHash(hash = location.hash) {
  const p = new URLSearchParams(hash.slice(1));
  if (!p.has('wiki')) return false;
  wikiOpen(p.get('wiki') || null, recOf(p.get('rec')));   // #wiki= (no key) = the index
  return true;
}
addEventListener('hashchange', e => {
  if (!/(^#|&)wiki=/.test(location.hash)) return;
  if (!WK.open) WK.restoreHash = e.oldURL ? new URL(e.oldURL).hash : null;
  wikiFromHash();
});

zw.wiki = { open: wikiOpen, close: wikiClose, explain: wikiExplain, ref: wikiRef, trace: wikiTrace, search: wikiSearch, addr: wikiAddr, follow: wikiFollow, fromHash: wikiFromHash, state: WK };
