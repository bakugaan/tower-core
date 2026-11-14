//! Saved views: the only place that writes the `views` table (besides migrations and option renames in
//! `write::rename_in_views`). Positions are dense per entity (0..n, migration 010); create / delete /
//! reorder are audited under the pseudo-entity `_views` and reverted by `write::undo`. Config / name / type
//! edits are not audited — the ⚙ panel saves them debounced on every click (UI state, not business data).

use crate::now;
use crate::schema::registry;
use crate::write::{audit_pub, new_batch};
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

/// Audit-log entity of view writes (never a registry entity).
pub const VIEWS: &str = "_views";

fn check_entity(entity: &str) -> Result<()> {
    registry().get(entity).ok_or_else(|| anyhow!("unknown entity {entity}"))?;
    Ok(())
}

fn ids_of(tx: &Connection, entity: &str) -> Result<Vec<i64>> {
    let mut st = tx.prepare("SELECT id FROM views WHERE entity = ? ORDER BY position, id")?;
    let r = st.query_map([entity], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(r)
}

/// Write positions 0..n in the given order (ids of one entity).
fn renumber(tx: &Connection, ids: &[i64]) -> Result<()> {
    for (i, id) in ids.iter().enumerate() {
        tx.execute("UPDATE views SET position = ? WHERE id = ?", params![i as i64, id])?;
    }
    Ok(())
}

/// `ids` first in the given order, every other view of the entity keeps its relative order after them.
/// Unknown / foreign ids are ignored (same rule as `write::reorder_options`).
fn merged_order(cur: &[i64], ids: &[i64]) -> Vec<i64> {
    let mut out: Vec<i64> = Vec::with_capacity(cur.len());
    for id in ids {
        if cur.contains(id) && !out.contains(id) {
            out.push(*id);
        }
    }
    let rest: Vec<i64> = cur.iter().copied().filter(|id| !out.contains(id)).collect();
    out.extend(rest);
    out
}

fn row_json(tx: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(tx
        .query_row(
            "SELECT entity, name, type, position, config, notion_view_id, import_note, created_at FROM views WHERE id = ?",
            [id],
            |r| {
                Ok(json!({
                    "id": id, "entity": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "type": r.get::<_, String>(2)?,
                    "position": r.get::<_, i64>(3)?, "config": r.get::<_, String>(4)?, "notion_view_id": r.get::<_, Option<String>>(5)?,
                    "import_note": r.get::<_, Option<String>>(6)?, "created_at": r.get::<_, String>(7)?,
                }))
            },
        )
        .optional()?)
}

/// Insert a view at `at` (None = last); later views shift down. Returns the new id.
fn insert_at(tx: &Connection, entity: &str, name: &str, vtype: &str, config: &str, at: Option<usize>) -> Result<i64> {
    let mut order = ids_of(tx, entity)?;
    tx.execute(
        "INSERT INTO views (entity, name, type, position, config, created_at, updated_at) VALUES (?,?,?,?,?,?,?)",
        params![entity, name, vtype, order.len() as i64, config, now(), now()],
    )?;
    let id = tx.last_insert_rowid();
    order.insert(at.unwrap_or(order.len()).min(order.len()), id);
    renumber(tx, &order)?;
    Ok(id)
}

/// Create a view (`at` None = append). Audited; returns (id, batch).
pub fn create(c: &mut Connection, actor: &str, entity: &str, name: &str, vtype: &str, config: &Value, at: Option<usize>) -> Result<(i64, i64)> {
    check_entity(entity)?;
    let name = name.trim();
    if name.is_empty() {
        bail!("name required");
    }
    let tx = c.transaction()?;
    let batch = new_batch(&tx, actor, &format!("Ansicht „{name}“ angelegt"))?;
    let id = insert_at(&tx, entity, name, vtype, &config.to_string(), at)?;
    audit_pub(&tx, batch, actor, VIEWS, id, "create", Some(entity), &Value::Null, &row_json(&tx, id)?.unwrap_or_default())?;
    tx.commit()?;
    Ok((id, batch))
}

/// Change name / type / config (any subset). Not audited (see module doc).
pub fn update(c: &mut Connection, id: i64, name: Option<&str>, vtype: Option<&str>, config: Option<&Value>) -> Result<()> {
    let tx = c.transaction()?;
    if tx.query_row("SELECT 1 FROM views WHERE id = ?", [id], |_| Ok(())).optional()?.is_none() {
        bail!("unknown view {id}");
    }
    if let Some(n) = name.map(str::trim) {
        if n.is_empty() {
            bail!("name required");
        }
        tx.execute("UPDATE views SET name = ? WHERE id = ?", params![n, id])?;
    }
    if let Some(t) = vtype {
        tx.execute("UPDATE views SET type = ? WHERE id = ?", params![t, id])?;
    }
    if let Some(cfg) = config {
        tx.execute("UPDATE views SET config = ? WHERE id = ?", params![cfg.to_string(), id])?;
    }
    tx.execute("UPDATE views SET version = version + 1, updated_at = ? WHERE id = ?", params![now(), id])?;
    tx.commit()?;
    Ok(())
}

/// Delete a view (never an entity's last one). Audited with the full row, so undo restores it in place.
/// Returns (entity, batch).
pub fn delete(c: &mut Connection, actor: &str, id: i64) -> Result<(String, i64)> {
    let tx = c.transaction()?;
    let row = row_json(&tx, id)?.ok_or_else(|| anyhow!("unknown view {id}"))?;
    let entity = row["entity"].as_str().unwrap_or_default().to_string();
    let mut order = ids_of(&tx, &entity)?;
    if order.len() <= 1 {
        bail!("Die letzte Ansicht einer Datenbank kann nicht gelöscht werden");
    }
    let batch = new_batch(&tx, actor, &format!("Ansicht „{}“ gelöscht", row["name"].as_str().unwrap_or_default()))?;
    tx.execute("DELETE FROM views WHERE id = ?", [id])?;
    order.retain(|x| *x != id);
    renumber(&tx, &order)?;
    audit_pub(&tx, batch, actor, VIEWS, id, "delete", Some(&entity), &row, &Value::Null)?;
    tx.commit()?;
    Ok((entity, batch))
}

/// Set an entity's view order in one transaction (see `merged_order`). Audited; returns the batch.
pub fn reorder(c: &mut Connection, actor: &str, entity: &str, ids: &[i64]) -> Result<i64> {
    check_entity(entity)?;
    let tx = c.transaction()?;
    let batch = new_batch(&tx, actor, "Ansichten umsortiert")?;
    let cur = ids_of(&tx, entity)?;
    let next = merged_order(&cur, ids);
    renumber(&tx, &next)?;
    audit_pub(&tx, batch, actor, VIEWS, 0, "order", Some(entity), &json!(cur), &json!(next))?;
    tx.commit()?;
    Ok(batch)
}

/// Revert one audited view write inside `write::undo`'s transaction. Returns whether anything changed.
pub(crate) fn undo_entry(tx: &Transaction, batch: i64, actor: &str, id: i64, action: &str, entity: &str, old: &Value, new: &Value) -> Result<bool> {
    match action {
        "create" => {
            if tx.execute("DELETE FROM views WHERE id = ?", [id])? == 0 {
                return Ok(false);
            }
            renumber(tx, &ids_of(tx, entity)?)?;
            audit_pub(tx, batch, actor, VIEWS, id, "delete", Some(entity), new, &Value::Null)?;
            Ok(true)
        }
        "delete" => {
            // restore under the old id when it is still free (links `#v=<id>` keep working), at its old place
            let free = tx.query_row("SELECT 1 FROM views WHERE id = ?", [id], |_| Ok(())).optional()?.is_none();
            let mut order = ids_of(tx, entity)?;
            tx.execute(
                "INSERT INTO views (id, entity, name, type, position, config, notion_view_id, import_note, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?)",
                params![
                    if free { Some(id) } else { None },
                    entity,
                    old["name"].as_str().unwrap_or("Ansicht"),
                    old["type"].as_str().unwrap_or("table"),
                    order.len() as i64,
                    old["config"].as_str().unwrap_or("{}"),
                    old["notion_view_id"].as_str(),
                    old["import_note"].as_str(),
                    old["created_at"].as_str().unwrap_or_default(),
                    now()
                ],
            )?;
            let nid = tx.last_insert_rowid();
            let at = old["position"].as_i64().unwrap_or(order.len() as i64).clamp(0, order.len() as i64) as usize;
            order.insert(at, nid);
            renumber(tx, &order)?;
            audit_pub(tx, batch, actor, VIEWS, nid, "create", Some(entity), &Value::Null, old)?;
            Ok(true)
        }
        "order" => {
            let ids: Vec<i64> = serde_json::from_value(old.clone()).unwrap_or_default();
            let cur = ids_of(tx, entity)?;
            let next = merged_order(&cur, &ids);
            renumber(tx, &next)?;
            audit_pub(tx, batch, actor, VIEWS, 0, "order", Some(entity), &json!(cur), &json!(next))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write::undo;

    fn names(c: &Connection, e: &str) -> Vec<String> {
        let mut st = c.prepare("SELECT name || ':' || position FROM views WHERE entity = ? ORDER BY position, id").unwrap();
        st.query_map([e], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn create_reorder_delete_undo() {
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        c.execute("DELETE FROM views", []).unwrap();
        let cfg = json!({"columns": []});
        let (a, _) = create(&mut c, "t", "products", "A", "table", &cfg, None).unwrap();
        let (b, _) = create(&mut c, "t", "products", "B", "table", &cfg, None).unwrap();
        let (cc, _) = create(&mut c, "t", "products", "C", "gallery", &cfg, Some(0)).unwrap();
        assert_eq!(names(&c, "products"), ["C:0", "A:1", "B:2"]);
        assert!(create(&mut c, "t", "nope", "X", "table", &cfg, None).is_err());

        // partial list: named first, rest keep their order; foreign ids ignored
        let ob = reorder(&mut c, "t", "products", &[b, 999]).unwrap();
        assert_eq!(names(&c, "products"), ["B:0", "C:1", "A:2"]);
        undo(&mut c, "t", ob).unwrap();
        assert_eq!(names(&c, "products"), ["C:0", "A:1", "B:2"]);

        // delete in the middle, undo restores same id at the same place with its config
        c.execute("UPDATE views SET config = '{\"wrap\":true}' WHERE id = ?", [a]).unwrap();
        let (ent, db) = delete(&mut c, "t", a).unwrap();
        assert_eq!(ent, "products");
        assert_eq!(names(&c, "products"), ["C:0", "B:1"]);
        let touched = undo(&mut c, "t", db).unwrap();
        assert_eq!(touched, vec![(VIEWS.to_string(), a)]);
        assert_eq!(names(&c, "products"), ["C:0", "A:1", "B:2"]);
        let cfg_a: String = c.query_row("SELECT config FROM views WHERE id = ?", [a], |r| r.get(0)).unwrap();
        assert_eq!(cfg_a, "{\"wrap\":true}");

        // the last view of an entity is never deleted
        delete(&mut c, "t", a).unwrap();
        delete(&mut c, "t", b).unwrap();
        assert!(delete(&mut c, "t", cc).is_err());
    }

    #[test]
    fn undo_create_removes_view() {
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let before = names(&c, "orders").len();
        let (_, batch) = create(&mut c, "t", "orders", "Neu", "table", &json!({}), None).unwrap();
        assert_eq!(names(&c, "orders").len(), before + 1);
        undo(&mut c, "t", batch).unwrap();
        assert_eq!(names(&c, "orders").len(), before);
    }
}
