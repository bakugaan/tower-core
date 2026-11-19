//! zwerk-core: SQLite schema + migrations, the typed entity registry, view queries, writes with
//! version check, audit log, undo and trash.

pub mod module;
pub mod prefs;
pub mod query;
pub mod sale;
pub mod schema;
pub mod views;
pub mod wiki;
pub mod wiki_docs;
pub mod wiki_i18n;
pub mod write;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use schema::{Entity, Field, Kind, registry};

/// One schema migration of a module: applied once, recorded in `_migrations(module, name)`.
/// Module crates ship their own `migrations/` dir and list it with `include_str!`; the runner is shared.
#[derive(Clone, Copy, Debug)]
pub struct Migration {
    pub name: &'static str,
    pub sql: &'static str,
}

/// Module id of zwerk-core's own migrations (001–009 predate namespacing and were renamed to it).
pub const CORE: &str = "core";

/// zwerk-core's migrations (module `core`). Order matters; names never change once released.
pub const MIGRATIONS: &[Migration] = &[
    Migration { name: "001_init", sql: include_str!("../migrations/001_init.sql") },
    Migration { name: "002_drop_upload_durations", sql: include_str!("../migrations/002_drop_upload_durations.sql") },
    Migration { name: "003_drop_shipping_explainer_image", sql: include_str!("../migrations/003_drop_shipping_explainer_image.sql") },
    Migration { name: "004_default_views_order", sql: include_str!("../migrations/004_default_views_order.sql") },
    Migration { name: "005_drop_retired_product_props", sql: include_str!("../migrations/005_drop_retired_product_props.sql") },
    Migration { name: "006_clients_gallery_default", sql: include_str!("../migrations/006_clients_gallery_default.sql") },
    Migration { name: "007_documents", sql: include_str!("../migrations/007_documents.sql") },
    Migration { name: "008_sale_model", sql: include_str!("../migrations/008_sale_model.sql") },
    Migration { name: "009_mapping_fields", sql: include_str!("../migrations/009_mapping_fields.sql") },
    Migration { name: "010_views_dense_positions", sql: include_str!("../migrations/010_views_dense_positions.sql") },
    Migration { name: "011_user_scoped_state", sql: include_str!("../migrations/011_user_scoped_state.sql") },
    Migration { name: "012_order_kind_multi", sql: include_str!("../migrations/012_order_kind_multi.sql") },
    Migration { name: "013_row_images", sql: include_str!("../migrations/013_row_images.sql") },
];
const SEED_OPTIONS: &str = include_str!("seed_options.json");

/// Local wall-clock timestamp, ISO without offset (the app is single-timezone: Europe/Berlin).
pub fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub struct Db {
    pub path: PathBuf,
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next: AtomicUsize,
}

fn tune(c: &Connection) -> Result<()> {
    c.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-64000; PRAGMA mmap_size=268435456; PRAGMA busy_timeout=5000;",
    )?;
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut w = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        tune(&w)?;
        // Two processes write this file (zwerk serve + zwerk-mcp). A deferred transaction that reads
        // first and then writes cannot wait for the other writer (SQLITE_BUSY at once, busy_timeout
        // does not apply); BEGIN IMMEDIATE takes the write lock up front and waits up to 5 s.
        w.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
        migrate(&w)?;
        let mut readers = Vec::new();
        for _ in 0..4 {
            let r = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            r.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA cache_size=-64000; PRAGMA mmap_size=268435456; PRAGMA busy_timeout=5000;")?;
            readers.push(Mutex::new(r));
        }
        Ok(Db { path: path.to_path_buf(), writer: Mutex::new(w), readers, next: AtomicUsize::new(0) })
    }

    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let i = self.next.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        let c = self.readers[i].lock().unwrap_or_else(|e| e.into_inner());
        f(&c)
    }

    pub fn write<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut c = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut c)
    }
}

/// Core schema: namespaced `_migrations`, core migrations, seed options. Modules run theirs afterwards
/// with [`migrate_module`].
pub fn migrate(c: &Connection) -> Result<()> {
    ensure_migrations_table(c)?;
    migrate_module(c, CORE, MIGRATIONS)?;
    seed_options(c)?;
    Ok(())
}

/// Create `_migrations(module, name, applied_at)`, or — on a DB from before namespacing
/// (`_migrations(name, applied_at)`) — rename it in one transaction: every existing row becomes module `core`.
/// Idempotent: a table that already has `module` is left alone.
pub fn ensure_migrations_table(c: &Connection) -> Result<()> {
    let exists: bool = c.query_row("SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = '_migrations'", [], |r| r.get(0))?;
    let create = "CREATE TABLE _migrations (module TEXT NOT NULL, name TEXT NOT NULL, applied_at TEXT NOT NULL, PRIMARY KEY (module, name))";
    if !exists {
        c.execute_batch(create)?;
        return Ok(());
    }
    let namespaced: bool = c.query_row("SELECT COUNT(*) > 0 FROM pragma_table_info('_migrations') WHERE name = 'module'", [], |r| r.get(0))?;
    if namespaced {
        return Ok(());
    }
    c.execute_batch(&format!(
        "BEGIN IMMEDIATE;
         ALTER TABLE _migrations RENAME TO _migrations_old;
         {create};
         INSERT INTO _migrations (module, name, applied_at) SELECT '{CORE}', name, applied_at FROM _migrations_old;
         DROP TABLE _migrations_old;
         COMMIT;"
    ))
    .context("namespace _migrations (pure rename to module 'core')")?;
    Ok(())
}

/// Apply `list` for `module` in order; each migration runs in its own transaction with its `_migrations` row.
pub fn migrate_module(c: &Connection, module: &str, list: &[Migration]) -> Result<()> {
    for m in list {
        let done: bool = c.query_row("SELECT COUNT(*) > 0 FROM _migrations WHERE module = ? AND name = ?", [module, m.name], |r| r.get(0))?;
        if !done {
            c.execute_batch(&format!("BEGIN; {}\nINSERT INTO _migrations (module, name, applied_at) VALUES ('{module}', '{}', '{}'); COMMIT;", m.sql, m.name, now()))
                .with_context(|| format!("migration {module}/{}", m.name))?;
        }
    }
    Ok(())
}

fn seed_options(c: &Connection) -> Result<()> {
    let n: i64 = c.query_row("SELECT COUNT(*) FROM prop_options", [], |r| r.get(0))?;
    if n > 0 {
        return Ok(());
    }
    let seed: serde_json::Map<String, serde_json::Value> = serde_json::from_str(SEED_OPTIONS)?;
    let extra: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("orders.kind", vec![("Verkauf", "green"), ("Restaurierung", "orange"), ("Neubau", "purple"), ("Vermietung", "blue")]),
        ("orders.channel", vec![("Online", "blue"), ("Direkt", "brown"), ("Shop", "green"), ("Pamono", "pink"), ("Selency", "yellow")]),
        ("orders.payment_state", vec![("offen", "red"), ("teilweise", "yellow"), ("bezahlt", "green")]),
        ("orders.origin", vec![("notion-split", "gray"), ("notion-legacy", "gray"), ("manuell", "default")]),
    ];
    let tx = c.unchecked_transaction()?;
    for (key, opts) in &seed {
        let (entity, field) = key.split_once('.').unwrap();
        for (i, o) in opts.as_array().unwrap().iter().enumerate() {
            tx.execute(
                "INSERT OR IGNORE INTO prop_options (entity, field, name, color, grp, position) VALUES (?,?,?,?,?,?)",
                rusqlite::params![entity, field, o["name"].as_str(), o["color"].as_str().unwrap_or("default"), o["group"].as_str(), i as i64],
            )?;
        }
    }
    for (key, opts) in extra {
        let (entity, field) = key.split_once('.').unwrap();
        for (i, (name, color)) in opts.iter().enumerate() {
            tx.execute(
                "INSERT OR IGNORE INTO prop_options (entity, field, name, color, position) VALUES (?,?,?,?,?)",
                rusqlite::params![entity, field, name, color, i as i64],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct OptionDef {
    pub name: String,
    pub color: String,
    pub group: Option<String>,
}

/// All select/status options: "entity.field" -> ordered options.
pub fn load_options(c: &Connection) -> Result<std::collections::BTreeMap<String, Vec<OptionDef>>> {
    let mut st = c.prepare("SELECT entity, field, name, color, grp FROM prop_options ORDER BY entity, field, position, name")?;
    let mut out: std::collections::BTreeMap<String, Vec<OptionDef>> = Default::default();
    let rows = st.query_map([], |r| {
        Ok((
            format!("{}.{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?),
            OptionDef { name: r.get(2)?, color: r.get(3)?, group: r.get(4)? },
        ))
    })?;
    for r in rows {
        let (k, o) = r?;
        out.entry(k).or_default().push(o);
    }
    Ok(out)
}

/// Ensure an option exists (new select values typed in the UI or imported) with the default colour; returns true when added.
pub fn ensure_option(c: &Connection, entity: &str, field: &str, name: &str) -> Result<bool> {
    let pos: i64 = c.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM prop_options WHERE entity = ? AND field = ?",
        [entity, field],
        |r| r.get(0),
    )?;
    // new options start uncoloured (Notion's grey "default"); the user picks a colour in the ⋯ option menu if needed
    let color = "default";
    let n = c.execute(
        "INSERT OR IGNORE INTO prop_options (entity, field, name, color, position) VALUES (?,?,?,?,?)",
        rusqlite::params![entity, field, name, color, pos],
    )?;
    Ok(n > 0)
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn legacy_migrations_table_is_renamed_to_core_idempotently() {
        crate::schema::test_registry();
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE _migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL);
            INSERT INTO _migrations VALUES ('001_init', '2026-11-04T13:40:41'), ('002_x', '2026-11-04T13:40:42');").unwrap();
        for _ in 0..2 {
            ensure_migrations_table(&c).unwrap();
        }
        let rows: Vec<(String, String, String)> = c
            .prepare("SELECT module, name, applied_at FROM _migrations ORDER BY name").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(rows, vec![
            ("core".into(), "001_init".into(), "2026-11-04T13:40:41".into()),
            ("core".into(), "002_x".into(), "2026-11-04T13:40:42".into()),
        ]);
        let old: i64 = c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = '_migrations_old'", [], |r| r.get(0)).unwrap();
        assert_eq!(old, 0);
    }

    #[test]
    fn same_name_in_two_modules_runs_twice() {
        crate::schema::test_registry();
        let c = Connection::open_in_memory().unwrap();
        ensure_migrations_table(&c).unwrap();
        let m = [Migration { name: "001_t", sql: "CREATE TABLE IF NOT EXISTS t (x);" }];
        migrate_module(&c, "a", &m).unwrap();
        migrate_module(&c, "b", &m).unwrap();
        migrate_module(&c, "a", &m).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM _migrations", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
    }
}
