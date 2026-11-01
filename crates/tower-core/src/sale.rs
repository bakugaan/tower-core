//! "Verkauft" — the zwerk version of Notion's `Als verkauft markieren` button.
//!
//! Notion wrote four properties onto the product row (Lieferstatus = Aktiv, Date of Sale = click day,
//! Lead Time = Sold, Progress = Finished); the buyer was a separate dual relation. In zwerk the sale
//! lives on its own rows, so one action does, in one transaction and one undo batch:
//!
//! 1. `Lead Time = 2-4 Wochen` (made-to-order listing, rule locked 2026-10-28): duplicate the product
//!    first — new AD number, same images/note/parts/partners, no `Alte Nr.`/`Date of Upload`/parent —
//!    and sell the copy; the original stays on sale.
//! 2. Product: `Lead Time = Sold`, `Progress = Finished`, optional note appended to `Extra-Info`.
//! 3. New order (`Lieferstatus = Aktiv`, sale date, client, Ansprechpartner, Kanal, external ref,
//!    delivery address snapshot) + one position (list price = `Preis*`, sale price = given, else
//!    `Discount Price`, else `Preis*`).
//! 4. Client (existing or created here): `Art des Auftrags` gets `Einkauf` when missing.
//!
//! Earlier buyers of the same product keep their own orders, so nothing is ever unlinked.

use crate::write::{self, audit_pub as audit, create_in, update_in};
use crate::now;
use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Deserialize, Default, Debug, Clone)]
pub struct NewClient {
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct SaleIn {
    /// Existing client id (Kunden). Mutually exclusive with `new_client`.
    #[serde(default)]
    pub client: Option<i64>,
    #[serde(default)]
    pub new_client: Option<NewClient>,
    /// YYYY-MM-DD; default today.
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub salesperson: Option<String>,
    /// Online / Direkt / Shop / Pamono / Selency
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub sale_price: Option<f64>,
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Appended to the product's Extra-Info (also on the duplicate).
    #[serde(default)]
    pub note: Option<String>,
    /// Override the 2-4 Wochen duplicate rule (sell this very row).
    #[serde(default)]
    pub no_duplicate: bool,
    /// Sell a row that is already `Sold` (adds a second order).
    #[serde(default)]
    pub force: bool,
}

/// Columns never carried over to a duplicate (Notion's duplicate drops Kunde, Date of Sale,
/// Date of Upload, Parent item, Sub-item and Alte Nr.; the sale fields live on orders here anyway).
const NO_COPY: &[&str] = &["id", "notion_id", "notion_edited", "version", "created_at", "updated_at", "deleted_at", "artikel_no", "old_nr", "date_of_upload", "parent_id", "extra_info"];

fn opt_str(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn append_info(old: Option<String>, add: &str) -> String {
    match old.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(o) => format!("{o}\n{add}"),
        None => add.to_string(),
    }
}

/// Duplicate a product row (columns, images, parts, partners). Returns (new id, new AD number).
fn duplicate(tx: &Transaction, batch: i64, actor: &str, pid: i64, orig_no: i64) -> Result<(i64, i64)> {
    let cols: Vec<String> = {
        let mut st = tx.prepare("SELECT name FROM pragma_table_info('products')")?;
        st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let copy: Vec<&String> = cols.iter().filter(|c| !NO_COPY.contains(&c.as_str())).collect();
    let list = copy.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ");
    let ts = now();
    tx.execute(
        &format!(
            "INSERT INTO products ({list}, created_at, updated_at, artikel_no, extra_info)
             SELECT {list}, ?1, ?1, (SELECT COALESCE(MAX(artikel_no), 0) + 1 FROM products), ?2 FROM products WHERE id = ?3"
        ),
        params![ts, format!("Dupliziert von AD-{orig_no}."), pid],
    )?;
    let nid = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO product_images (product_id, file_id, position, alt, created_at) SELECT ?, file_id, position, alt, ? FROM product_images WHERE product_id = ? ORDER BY position, id",
        params![nid, ts, pid],
    )?;
    tx.execute("INSERT OR IGNORE INTO part_products (part_id, product_id) SELECT part_id, ? FROM part_products WHERE product_id = ?", params![nid, pid])?;
    tx.execute("INSERT OR IGNORE INTO partner_products (partner_id, product_id) SELECT partner_id, ? FROM partner_products WHERE product_id = ?", params![nid, pid])?;
    let new_no: i64 = tx.query_row("SELECT artikel_no FROM products WHERE id = ?", [nid], |r| r.get(0))?;
    let imgs: i64 = tx.query_row("SELECT COUNT(*) FROM product_images WHERE product_id = ?", [nid], |r| r.get(0))?;
    let src_imgs: i64 = tx.query_row("SELECT COUNT(*) FROM product_images WHERE product_id = ?", [pid], |r| r.get(0))?;
    if imgs != src_imgs {
        bail!("duplicate AD-{new_no} got {imgs} of {src_imgs} images — nothing written");
    }
    audit(tx, batch, actor, "products", nid, "create", None, &Value::Null, &json!({"duplicated_from": format!("AD-{orig_no}"), "images": imgs}))?;
    Ok((nid, new_no))
}

/// Record a sale of product `pid`. Runs inside `tx`; the caller commits (or drops it for a dry run).
pub fn mark_sold(tx: &Transaction, actor: &str, pid: i64, s: &SaleIn) -> Result<Value> {
    let (orig_no, lead, deleted, price, discount, kinds_json, notion_id): (i64, Option<String>, Option<String>, Option<f64>, Option<f64>, String, Option<String>) = tx
        .query_row(
            "SELECT artikel_no, lead_time, deleted_at, price, discount_price, kind, notion_id FROM products WHERE id = ?",
            [pid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("Produkt #{pid} not found"))?;
    if deleted.is_some() {
        bail!("AD-{orig_no} liegt im Papierkorb");
    }
    if lead.as_deref() == Some("Sold") && !s.force {
        bail!("AD-{orig_no} ist bereits verkauft (Lead Time = Sold)");
    }
    if s.client.is_some() && s.new_client.is_some() {
        bail!("client and new_client are mutually exclusive");
    }
    let date = opt_str(&s.date).unwrap_or_else(|| now()[..10].to_string());
    if chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").is_err() {
        bail!("'{date}' is not a date (YYYY-MM-DD)");
    }

    let batch = write::new_batch(tx, actor, &format!("Verkauft AD-{orig_no}"))?;
    let made_to_order = lead.as_deref() == Some("2-4 Wochen") && !s.no_duplicate;

    // 1. the row that is actually sold
    let (target, target_no) = if made_to_order { duplicate(tx, batch, actor, pid, orig_no)? } else { (pid, orig_no) };

    // 2. product state (the Notion button's Lead Time + Progress)
    let mut ch = Map::new();
    ch.insert("lead_time".into(), json!("Sold"));
    ch.insert("progress".into(), json!("Finished"));
    if let Some(n) = opt_str(&s.note) {
        let old: Option<String> = tx.query_row("SELECT extra_info FROM products WHERE id = ?", [target], |r| r.get(0))?;
        ch.insert("extra_info".into(), json!(append_info(old, &n)));
    }
    update_in(tx, batch, actor, "products", target, None, &ch)?;

    // 3. client
    let client_id = match (&s.client, &s.new_client) {
        (Some(c), _) => {
            let ok: bool = tx.query_row("SELECT COUNT(*) > 0 FROM clients WHERE id = ? AND deleted_at IS NULL", [c], |r| r.get(0))?;
            if !ok {
                bail!("Kunde #{c} not found");
            }
            Some(*c)
        }
        (None, Some(nc)) => {
            let name = nc.name.trim();
            if name.is_empty() {
                bail!("new client needs a name");
            }
            let mut v = Map::new();
            v.insert("name".into(), json!(name));
            for (k, val) in [("email", &nc.email), ("phone", &nc.phone), ("address", &nc.address)] {
                if let Some(x) = opt_str(val) {
                    v.insert(k.into(), json!(x));
                }
            }
            Some(create_in(tx, batch, actor, "clients", &v)?)
        }
        (None, None) => None,
    };
    let kinds: Vec<String> = serde_json::from_str(&kinds_json).unwrap_or_default();
    let kind = if kinds.iter().any(|k| k == "Restaurierung") {
        "Restaurierung"
    } else if kinds.iter().any(|k| k == "Neubau") && !kinds.iter().any(|k| k == "Produkt") {
        "Neubau"
    } else {
        "Verkauf"
    };
    if let Some(cid) = client_id {
        let ok_json: String = tx.query_row("SELECT order_kinds FROM clients WHERE id = ?", [cid], |r| r.get(0))?;
        let mut ok: Vec<String> = serde_json::from_str(&ok_json).unwrap_or_default();
        let want = if kind == "Verkauf" { "Einkauf" } else { kind };
        if !ok.iter().any(|k| k == want) {
            ok.push(want.into());
            let mut m = Map::new();
            m.insert("order_kinds".into(), json!(ok));
            update_in(tx, batch, actor, "clients", cid, None, &m)?;
        }
    }

    // 4. order + position
    let address: Option<String> = match client_id {
        Some(cid) => tx.query_row("SELECT address FROM clients WHERE id = ?", [cid], |r| r.get(0))?,
        None => None,
    };
    let mut o = Map::new();
    if let Some(cid) = client_id {
        o.insert("client".into(), json!(cid));
    }
    o.insert("date".into(), json!(date));
    o.insert("status".into(), json!("Aktiv"));
    o.insert("kind".into(), json!(kind));
    for (k, v) in [("salesperson", &s.salesperson), ("channel", &s.channel), ("external_ref", &s.external_ref), ("delivery_address", &address)] {
        if let Some(x) = opt_str(v) {
            o.insert(k.into(), json!(x));
        }
    }
    let oid = create_in(tx, batch, actor, "orders", &o)?;
    // Tie the order to the Notion row (when selling the original) so a later re-import that finds the
    // row sold in Notion matches this order instead of creating a second one.
    if !made_to_order {
        if let Some(n) = &notion_id {
            let taken: bool = tx.query_row("SELECT COUNT(*) > 0 FROM orders WHERE source_product_notion_id = ?", [n], |r| r.get(0))?;
            if !taken {
                tx.execute("UPDATE orders SET source_product_notion_id = ? WHERE id = ?", params![n, oid])?;
            }
        }
    }
    let sale_price = s.sale_price.or(discount).or(price);
    let mut it = Map::new();
    it.insert("order".into(), json!(oid));
    it.insert("product".into(), json!(target));
    it.insert("quantity".into(), json!(1));
    it.insert("list_price".into(), json!(price));
    it.insert("sale_price".into(), json!(sale_price));
    create_in(tx, batch, actor, "order_items", &it)?;
    let order_no: i64 = tx.query_row("SELECT order_no FROM orders WHERE id = ?", [oid], |r| r.get(0))?;

    Ok(json!({
        "batch": batch,
        "product": target, "artikel_no": target_no,
        "duplicated_from": if made_to_order { Some(orig_no) } else { None },
        "order": oid, "order_no": order_no,
        "client": client_id, "client_created": s.new_client.is_some(),
        "date": date, "sale_price": sale_price, "kind": kind,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let ts = now();
        c.execute("INSERT INTO products (created_at, updated_at, artikel_no, name, lead_time, progress, price, discount_price, kind, extra_info) VALUES (?1, ?1, 10, 'Sessel', 'Available', 'Ready to Upload', 1000, 900, '[\"Produkt\"]', NULL)", [&ts]).unwrap();
        c.execute("INSERT INTO products (created_at, updated_at, artikel_no, name, lead_time, price, kind, old_nr) VALUES (?1, ?1, 11, 'Sideboard Z411', '2-4 Wochen', 2400, '[\"Neubau\",\"Produkt\"]', 'X-1')", [&ts]).unwrap();
        c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES ('ab', 'jpg', 'image/jpeg', 1, ?1)", [&ts]).unwrap();
        c.execute("INSERT INTO product_images (product_id, file_id, position, created_at) VALUES (2, 1, 0, ?1)", [&ts]).unwrap();
        c.execute("INSERT INTO clients (created_at, updated_at, name, address, order_kinds) VALUES (?1, ?1, 'Gebauer', 'Hauptstr. 1', '[]')", [&ts]).unwrap();
        c
    }

    #[test]
    fn sells_unique_piece() {
        let mut c = db();
        let tx = c.transaction().unwrap();
        let r = mark_sold(&tx, "t", 1, &SaleIn { client: Some(1), channel: Some("Online".into()), note: Some("verkauft via Pamono".into()), ..Default::default() }).unwrap();
        tx.commit().unwrap();
        assert_eq!(r["product"], 1);
        let (lt, pr, ei): (String, String, String) = c.query_row("SELECT lead_time, progress, extra_info FROM products WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((lt.as_str(), pr.as_str(), ei.as_str()), ("Sold", "Finished", "verkauft via Pamono"));
        let (st, cl, addr, ch): (String, i64, String, String) = c.query_row("SELECT status, client_id, delivery_address, channel FROM orders", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!((st.as_str(), cl, addr.as_str(), ch.as_str()), ("Aktiv", 1, "Hauptstr. 1", "Online"));
        let sp: f64 = c.query_row("SELECT sale_price FROM order_items", [], |r| r.get(0)).unwrap();
        assert_eq!(sp, 900.0);
        let ok: String = c.query_row("SELECT order_kinds FROM clients WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(ok, "[\"Einkauf\"]");
        // second sale refused, undo restores everything
        let tx = c.transaction().unwrap();
        assert!(mark_sold(&tx, "t", 1, &SaleIn::default()).is_err());
        drop(tx);
        crate::write::undo(&mut c, "t", r["batch"].as_i64().unwrap()).unwrap();
        let lt: String = c.query_row("SELECT lead_time FROM products WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(lt, "Available");
        let live: i64 = c.query_row("SELECT COUNT(*) FROM orders WHERE deleted_at IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(live, 0);
    }

    #[test]
    fn made_to_order_sells_a_copy() {
        let mut c = db();
        let tx = c.transaction().unwrap();
        let r = mark_sold(&tx, "t", 2, &SaleIn { new_client: Some(NewClient { name: "Neu".into(), ..Default::default() }), sale_price: Some(2200.0), ..Default::default() }).unwrap();
        tx.commit().unwrap();
        assert_eq!(r["duplicated_from"], 11);
        assert_eq!(r["artikel_no"], 12);
        let orig: String = c.query_row("SELECT lead_time FROM products WHERE id = 2", [], |r| r.get(0)).unwrap();
        assert_eq!(orig, "2-4 Wochen");
        let (lt, old, ei, n): (String, Option<String>, String, String) = c.query_row("SELECT lead_time, old_nr, extra_info, name FROM products WHERE artikel_no = 12", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!((lt.as_str(), old, ei.as_str(), n.as_str()), ("Sold", None, "Dupliziert von AD-11.", "Sideboard Z411"));
        let imgs: i64 = c.query_row("SELECT COUNT(*) FROM product_images pi JOIN products p ON p.id = pi.product_id WHERE p.artikel_no = 12", [], |r| r.get(0)).unwrap();
        assert_eq!(imgs, 1);
        let (prod, kind): (i64, String) = c.query_row("SELECT i.product_id, o.kind FROM order_items i JOIN orders o ON o.id = i.order_id", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(prod, r["product"].as_i64().unwrap());
        assert_eq!(kind, "Verkauf");
        let cl: i64 = c.query_row("SELECT COUNT(*) FROM clients WHERE name = 'Neu'", [], |r| r.get(0)).unwrap();
        assert_eq!(cl, 1);
    }
}
