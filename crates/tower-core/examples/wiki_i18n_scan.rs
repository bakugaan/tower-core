//! Dev scan (not a test): build every wiki page in German and report strict-tr misses.
use std::sync::Arc;

use zwerk_core::module::CoreModule;
use zwerk_core::wiki::Wiki;
use zwerk_core::wiki_docs::Docs;
use zwerk_core::wiki_i18n::{Lang, MISSES};

fn main() {
    let mods: Vec<Arc<dyn zwerk_core::module::Module>> = vec![Arc::new(CoreModule)];
    zwerk_core::module::init_registry(mods.iter().map(|m| m.as_ref())).unwrap();
    let w = Wiki::new(&mods, &[], "philip")
        .with_docs(Docs::load(&std::path::PathBuf::from(
            std::env::var("ZWERK_DOC").unwrap_or_else(|_| "/home/julian/cmd-center/projects/zwerk-doc".into()),
        )))
        .with_lang(Lang::De);
    for k in w.keys() {
        let _ = w.page(None, &k, None);
    }
    let misses = MISSES.lock().unwrap();
    let uniq: std::collections::BTreeSet<&String> = misses.iter().collect();
    println!("MISS total {} unique {}", misses.len(), uniq.len());
    for m in uniq {
        println!("  MISS: {m}");
    }
}
