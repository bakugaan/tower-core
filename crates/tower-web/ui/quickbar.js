/* Pipette (Q) + cursor ghost + clipboard token — ADR 0011 C2 + C4, contract `platform/quickbar-contract.md`.
   Loaded after app.js (shares its globals: h, t, S, M, ENT, thumb, toast, zw). CSP: no inline handlers.
   Desktop only: under the mobile media query (same as quickbar.css) Q does nothing and nothing is shown.

   Q over a `[data-q]` element arms the pipette: S.q = the payload (read from the DOM at press time — virtualised rows
   recycle under a stationary cursor), its token goes to the clipboard, and a half-transparent ghost of the held thing
   follows the pointer at its bottom-left. While armed, a capture-phase click handler swallows the next click and
   hands it to the drop resolver (no drops before C3: the click only clears). Esc / right-click / a click with no drop
   target clears and releases the swallow. */
'use strict';
(() => {
  const MOBILE = '(hover: none), (pointer: coarse), (max-width: 820px)';
  const mq = window.matchMedia ? window.matchMedia(MOBILE) : { matches: false };
  const DX = 14, DY = 18;   // ghost offset from the pointer hotspot: its right edge DX px left, its top DY px below
  const ICONS = new Set(['record', 'token', 'file', 'value', 'action']);
  let px = -1, py = -1, raf = 0, ghost = null;

  /** The clipboard token of a payload (grammar in the contract); null = nothing to copy (actions). */
  function token(p) {
    switch (p?.k) {
      case 'record': return `@${p.e}:${p.id}`;
      case 'token': return String(p.t);
      case 'file': return `@file:${String(p.name || '').replace(/\.[^.]*$/, '')}`;
      case 'value': return `@${p.e}.${p.f}:${JSON.stringify(String(p.v))}`;
      default: return null;
    }
  }

  /** Short human label of the held thing (ghost chip, toast). */
  function label(p) {
    switch (p.k) {
      case 'record': return p.t || `${ENT(p.e)?.singular || p.e} #${p.id}`;
      case 'token': return String(p.t);
      case 'value': return String(p.v);
      case 'action': return p.l || p.a;
      default: return '';
    }
  }

  const icon = k => h('span', { class: `q-ic q-ic-${ICONS.has(k) ? k : 'any'}` });
  const cut = s => (s.length > 28 ? s.slice(0, 27) + '…' : s);

  /** Ghost content per payload kind (ADR 0011 amendment 4). */
  function ghostBody(p) {
    if (p.k === 'file' && p.name) return [h('img', { class: 'q-thumb', src: thumb(p.name, 160), alt: '' })];
    if (p.k === 'record' && p.c) return [h('img', { class: 'q-thumb', src: thumb(p.c, 160), alt: '' }), h('span', { class: 'q-chip' }, cut(label(p)))];
    if (p.k === 'record') {
      const ei = ENT(p.e)?.icon;
      return [h('span', { class: 'q-box' }, icon('record'), ei ? h('span', { class: 'q-emoji' }, ei) : null), h('span', { class: 'q-chip' }, cut(label(p)))];
    }
    if (p.k === 'action') return [h('span', { class: 'q-box' }, p.i ? h('span', { class: 'q-emoji solo' }, p.i) : icon('action')), h('span', { class: 'q-chip' }, cut(label(p)))];
    if (p.k === 'value') return [h('span', { class: 'q-chip q-val' }, cut(label(p)))];
    return [h('span', { class: 'q-box' }, icon(p.k)), h('span', { class: 'q-chip mono' }, cut(label(p)))];
  }

  function place() {
    raf = 0;
    if (ghost) ghost.style.transform = `translate(calc(${px - DX}px - 100%), ${py + DY}px)`;
  }

  function clear() {
    if (!S.q) return;
    S.q = null;
    ghost?.remove(); ghost = null;
    document.body.classList.remove('q-armed');
  }

  /** Copy `text` as text/plain. navigator.clipboard needs a secure context; plain-http sandboxes fall back to
   *  execCommand('copy') (still inside the keydown gesture). */
  async function copy(text) {
    try { if (navigator.clipboard?.writeText) { await navigator.clipboard.writeText(text); return true; } } catch { /* fall through */ }
    const ta = h('textarea', { class: 'q-clip', readonly: true }); ta.value = text;
    const prev = document.activeElement;
    document.body.append(ta); ta.select();
    let ok = false;
    try { ok = document.execCommand('copy'); } catch { ok = false; }
    ta.remove(); prev?.focus?.();
    return ok;
  }

  function grab(p) {
    clear();
    S.q = p;
    document.body.classList.add('q-armed');
    ghost = h('div', { id: 'qghost', class: `q-${p.k}`, 'aria-hidden': 'true' }, ...ghostBody(p));
    document.body.append(ghost);
    place();
    const tok = token(p);
    if (tok) copy(tok).then(ok => toast(ok ? t('q.copied', { token: tok }) : t('q.clip_failed'), ok ? '' : 'warn'));
  }

  /** The payload under the pointer, parsed now; null if none. */
  function under() {
    if (px < 0) return null;
    const el = document.elementFromPoint(px, py)?.closest('[data-q]');
    if (!el) return null;
    try { return JSON.parse(el.dataset.q); } catch { return null; }
  }

  /** Q must not fire while Philip types or a dialog/editor owns the keyboard. */
  function busy(e) {
    if (e.target.closest?.('input,textarea,select,[contenteditable="true"]')) return true;
    if (typeof openEditor !== 'undefined' && openEditor) return true;
    return !!document.querySelector('.ask-bg, .lightbox, .lab-overlay, #qs.open');
  }

  /** Drop resolver: the verb for (held payload × click target). C3 fills this; until then no target exists. */
  const dropFor = () => null;

  document.addEventListener('pointermove', e => {
    px = e.clientX; py = e.clientY;
    if (ghost && !raf) raf = requestAnimationFrame(place);
  }, { passive: true, capture: true });

  window.addEventListener('keydown', e => {
    if (S.q && e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); clear(); return; }
    if (e.key !== 'q' && e.key !== 'Q') return;
    if (e.ctrlKey || e.metaKey || e.altKey || e.repeat || mq.matches || busy(e)) return;
    const p = under();
    if (!p) { clear(); return; }
    e.preventDefault(); e.stopPropagation();
    grab(p);
  }, true);

  document.addEventListener('click', e => {
    if (!S.q) return;
    e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation();
    const verb = dropFor(S.q, e.target);
    if (verb) verb(); else clear();
  }, true);

  document.addEventListener('contextmenu', e => {
    if (!S.q) return;
    e.preventDefault(); e.stopPropagation();
    clear();
  }, true);

  // a mobile switch (window narrowed below the breakpoint) drops whatever is held
  mq.addEventListener?.('change', () => { if (mq.matches) clear(); });

  zw.q = { grab, clear, token, held: () => S.q };
})();
