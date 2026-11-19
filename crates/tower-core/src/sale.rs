//! "💶 Verkaufen" — record a sale (sale model, plan 2026-11-03).
//!
//! A sale never edits the product's catalog fields (Lead Time, Progress, Extra-Info, price). The purchase lives
//! in Auftrag + Positionen; the only product field it touches is **Bestand** (`products.quantity`, units on
//! hand), and only through the stock hook in `write.rs` (a new live Position takes its units). Lead Time is a
//! formula over Bestand / Wiederholbar / Reserviert, so a unique piece reads "Sold" once its Bestand is 0.
//!
//! One call, one transaction, one undo batch:
//! 1. Auftrag: either `order` (an open one — status neither Abgeschlossen nor Canceled) or a new one
//!    (Lieferstatus Aktiv, date, client / new client, Ansprechpartner, Kanal, external ref, delivery address).
//! 2. One Position per line with a snapshot of what was sold: AD-Nr., name, the product's **first image only**
//!    (`cover`), details (given, else Maße · Material), list price = Preis*, sale price = given, else Preis*.
//! 3. Bestand −= quantity for tracked products; refused when the stock is short (fix Bestand, then sell).
//!    Wiederholbar products are never tracked and sell any number of times as one product.
//! 4. Client: `Art des Auftrags` gets Einkauf / Neubau / Restaurierung when missing.

use crate::now;
use crate::write::{self, create_in, update_in};
use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, Transaction};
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

/// One product line of a sale.
#[derive(Deserialize, Debug, Clone)]
pub struct Line {
    /// products.id
    pub product: i64,
    /// units, default 1
    #[serde(default)]
    pub quantity: Option<f64>,
    /// default Preis*
    #[serde(default)]
    pub sale_price: Option<f64>,
    /// Position details (snapshot); default "Maße · Material" of the product
    #[serde(default)]
    pub details: Option<String>,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct SaleIn {
    pub lines: Vec<Line>,
    /// Add to this open Auftrag (status not Abgeschlossen/Canceled) instead of creating one.
    #[serde(default)]
    pub order: Option<i64>,
    /// New Auftrag: existing client id (Kunden). Mutually exclusive with `new_client`.
    #[serde(default)]
    pub client: Option<i64>,
    #[serde(default)]
    pub new_client: Option<NewClient>,
    /// New Auftrag: YYYY-MM-DD; default today.
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub salesperson: Option<String>,
    /// Online / Direkt / Shop / Pamono / Selency
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub external_ref: Option<String>,
}

fn opt_str(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// Order kind from the products' "Produkt oder Dienstleistung".
fn kind_of(kinds: &[String]) -> &'static str {
    if kinds.iter().any(|k| k == "Restaurierung") {
        "Restaurierung"
    } else if kinds.iter().any(|k| k == "Neubau") && !kinds.iter().any(|k| k == "Produkt") {
        "Neubau"
    } else {
        "Verkauf"
    }
}

/// The product's first image (cover), `sha.ext`.
pub fn first_image(tx: &rusqlite::Connection, pid: i64) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT f.sha256 || '.' || f.ext FROM product_images pi JOIN files f ON f.id = pi.file_id WHERE pi.product_id = ? ORDER BY pi.position, pi.id LIMIT 1",
            [pid],
            |r| r.get(0),
        )
        .optional()?)
}

struct Prod {
    id: i64,
    no: i64,
    name: String,
    price: Option<f64>,
    details: Option<String>,
    kinds: Vec<String>,
    repeatable: bool,
    stock: f64,
}

/// Record a sale. Runs inside `tx`; the caller commits (or drops it for a dry run).
pub fn sell(tx: &Transaction, actor: &str, s: &SaleIn) -> Result<Value> {
    if s.lines.is_empty() {
        bail!("mindestens ein Produkt");
    }
    // read + check every product first
    let mut prods: Vec<Prod> = Vec::new();
    for l in &s.lines {
        type Row = (i64, String, Option<String>, Option<f64>, String, bool, Option<f64>, Option<String>, Option<String>);
        let r: Option<Row> = tx
            .query_row(
                "SELECT artikel_no, name, deleted_at, price, kind, repeatable, quantity, dimensions, material FROM products WHERE id = ?",
                [l.product],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
            .optional()?;
        let (no, name, deleted, price, kinds, repeatable, qty, dim, mat) = r.ok_or_else(|| anyhow!("Produkt #{} not found", l.product))?;
        if deleted.is_some() {
            bail!("AD-{no} liegt im Papierkorb");
        }
        let want = l.quantity.unwrap_or(1.0);
        if !(want > 0.0) {
            bail!("AD-{no}: Menge muss > 0 sein");
        }
        let stock = qty.unwrap_or(0.0);
        let earlier: f64 = s.lines.iter().take(prods.len()).filter(|x| x.product == l.product).map(|x| x.quantity.unwrap_or(1.0)).sum();
        if !repeatable && stock < want + earlier {
            bail!("AD-{no}: Bestand {stock} reicht nicht für {} Stück — erst Bestand korrigieren, dann verkaufen", want + earlier);
        }
        let details = [dim, mat].into_iter().flatten().map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
        prods.push(Prod {
            id: l.product,
            no,
            name,
            price,
            details: (!details.is_empty()).then_some(details),
            kinds: serde_json::from_str(&kinds).unwrap_or_default(),
            repeatable,
            stock,
        });
    }
    let all_kinds: Vec<String> = prods.iter().flat_map(|p| p.kinds.clone()).collect();
    let kind = kind_of(&all_kinds);
    let label = prods.iter().map(|p| format!("AD-{}", p.no)).collect::<Vec<_>>().join(", ");
    let batch = write::new_batch(tx, actor, &format!("Verkauft {label}"))?;

    // 1. Auftrag
    let (oid, client_id, created) = if let Some(oid) = s.order {
        if s.client.is_some() || s.new_client.is_some() {
            bail!("order and client/new_client are mutually exclusive");
        }
        let r: Option<(Option<String>, Option<String>, Option<i64>)> =
            tx.query_row("SELECT status, deleted_at, client_id FROM orders WHERE id = ?", [oid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let (status, deleted, cid) = r.ok_or_else(|| anyhow!("Auftrag #{oid} not found"))?;
        if deleted.is_some() || matches!(status.as_deref(), Some("Abgeschlossen") | Some("Canceled")) {
            bail!("Auftrag #{oid} ist nicht offen (Lieferstatus {})", status.unwrap_or_default());
        }
        (oid, cid, false)
    } else {
        if s.client.is_some() && s.new_client.is_some() {
            bail!("client and new_client are mutually exclusive");
        }
        let date = opt_str(&s.date).unwrap_or_else(|| now()[..10].to_string());
        if chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").is_err() {
            bail!("'{date}' is not a date (YYYY-MM-DD)");
        }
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
        (create_in(tx, batch, actor, "orders", &o)?, client_id, true)
    };

    // 2. Positionen with snapshot; 3. Bestand (stock hook in create_in)
    let mut items = Vec::new();
    for (l, p) in s.lines.iter().zip(&prods) {
        let q = l.quantity.unwrap_or(1.0);
        let sale_price = l.sale_price.or(p.price);
        let mut it = Map::new();
        it.insert("order".into(), json!(oid));
        it.insert("product".into(), json!(p.id));
        it.insert("quantity".into(), json!(q));
        it.insert("list_price".into(), json!(p.price));
        it.insert("sale_price".into(), json!(sale_price));
        it.insert("name".into(), json!(p.name));
        if let Some(d) = opt_str(&l.details).or_else(|| p.details.clone()) {
            it.insert("details".into(), json!(d));
        }
        let iid = create_in(tx, batch, actor, "order_items", &it)?;
        // snapshot columns that are not editable fields: AD-Nr. and the product's first image only
        tx.execute("UPDATE order_items SET artikel_no = ?, cover = ? WHERE id = ?", rusqlite::params![p.no, first_image(tx, p.id)?, iid])?;
        let left: Option<f64> = tx.query_row("SELECT quantity FROM products WHERE id = ?", [p.id], |r| r.get(0))?;
        items.push(json!({"item": iid, "product": p.id, "artikel_no": p.no, "quantity": q, "sale_price": sale_price,
            "repeatable": p.repeatable, "stock_before": if p.repeatable { Value::Null } else { json!(p.stock) },
            "stock_after": if p.repeatable { Value::Null } else { json!(left) }}));
    }

    // 4. client order kinds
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
    let (order_no, date): (i64, Option<String>) = tx.query_row("SELECT order_no, date FROM orders WHERE id = ?", [oid], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(json!({
        "batch": batch, "order": oid, "order_no": order_no, "order_created": created,
        "client": client_id, "client_created": s.new_client.is_some() && created,
        "date": date, "kind": kind, "items": items,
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
        // 1: unique piece (Bestand 1); 2: Wiederholbar; 3: Bestand 3
        c.execute("INSERT INTO products (created_at, updated_at, artikel_no, name, quantity, progress, price, kind, dimensions, material) VALUES (?1, ?1, 10, 'Sessel', 1, 'Ready to Upload', 1000, '[\"Produkt\"]', '60x70x80', 'Eiche')", [&ts]).unwrap();
        c.execute("INSERT INTO products (created_at, updated_at, artikel_no, name, repeatable, own_make, price, kind) VALUES (?1, ?1, 11, 'Sideboard Z411', 1, 1, 2400, '[\"Neubau\",\"Produkt\"]')", [&ts]).unwrap();
        c.execute("INSERT INTO products (created_at, updated_at, artikel_no, name, quantity, price, kind) VALUES (?1, ?1, 12, 'Stuhl', 3, 300, '[\"Produkt\"]')", [&ts]).unwrap();
        c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES ('aa', 'jpg', 'image/jpeg', 1, ?1)", [&ts]).unwrap();
        c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES ('bb', 'jpg', 'image/jpeg', 1, ?1)", [&ts]).unwrap();
        c.execute("INSERT INTO product_images (product_id, file_id, position, created_at) VALUES (1, 2, 1, ?1)", [&ts]).unwrap();
        c.execute("INSERT INTO product_images (product_id, file_id, position, created_at) VALUES (1, 1, 0, ?1)", [&ts]).unwrap();
        c.execute("INSERT INTO clients (created_at, updated_at, name, address, order_kinds) VALUES (?1, ?1, 'Gebauer', 'Hauptstr. 1', '[]')", [&ts]).unwrap();
        c
    }
    fn line(p: i64, q: f64) -> Line {
        Line { product: p, quantity: Some(q), sale_price: None, details: None }
    }
    fn lead(c: &Connection, id: i64) -> String {
        c.query_row(&format!("SELECT {} FROM products t WHERE t.id = ?", crate::schema::LEAD_TIME), [id], |r| r.get(0)).unwrap()
    }
    fn stock(c: &Connection, id: i64) -> f64 {
        c.query_row("SELECT COALESCE(quantity, 0) FROM products WHERE id = ?", [id], |r| r.get(0)).unwrap()
    }
    fn go(c: &mut Connection, s: SaleIn) -> Result<Value> {
        let tx = c.transaction().unwrap();
        let r = sell(&tx, "t", &s)?;
        tx.commit().unwrap();
        Ok(r)
    }
    fn set(c: &mut Connection, ek: &str, id: i64, k: &str, v: Value) {
        let mut m = Map::new();
        m.insert(k.into(), v);
        crate::write::update(c, "t", ek, id, None, &m).unwrap();
    }

    #[test]
    fn unique_piece_sells_once_and_product_is_untouched() {
        crate::schema::test_registry();
        let mut c = db();
        assert_eq!(lead(&c, 1), "Available");
        let r = go(&mut c, SaleIn { lines: vec![line(1, 1.0)], client: Some(1), channel: Some("Online".into()), ..Default::default() }).unwrap();
        assert_eq!(lead(&c, 1), "Sold");
        assert_eq!(stock(&c, 1), 0.0);
        let (pr, price): (String, f64) = c.query_row("SELECT progress, price FROM products WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((pr.as_str(), price), ("Ready to Upload", 1000.0));
        let (st, cl, addr, ch): (String, i64, String, String) = c.query_row("SELECT status, client_id, delivery_address, channel FROM orders", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!((st.as_str(), cl, addr.as_str(), ch.as_str()), ("Aktiv", 1, "Hauptstr. 1", "Online"));
        let ok: String = c.query_row("SELECT order_kinds FROM clients WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(ok, "[\"Einkauf\"]");
        // second sale refused
        assert!(go(&mut c, SaleIn { lines: vec![line(1, 1.0)], ..Default::default() }).is_err());
        // undo restores everything in one step
        crate::write::undo(&mut c, "t", r["batch"].as_i64().unwrap()).unwrap();
        assert_eq!(stock(&c, 1), 1.0);
        assert_eq!(lead(&c, 1), "Available");
        let live: i64 = c.query_row("SELECT COUNT(*) FROM orders WHERE deleted_at IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(live, 0);
    }

    #[test]
    fn snapshot_has_first_image_only_and_survives_edits() {
        crate::schema::test_registry();
        let mut c = db();
        go(&mut c, SaleIn { lines: vec![line(1, 1.0)], ..Default::default() }).unwrap();
        let (no, name, cover, det, sp): (i64, String, String, String, f64) =
            c.query_row("SELECT artikel_no, name, cover, details, sale_price FROM order_items", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap();
        assert_eq!((no, name.as_str(), cover.as_str(), det.as_str(), sp), (10, "Sessel", "aa.jpg", "60x70x80 · Eiche", 1000.0));
        set(&mut c, "products", 1, "name", json!("Sessel (umbenannt)"));
        set(&mut c, "products", 1, "price", json!(1500));
        c.execute("DELETE FROM product_images WHERE product_id = 1", []).unwrap();
        let (name, sp): (String, f64) = c.query_row("SELECT name, sale_price FROM order_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((name.as_str(), sp), ("Sessel", 1000.0));
        // the Auftrag card still shows the snapshot photo
        let e = crate::registry().get("orders").unwrap();
        let row = crate::query::get_row(&c, e, 1).unwrap().unwrap();
        assert_eq!(row["values"]["cover"], json!("aa.jpg"));
    }

    #[test]
    fn repeatable_sells_twice_as_one_product() {
        crate::schema::test_registry();
        let mut c = db();
        go(&mut c, SaleIn { lines: vec![line(2, 1.0)], ..Default::default() }).unwrap();
        go(&mut c, SaleIn { lines: vec![line(2, 1.0)], new_client: Some(NewClient { name: "Neu".into(), ..Default::default() }), ..Default::default() }).unwrap();
        assert_eq!(lead(&c, 2), "2-4 Wochen");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM order_items WHERE product_id = 2", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        let products: i64 = c.query_row("SELECT COUNT(*) FROM products", [], |r| r.get(0)).unwrap();
        assert_eq!(products, 3);
        let kind: String = c.query_row("SELECT kind FROM orders ORDER BY id LIMIT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(kind, r#"["Verkauf"]"#);
    }

    #[test]
    fn stock_three_sell_two_cancel_and_uncancel() {
        crate::schema::test_registry();
        let mut c = db();
        let r = go(&mut c, SaleIn { lines: vec![line(3, 2.0)], ..Default::default() }).unwrap();
        assert_eq!(stock(&c, 3), 1.0);
        assert_eq!(lead(&c, 3), "Available");
        assert!(go(&mut c, SaleIn { lines: vec![line(3, 2.0)], ..Default::default() }).is_err());
        let oid = r["order"].as_i64().unwrap();
        set(&mut c, "orders", oid, "status", json!("Canceled"));
        assert_eq!(stock(&c, 3), 3.0);
        set(&mut c, "orders", oid, "status", json!("Aktiv"));
        assert_eq!(stock(&c, 3), 1.0);
        // trash the Position: back; trash the Auftrag too (no double count); restore order of operations
        let iid = r["items"][0]["item"].as_i64().unwrap();
        crate::write::set_trashed(&mut c, "t", "order_items", &[iid], true).unwrap();
        assert_eq!(stock(&c, 3), 3.0);
        crate::write::set_trashed(&mut c, "t", "orders", &[oid], true).unwrap();
        assert_eq!(stock(&c, 3), 3.0);
        crate::write::set_trashed(&mut c, "t", "order_items", &[iid], false).unwrap();
        assert_eq!(stock(&c, 3), 3.0); // Auftrag still trashed → not live
        let b = crate::write::set_trashed(&mut c, "t", "orders", &[oid], false).unwrap();
        assert_eq!(stock(&c, 3), 1.0);
        crate::write::undo(&mut c, "t", b).unwrap();
        assert_eq!(stock(&c, 3), 3.0);
    }

    #[test]
    fn two_positions_in_one_auftrag_and_add_to_open_order() {
        crate::schema::test_registry();
        let mut c = db();
        let r = go(&mut c, SaleIn { lines: vec![line(1, 1.0), line(3, 1.0)], client: Some(1), ..Default::default() }).unwrap();
        let oid = r["order"].as_i64().unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM order_items WHERE order_id = ?", [oid], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        let r2 = go(&mut c, SaleIn { lines: vec![line(2, 1.0)], order: Some(oid), ..Default::default() }).unwrap();
        assert_eq!(r2["order"], json!(oid));
        assert_eq!(r2["order_created"], json!(false));
        assert_eq!(c.query_row("SELECT COUNT(*) FROM orders", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        set(&mut c, "orders", oid, "status", json!("Abgeschlossen"));
        assert!(go(&mut c, SaleIn { lines: vec![line(3, 1.0)], order: Some(oid), ..Default::default() }).is_err());
        // undo of the first sale restores both products
        crate::write::undo(&mut c, "t", r["batch"].as_i64().unwrap()).unwrap();
        assert_eq!((stock(&c, 1), stock(&c, 3)), (1.0, 3.0));
    }
}

#[cfg(test)]
mod new_product_defaults {
    use rusqlite::Connection;
    use serde_json::json;

    #[test]
    fn new_product_gets_notion_template_defaults_unless_given() {
        crate::schema::test_registry();
        let mut c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        let v = json!({"name": "Test"}).as_object().cloned().unwrap();
        let (id, _) = crate::write::create(&mut c, "t", "products", &v).unwrap();
        let (p, k, ppu, q): (String, String, f64, f64) =
            c.query_row("SELECT progress, kind, pieces_per_unit, quantity FROM products WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!((p.as_str(), k.as_str(), ppu, q), ("New Product", "[\"Produkt\"]", 1.0, 1.0));
        let v = json!({"name": "X", "quantity": 0, "kind": ["Neubau"]}).as_object().cloned().unwrap();
        let (id, _) = crate::write::create(&mut c, "t", "products", &v).unwrap();
        let (k, q): (String, f64) = c.query_row("SELECT kind, quantity FROM products WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((k.as_str(), q), ("[\"Neubau\"]", 0.0));
    }
}
