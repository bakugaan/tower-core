//! Writes: create / update / trash / restore with per-row version check. Every change is recorded
//! in `audit_log` under a batch; undo replays a batch backwards.

use crate::schema::{Entity, Field, Kind, registry};
use crate::{ensure_option, now};
use anyhow::{Result, anyhow, bail};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

#[derive(Debug)]
pub struct Conflict {
    pub entity: String,
    pub id: i64,
    pub expected: i64,
    pub actual: i64,
}
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "conflict: {} #{} changed meanwhile (you had v{}, now v{})", self.entity, self.id, self.expected, self.actual)
    }
}
impl std::error::Error for Conflict {}

pub fn new_batch(tx: &Connection, actor: &str, label: &str) -> Result<i64> {
    tx.execute("INSERT INTO batches (actor, ts, label) VALUES (?,?,?)", params![actor, now(), label])?;
    Ok(tx.last_insert_rowid())
}

fn audit(tx: &Connection, batch: i64, actor: &str, entity: &str, id: i64, action: &str, field: Option<&str>, old: &Value, new: &Value) -> Result<()> {
    tx.execute(
        "INSERT INTO audit_log (batch_id, ts, actor, entity, row_id, action, field, old, new) VALUES (?,?,?,?,?,?,?,?,?)",
        params![batch, now(), actor, entity, id, action, field, old.to_string(), new.to_string()],
    )?;
    Ok(())
}

/// For composite actions (e.g. `sale::mark_sold`) that write rows outside `create_in`/`update_in`.
#[allow(clippy::too_many_arguments)]
pub fn audit_pub(tx: &Connection, batch: i64, actor: &str, entity: &str, id: i64, action: &str, field: Option<&str>, old: &Value, new: &Value) -> Result<()> {
    audit(tx, batch, actor, entity, id, action, field, old, new)
}

fn entity(key: &str) -> Result<&'static Entity> {
    registry().get(key).ok_or_else(|| anyhow!("unknown entity {key}"))
}

fn rel_ids(tx: &Connection, f: &Field, id: i64, table: &str) -> Result<Vec<i64>> {
    let r = f.rel.as_ref().unwrap();
    let sql = format!("SELECT x FROM (SELECT ({}) AS x FROM {table} t WHERE t.id = ?)", "NULL");
    let _ = sql;
    if let Some((jt, me, other)) = r.join {
        let mut st = tx.prepare_cached(&format!("SELECT {other} FROM {jt} WHERE {me} = ? ORDER BY rowid"))?;
        let v = st.query_map([id], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    } else if let Some(col) = r.fk_col {
        let v: Option<i64> = tx.query_row(&format!("SELECT {col} FROM {table} WHERE id = ?"), [id], |r| r.get(0))?;
        Ok(v.into_iter().collect())
    } else {
        bail!("relation {} is read-only", f.key)
    }
}

fn read_cell(tx: &Connection, e: &Entity, f: &Field, id: i64) -> Result<Value> {
    if f.kind == Kind::Relation {
        return Ok(json!(rel_ids(tx, f, id, e.table)?));
    }
    let col = f.col.ok_or_else(|| anyhow!("field {} is read-only", f.key))?;
    let v: SqlValue = tx.query_row(&format!("SELECT {col} FROM {} WHERE id = ?", e.table), [id], |r| r.get(0))?;
    Ok(crate::query::sql_to_json(Some(f), v))
}

/// Normalise an incoming value for a field and write it. Returns the stored value.
fn write_cell(tx: &Connection, e: &Entity, f: &Field, id: i64, v: &Value) -> Result<Value> {
    if !f.editable {
        bail!("field {} is read-only", f.key);
    }
    if f.kind == Kind::Relation {
        let r = f.rel.as_ref().unwrap();
        let ids: Vec<i64> = match v {
            Value::Null => vec![],
            Value::Array(a) => a.iter().filter_map(|x| x.as_i64().or_else(|| x.get("id").and_then(|i| i.as_i64()))).collect(),
            x => x.as_i64().into_iter().collect(),
        };
        let target = entity(r.target)?;
        for i in &ids {
            let ok: bool = tx.query_row(&format!("SELECT COUNT(*) > 0 FROM {} WHERE id = ?", target.table), [i], |r| r.get(0))?;
            if !ok {
                bail!("{} #{i} does not exist", target.singular);
            }
        }
        if let Some((jt, me, other)) = r.join {
            tx.execute(&format!("DELETE FROM {jt} WHERE {me} = ?"), [id])?;
            for i in &ids {
                tx.execute(&format!("INSERT OR IGNORE INTO {jt} ({me}, {other}) VALUES (?, ?)"), [id, *i])?;
            }
        } else if let Some(col) = r.fk_col {
            if ids.len() > 1 {
                bail!("{} takes one value", f.label);
            }
            if col == "parent_id" && ids.first() == Some(&id) {
                bail!("a product cannot be its own parent");
            }
            tx.execute(&format!("UPDATE {} SET {col} = ? WHERE id = ?", e.table), params![ids.first(), id])?;
        }
        return Ok(json!(ids));
    }
    let col = f.col.unwrap();
    let (sql_v, stored): (SqlValue, Value) = match f.kind {
        Kind::Number | Kind::Money => match v {
            Value::Null => (SqlValue::Null, Value::Null),
            Value::String(s) if s.trim().is_empty() => (SqlValue::Null, Value::Null),
            Value::String(s) => {
                let n: f64 = s.trim().replace('€', "").replace(' ', "").replace(',', ".").parse().map_err(|_| anyhow!("'{s}' is not a number"))?;
                (SqlValue::Real(n), json!(n))
            }
            Value::Number(n) => (SqlValue::Real(n.as_f64().unwrap()), v.clone()),
            _ => bail!("{} expects a number", f.label),
        },
        Kind::Checkbox => {
            let b = v.as_bool().unwrap_or(false);
            (SqlValue::Integer(b as i64), json!(b))
        }
        Kind::Multi => {
            let list: Vec<String> = match v {
                Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect(),
                Value::String(s) if !s.trim().is_empty() => vec![s.trim().to_string()],
                _ => vec![],
            };
            for o in &list {
                ensure_option(tx, e.key, f.key, o)?;
            }
            let j = json!(list);
            (SqlValue::Text(j.to_string()), j)
        }
        Kind::Select | Kind::Status => match v.as_str().map(str::trim) {
            Some(s) if !s.is_empty() => {
                if f.kind == Kind::Select {
                    ensure_option(tx, e.key, f.key, s)?;
                } else {
                    let ok: bool = tx.query_row(
                        "SELECT COUNT(*) > 0 FROM prop_options WHERE entity = ? AND field = ? AND name = ?",
                        params![e.key, f.key, s],
                        |r| r.get(0),
                    )?;
                    if !ok {
                        bail!("'{s}' is not a {} option", f.label);
                    }
                }
                (SqlValue::Text(s.into()), json!(s))
            }
            _ => (SqlValue::Null, Value::Null),
        },
        Kind::Date => match v.as_str().map(str::trim) {
            Some(s) if !s.is_empty() => {
                let d = &s[..s.len().min(19)];
                if chrono::NaiveDate::parse_from_str(&d[..d.len().min(10)], "%Y-%m-%d").is_err() {
                    bail!("'{s}' is not a date (YYYY-MM-DD)");
                }
                (SqlValue::Text(d.into()), json!(d))
            }
            _ => (SqlValue::Null, Value::Null),
        },
        Kind::Title => {
            let s = v.as_str().unwrap_or("").to_string();
            (SqlValue::Text(s.clone()), json!(s))
        }
        _ => match v.as_str() {
            Some(s) if !s.is_empty() => (SqlValue::Text(s.into()), json!(s)),
            _ => (SqlValue::Null, Value::Null),
        },
    };
    tx.execute(&format!("UPDATE {} SET {col} = ? WHERE id = ?", e.table), params![sql_v, id])?;
    Ok(stored)
}

fn current_version(tx: &Connection, e: &Entity, id: i64) -> Result<i64> {
    tx.query_row(&format!("SELECT version FROM {} WHERE id = ?", e.table), [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| anyhow!("{} #{id} not found", e.singular))
}

fn bump(tx: &Connection, e: &Entity, id: i64) -> Result<i64> {
    tx.execute(&format!("UPDATE {} SET version = version + 1, updated_at = ? WHERE id = ?", e.table), params![now(), id])?;
    current_version(tx, e, id)
}

/// Field-level changes on one row. `expected` = the version the client last saw (None = no check).
/// `changes` keys are field keys, plus `_note` for the Markdown body.
pub fn update_in(tx: &Transaction, batch: i64, actor: &str, ekey: &str, id: i64, expected: Option<i64>, changes: &serde_json::Map<String, Value>) -> Result<i64> {
    let e = entity(ekey)?;
    let cur = current_version(tx, e, id)?;
    if let Some(x) = expected {
        if x != cur {
            return Err(Conflict { entity: ekey.into(), id, expected: x, actual: cur }.into());
        }
    }
    let mut changed = false;
    for (k, v) in changes {
        if k == "_note" {
            let old: String = tx.query_row(&format!("SELECT note_md FROM {} WHERE id = ?", e.table), [id], |r| r.get(0))?;
            let new = v.as_str().unwrap_or("");
            if old != new {
                tx.execute(&format!("UPDATE {} SET note_md = ? WHERE id = ?", e.table), params![new, id])?;
                audit(tx, batch, actor, ekey, id, "update", Some("_note"), &json!(old), &json!(new))?;
                changed = true;
            }
            continue;
        }
        let f = e.field(k).ok_or_else(|| anyhow!("unknown field {k}"))?;
        let old = read_cell(tx, e, f, id)?;
        let new = write_cell(tx, e, f, id, v)?;
        if old != new {
            audit(tx, batch, actor, ekey, id, "update", Some(f.key), &old, &new)?;
            changed = true;
        }
    }
    if changed { bump(tx, e, id) } else { Ok(cur) }
}

pub fn update(c: &mut Connection, actor: &str, ekey: &str, id: i64, expected: Option<i64>, changes: &serde_json::Map<String, Value>) -> Result<(i64, i64)> {
    let tx = c.transaction()?;
    let batch = new_batch(&tx, actor, &format!("edit {ekey} #{id}"))?;
    let v = update_in(&tx, batch, actor, ekey, id, expected, changes)?;
    tx.commit()?;
    Ok((v, batch))
}

/// Same changes on many rows (bulk edit), one batch = one undo step. No version check.
pub fn bulk_update(c: &mut Connection, actor: &str, ekey: &str, ids: &[i64], changes: &serde_json::Map<String, Value>) -> Result<i64> {
    let tx = c.transaction()?;
    let batch = new_batch(&tx, actor, &format!("bulk edit {} {ekey}", ids.len()))?;
    for id in ids {
        update_in(&tx, batch, actor, ekey, *id, None, changes)?;
    }
    tx.commit()?;
    Ok(batch)
}

pub fn create_in(tx: &Transaction, batch: i64, actor: &str, ekey: &str, values: &serde_json::Map<String, Value>) -> Result<i64> {
    let e = entity(ekey)?;
    let ts = now();
    tx.execute(&format!("INSERT INTO {} (created_at, updated_at) VALUES (?, ?)", e.table), params![ts, ts])?;
    let id = tx.last_insert_rowid();
    for f in &e.fields {
        if f.kind == Kind::AutoId {
            tx.execute(
                &format!("UPDATE {t} SET {k} = (SELECT COALESCE(MAX({k}), 0) + 1 FROM {t}) WHERE id = ?", t = e.table, k = f.key),
                [id],
            )?;
        }
    }
    if ekey == "orders" && !values.contains_key("origin") {
        tx.execute("UPDATE orders SET origin = 'manuell' WHERE id = ?", [id])?;
    }
    audit(tx, batch, actor, ekey, id, "create", None, &Value::Null, &json!(values))?;
    for (k, v) in values {
        if k == "_note" {
            tx.execute(&format!("UPDATE {} SET note_md = ? WHERE id = ?", e.table), params![v.as_str().unwrap_or(""), id])?;
            continue;
        }
        let f = e.field(k).ok_or_else(|| anyhow!("unknown field {k}"))?;
        write_cell(tx, e, f, id, v)?;
    }
    Ok(id)
}

pub fn create(c: &mut Connection, actor: &str, ekey: &str, values: &serde_json::Map<String, Value>) -> Result<(i64, i64)> {
    let tx = c.transaction()?;
    let batch = new_batch(&tx, actor, &format!("new {ekey}"))?;
    let id = create_in(&tx, batch, actor, ekey, values)?;
    tx.commit()?;
    Ok((id, batch))
}

/// Move rows to the trash (soft delete) or restore them.
pub fn set_trashed(c: &mut Connection, actor: &str, ekey: &str, ids: &[i64], trashed: bool) -> Result<i64> {
    let e = entity(ekey)?;
    let tx = c.transaction()?;
    let label = format!("{} {} {ekey}", if trashed { "trash" } else { "restore" }, ids.len());
    let batch = new_batch(&tx, actor, &label)?;
    let ts = now();
    for id in ids {
        let old: Option<String> = tx.query_row(&format!("SELECT deleted_at FROM {} WHERE id = ?", e.table), [id], |r| r.get(0))?;
        let new = if trashed { Some(ts.clone()) } else { None };
        if old.is_some() == trashed {
            continue;
        }
        tx.execute(&format!("UPDATE {} SET deleted_at = ? WHERE id = ?", e.table), params![new, id])?;
        bump(&tx, e, *id)?;
        audit(&tx, batch, actor, ekey, *id, if trashed { "delete" } else { "restore" }, None, &json!(old), &json!(new))?;
    }
    tx.commit()?;
    Ok(batch)
}

/// Undo one batch: reverse its audit entries newest-first. Returns affected (entity, id) pairs.
pub fn undo(c: &mut Connection, actor: &str, batch: i64) -> Result<Vec<(String, i64)>> {
    let tx = c.transaction()?;
    let undone: Option<i64> = tx.query_row("SELECT undone FROM batches WHERE id = ?", [batch], |r| r.get(0)).optional()?;
    match undone {
        None => bail!("unknown batch {batch}"),
        Some(1) => bail!("already undone"),
        _ => {}
    }
    let entries: Vec<(String, i64, String, Option<String>, String)> = {
        let mut st = tx.prepare("SELECT entity, row_id, action, field, old FROM audit_log WHERE batch_id = ? ORDER BY id DESC")?;
        st.query_map([batch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let ub = new_batch(&tx, actor, &format!("undo #{batch}"))?;
    let mut touched = Vec::new();
    for (ekey, id, action, field, old) in entries {
        let e = entity(&ekey)?;
        let old: Value = serde_json::from_str(&old).unwrap_or(Value::Null);
        match action.as_str() {
            "update" => {
                let mut m = serde_json::Map::new();
                m.insert(field.unwrap_or_default(), old);
                update_in(&tx, ub, actor, &ekey, id, None, &m)?;
            }
            "create" | "restore" => {
                tx.execute(&format!("UPDATE {} SET deleted_at = ? WHERE id = ?", e.table), params![now(), id])?;
                bump(&tx, e, id)?;
                audit(&tx, ub, actor, &ekey, id, "delete", None, &Value::Null, &Value::Null)?;
            }
            "delete" => {
                tx.execute(&format!("UPDATE {} SET deleted_at = NULL WHERE id = ?", e.table), [id])?;
                bump(&tx, e, id)?;
                audit(&tx, ub, actor, &ekey, id, "restore", None, &Value::Null, &Value::Null)?;
            }
            _ => {}
        }
        touched.push((ekey, id));
    }
    tx.execute("UPDATE batches SET undone = 1 WHERE id = ?", [batch])?;
    tx.commit()?;
    Ok(touched)
}
