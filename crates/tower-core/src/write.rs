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

/// For composite actions (e.g. `sale::sell`) that write rows outside `create_in`/`update_in`.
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

// ── stock follows the Auftrag (sale model) ──────────────────────────────────
// Bestand (products.quantity) = units on hand. A live Position holds `quantity` units of its product; the stock
// moves only when a Position's "live" state (or its product / quantity) changes, computed before and after the
// write, in the same batch. Wiederholbar products are not tracked. Undo replays the audited Bestand entries
// itself, so it never runs these hooks (no double counting).

/// Positionen whose live state a change to row `ekey #id` can flip.
fn stock_items(tx: &Connection, ekey: &str, id: i64) -> Result<Vec<i64>> {
    Ok(match ekey {
        "orders" => {
            let mut st = tx.prepare_cached("SELECT id FROM order_items WHERE order_id = ?")?;
            st.query_map([id], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?
        }
        "order_items" => vec![id],
        _ => vec![],
    })
}

/// Is this Position live — not trashed, its Auftrag not trashed and not Canceled? Returns (product, units) when it is.
pub fn live_position(tx: &Connection, item: i64) -> Result<Option<(i64, f64)>> {
    Ok(tx
        .query_row(
            "SELECT i.product_id, COALESCE(i.quantity, 1) FROM order_items i LEFT JOIN orders o ON o.id = i.order_id
             WHERE i.id = ? AND i.deleted_at IS NULL AND i.product_id IS NOT NULL
               AND (i.order_id IS NULL OR (o.deleted_at IS NULL AND COALESCE(o.status, '') <> 'Canceled'))",
            [item],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)),
        )
        .optional()?)
}

/// Units held per product by the live Positionen among `items`.
fn held(tx: &Connection, items: &[i64]) -> Result<std::collections::BTreeMap<i64, f64>> {
    let mut m = std::collections::BTreeMap::new();
    for i in items {
        if let Some((p, q)) = live_position(tx, *i)? {
            *m.entry(p).or_insert(0.0) += q;
        }
    }
    Ok(m)
}

/// Move Bestand by the difference of held units before/after a write (units no longer held go back to stock).
/// Never below 0; Wiederholbar products are skipped.
fn settle(tx: &Transaction, batch: i64, actor: &str, before: &std::collections::BTreeMap<i64, f64>, after: &std::collections::BTreeMap<i64, f64>) -> Result<()> {
    let mut pids: Vec<i64> = before.keys().chain(after.keys()).copied().collect();
    pids.sort();
    pids.dedup();
    for pid in pids {
        let diff = before.get(&pid).copied().unwrap_or(0.0) - after.get(&pid).copied().unwrap_or(0.0);
        if diff == 0.0 {
            continue;
        }
        let row: Option<(bool, Option<f64>)> = tx.query_row("SELECT repeatable, quantity FROM products WHERE id = ?", [pid], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some((repeatable, qty)) = row else { continue };
        if repeatable {
            continue;
        }
        let new = qty.unwrap_or(0.0) + diff;
        if new < 0.0 {
            let no: Option<i64> = tx.query_row("SELECT artikel_no FROM products WHERE id = ?", [pid], |r| r.get(0))?;
            bail!("Bestand reicht nicht: AD-{} hat {} Stück, gebraucht {} — erst Bestand korrigieren", no.unwrap_or(pid), qty.unwrap_or(0.0), -diff);
        }
        let mut m = serde_json::Map::new();
        m.insert("quantity".into(), json!(new));
        update_cells(tx, batch, actor, "products", pid, None, &m)?;
    }
    Ok(())
}

fn moves_stock(ekey: &str, changes: &serde_json::Map<String, Value>) -> bool {
    match ekey {
        "orders" => changes.contains_key("status"),
        "order_items" => ["product", "quantity", "order"].iter().any(|k| changes.contains_key(*k)),
        _ => false,
    }
}

/// Field-level changes on one row. `expected` = the version the client last saw (None = no check).
/// `changes` keys are field keys, plus `_note` for the Markdown body. Adjusts Bestand when a Position's live
/// state changes (Auftrag status ↔ Canceled, Position product / quantity / Auftrag).
pub fn update_in(tx: &Transaction, batch: i64, actor: &str, ekey: &str, id: i64, expected: Option<i64>, changes: &serde_json::Map<String, Value>) -> Result<i64> {
    let items = if moves_stock(ekey, changes) { stock_items(tx, ekey, id)? } else { vec![] };
    let before = held(tx, &items)?;
    let v = update_cells(tx, batch, actor, ekey, id, expected, changes)?;
    if !items.is_empty() {
        let after = held(tx, &items)?;
        settle(tx, batch, actor, &before, &after)?;
    }
    Ok(v)
}

/// `update_in` without the stock hook (undo replays audited Bestand changes itself).
fn update_cells(tx: &Transaction, batch: i64, actor: &str, ekey: &str, id: i64, expected: Option<i64>, changes: &serde_json::Map<String, Value>) -> Result<i64> {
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
            if ekey == "products" && f.key == "progress" && new.as_str().is_some_and(|x| x.eq_ignore_ascii_case(CHANGED)) {
                flag_changed(tx, actor, id, &old)?;
            }
        }
    }
    if changed { bump(tx, e, id) } else { Ok(cur) }
}

/// Progress option that puts a product on the Prüfliste.
pub const CHANGED: &str = "Product was Changed";

/// Prüfliste entry (kind `changed`) for a product whose Progress was set to "Product was Changed".
/// One entry per product: setting it again after "Geprüft" reopens that entry with the new actor/time.
fn flag_changed(tx: &Connection, actor: &str, id: i64, old: &Value) -> Result<()> {
    let ts = crate::now();
    let raw = json!({"actor": actor, "at": ts, "from": old});
    tx.execute(
        "INSERT INTO import_review (product_notion_id, product_id, kind, reason, raw, created_at) VALUES (?1, ?2, 'changed', ?3, ?4, ?5)
         ON CONFLICT (product_notion_id, kind) DO UPDATE SET reason = excluded.reason, raw = excluded.raw, created_at = excluded.created_at,
           resolved_at = NULL, resolved_by = NULL, resolution = NULL",
        params![format!("changed:{id}"), id, format!("Progress auf „{CHANGED}“ gesetzt von {actor}"), raw.to_string(), ts],
    )?;
    Ok(())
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
    create_row(tx, batch, actor, ekey, values, true)
}

/// Create a row recording a past sale (Prüfliste "Auftrag anlegen"): its units left the stock long ago, so a new
/// Position does not take Bestand.
pub fn create_in_history(tx: &Transaction, batch: i64, actor: &str, ekey: &str, values: &serde_json::Map<String, Value>) -> Result<i64> {
    create_row(tx, batch, actor, ekey, values, false)
}

fn create_row(tx: &Transaction, batch: i64, actor: &str, ekey: &str, values: &serde_json::Map<String, Value>, stock: bool) -> Result<i64> {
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
    // New-product defaults (the Notion "new entry" template, 2026-11-04): Progress New Product, Produkt oder
    // Dienstleistung = Produkt, Pieces per Unit 1, Bestand 1. Only for fields the caller did not give.
    // Lead Time / Date of Sale / Kunde / Lieferstatus of the Notion template are derived here, not set.
    let mut values = values.clone();
    if ekey == "products" {
        for (k, v) in [("progress", json!("New Product")), ("kind", json!(["Produkt"])), ("pieces_per_unit", json!(1)), ("quantity", json!(1))] {
            values.entry(k).or_insert(v);
        }
    }
    let values = &values;
    audit(tx, batch, actor, ekey, id, "create", None, &Value::Null, &json!(values))?;
    for (k, v) in values {
        if k == "_note" {
            tx.execute(&format!("UPDATE {} SET note_md = ? WHERE id = ?", e.table), params![v.as_str().unwrap_or(""), id])?;
            continue;
        }
        let f = e.field(k).ok_or_else(|| anyhow!("unknown field {k}"))?;
        write_cell(tx, e, f, id, v)?;
    }
    if ekey == "order_items" && stock {
        // a new live Position takes its units from Bestand
        let after = held(tx, &[id])?;
        settle(tx, batch, actor, &Default::default(), &after)?;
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

/// Retire a select/multi option: strip it from every row that carries it (trashed rows included, one batch =
/// one undo step; undo re-creates the option through `write_cell`) and delete it from `prop_options`.
/// `dry` only counts the rows. Status options are workflow states and cannot be retired here.
pub fn delete_option(c: &mut Connection, actor: &str, ekey: &str, fkey: &str, name: &str, dry: bool) -> Result<(usize, Option<i64>)> {
    let e = entity(ekey)?;
    let f = e.field(fkey).ok_or_else(|| anyhow!("unknown field {fkey}"))?;
    let col = f.col.ok_or_else(|| anyhow!("field {fkey} is read-only"))?;
    let filter = match f.kind {
        Kind::Multi => format!("EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid({col}) THEN {col} ELSE '[]' END) WHERE value = ?1)"),
        Kind::Select => format!("{col} = ?1"),
        _ => return Err(anyhow!("only select / multi-select options can be deleted")),
    };
    let tx = c.transaction()?;
    let ids: Vec<i64> = {
        let mut st = tx.prepare(&format!("SELECT id FROM {} WHERE {filter}", e.table))?;
        let rows = st.query_map([name], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if dry {
        return Ok((ids.len(), None));
    }
    let batch = if ids.is_empty() {
        None
    } else {
        let b = new_batch(&tx, actor, &format!("delete option {ekey}.{fkey} \"{name}\""))?;
        for id in &ids {
            let mut ch = serde_json::Map::new();
            let new = match read_cell(&tx, e, f, *id)? {
                Value::Array(a) => json!(a.into_iter().filter(|x| x.as_str() != Some(name)).collect::<Vec<_>>()),
                _ => Value::Null,
            };
            ch.insert(fkey.to_string(), new);
            update_in(&tx, b, actor, ekey, *id, None, &ch)?;
        }
        Some(b)
    };
    tx.execute("DELETE FROM prop_options WHERE entity = ? AND field = ? AND name = ?", params![ekey, fkey, name])?;
    tx.commit()?;
    Ok((ids.len(), batch))
}

/// Edit an option like Notion does: rename and/or recolour. A rename rewrites every row that carries the old name
/// (trashed rows included, one batch = one undo step) and the saved views that filter / hide groups by it; the
/// colour is metadata (not undoable, like reorder). Status options can be recoloured but not renamed (workflow
/// states the code relies on). Returns (rows renamed, batch).
pub fn edit_option(c: &mut Connection, actor: &str, ekey: &str, fkey: &str, name: &str, new_name: Option<&str>, color: Option<&str>) -> Result<(usize, Option<i64>)> {
    const COLORS: &[&str] = &["default", "gray", "brown", "orange", "yellow", "green", "blue", "purple", "pink", "red"];
    let e = entity(ekey)?;
    let f = e.field(fkey).ok_or_else(|| anyhow!("unknown field {fkey}"))?;
    if !matches!(f.kind, Kind::Select | Kind::Multi | Kind::Status) {
        bail!("only select / multi-select / status options can be edited");
    }
    let tx = c.transaction()?;
    let exists: bool = tx.query_row("SELECT COUNT(*) > 0 FROM prop_options WHERE entity = ? AND field = ? AND name = ?", params![ekey, fkey, name], |r| r.get(0))?;
    if !exists {
        bail!("{} has no option '{name}'", f.label);
    }
    if let Some(col) = color {
        if !COLORS.contains(&col) {
            bail!("unknown colour '{col}'");
        }
        tx.execute("UPDATE prop_options SET color = ? WHERE entity = ? AND field = ? AND name = ?", params![col, ekey, fkey, name])?;
    }
    let new = new_name.map(str::trim).filter(|n| !n.is_empty() && *n != name);
    let mut out = (0, None);
    if let Some(new) = new {
        if f.kind == Kind::Status {
            bail!("status options cannot be renamed");
        }
        let taken: bool = tx.query_row("SELECT COUNT(*) > 0 FROM prop_options WHERE entity = ? AND field = ? AND name = ?", params![ekey, fkey, new], |r| r.get(0))?;
        if taken {
            bail!("{} already has an option '{new}'", f.label);
        }
        let col = f.col.ok_or_else(|| anyhow!("field {fkey} is read-only"))?;
        let filter = match f.kind {
            Kind::Multi => format!("EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid({col}) THEN {col} ELSE '[]' END) WHERE value = ?1)"),
            _ => format!("{col} = ?1"),
        };
        let ids: Vec<i64> = {
            let mut st = tx.prepare(&format!("SELECT id FROM {} WHERE {filter}", e.table))?;
            let rows = st.query_map([name], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        // rename the option first, so write_cell's ensure_option finds the new name in place (keeps colour/position)
        tx.execute("UPDATE prop_options SET name = ? WHERE entity = ? AND field = ? AND name = ?", params![new, ekey, fkey, name])?;
        if !ids.is_empty() {
            let b = new_batch(&tx, actor, &format!("rename option {ekey}.{fkey} \"{name}\" → \"{new}\""))?;
            for id in &ids {
                let v = match read_cell(&tx, e, f, *id)? {
                    Value::Array(a) => json!(a.into_iter().map(|x| if x.as_str() == Some(name) { json!(new) } else { x }).collect::<Vec<_>>()),
                    _ => json!(new),
                };
                let mut ch = serde_json::Map::new();
                ch.insert(fkey.to_string(), v);
                update_in(&tx, b, actor, ekey, *id, None, &ch)?;
            }
            out = (ids.len(), Some(b));
        }
        rename_in_views(&tx, ekey, fkey, name, new)?;
    }
    tx.commit()?;
    Ok(out)
}

/// Saved views follow an option rename: filter values (incl. colour-rule filters) on this field and the hidden
/// board groups / sub-groups when the view groups by it.
fn rename_in_views(tx: &Transaction, ekey: &str, fkey: &str, old: &str, new: &str) -> Result<()> {
    fn walk(v: &mut Value, fkey: &str, old: &str, new: &str) -> bool {
        let mut hit = false;
        match v {
            Value::Object(m) => {
                if m.get("field").and_then(Value::as_str) == Some(fkey) {
                    if let Some(val) = m.get_mut("value") {
                        match val {
                            Value::String(s) if s == old => {
                                *val = json!(new);
                                hit = true;
                            }
                            Value::Array(a) => {
                                for x in a.iter_mut().filter(|x| x.as_str() == Some(old)) {
                                    *x = json!(new);
                                    hit = true;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                for (_, x) in m.iter_mut() {
                    hit |= walk(x, fkey, old, new);
                }
            }
            Value::Array(a) => {
                for x in a {
                    hit |= walk(x, fkey, old, new);
                }
            }
            _ => {}
        }
        hit
    }
    let views: Vec<(i64, String)> = {
        let mut st = tx.prepare("SELECT id, config FROM views WHERE entity = ?")?;
        let rows = st.query_map([ekey], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, raw) in views {
        let Ok(mut cfg) = serde_json::from_str::<Value>(&raw) else { continue };
        let mut hit = walk(&mut cfg, fkey, old, new);
        let groups = [("board_by", "hidden_groups"), ("board_by", "board_order"), ("group", "hidden_groups"), ("sub_group", "hidden_sub_groups")];
        for (by, hid) in groups {
            let on = match &cfg[by] {
                Value::String(s) => s == fkey,
                Value::Object(m) => m.get("field").and_then(Value::as_str) == Some(fkey),
                _ => false,
            };
            if on {
                if let Some(a) = cfg.get_mut(hid).and_then(Value::as_array_mut) {
                    for x in a.iter_mut().filter(|x| x.as_str() == Some(old)) {
                        *x = json!(new);
                        hit = true;
                    }
                }
            }
        }
        if hit {
            tx.execute("UPDATE views SET config = ?, version = version + 1, updated_at = ? WHERE id = ?", params![cfg.to_string(), now(), id])?;
        }
    }
    Ok(())
}

/// Reorder a select / multi / status field's options: `names` first in the given order, any option not named
/// keeps its relative order after them. Unknown names are ignored.
pub fn reorder_options(c: &mut Connection, ekey: &str, fkey: &str, names: &[String]) -> Result<()> {
    let tx = c.transaction()?;
    let cur: Vec<String> = {
        let mut st = tx.prepare("SELECT name FROM prop_options WHERE entity = ? AND field = ? ORDER BY position, name")?;
        let rows = st.query_map([ekey, fkey], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if cur.is_empty() {
        bail!("{ekey}.{fkey} has no options");
    }
    let mut order: Vec<&String> = names.iter().filter(|n| cur.contains(n)).collect();
    order.dedup();
    order.extend(cur.iter().filter(|n| !names.contains(n)));
    for (i, n) in order.iter().enumerate() {
        tx.execute("UPDATE prop_options SET position = ? WHERE entity = ? AND field = ? AND name = ?", params![i as i64, ekey, fkey, n])?;
    }
    tx.commit()?;
    Ok(())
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
        let items = stock_items(&tx, ekey, *id)?;
        let before = held(&tx, &items)?;
        tx.execute(&format!("UPDATE {} SET deleted_at = ? WHERE id = ?", e.table), params![new, id])?;
        bump(&tx, e, *id)?;
        audit(&tx, batch, actor, ekey, *id, if trashed { "delete" } else { "restore" }, None, &json!(old), &json!(new))?;
        // trashing a Position / Auftrag gives its units back, restoring takes them again
        let after = held(&tx, &items)?;
        settle(&tx, batch, actor, &before, &after)?;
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
    let entries: Vec<(String, i64, String, Option<String>, String, String)> = {
        let mut st = tx.prepare("SELECT entity, row_id, action, field, old, new FROM audit_log WHERE batch_id = ? ORDER BY id DESC")?;
        st.query_map([batch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let ub = new_batch(&tx, actor, &format!("undo #{batch}"))?;
    let mut touched = Vec::new();
    for (ekey, id, action, field, old, new) in entries {
        let old: Value = serde_json::from_str(&old).unwrap_or(Value::Null);
        if ekey == crate::views::VIEWS {
            // saved views (create / delete / order): `field` holds the view's entity
            let newv: Value = serde_json::from_str(&new).unwrap_or(Value::Null);
            if crate::views::undo_entry(&tx, ub, actor, id, &action, field.as_deref().unwrap_or_default(), &old, &newv)? {
                touched.push((ekey, id));
            }
            continue;
        }
        let e = entity(&ekey)?;
        match action.as_str() {
            "update" => {
                let mut m = serde_json::Map::new();
                m.insert(field.unwrap_or_default(), old);
                // no stock hook: the batch's own Bestand entries are replayed too
                update_cells(&tx, ub, actor, &ekey, id, None, &m)?;
            }
            "document" => {
                // a document add (audit old is 'null', new = name) soft-deletes the newest matching row;
                // a document delete (audit old = name, new = '"delete"') un-deletes it.
                let newv: Value = serde_json::from_str(&new).unwrap_or(Value::Null);
                let added = old.is_null();
                let dname = if added { newv.as_str().unwrap_or_default() } else { old.as_str().unwrap_or_default() };
                let ts_val: SqlValue = if added { SqlValue::Text(now()) } else { SqlValue::Null };
                let changed = if let (false, Some(doc)) = (added, newv["doc"].as_i64()) {
                    // a precise removal (`trash_document`, new = {"delete": true, "doc": id}): restore exactly that row
                    tx.execute("UPDATE documents SET deleted_at = NULL WHERE id = ? AND entity = ? AND row_id = ? AND deleted_at IS NOT NULL", params![doc, ekey, id])?
                } else {
                    tx.execute(
                    &format!(
                        "UPDATE documents SET deleted_at = ? WHERE id = (SELECT MAX(id) FROM documents \
                         WHERE entity = ? AND row_id = ? AND name = ? AND deleted_at IS {})",
                        if added { "NULL" } else { "NOT NULL" }
                    ),
                    params![ts_val, ekey, id, dname],
                )?
                };
                if changed == 0 {
                    continue; // the document row is gone or was already reverted meanwhile
                }
                bump(&tx, e, id)?;
                audit(&tx, ub, actor, &ekey, id, "document", None, &old, &newv)?;
            }
            "image" if field.as_deref() == Some(IMAGE_SWAP_FIELD) => {
                // a picture swapped in place (see `swap_image_file`): point the row back at the old file.
                // Other `image` entries (add / delete / first, old/new = plain names) stay non-undoable.
                let newv: Value = serde_json::from_str(&new).unwrap_or(Value::Null);
                let (Some(pi), Some(from), Some(to)) = (old["pi"].as_i64(), newv["file_id"].as_i64(), old["file_id"].as_i64()) else { continue };
                if tx.execute("UPDATE product_images SET file_id = ? WHERE id = ? AND file_id = ?", params![to, pi, from])? == 0 {
                    continue; // the row is gone or was changed again meanwhile
                }
                bump(&tx, e, id)?;
                audit(&tx, ub, actor, &ekey, id, "image", Some(IMAGE_SWAP_FIELD), &newv, &old)?;
            }
            "image" if field.as_deref() == Some(IMAGE_LINK_FIELD) => {
                // an image link added / removed / moved first (add_image, remove_image, image_first)
                let newv: Value = serde_json::from_str(&new).unwrap_or(Value::Null);
                if !undo_image_link(&tx, &ekey, &old, &newv)? {
                    continue;
                }
                bump(&tx, e, id)?;
                // audit the inverse; it is never undone itself (redo is not offered)
                audit(&tx, ub, actor, &ekey, id, "image", Some("_image_undo"), &newv, &old)?;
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

/// Audit field of an in-place picture swap (`swap_image_file`), reverted by `undo`.
pub const IMAGE_SWAP_FIELD: &str = "_image_file";
/// Audit field of an image link added / removed / moved to the front (`add_image`, `remove_image`,
/// `image_first`), reverted by `undo`. Older `_images` entries (plain names) stay non-undoable.
pub const IMAGE_LINK_FIELD: &str = "_image_link";

/// Image table + owner column of an entity with an image strip (`schema::image_table`).
fn img_t(ekey: &str) -> Result<(&'static str, &'static str)> {
    crate::schema::image_table(ekey).ok_or_else(|| anyhow!("{ekey} has no images"))
}

fn image_row(tx: &Connection, ekey: &str, pi: i64) -> Result<Value> {
    let (t, o) = img_t(ekey)?;
    Ok(tx.query_row(
        &format!(
            "SELECT pi.{o}, pi.file_id, pi.position, pi.alt, pi.notion_block_id, pi.created_at, f.sha256 || '.' || f.ext \
             FROM {t} pi JOIN files f ON f.id = pi.file_id WHERE pi.id = ?"
        ),
        [pi],
        |r| {
            // `product_id` keeps its name (older audit entries); every image table's owner goes there
            Ok(json!({"pi": pi, "product_id": r.get::<_, i64>(0)?, "file_id": r.get::<_, i64>(1)?, "position": r.get::<_, i64>(2)?,
                "alt": r.get::<_, Option<String>>(3)?, "notion_block_id": r.get::<_, Option<String>>(4)?,
                "created_at": r.get::<_, String>(5)?, "name": r.get::<_, String>(6)?}))
        },
    )?)
}

fn image_order(tx: &Connection, ekey: &str, pid: i64) -> Result<Value> {
    let (t, o) = img_t(ekey)?;
    let mut s = tx.prepare(&format!("SELECT id, position FROM {t} WHERE {o} = ? ORDER BY position, id"))?;
    let v: Vec<Value> = s.query_map([pid], |r| Ok(json!([r.get::<_, i64>(0)?, r.get::<_, i64>(1)?])))?.collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "order": v }))
}

/// Owner row of image `pi` in `ekey`'s image table.
pub fn image_owner(tx: &Connection, ekey: &str, pi: i64) -> Result<i64> {
    let (t, o) = img_t(ekey)?;
    Ok(tx.query_row(&format!("SELECT {o} FROM {t} WHERE id = ?"), [pi], |r| r.get(0))?)
}

/// Link the stored file `file_id` to product `pid` as an image — at `position` (shifting the others back)
/// or, with `None`, at the end. Undoable (`_image_link`). Returns the new `product_images.id`.
pub fn add_image(tx: &rusqlite::Transaction, batch: i64, actor: &str, pid: i64, file_id: i64, position: Option<i64>) -> Result<i64> {
    add_row_image(tx, batch, actor, "products", pid, file_id, position)
}

/// `add_image` for any entity with an image strip (products, clients, orders — 0.10.40).
pub fn add_row_image(tx: &rusqlite::Transaction, batch: i64, actor: &str, ekey: &str, pid: i64, file_id: i64, position: Option<i64>) -> Result<i64> {
    let (t, o) = img_t(ekey)?;
    let pos = match position {
        Some(p) => {
            tx.execute(&format!("UPDATE {t} SET position = position + 1 WHERE {o} = ? AND position >= ?"), params![pid, p])?;
            p
        }
        None => tx.query_row(&format!("SELECT COALESCE(MAX(position), -1) + 1 FROM {t} WHERE {o} = ?"), [pid], |r| r.get(0))?,
    };
    tx.execute(&format!("INSERT INTO {t} ({o}, file_id, position, created_at) VALUES (?, ?, ?, ?)"), params![pid, file_id, pos, now()])?;
    let pi = tx.last_insert_rowid();
    audit(tx, batch, actor, ekey, pid, "image", Some(IMAGE_LINK_FIELD), &Value::Null, &image_row(tx, ekey, pi)?)?;
    bump(tx, entity(ekey)?, pid)?;
    Ok(pi)
}

/// Unlink one product image (`product_images.id = pi`); the file stays in the store. Undoable: `undo`
/// re-inserts the row with the same id, file, position and alt. Returns the product id.
pub fn remove_image(tx: &rusqlite::Transaction, batch: i64, actor: &str, pi: i64) -> Result<i64> {
    remove_row_image(tx, batch, actor, "products", pi)
}

pub fn remove_row_image(tx: &rusqlite::Transaction, batch: i64, actor: &str, ekey: &str, pi: i64) -> Result<i64> {
    let (t, _) = img_t(ekey)?;
    let row = image_row(tx, ekey, pi)?;
    let pid = row["product_id"].as_i64().unwrap_or_default();
    tx.execute(&format!("DELETE FROM {t} WHERE id = ?"), [pi])?;
    audit(tx, batch, actor, ekey, pid, "image", Some(IMAGE_LINK_FIELD), &row, &Value::Null)?;
    bump(tx, entity(ekey)?, pid)?;
    Ok(pid)
}

/// Make image `pi` the first one (title image). Undoable: `undo` restores the previous order. Returns the product id.
pub fn image_first(tx: &rusqlite::Transaction, batch: i64, actor: &str, pi: i64) -> Result<i64> {
    row_image_first(tx, batch, actor, "products", pi)
}

pub fn row_image_first(tx: &rusqlite::Transaction, batch: i64, actor: &str, ekey: &str, pi: i64) -> Result<i64> {
    let (t, o) = img_t(ekey)?;
    let pid = image_owner(tx, ekey, pi)?;
    let before = image_order(tx, ekey, pid)?;
    tx.execute(&format!("UPDATE {t} SET position = position + 1 WHERE {o} = ?"), [pid])?;
    tx.execute(&format!("UPDATE {t} SET position = 0 WHERE id = ?"), [pi])?;
    let after = image_order(tx, ekey, pid)?;
    audit(tx, batch, actor, ekey, pid, "image", Some(IMAGE_LINK_FIELD), &before, &after)?;
    bump(tx, entity(ekey)?, pid)?;
    Ok(pid)
}

/// Put product `pid`'s images in the order `order` (product_images ids; drag & drop, 0.9.7). Ids missing from
/// `order` keep their relative order behind the listed ones. Undoable like `image_first`. Returns the product id.
pub fn image_reorder(tx: &rusqlite::Transaction, batch: i64, actor: &str, pid: i64, order: &[i64]) -> Result<i64> {
    row_image_reorder(tx, batch, actor, "products", pid, order)
}

pub fn row_image_reorder(tx: &rusqlite::Transaction, batch: i64, actor: &str, ekey: &str, pid: i64, order: &[i64]) -> Result<i64> {
    let (t, _) = img_t(ekey)?;
    let before = image_order(tx, ekey, pid)?;
    let current: Vec<i64> = before["order"].as_array().map(|a| a.iter().filter_map(|p| p[0].as_i64()).collect()).unwrap_or_default();
    if let Some(bad) = order.iter().find(|i| !current.contains(i)) {
        anyhow::bail!("image {bad} does not belong to {ekey} {pid}");
    }
    let mut seq: Vec<i64> = Vec::with_capacity(current.len());
    for i in order.iter().chain(current.iter()) {
        if !seq.contains(i) {
            seq.push(*i);
        }
    }
    for (pos, pi) in seq.iter().enumerate() {
        tx.execute(&format!("UPDATE {t} SET position = ? WHERE id = ?"), params![pos as i64, pi])?;
    }
    let after = image_order(tx, ekey, pid)?;
    audit(tx, batch, actor, ekey, pid, "image", Some(IMAGE_LINK_FIELD), &before, &after)?;
    bump(tx, entity(ekey)?, pid)?;
    Ok(pid)
}

/// Revert one `_image_link` audit entry of `ekey`. `false` = nothing to do (already changed meanwhile).
fn undo_image_link(tx: &Connection, ekey: &str, old: &Value, new: &Value) -> Result<bool> {
    let (t, o) = img_t(ekey)?;
    if let Some(order) = old["order"].as_array() {
        // a reorder: put every row that still exists back on its old position
        for p in order {
            if let (Some(id), Some(pos)) = (p[0].as_i64(), p[1].as_i64()) {
                tx.execute(&format!("UPDATE {t} SET position = ? WHERE id = ?"), params![pos, id])?;
            }
        }
        return Ok(true);
    }
    if old.is_null() {
        // an add: drop exactly that row, if it still holds the same file
        let (Some(pi), Some(fid)) = (new["pi"].as_i64(), new["file_id"].as_i64()) else {
            return Ok(false);
        };
        return Ok(tx.execute(&format!("DELETE FROM {t} WHERE id = ? AND file_id = ?"), params![pi, fid])? > 0);
    }
    // a removal: re-insert the row (same id), making room at its old position
    let (Some(pi), Some(pid), Some(fid), Some(pos)) = (old["pi"].as_i64(), old["product_id"].as_i64(), old["file_id"].as_i64(), old["position"].as_i64()) else {
        return Ok(false);
    };
    let taken: bool = tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {t} WHERE id = ?)"), [pi], |r| r.get(0))?;
    if taken {
        return Ok(false);
    }
    tx.execute(&format!("UPDATE {t} SET position = position + 1 WHERE {o} = ? AND position >= ?"), params![pid, pos])?;
    tx.execute(
        &format!("INSERT INTO {t} (id, {o}, file_id, position, alt, notion_block_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)"),
        params![pi, pid, fid, pos, old["alt"].as_str(), old["notion_block_id"].as_str(), old["created_at"].as_str().unwrap_or_default()],
    )?;
    Ok(true)
}


/// Replace the picture of one product image row (`product_images.id = pi`) with `file_id`, keeping its
/// position, alt and id — inside the caller's `tx`/`batch`. Undoable: the audit row (action `image`,
/// field `_image_file`, old/new = `{pi, file_id, name}`) is reverted by `undo`. The old file stays in the
/// store. Returns the product id.
pub fn swap_image_file(tx: &rusqlite::Transaction, batch: i64, actor: &str, pi: i64, file_id: i64) -> Result<i64> {
    let (pid, old_fid, old_name): (i64, i64, String) = tx.query_row(
        "SELECT pi.product_id, pi.file_id, f.sha256 || '.' || f.ext FROM product_images pi JOIN files f ON f.id = pi.file_id WHERE pi.id = ?",
        [pi],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let new_name: String = tx.query_row("SELECT sha256 || '.' || ext FROM files WHERE id = ?", [file_id], |r| r.get(0))?;
    tx.execute("UPDATE product_images SET file_id = ? WHERE id = ?", params![file_id, pi])?;
    audit(
        tx,
        batch,
        actor,
        "products",
        pid,
        "image",
        Some(IMAGE_SWAP_FIELD),
        &json!({"pi": pi, "file_id": old_fid, "name": old_name}),
        &json!({"pi": pi, "file_id": file_id, "name": new_name}),
    )?;
    bump(tx, entity("products")?, pid)?;
    Ok(pid)
}

/// Attach an already-stored file (`file_id`) as a Dokument on `entity #id`: documents row (position = next),
/// audit row (action `document`, old 'null', new = json name), version bump — inside the caller's `tx`/`batch`.
/// The server's document upload and the Mapping print jobs share this. Returns the new `documents.id`.
pub fn add_document(tx: &rusqlite::Transaction, batch: i64, actor: &str, entity: &str, id: i64, file_id: i64, name: &str) -> anyhow::Result<i64> {
    let table = registry().get(entity).ok_or_else(|| anyhow!("unknown entity {entity}"))?.table;
    tx.execute(
        "INSERT INTO documents (entity, row_id, file_id, name, position, created_at, created_by) \
         VALUES (?, ?, ?, ?, (SELECT COALESCE(MAX(position), -1) + 1 FROM documents WHERE entity = ? AND row_id = ?), ?, ?)",
        params![entity, id, file_id, name, entity, id, now(), actor],
    )?;
    let doc = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO audit_log (batch_id, ts, actor, entity, row_id, action, field, old, new) VALUES (?,?,?,?,?,'document','_documents','null',?)",
        params![batch, now(), actor, entity, id, json!(name).to_string()],
    )?;
    tx.execute(&format!("UPDATE {table} SET version = version + 1, updated_at = ? WHERE id = ?"), params![now(), id])?;
    Ok(doc)
}

/// Soft-delete one live Dokument (`documents.id = doc`) inside the caller's `tx`/`batch`: sets `deleted_at`,
/// audit row (action `document`, old = json name, new = `{"delete": true, "doc": id}`), version bump. Undoable:
/// `undo` restores exactly this row (by id, so same-named documents can't be mixed up). The file stays in the
/// store. Returns `(entity, row_id)`.
pub fn trash_document(tx: &rusqlite::Transaction, batch: i64, actor: &str, doc: i64) -> anyhow::Result<(String, i64)> {
    let (ekey, rid, name): (String, i64, String) =
        tx.query_row("SELECT entity, row_id, name FROM documents WHERE id = ? AND deleted_at IS NULL", [doc], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let e = entity(&ekey)?;
    tx.execute("UPDATE documents SET deleted_at = ? WHERE id = ?", params![now(), doc])?;
    audit(tx, batch, actor, &ekey, rid, "document", Some("_documents"), &json!(name), &json!({"delete": true, "doc": doc}))?;
    bump(tx, e, rid)?;
    Ok((ekey, rid))
}

#[cfg(test)]
mod document_replace_tests {
    use super::*;

    fn live(c: &Connection, pid: i64) -> Vec<(i64, String)> {
        let mut st = c.prepare("SELECT id, name FROM documents WHERE entity = 'products' AND row_id = ? AND deleted_at IS NULL ORDER BY id").unwrap();
        st.query_map([pid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn trash_and_add_same_name_in_one_batch_undoes_to_the_old_row() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let (pid, _) = create(&mut c, "t", "products", &serde_json::Map::new()).unwrap();
        c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES ('a','pdf','application/pdf',1,'x'), ('b','pdf','application/pdf',1,'x')", []).unwrap();
        let tx = c.transaction().unwrap();
        let b1 = new_batch(&tx, "t", "first").unwrap();
        let old = add_document(&tx, b1, "t", "products", pid, 1, "label-AD-1.pdf").unwrap();
        tx.commit().unwrap();
        // replace: trash the old row, then add the new one with the SAME name — one batch
        let tx = c.transaction().unwrap();
        let b2 = new_batch(&tx, "t", "replace").unwrap();
        trash_document(&tx, b2, "t", old).unwrap();
        let new = add_document(&tx, b2, "t", "products", pid, 2, "label-AD-1.pdf").unwrap();
        tx.commit().unwrap();
        assert_eq!(live(&c, pid), vec![(new, "label-AD-1.pdf".into())]);
        undo(&mut c, "t", b2).unwrap();
        assert_eq!(live(&c, pid), vec![(old, "label-AD-1.pdf".into())]);
    }
}

#[cfg(test)]
mod option_order_tests {
    use super::*;

    #[test]
    fn reorder_options_moves_named_first_and_keeps_the_rest() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        for (i, n) in ["A", "B", "C", "D"].iter().enumerate() {
            c.execute("INSERT INTO prop_options (entity, field, name, position) VALUES ('products', 'zz_test', ?, ?)", params![n, i as i64]).unwrap();
        }
        reorder_options(&mut c, "products", "zz_test", &["C".into(), "A".into(), "X".into()]).unwrap();
        let names: Vec<String> = c.prepare("SELECT name FROM prop_options WHERE entity='products' AND field='zz_test' ORDER BY position").unwrap()
            .query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(names, ["C", "A", "B", "D"]);
        assert!(reorder_options(&mut c, "products", "nope", &[]).is_err());
    }
}

#[cfg(test)]
mod changed_flag_tests {
    use super::*;

    #[test]
    fn product_was_changed_lands_on_pruefliste_and_reopens() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let mut v = serde_json::Map::new();
        v.insert("name".into(), json!("Lamp"));
        let (id, _) = create(&mut c, "t", "products", &v).unwrap();
        let open = |c: &Connection| -> i64 { c.query_row("SELECT COUNT(*) FROM import_review WHERE kind='changed' AND resolved_at IS NULL AND product_id = ?", [id], |r| r.get(0)).unwrap() };
        let mut ch = serde_json::Map::new();
        ch.insert("progress".into(), json!("Finished"));
        update(&mut c, "anna", "products", id, None, &ch).unwrap();
        assert_eq!(open(&c), 0);
        ch.insert("progress".into(), json!(CHANGED));
        update(&mut c, "anna", "products", id, None, &ch).unwrap();
        assert_eq!(open(&c), 1);
        // unchanged value → no new entry; Geprüft → closed; set again → reopened (still one row)
        update(&mut c, "anna", "products", id, None, &ch).unwrap();
        c.execute("UPDATE import_review SET resolved_at = 'x' WHERE kind='changed'", []).unwrap();
        assert_eq!(open(&c), 0);
        ch.insert("progress".into(), json!("Finished"));
        update(&mut c, "anna", "products", id, None, &ch).unwrap();
        ch.insert("progress".into(), json!(CHANGED));
        bulk_update(&mut c, "mcp:bot", "products", &[id], &ch).unwrap();
        assert_eq!(open(&c), 1);
        let (n, why): (i64, String) = c.query_row("SELECT COUNT(*), MAX(reason) FROM import_review WHERE kind='changed'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(n, 1);
        assert!(why.contains("mcp:bot"));
    }
}

#[cfg(test)]
mod option_edit_tests {
    use super::*;

    #[test]
    fn rename_option_rewrites_rows_views_and_undoes() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let mut v = serde_json::Map::new();
        v.insert("name".into(), json!("Lamp"));
        v.insert("style".into(), json!(["Tang-Stil", "Bauhaus"]));
        let (id, _) = create(&mut c, "t", "products", &v).unwrap();
        c.execute("INSERT INTO views (entity, name, config, created_at, updated_at) VALUES ('products', 'v', ?, '', '')",
            [json!({"filter": {"op": "and", "items": [{"field": "style", "cmp": "has_any", "value": ["Tang-Stil"]}]}, "board_by": "style", "hidden_groups": ["Tang-Stil"]}).to_string()]).unwrap();
        // taken name refused, unknown colour refused
        assert!(edit_option(&mut c, "t", "products", "style", "Tang-Stil", Some("Bauhaus"), None).is_err());
        assert!(edit_option(&mut c, "t", "products", "style", "Tang-Stil", None, Some("neon")).is_err());
        let (n, b) = edit_option(&mut c, "t", "products", "style", "Tang-Stil", Some("Tang"), Some("red")).unwrap();
        assert_eq!(n, 1);
        let style: String = c.query_row("SELECT style FROM products WHERE id = ?", [id], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&style).unwrap(), json!(["Tang", "Bauhaus"]));
        let color: String = c.query_row("SELECT color FROM prop_options WHERE entity='products' AND field='style' AND name='Tang'", [], |r| r.get(0)).unwrap();
        assert_eq!(color, "red");
        let old: i64 = c.query_row("SELECT COUNT(*) FROM prop_options WHERE entity='products' AND field='style' AND name='Tang-Stil'", [], |r| r.get(0)).unwrap();
        assert_eq!(old, 0);
        let cfg: String = c.query_row("SELECT config FROM views", [], |r| r.get(0)).unwrap();
        assert!(cfg.contains("\"Tang\"") && !cfg.contains("Tang-Stil"), "{cfg}");
        undo(&mut c, "t", b.unwrap()).unwrap();
        let style: String = c.query_row("SELECT style FROM products WHERE id = ?", [id], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&style).unwrap(), json!(["Tang-Stil", "Bauhaus"]));
    }
}

#[cfg(test)]
mod image_link_undo_tests {
    use super::*;

    fn order(c: &Connection, pid: i64) -> Vec<(i64, i64)> {
        let mut s = c
            .prepare(
                "SELECT id, file_id FROM product_images WHERE product_id = ? ORDER BY position, id",
            )
            .unwrap();
        s.query_map([pid], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn add_remove_first_each_undo_exactly() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let (pid, _) = create(&mut c, "t", "products", &serde_json::Map::new()).unwrap();
        c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES ('a','jpg','image/jpeg',1,'x'), ('b','jpg','image/jpeg',1,'x'), ('c','jpg','image/jpeg',1,'x')", []).unwrap();
        let step =
            |c: &mut Connection, f: &dyn Fn(&rusqlite::Transaction, i64) -> i64| -> (i64, i64) {
                let tx = c.transaction().unwrap();
                let b = new_batch(&tx, "t", "x").unwrap();
                let r = f(&tx, b);
                tx.commit().unwrap();
                (b, r)
            };
        let (_, a) = step(&mut c, &|tx, b| {
            add_image(tx, b, "t", pid, 1, None).unwrap()
        });
        let (_, bb) = step(&mut c, &|tx, b| {
            add_image(tx, b, "t", pid, 2, None).unwrap()
        });
        let (b3, cc) = step(&mut c, &|tx, b| {
            add_image(tx, b, "t", pid, 3, Some(0)).unwrap()
        });
        assert_eq!(order(&c, pid), vec![(cc, 3), (a, 1), (bb, 2)]);
        undo(&mut c, "t", b3).unwrap(); // add at front undone
        assert_eq!(order(&c, pid), vec![(a, 1), (bb, 2)]);
        let (b4, _) = step(&mut c, &|tx, b| image_first(tx, b, "t", bb).unwrap());
        assert_eq!(order(&c, pid), vec![(bb, 2), (a, 1)]);
        undo(&mut c, "t", b4).unwrap(); // title image undone
        assert_eq!(order(&c, pid), vec![(a, 1), (bb, 2)]);
        let (b5, _) = step(&mut c, &|tx, b| remove_image(tx, b, "t", a).unwrap());
        assert_eq!(order(&c, pid), vec![(bb, 2)]);
        undo(&mut c, "t", b5).unwrap(); // removal undone: same id, same place
        assert_eq!(order(&c, pid), vec![(a, 1), (bb, 2)]);
        assert!(undo(&mut c, "t", b5).is_err()); // already undone
    }
}

/// Markdown images `![alt](/f/<sha>.<ext>)` in a note, in order: (byte range, file name). Other text untouched.
pub fn note_images(md: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(a) = md[i..].find("![").map(|p| p + i) {
        let Some(close) = md[a + 2..].find("](").map(|p| p + a + 2) else { break };
        if md[a + 2..close].contains('\n') || !md[close + 2..].starts_with("/f/") {
            i = a + 2;
            continue;
        }
        let Some(end) = md[close + 2..].find(')').map(|p| p + close + 2) else { break };
        let name = md[close + 5..end].split('?').next().unwrap_or_default().to_string();
        out.push((a..end + 1, name));
        i = end + 1;
    }
    out
}

/// One-off (0.10.40): move the pictures in `ekey #id`'s note into its image strip, in note order, and take
/// them out of the note (text kept; blank-line runs collapsed). One batch, undoable like any edit.
/// Returns (images moved, batch) or None when the note holds no stored picture.
pub fn move_note_images(c: &mut Connection, actor: &str, ekey: &str, id: i64) -> Result<Option<(usize, i64)>> {
    let e = entity(ekey)?;
    img_t(ekey)?;
    let tx = c.transaction()?;
    let md: String = tx.query_row(&format!("SELECT note_md FROM {} WHERE id = ?", e.table), [id], |r| r.get(0))?;
    let found = note_images(&md);
    if found.is_empty() {
        return Ok(None);
    }
    let batch = new_batch(&tx, actor, &format!("note images → strip {ekey} #{id}"))?;
    let (t, o) = img_t(ekey)?;
    let mut moved = 0;
    for (_, name) in &found {
        let sha = name.split('.').next().unwrap_or_default();
        let Some(fid) = tx.query_row("SELECT id FROM files WHERE sha256 = ?", [sha], |r| r.get::<_, i64>(0)).optional()? else { continue };
        let dup: bool = tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {t} WHERE {o} = ? AND file_id = ?)"), params![id, fid], |r| r.get(0))?;
        if !dup {
            add_row_image(&tx, batch, actor, ekey, id, fid, None)?;
            moved += 1;
        }
    }
    let mut rest = String::with_capacity(md.len());
    let mut last = 0;
    for (r, _) in &found {
        rest.push_str(&md[last..r.start]);
        last = r.end;
    }
    rest.push_str(&md[last..]);
    let mut clean = String::new();
    for l in rest.lines() {
        let l = l.trim_end();
        if l.is_empty() && (clean.is_empty() || clean.ends_with("\n\n")) {
            continue;
        }
        clean.push_str(l);
        clean.push('\n');
    }
    let clean = clean.trim_end().to_string();
    let mut m = serde_json::Map::new();
    m.insert("_note".into(), json!(clean));
    update_in(&tx, batch, actor, ekey, id, None, &m)?;
    tx.commit()?;
    Ok(Some((moved, batch)))
}

#[cfg(test)]
mod note_image_tests {
    use super::*;

    #[test]
    fn moves_pictures_out_of_the_note_and_undo_restores() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let mut v = serde_json::Map::new();
        v.insert("name".into(), json!("K"));
        let (id, _) = create(&mut c, "t", "clients", &v).unwrap();
        c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES ('aa','jpg','image/jpeg',1,'x'), ('bb','png','image/png',1,'x')", []).unwrap();
        let note = "Hallo\n\n![](/f/aa.jpg)\n\n![Bild](/f/bb.png)\n\n![](/f/aa.jpg)\n\nText ![x](https://e.com/y.jpg) Ende";
        c.execute("UPDATE clients SET note_md = ? WHERE id = ?", params![note, id]).unwrap();
        let (n, b) = move_note_images(&mut c, "t", "clients", id).unwrap().unwrap();
        assert_eq!(n, 2);
        let md: String = c.query_row("SELECT note_md FROM clients WHERE id = ?", [id], |r| r.get(0)).unwrap();
        assert_eq!(md, "Hallo\n\nText ![x](https://e.com/y.jpg) Ende");
        let files: Vec<i64> = c.prepare("SELECT file_id FROM client_images WHERE client_id = ? ORDER BY position").unwrap()
            .query_map([id], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(files, vec![1, 2]);
        assert!(move_note_images(&mut c, "t", "clients", id).unwrap().is_none());
        undo(&mut c, "t", b).unwrap();
        let md: String = c.query_row("SELECT note_md FROM clients WHERE id = ?", [id], |r| r.get(0)).unwrap();
        assert_eq!(md, note);
        let left: i64 = c.query_row("SELECT COUNT(*) FROM client_images", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn order_images_reorder_and_first_undo() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let (oid, _) = create(&mut c, "t", "orders", &serde_json::Map::new()).unwrap();
        c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES ('a','jpg','image/jpeg',1,'x'), ('b','jpg','image/jpeg',1,'x')", []).unwrap();
        let tx = c.transaction().unwrap();
        let b = new_batch(&tx, "t", "x").unwrap();
        let a = add_row_image(&tx, b, "t", "orders", oid, 1, None).unwrap();
        let bb = add_row_image(&tx, b, "t", "orders", oid, 2, None).unwrap();
        tx.commit().unwrap();
        let tx = c.transaction().unwrap();
        let b2 = new_batch(&tx, "t", "y").unwrap();
        row_image_reorder(&tx, b2, "t", "orders", oid, &[bb, a]).unwrap();
        tx.commit().unwrap();
        let first: i64 = c.query_row("SELECT id FROM order_images WHERE order_id = ? ORDER BY position LIMIT 1", [oid], |r| r.get(0)).unwrap();
        assert_eq!(first, bb);
        undo(&mut c, "t", b2).unwrap();
        let first: i64 = c.query_row("SELECT id FROM order_images WHERE order_id = ? ORDER BY position LIMIT 1", [oid], |r| r.get(0)).unwrap();
        assert_eq!(first, a);
    }
}
