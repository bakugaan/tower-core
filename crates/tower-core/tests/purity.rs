//! Kernel purity (ADR 0016 §2): the kernel crates hold no business vocabulary. Every `src/**/*.rs`,
//! `migrations/**/*.sql` and `ui/**/*.{js,html,css}` of the kernel crates is scanned; a non-comment line naming a
//! Zeitwerk concept fails (also the app's name: the shell gets it from `AppSpec`, never as a literal).
//! Business entities, the sale and the stock hook live in `crates/zwerk-domain`.
//!
//! Skipped: whole-line `//` comments (incl. `///`, `//!`), whole-line `--` SQL comments, lines inside or opening a
//! `/* … */` block comment (JS/CSS) and `#[cfg(test)]` items (test fixtures may name any entity). Paths are relative to this crate's parent dir, so the test
//! survives crate renames.

use regex::Regex;
use std::path::{Path, PathBuf};

/// Kernel crates, as directory names under `crates/`: this crate (`<prefix>-core`) and its `-files` / `-auth` /
/// `-web` / `-mcp` siblings — derived from the package name, so a crate rename needs no edit here.
fn kernel() -> Vec<String> {
    let me = env!("CARGO_PKG_NAME");
    let prefix = me.strip_suffix("-core").expect("kernel package is named <prefix>-core");
    vec![me.to_string(), format!("{prefix}-files"), format!("{prefix}-auth"), format!("{prefix}-web"), format!("{prefix}-mcp")]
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
    // The image-order request body `{op: "order", order: [ids]}` of `POST /api/images/{id}` (client + server).
    ("lib.rs", r#""order" => write::row_image_reorder"#, "image-order op name (API)"),
    ("lib.rs", "order: Vec<i64>,", "image-order request field (API)"),
    ("app.js", "op: 'order', order: ids", "image-order request body (API)"),
    // Saved-view reorder endpoint `PUT /api/views/order` and the option reorder `/api/options/…/order`.
    ("lib.rs", r#""/api/views/order""#, "view reorder route"),
    ("lib.rs", r#""/api/options/{entity}/{field}/order""#, "option reorder route"),
    ("app.js", "/api/views/order", "view reorder route"),
    ("app.js", "/order`, { body: { names:", "option reorder route"),
    // CSS flex `order` property (a language keyword, not an Auftrag).
    ("app.css", "order: ", "CSS order property"),
];

/// The new shell crates (`-web`, `-mcp`) may not name the app either: brand, cookie, env prefix come from the
/// app's `AppSpec` / `tower_core::app`. (`-core`'s wiki texts still name zwerk paths — see ADR 0016 Phase 3.)
fn shell() -> Vec<String> {
    let prefix = env!("CARGO_PKG_NAME").strip_suffix("-core").unwrap();
    vec![format!("{prefix}-web"), format!("{prefix}-mcp")]
}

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

/// Lines of a JS/CSS/HTML file that are not inside (or do not open / close) a `/* … */` or `<!-- … -->` comment;
/// a trailing `// …` comment is cut off.
fn without_block_comments(src: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut inside = false;
    for (i, l) in src.lines().enumerate() {
        let t = l.trim_start();
        if inside {
            if l.contains("*/") || l.contains("-->") {
                inside = false;
            }
            continue;
        }
        if t.starts_with("/*") || t.starts_with("<!--") || t.starts_with("*") {
            inside = !(l.contains("*/") || l.contains("-->"));
            continue;
        }
        // a trailing `/* … */` comment (CSS) is cut off too
        let l = match l.find("/*") {
            Some(p) if l[p..].contains("*/") && l[p..].trim_end().ends_with("*/") => &l[..p],
            _ => l,
        };
        let code = match l.find(" // ") {
            Some(p) if !l[..p].contains('`') && !l[..p].contains("http") => &l[..p],
            _ => l,
        };
        out.push((i + 1, code));
    }
    out
}

#[test]
fn kernel_crates_have_no_business_vocabulary() {
    let re = Regex::new(r"\b(products?|clients?|orders?|order_items|partners?|parts|Auftrag|Bestand|Zeitwerk|AD-\d)\b").unwrap();
    let app = Regex::new(r"(?i)\bzwerk").unwrap();
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut hits = Vec::new();
    let mut scanned = 0;
    for k in kernel() {
        let root = crates.join(&k);
        assert!(root.is_dir(), "kernel crate dir missing: {}", root.display());
        let mut fs = Vec::new();
        files(&root.join("src"), "rs", &mut fs);
        files(&root.join("migrations"), "sql", &mut fs);
        for ext in ["js", "html", "css"] {
            files(&root.join("ui"), ext, &mut fs);
        }
        for f in fs {
            scanned += 1;
            let src = std::fs::read_to_string(&f).unwrap();
            let sql = f.extension().is_some_and(|x| x == "sql");
            let rs = f.extension().is_some_and(|x| x == "rs");
            let name = f.file_name().unwrap().to_string_lossy().to_string();
            let lines = if rs { without_tests(&src) } else if sql { src.lines().enumerate().map(|(i, l)| (i + 1, l)).collect() } else { without_block_comments(&src) };
            for (n, l) in lines {
                let t = l.trim_start();
                let named = shell().contains(&k) && app.is_match(l);
                if t.starts_with(if sql { "--" } else { "//" }) || !(re.is_match(l) || named) {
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
