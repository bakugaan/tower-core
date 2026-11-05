//! zwerk-core: SQLite schema + migrations, the typed entity registry, view queries, writes with
//! version check, audit log, undo and trash.

pub mod query;
pub mod sale;
pub mod schema;
pub mod write;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use schema::{Entity, Field, Kind, registry};

const MIGRATIONS: &[(&str, &str)] = &[
    ("001_init", include_str!("../migrations/001_init.sql")),
    ("002_drop_upload_durations", include_str!("../migrations/002_drop_upload_durations.sql")),
    ("003_drop_shipping_explainer_image", include_str!("../migrations/003_drop_shipping_explainer_image.sql")),
    ("004_default_views_order", include_str!("../migrations/004_default_views_order.sql")),
    ("005_drop_retired_product_props", include_str!("../migrations/005_drop_retired_product_props.sql")),
    ("006_clients_gallery_default", include_str!("../migrations/006_clients_gallery_default.sql")),
    ("007_documents", include_str!("../migrations/007_documents.sql")),
    ("008_sale_model", include_str!("../migrations/008_sale_model.sql")),
    ("009_mapping_fields", include_str!("../migrations/009_mapping_fields.sql")),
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

pub fn migrate(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS _migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL)")?;
    for (name, sql) in MIGRATIONS {
        let done: bool = c.query_row("SELECT COUNT(*) > 0 FROM _migrations WHERE name = ?", [name], |r| r.get(0))?;
        if !done {
            c.execute_batch(&format!("BEGIN; {sql}\nINSERT INTO _migrations VALUES ('{name}', '{}'); COMMIT;", now()))
                .with_context(|| format!("migration {name}"))?;
        }
    }
    seed_options(c)?;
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

/// Ensure an option exists (new select values typed in the UI or imported); returns true when added.
pub fn ensure_option(c: &Connection, entity: &str, field: &str, name: &str) -> Result<bool> {
    let pos: i64 = c.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM prop_options WHERE entity = ? AND field = ?",
        [entity, field],
        |r| r.get(0),
    )?;
    const COLORS: &[&str] = &["gray", "brown", "orange", "yellow", "green", "blue", "purple", "pink", "red"];
    let color = COLORS[(pos as usize) % COLORS.len()];
    let n = c.execute(
        "INSERT OR IGNORE INTO prop_options (entity, field, name, color, position) VALUES (?,?,?,?,?)",
        rusqlite::params![entity, field, name, color, pos],
    )?;
    Ok(n > 0)
}
