//! SQLite store: one `items` table holding each Item as JSON. Migrations are append-only.

use rusqlite::{Connection, params};
use std::path::Path;
use tower_queue::types::{Item, Kind};

/// Append-only. Never edit an applied entry; add a new one.
const MIGRATIONS: &[&str] = &["CREATE TABLE items (
        id INTEGER PRIMARY KEY,
        kind TEXT NOT NULL,
        state TEXT NOT NULL,
        updated_ms INTEGER NOT NULL,
        json TEXT NOT NULL
    );
    CREATE INDEX items_state ON items(state);
    CREATE INDEX items_updated ON items(updated_ms);"];

pub struct Store {
    db: Connection,
}

const TERMINAL: &str = "('done','failed','cancelled')";

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS _migrations (id INTEGER PRIMARY KEY, applied_ms INTEGER NOT NULL)")?;
        let done: i64 = db.query_row("SELECT COALESCE(MAX(id), 0) FROM _migrations", [], |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate() {
            let id = i as i64 + 1;
            if id > done {
                let tx = db.unchecked_transaction()?;
                tx.execute_batch(sql)?;
                tx.execute("INSERT INTO _migrations (id, applied_ms) VALUES (?1, ?2)", params![id, super::now_ms() as i64])?;
                tx.commit()?;
            }
        }
        Ok(Store { db })
    }

    pub fn save(&self, items: &[Item]) -> rusqlite::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO items (id, kind, state, updated_ms, json) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, state = excluded.state, updated_ms = excluded.updated_ms, json = excluded.json",
            )?;
            for it in items {
                let kind = kind_str(it.kind);
                st.execute(params![it.id as i64, kind, it.state.as_str(), it.updated_ms as i64, serde_json::to_string(it).unwrap()])?;
            }
        }
        tx.commit()
    }

    fn rows(&self, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<Item>> {
        let mut st = self.db.prepare(sql)?;
        let out = st.query_map(p, |r| r.get::<_, String>(0))?.filter_map(|r| r.ok()).filter_map(|j| serde_json::from_str(&j).ok()).collect();
        Ok(out)
    }

    /// Non-terminal items and the highest id ever used.
    pub fn load_active(&self) -> rusqlite::Result<(Vec<Item>, u64)> {
        let items = self.rows(&format!("SELECT json FROM items WHERE state NOT IN {TERMINAL}"), [])?;
        let max: i64 = self.db.query_row("SELECT COALESCE(MAX(id), 0) FROM items", [], |r| r.get(0))?;
        Ok((items, max as u64))
    }

    /// Finished items, newest first.
    pub fn history(&self, limit: usize) -> rusqlite::Result<Vec<Item>> {
        self.rows(&format!("SELECT json FROM items WHERE state IN {TERMINAL} ORDER BY updated_ms DESC, id DESC LIMIT ?1"), params![limit as i64])
    }

    /// Every item (finished or not) with `updated_ms >= ms`, optionally of one kind, ascending by
    /// `(updated_ms, id)`, at most `limit`.
    pub fn since(&self, ms: u64, kind: Option<Kind>, limit: usize) -> rusqlite::Result<Vec<Item>> {
        self.rows(
            "SELECT json FROM items WHERE updated_ms >= ?1 AND (?2 IS NULL OR kind = ?2) ORDER BY updated_ms, id LIMIT ?3",
            params![ms as i64, kind.map(kind_str), limit as i64],
        )
    }

    pub fn get(&self, id: u64) -> rusqlite::Result<Option<Item>> {
        Ok(self.rows("SELECT json FROM items WHERE id = ?1", params![id as i64])?.into_iter().next())
    }

    pub fn ping(&self) -> bool {
        self.db.query_row("SELECT 1", [], |r| r.get::<_, i64>(0)).is_ok()
    }
}

fn kind_str(k: Kind) -> &'static str {
    if k == Kind::Job { "job" } else { "lease" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_queue::State;

    fn store() -> Store {
        Store::open(Path::new(":memory:")).unwrap()
    }

    /// An item as stored before `started_ms` existed.
    fn old_json(id: u64, kind: &str, state: &str, updated_ms: u64) -> String {
        format!(
            r#"{{"id":{id},"kind":"{kind}","name":"n{id}","pos":{id},"steps":[{{"lanes":["a"]}}],"state":"{state}","ttl_s":60,"created_ms":1,"updated_ms":{updated_ms},"granted_ms":null,"expires_ms":9}}"#
        )
    }

    fn item(id: u64, kind: &str, state: &str, updated_ms: u64) -> Item {
        serde_json::from_str(&old_json(id, kind, state, updated_ms)).unwrap()
    }

    fn ids(items: &[Item]) -> Vec<u64> {
        items.iter().map(|i| i.id).collect()
    }

    #[test]
    fn since_returns_finished_and_active_ascending_within_limit() {
        let s = store();
        s.save(&[
            item(1, "job", "done", 100),
            item(2, "job", "running", 300),
            item(3, "lease", "cancelled", 200),
            item(4, "job", "queued", 200),
            item(5, "job", "failed", 50),
        ])
        .unwrap();
        assert_eq!(ids(&s.since(100, None, 500).unwrap()), [1, 3, 4, 2], "ascending by (updated_ms, id), 5 is older");
        assert_eq!(ids(&s.since(100, None, 2).unwrap()), [1, 3]);
        assert_eq!(ids(&s.since(200, Some(Kind::Job), 500).unwrap()), [4, 2]);
        assert!(s.since(301, None, 500).unwrap().is_empty());
    }

    #[test]
    fn an_item_stored_before_started_ms_loads() {
        let s = store();
        s.db.execute(
            "INSERT INTO items (id, kind, state, updated_ms, json) VALUES (7, 'job', 'done', 500, ?1)",
            params![old_json(7, "job", "done", 500)],
        )
        .unwrap();
        let got = s.since(0, None, 10).unwrap();
        assert_eq!(ids(&got), [7]);
        assert_eq!((got[0].state, got[0].started_ms), (State::Done, None));
        let wire = serde_json::to_value(&got[0]).unwrap();
        assert!(wire.get("started_ms").is_none(), "absent started_ms is not serialized");
    }
}
