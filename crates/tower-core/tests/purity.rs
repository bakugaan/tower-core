//! Kernel purity (ADR 0016 §2): the kernel crates hold no business vocabulary. Every `src/**/*.rs` and
//! `migrations/**/*.sql` of the kernel crates is scanned; a non-comment line naming a Zeitwerk concept fails.
//! Business entities, the sale and the stock hook live in `crates/zwerk-domain`.
//!
//! Skipped: whole-line `//` comments (incl. `///`, `//!`), whole-line `--` SQL comments, and `#[cfg(test)]`
//! items (test fixtures may name any entity). Paths are relative to this crate's parent dir, so the test
//! survives crate renames.

use regex::Regex;
use std::path::{Path, PathBuf};

/// Kernel crates, as directory names under `crates/`: this crate (`<prefix>-core`) and its `-files` /
/// `-auth` siblings — derived from the package name, so a crate rename needs no edit here.
fn kernel() -> Vec<String> {
    let me = env!("CARGO_PKG_NAME");
    let prefix = me.strip_suffix("-core").expect("kernel package is named <prefix>-core");
    vec![me.to_string(), format!("{prefix}-files"), format!("{prefix}-auth")]
}

/// Narrow exceptions: (file name, exact substring that makes the line OK, why).
/// Keep this list small. Generic words used as variable names are renamed instead of listed here.
const ALLOW: &[(&str, &str, &str)] = &[
    // The image-order audit value `{"order": [[id, pos], …]}` is stored in `audit_log` and read back by
    // `undo`; renaming the key would break undo of existing entries. "order" = sort order, not an Auftrag.
    ("write.rs", r#"["order"]"#, "stored audit JSON key (image order)"),
    ("write.rs", r#"json!({ "order": v })"#, "stored audit JSON key (image order)"),
    // View reorder is audited with action "order" (stored in `audit_log.action`, matched by undo).
    ("views.rs", r#""order""#, "stored audit action name (view reorder)"),
    // Not hit today, listed so the rename stays deliberate: `Module::on_sale(…, product_ids)` is a Zeitwerk
    // event in the kernel trait; generic event bus = ADR 0016 Phase 2.
    ("module.rs", "fn on_sale(", "Module::on_sale — later generic-event rename (Phase 2)"),
];

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, ext, out);
        } else if p.extension().is_some_and(|x| x == ext) {
            out.push(p);
        }
    }
}

/// Lines of `src` that are not inside a `#[cfg(test)]` item (brace-counted from the attribute on).
fn without_tests(src: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let (mut skipping, mut depth, mut opened) = (false, 0i64, false);
    for (i, l) in src.lines().enumerate() {
        if !skipping && l.trim_start().starts_with("#[cfg(test)]") {
            (skipping, depth, opened) = (true, 0, false);
        }
        if skipping {
            for ch in l.chars() {
                match ch {
                    '{' => {
                        depth += 1;
                        opened = true;
                    }
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            // `#[cfg(test)] use …;` / a one-line item ends without braces
            if (opened && depth <= 0) || (!opened && l.trim_end().ends_with(';')) {
                skipping = false;
            }
            continue;
        }
        out.push((i + 1, l));
    }
    out
}

#[test]
fn kernel_crates_have_no_business_vocabulary() {
    let re = Regex::new(r"\b(products?|clients?|orders?|order_items|partners?|parts|Auftrag|Bestand|Zeitwerk|AD-\d)\b").unwrap();
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut hits = Vec::new();
    let mut scanned = 0;
    for k in kernel() {
        let root = crates.join(k);
        assert!(root.is_dir(), "kernel crate dir missing: {}", root.display());
        let mut fs = Vec::new();
        files(&root.join("src"), "rs", &mut fs);
        files(&root.join("migrations"), "sql", &mut fs);
        for f in fs {
            scanned += 1;
            let src = std::fs::read_to_string(&f).unwrap();
            let sql = f.extension().is_some_and(|x| x == "sql");
            let name = f.file_name().unwrap().to_string_lossy().to_string();
            let lines = if sql { src.lines().enumerate().map(|(i, l)| (i + 1, l)).collect() } else { without_tests(&src) };
            for (n, l) in lines {
                let t = l.trim_start();
                if t.starts_with(if sql { "--" } else { "//" }) || !re.is_match(l) {
                    continue;
                }
                if ALLOW.iter().any(|(file, sub, _)| *file == name && l.contains(sub)) {
                    continue;
                }
                hits.push(format!("{}:{n}: {}", f.strip_prefix(crates).unwrap().display(), t));
            }
        }
    }
    assert!(scanned > 5, "scanned only {scanned} files — wrong paths?");
    assert!(hits.is_empty(), "business vocabulary in kernel crates (move it to zwerk-domain or make it generic):\n{}", hits.join("\n"));
}

#[test]
fn test_items_are_skipped() {
    let src = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() { let x = \"{}\"; }\n}\nfn c() {}\n";
    let kept: Vec<_> = without_tests(src).into_iter().map(|(n, _)| n).collect();
    assert_eq!(kept, vec![1, 6]);
}
