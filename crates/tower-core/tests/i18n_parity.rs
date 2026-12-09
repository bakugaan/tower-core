//! Kernel i18n parity (ADR 0018 §3): the client string table `tower-web/ui/i18n.js` must stay a clean
//! two-language table — same key set in `de` and `en`, no duplicate key, no empty value — and every key the
//! kernel UI asks for with `t('<key>')` must exist. `de` holds the German literals the kernel used before the
//! table existed, so a missing key is a regression in the app that still reads German.
//!
//! The table is parsed textually (the same way the browser loads it) so the test also fails on a broken file
//! shape: the object must open with `const I18N = {` and close with a `};` line, with exactly one top-level
//! `en: {` block.

use regex::Regex;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

fn ui(file: &str) -> PathBuf {
    // CARGO_MANIFEST_DIR is `<...>/crates/<prefix>-core`; the UI files live in its `<prefix>-web` sibling.
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    crates.join("tower-web").join("ui").join(file)
}

fn read(file: &str) -> String {
    let p = ui(file);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The `de` / `en` maps of `i18n.js`, in file order per language.
fn table() -> (HashMap<String, String>, HashMap<String, String>) {
    let src = read("i18n.js");
    let open = src.find("const I18N = {").expect("i18n.js: missing `const I18N = {`");
    let body_start = open + "const I18N = {".len();
    let body_end = src[body_start..].find("\n};").expect("i18n.js: missing the closing `};` of I18N") + body_start;
    let body = &src[body_start..body_end];

    let en_at: Vec<usize> = Regex::new(r"\n  en: \{").unwrap().find_iter(body).map(|m| m.start()).collect();
    assert_eq!(en_at.len(), 1, "i18n.js: expected exactly one top-level `en: {{` block, found {}", en_at.len());
    let (de_raw, en_raw) = body.split_at(en_at[0]);

    let entry = Regex::new(r"'([A-Za-z0-9_.\-]+)':\s*'((?:[^'\\]|\\.)*)'").unwrap();
    let parse = |block: &str, lang: &str| -> HashMap<String, String> {
        let mut out = HashMap::new();
        for c in entry.captures_iter(block) {
            let k = c[1].to_string();
            let v = c[2].to_string();
            assert!(!v.trim().is_empty(), "i18n.js {lang}: empty value for key `{k}`");
            assert!(out.insert(k.clone(), v).is_none(), "i18n.js {lang}: duplicate key `{k}`");
        }
        out
    };
    (parse(de_raw, "de"), parse(en_raw, "en"))
}

#[test]
fn i18n_table_has_both_languages() {
    let (de, en) = table();
    assert!(de.len() > 100, "parsed only {} de keys — wrong file shape?", de.len());
    let (dk, ek): (BTreeSet<_>, BTreeSet<_>) = (de.keys().cloned().collect(), en.keys().cloned().collect());
    let only_de: Vec<_> = dk.difference(&ek).cloned().collect();
    let only_en: Vec<_> = ek.difference(&dk).cloned().collect();
    assert!(only_de.is_empty() && only_en.is_empty(), "i18n.js key sets differ — only de: {only_de:?}, only en: {only_en:?}");
}

#[test]
fn every_key_the_ui_asks_for_exists() {
    let (de, _) = table();
    let key_re = Regex::new(r"\bt\('([A-Za-z0-9_.\-]+)'").unwrap();
    let mut hits = Vec::new();
    let mut asked = 0;
    for file in ["app.js", "views.js", "chart.js", "quickbar.js"] {
        for c in key_re.captures_iter(&read(file)) {
            asked += 1;
            if !de.contains_key(&c[1]) {
                hits.push(format!("{file}: t('{}') is not in the table", &c[1]));
            }
        }
    }
    assert!(asked > 100, "found only {asked} t('…') calls — wrong file?",);
    assert!(hits.is_empty(), "unknown i18n keys:\n{}", hits.join("\n"));
}

/// The CSP is `script-src 'self'`: an inline `<script>` in a served page is silently blocked by the browser
/// (v0.3.0 shipped `<script>window.LANG=…</script>` → `t()` hit the TDZ of `S` and the app never booted).
#[test]
fn pages_have_no_inline_script() {
    let re = Regex::new(r"<script(\s[^>]*)?>").unwrap();
    for f in ["index.html", "login.html"] {
        for m in re.find_iter(&read(f)) {
            assert!(m.as_str().contains("src="), "{f}: inline script {:?} is blocked by the CSP", m.as_str());
        }
    }
}

/// `t()` runs at app.js load (before `let S` is evaluated): a bare `typeof S` there throws in the TDZ.
#[test]
fn t_survives_the_tdz_of_s() {
    let s = read("i18n.js");
    assert!(!s.contains("typeof S"), "i18n.js: `typeof S` throws while app.js's `let S` is in its TDZ — use try/catch");
}
