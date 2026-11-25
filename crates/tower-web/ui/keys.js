/* Central shortcut registry (ADR 0020 §7): one source for every global app-shell key — the same entry both
   dispatches the keypress and supplies its display string. Plain ES, no build step, no framework. Loaded after
   i18n.js and before app.js: it owns nothing but the mechanism, computes the platform from navigator itself and
   creates window.zw so app.js can reuse it (app.js: `const zw = window.zw ||= {…}` — same object, `keys` kept).
   register({id, combo, label?, when?, run?}): combo 'mod+k' | 'mod+shift+ArrowLeft' | 'alt+ArrowLeft' | 'n' |
   'mod+Enter' | 'mod+alt+Digit5' (a KeyboardEvent.code name = the physical key, any layout) …; label is an i18n key; when(e) returning falsy = guard not met → no preventDefault, no run, the
   next candidate binding gets its chance (the old keys() if-chain, where each condition guarded its own action).
   A binding without run is display-only (gesture hints in labels): it never dispatches and never preventDefaults.
   Registration sequence IS dispatch sequence: app.js registers the shell bindings in the exact order of the old
   keys() if-chain, so the short-circuit semantics are unchanged. The dispatcher runs in the BUBBLE phase: the
   dialog listeners of app.js (ask/askText/askView/editView) and the Q/wiki handlers sit in the capture phase
   with stopPropagation and therefore keep winning. preventDefault stays inside each run body, byte-for-byte as
   in the old chain (Escape and the bare digit jumps never had one). */
'use strict';
(() => {
  const MAC = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);   // same test as app.js — keys.js runs first, so platform comes from navigator here
  const MOD = MAC ? '⌘' : (document.documentElement.lang || 'de').startsWith('de') ? 'Strg' : 'Ctrl';
  const SEQ = [], BY_ID = new Map();

  /** 'mod+shift+ArrowLeft' → {mod, shift, alt, key:'arrowleft'} (last segment = the key, the rest modifiers). */
  function parse(combo) {
    const seg = combo.toLowerCase().split('+'), key = seg.pop();
    return { mod: seg.includes('mod'), shift: seg.includes('shift'), alt: seg.includes('alt'), key };
  }
  const NAMED = { arrowleft: '←', arrowright: '→', arrowup: '↑', arrowdown: '↓', tab: '⇥', enter: 'Enter', escape: 'Esc',
    bracketleft: '[', bracketright: ']', digit5: '5', digit6: '6' };

  function matches(b, e) {
    const c = b.combo, k = String(e.key).toLowerCase();
    // the key segment matches the produced character (e.key) OR the physical key (e.code: 'digit5', 'bracketleft'),
    // so a layout-dependent chord can be pinned to a key position (German Mac: '[' is ⌥5 — e.key alone can't say it)
    if (k !== c.key && String(e.code).toLowerCase() !== c.key) return false;
    if (c.mod ? !(e.ctrlKey || e.metaKey) : e.ctrlKey || e.metaKey) return false;
    if (c.alt ? !e.altKey : e.altKey) return false;
    // a binding without `shift` must not catch a shift-decorated variant; the gate is the character keys —
    // mod+Tab deliberately covers ⇧ as well (wtStep reads it), like the old chain
    if (c.key.length === 1 && (c.shift ? !e.shiftKey : e.shiftKey)) return false;
    return true;
  }

  /** The combo rendered per platform AND UI language: Mac '⌘K', '⌘⇧←'; German UI 'Strg+K'; else 'Ctrl+K'. */
  function display(id) {
    const b = BY_ID.get(id); if (!b) return id;   // unknown id: show the id (visible, greppable — like t()'s missing keys)
    const c = b.combo, seg = [];
    if (c.mod) seg.push(MOD);
    if (c.shift) seg.push(MAC ? '⇧' : 'Shift');
    if (c.alt) seg.push(MAC ? '⌥' : 'Alt');
    seg.push(NAMED[c.key] || (/^[a-z]$/.test(c.key) ? c.key.toUpperCase() : c.key));
    return MAC ? seg.join('') : seg.join('+');
  }

  const keys = {
    MAC, MOD,
    tauri: !!(window.__TAURI__ && window.__TAURI__.core),
    register(b) {
      if (!b || !b.id || !b.combo) throw new Error('keys.register: id and combo required');
      const e = { id: b.id, label: b.label, when: b.when, run: b.run, combo: parse(b.combo) };
      BY_ID.set(b.id, e);
      if (b.run) SEQ.push(e);   // display-only entries never reach the dispatch seq
      return b.id;
    },
    get: id => BY_ID.get(id) && { id, combo: BY_ID.get(id).combo, label: BY_ID.get(id).label },
    display,
  };
  document.addEventListener('keydown', e => {
    for (const b of SEQ) {
      if (!matches(b, e)) continue;
      // guard not met → the next candidate (old chain semantics). ANY falsy result fails the guard: guards are
      // written as `TAURI && S.recWin`, which yields undefined/null, not false — `=== false` let ⌘W's
      // record-window binding (tabs.close_rec) win in every normal window and close it whatever the tab count.
      if (b.when && !b.when(e)) continue;
      b.run(e);
      return;   // one binding per keypress — every hit in the old chain ended it
    }
  });
  // window.zw is app.js's app object — keys.js only creates it early and hangs `keys` on it; never clobber one
  // an embedder may have set before this script ran.
  (window.zw ||= {}).keys = keys;
})();

/* ── WASD hold-to-scroll (shared by every app; lifted from an app module, plan 2026-11-25 kernel-wasd-scroll) ──
   Hold W/A/S/D (physical keys, e.code — any layout) to scroll smoothly like a game camera: a rAF loop moves
   the box under the mouse (per axis: the nearest ancestor that scrolls that way), falling back to the main
   view (#view .tbl / #view .scroll), then the document. Two keys = diagonal (normalised), Shift = sprint.
   Inert while typing, with any Ctrl/Cmd/Alt chord, and while a surface owns the keyboard.
   CONTRACT for app/module overlays: a surface that owns the keyboard marks itself with the attribute
   `data-keys-own` or, for a modal, the standard `aria-modal="true"` — then WASD stays off while it is in the
   DOM. Kernel surfaces (.cell-editor, .ask-bg, .lightbox, #qs.open) are listed by class. Capture phase +
   preventDefault on w/a/s/d pre-empts any bare w/a/s/d binding registered above — grep 'KeyW' before adding one. */
(function () {
  'use strict';
  const BASE = 1100, SPRINT = 3, RAMP_MS = 150, RAMP_MIN = 0.25;   // px/s, ×, ms
  const DIR = { KeyW: [0, -1], KeyS: [0, 1], KeyA: [-1, 0], KeyD: [1, 0] };
  const held = new Set();
  let shift = false, px = -1, py = -1, raf = 0, last = 0, start = 0, remX = 0, remY = 0;

  document.addEventListener('pointermove', e => { px = e.clientX; py = e.clientY; }, { passive: true, capture: true });

  const EDIT = 'input,textarea,select,[contenteditable="true"],[contenteditable=""]';
  /** True when the keyboard belongs to someone else (typing, editor, dialog, data-keys-own overlay, chord). */
  function blocked(e) {
    if (e && (e.ctrlKey || e.metaKey || e.altKey)) return true;
    if (e?.target?.closest?.(EDIT)) return true;
    const a = document.activeElement;
    if (a && (a.isContentEditable || a.closest?.(EDIT))) return true;
    return !!document.querySelector('.cell-editor, .ask-bg, .lightbox, #qs.open, [aria-modal="true"], [data-keys-own]');
  }

  const scrolls = (el, ax) => {
    const cs = getComputedStyle(el), ov = ax === 'x' ? cs.overflowX : cs.overflowY;
    return (ov === 'auto' || ov === 'scroll') &&
      (ax === 'x' ? el.scrollWidth > el.clientWidth + 1 : el.scrollHeight > el.clientHeight + 1);
  };
  /** The box to move along one axis: under the pointer first, then the main view, then the page. */
  function target(ax) {
    let el = px >= 0 ? document.elementFromPoint(px, py) : null;
    for (; el && el !== document.body && el !== document.documentElement; el = el.parentElement)
      if (scrolls(el, ax)) return el;
    for (const m of document.querySelectorAll('#view .tbl, #view .scroll')) if (scrolls(m, ax)) return m;
    return document.scrollingElement;
  }

  function stop() { held.clear(); if (raf) cancelAnimationFrame(raf); raf = 0; remX = remY = 0; }

  function tick(now) {
    raf = 0;
    if (!held.size || blocked(null)) { stop(); return; }
    const dt = Math.min(now - last, 50); last = now;
    let dx = 0, dy = 0;
    for (const c of held) { dx += DIR[c][0]; dy += DIR[c][1]; }
    const n = Math.hypot(dx, dy);
    if (n) {
      const ramp = RAMP_MIN + (1 - RAMP_MIN) * Math.min(1, (now - start) / RAMP_MS);
      const v = BASE * (shift ? SPRINT : 1) * ramp / 1000;           // px per ms
      remX += dx / n * v * dt; remY += dy / n * v * dt;
      const mx = Math.trunc(remX), my = Math.trunc(remY);
      remX -= mx; remY -= my;
      if (mx) target('x').scrollBy({ left: mx, behavior: 'instant' });
      if (my) target('y').scrollBy({ top: my, behavior: 'instant' });
    }
    raf = requestAnimationFrame(tick);
  }

  document.addEventListener('keydown', e => {
    if (e.key === 'Shift') { shift = true; return; }
    if (!DIR[e.code]) return;
    if (blocked(e)) { if (held.size) stop(); return; }   // never preventDefault when blocked — the letter types
    e.preventDefault();
    if (e.repeat || held.has(e.code)) return;
    if (!held.size) { start = last = performance.now(); remX = remY = 0; }
    held.add(e.code);
    if (!raf) raf = requestAnimationFrame(tick);
  }, true);
  document.addEventListener('keyup', e => {
    if (e.key === 'Shift') { shift = false; return; }
    if (DIR[e.code]) held.delete(e.code);                // always, so no key ever sticks
  }, true);
  window.addEventListener('blur', () => { shift = false; stop(); });
  document.addEventListener('visibilitychange', () => { if (document.hidden) { shift = false; stop(); } });
})();
