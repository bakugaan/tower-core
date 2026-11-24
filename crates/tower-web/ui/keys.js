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
