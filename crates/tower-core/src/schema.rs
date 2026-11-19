//! Entity + field registry: the typed Zeitwerk core described as data, so queries, writes,
//! the REST API and the UI are generated from one place. Real columns are editable; computed
//! fields (formulas, rollups, reverse relations) are SQL expressions over the row alias `t`.

use serde::Serialize;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Title,
    Text,
    Number,
    Money,
    Select,
    Multi,
    Status,
    Checkbox,
    Date,
    Email,
    Phone,
    Url,
    AutoId,
    Created,
    Edited,
    Relation,
    Image,
}

#[derive(Clone, Debug, Serialize)]
pub struct Rel {
    pub target: &'static str,
    /// SQL returning the related ids; may reference the row alias `t`.
    #[serde(skip)]
    pub ids_sql: String,
    /// Single-valued foreign-key column on this table (editable).
    #[serde(skip)]
    pub fk_col: Option<&'static str>,
    /// Join table (table, this side's column, other side's column) (editable, many-to-many).
    #[serde(skip)]
    pub join: Option<(&'static str, &'static str, &'static str)>,
    pub many: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    /// Writable column; None = computed / read-only.
    #[serde(skip)]
    pub col: Option<&'static str>,
    #[serde(skip)]
    pub expr: String,
    /// expr yields JSON text (multi-selects, relations, list formulas)
    #[serde(skip)]
    pub json: bool,
    pub rel: Option<Rel>,
    pub prefix: Option<&'static str>,
    pub editable: bool,
    pub computed: bool,
    /// For computed list values shown as options (e.g. activity statuses): the option source field.
    pub options_from: Option<(&'static str, &'static str)>,
    /// Detail-page section the field is shown in (collapsed by default); None = main property list.
    pub group: Option<&'static str>,
    /// Leading icon for the most-used fields (detail list, table header, field pickers); None = label only.
    pub icon: Option<&'static str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Entity {
    pub key: &'static str,
    pub label: &'static str,
    pub singular: &'static str,
    #[serde(skip)]
    pub table: &'static str,
    /// SQL title expression; `{a}` is replaced by the table alias.
    #[serde(skip)]
    pub title_tpl: &'static str,
    pub title_field: &'static str,
    pub icon: &'static str,
    pub fields: Vec<Field>,
    pub has_images: bool,
}

/// Image table and its owner column for entities with an image strip (`has_images`): products since the
/// start, Kunden and Aufträge since 0.10.40 (before that their pictures lived in the note body).
pub fn image_table(ekey: &str) -> Option<(&'static str, &'static str)> {
    match ekey {
        "products" => Some(("product_images", "product_id")),
        "clients" => Some(("client_images", "client_id")),
        "orders" => Some(("order_images", "order_id")),
        _ => None,
    }
}

impl Entity {
    pub fn field(&self, key: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.key == key)
    }
    pub fn title_expr(&self, alias: &str) -> String {
        self.title_tpl.replace("{a}", alias)
    }
}

pub struct Registry {
    pub entities: Vec<Entity>,
}

impl Registry {
    pub fn get(&self, key: &str) -> Option<&Entity> {
        self.entities.iter().find(|e| e.key == key)
    }
}

fn col(key: &'static str, label: &'static str, kind: Kind) -> Field {
    let json = matches!(kind, Kind::Multi);
    let expr = match kind {
        Kind::Created => "t.created_at".to_string(),
        Kind::Edited => "t.updated_at".to_string(),
        _ => format!("t.{key}"),
    };
    let editable = !matches!(kind, Kind::Created | Kind::Edited | Kind::AutoId);
    Field {
        key,
        label,
        kind,
        col: if editable { Some(key) } else { None },
        expr,
        json,
        rel: None,
        prefix: None,
        editable,
        computed: false,
        options_from: None,
        group: None,
        icon: None,
    }
}

/// Put a field into a collapsed detail-page section.
fn grouped(group: &'static str, mut f: Field) -> Field {
    f.group = Some(group);
    f
}

/// Give a field a leading icon (the handful of fields looked up daily).
fn ic(icon: &'static str, mut f: Field) -> Field {
    f.icon = Some(icon);
    f
}

fn auto(key: &'static str, label: &'static str, prefix: &'static str) -> Field {
    let mut f = col(key, label, Kind::AutoId);
    f.prefix = Some(prefix);
    f
}

fn formula(key: &'static str, label: &'static str, kind: Kind, expr: &str) -> Field {
    Field {
        key,
        label,
        kind,
        col: None,
        expr: format!("({expr})"),
        json: matches!(kind, Kind::Multi),
        rel: None,
        prefix: None,
        editable: false,
        computed: true,
        options_from: None,
        group: None,
        icon: None,
    }
}

const TITLES: &[(&str, &str)] = &[
    ("products", "{a}.name"),
    ("clients", "{a}.name"),
    (
        "orders",
        // the external order number (Externe Ref., e.g. Pamono ORD…) leads the title: "ORD1149284 | Schreibtisch"
        "COALESCE(NULLIF(TRIM({a}.external_ref), '') || ' | ', '') || COALESCE((SELECT group_concat(p_.name, ' + ') FROM order_items i_ JOIN products p_ ON p_.id = i_.product_id WHERE i_.order_id = {a}.id AND i_.deleted_at IS NULL), 'Auftrag OR-' || {a}.order_no)",
    ),
    (
        "order_items",
        "COALESCE((SELECT p_.name FROM products p_ WHERE p_.id = {a}.product_id), {a}.name, 'Position ' || {a}.id)",
    ),
    ("parts", "{a}.name"),
    ("partners", "{a}.name"),
];

fn table_of(entity: &str) -> &'static str {
    match entity {
        "products" => "products",
        "clients" => "clients",
        "orders" => "orders",
        "order_items" => "order_items",
        "parts" => "parts",
        "partners" => "partners",
        _ => panic!("unknown entity {entity}"),
    }
}

pub fn title_tpl(entity: &str) -> &'static str {
    TITLES.iter().find(|(e, _)| *e == entity).map(|(_, t)| *t).expect("title")
}

/// Relation display expression: JSON array of {id, t(itle)} for the ids in `ids_sql`.
fn rel_expr(target: &str, ids_sql: &str) -> String {
    let title = title_tpl(target).replace("{a}", "x");
    format!(
        "(SELECT json_group_array(json_object('id', x.id, 't', {title})) FROM {tbl} x WHERE x.id IN ({ids_sql}) AND x.deleted_at IS NULL)",
        tbl = table_of(target)
    )
}

fn rel_fk(key: &'static str, label: &'static str, col_: &'static str, target: &'static str) -> Field {
    let ids_sql = format!("SELECT t.{col_} WHERE t.{col_} IS NOT NULL");
    Field {
        key,
        label,
        kind: Kind::Relation,
        col: Some(col_),
        expr: rel_expr(target, &ids_sql),
        json: true,
        rel: Some(Rel { target, ids_sql, fk_col: Some(col_), join: None, many: false }),
        prefix: None,
        editable: true,
        computed: false,
        options_from: None,
        group: None,
        icon: None,
    }
}

fn rel_join(
    key: &'static str,
    label: &'static str,
    target: &'static str,
    join: (&'static str, &'static str, &'static str),
) -> Field {
    let ids_sql = format!("SELECT j.{} FROM {} j WHERE j.{} = t.id", join.2, join.0, join.1);
    Field {
        key,
        label,
        kind: Kind::Relation,
        col: None,
        expr: rel_expr(target, &ids_sql),
        json: true,
        rel: Some(Rel { target, ids_sql, fk_col: None, join: Some(join), many: true }),
        prefix: None,
        editable: true,
        computed: false,
        options_from: None,
        group: None,
        icon: None,
    }
}

fn rel_ro(key: &'static str, label: &'static str, target: &'static str, ids_sql: &str) -> Field {
    Field {
        key,
        label,
        kind: Kind::Relation,
        col: None,
        expr: rel_expr(target, ids_sql),
        json: true,
        rel: Some(Rel { target, ids_sql: ids_sql.to_string(), fk_col: None, join: None, many: true }),
        prefix: None,
        editable: false,
        computed: true,
        options_from: None,
        group: None,
        icon: None,
    }
}

/// Lead Time formula: Wiederholbar → 2-4 Wochen; no Bestand → Sold; Reserviert → Reserved; else Available.
pub const LEAD_TIME: &str = "CASE WHEN t.repeatable THEN '2-4 Wochen' WHEN COALESCE(t.quantity, 0) <= 0 THEN 'Sold' WHEN t.reserved THEN 'Reserved' ELSE 'Available' END";

/// First image of the product of Position `i` (live), the fallback when a Position has no photo snapshot.
const COVER_ITEM_LIVE: &str = "SELECT f.sha256 || '.' || f.ext FROM product_images pi JOIN files f ON f.id = pi.file_id WHERE pi.product_id = i.product_id ORDER BY pi.position, pi.id LIMIT 1";

const COVER_CLIENT: &str = "SELECT f.sha256 || '.' || f.ext FROM client_images ci JOIN files f ON f.id = ci.file_id WHERE ci.client_id = t.id ORDER BY ci.position, ci.id LIMIT 1";
const COVER_ORDER: &str = "SELECT f.sha256 || '.' || f.ext FROM order_images oi JOIN files f ON f.id = oi.file_id WHERE oi.order_id = t.id ORDER BY oi.position, oi.id LIMIT 1";
const COVER_PRODUCT: &str = "SELECT f.sha256 || '.' || f.ext FROM product_images pi JOIN files f ON f.id = pi.file_id WHERE pi.product_id = t.id ORDER BY pi.position, pi.id LIMIT 1";

/// Detail-page section of the mapping/SEO texts.
const SEO: &str = "SEO & Übersetzung";

fn build() -> Registry {
    use Kind::*;
    let order_total = "SELECT ROUND(SUM(COALESCE(i.quantity, 1) * COALESCE(i.sale_price, i.list_price, 0)), 2) FROM order_items i WHERE i.order_id = t.id AND i.deleted_at IS NULL";
    let client_last = "SELECT MAX(d) FROM (SELECT substr(o.date, 1, 10) AS d FROM orders o WHERE o.client_id = t.id AND o.deleted_at IS NULL AND o.date IS NOT NULL UNION ALL SELECT substr(t.last_purchase_legacy, 1, 10) WHERE t.last_purchase_legacy IS NOT NULL)";

    let products = Entity {
        key: "products",
        label: "Produkte",
        singular: "Produkt",
        table: "products",
        title_tpl: title_tpl("products"),
        title_field: "name",
        icon: "🪑",
        has_images: true,
        fields: vec![
            auto("artikel_no", "Artikel-Nr.", "AD-"),
            col("name", "Name", Title),
            formula("cover", "Bild", Image, COVER_PRODUCT),
            // availability, derived (sale model 2026-11-03): same option names as the old Notion select,
            // so saved views filter / sort / group on it unchanged. Never written; a sale only moves Bestand.
            // icons: the 8 fields looked up daily (availability, stock, workflow, price, size, weight, material, category)
            ic("🚦", formula("lead_time", "Lead Time", Select, LEAD_TIME)),
            ic("📦", col("quantity", "Bestand", Number)),
            col("repeatable", "Wiederholbar", Checkbox),
            col("own_make", "Eigenfertigung", Checkbox),
            col("reserved", "Reserviert", Checkbox),
            ic("🔄", col("progress", "Progress", Status)),
            ic("💶", col("price", "Preis*", Money)),
            col("ek", "EK", Money),
            col("uvp", "UVP", Money),
            col("compare_price", "Vergleichspreis", Money),
            formula("margin", "Marge", Money, "CASE WHEN t.price IS NOT NULL AND t.ek IS NOT NULL THEN t.price - t.ek END"),
            ic("📐", col("dimensions", "Maße (WxDxH)", Text)),
            ic("🪵", col("material", "Material", Text)),
            ic("⚖", col("weight_kg", "Gewicht (kg) ≈", Number)),
            ic("🗂", col("category", "Category", Select)),
            col("style", "Style", Multi),
            col("color", "Color", Select),
            col("designer", "Designer", Select),
            col("manufacturer", "Manufacturer", Select),
            col("origin", "Origin", Select),
            col("state", "State", Multi),
            col("kind", "Produkt oder Dienstleistung", Multi),
            col("pieces_per_unit", "Pieces per Unit", Number),
            col("posted_to", "Posted To", Multi),
            col("location", "Shop", Multi),
            col("date_of_upload", "Date of Upload", Date),
            col("label", "Label", Checkbox),
            col("description", "Beschreibung", Text),
            col("extra_info", "Extra-Info", Text),
            // mapping fields (migration 009): written by the enrich pipeline, shown in a collapsed section
            grouped(SEO, col("meta_description", "Meta Description", Text)),
            grouped(SEO, col("title_en", "Title EN", Text)),
            grouped(SEO, col("description_en", "Description EN", Text)),
            grouped(SEO, col("meta_description_en", "Meta Description EN", Text)),
            grouped(SEO, col("material_en", "Material EN", Text)),
            formula(
                "date_of_sale",
                "Date of Sale",
                Date,
                "SELECT MAX(o.date) FROM order_items i JOIN orders o ON o.id = i.order_id WHERE i.product_id = t.id AND i.deleted_at IS NULL AND o.deleted_at IS NULL",
            ),
            rel_ro(
                "client",
                "Kunde",
                "clients",
                "SELECT o.client_id FROM order_items i JOIN orders o ON o.id = i.order_id WHERE i.product_id = t.id AND i.deleted_at IS NULL AND o.deleted_at IS NULL",
            ),
            rel_ro("orders", "Aufträge", "orders", "SELECT i.order_id FROM order_items i WHERE i.product_id = t.id AND i.deleted_at IS NULL"),
            rel_fk("parent", "Parent item", "parent_id", "products"),
            rel_ro("subitems", "Sub-item", "products", "SELECT s.id FROM products s WHERE s.parent_id = t.id"),
            rel_join("parts", "Einzelteile", "parts", ("part_products", "product_id", "part_id")),
            rel_join("partners", "Partner - Zeitwerk", "partners", ("partner_products", "product_id", "partner_id")),
            formula("image_count", "Bilder", Number, "SELECT COUNT(*) FROM product_images pi WHERE pi.product_id = t.id"),
            col("created", "Created", Created),
            col("edited", "Last Edited", Edited),
        ],
    };

    let mut activity = formula(
        "activity",
        "Aktivitäts-Status",
        Multi,
        "SELECT json_group_array(s) FROM (SELECT DISTINCT o.status AS s FROM orders o WHERE o.client_id = t.id AND o.deleted_at IS NULL AND o.status IS NOT NULL)",
    );
    activity.options_from = Some(("orders", "status"));

    let clients = Entity {
        key: "clients",
        label: "Kunden",
        singular: "Kunde",
        table: "clients",
        title_tpl: title_tpl("clients"),
        title_field: "name",
        icon: "👤",
        has_images: true,
        fields: vec![
            auto("display_no", "ID", "KD-"),
            col("name", "Name", Title),
            // gallery cover = first photo of the product from the client's most recent purchase (Philip, 2026-11-02)
            formula(
                "cover",
                "Bild",
                Image,
                // own image first (0.10.40), else the product photo of the latest purchase
                &format!(
                    "SELECT COALESCE(({COVER_CLIENT}), (SELECT COALESCE(i.cover, ({COVER_ITEM_LIVE})) AS c FROM orders o JOIN order_items i ON i.order_id = o.id AND i.deleted_at IS NULL WHERE o.client_id = t.id AND o.deleted_at IS NULL AND COALESCE(i.cover, ({COVER_ITEM_LIVE})) IS NOT NULL ORDER BY o.date IS NULL, o.date DESC, o.id DESC, i.id LIMIT 1))"
                ),
            ),
            col("email", "E-Mail", Email),
            col("phone", "Telefon", Phone),
            col("address", "Adresse", Text),
            rel_ro("orders", "Einkäufe", "orders", "SELECT o.id FROM orders o WHERE o.client_id = t.id"),
            activity,
            // the Ansprechpartner of the most recent order that records one (date, newest id on ties)
            {
                let mut sp = formula(
                    "salesperson",
                    "Ansprechpartner",
                    Select,
                    "SELECT o.salesperson FROM orders o WHERE o.client_id = t.id AND o.deleted_at IS NULL AND o.salesperson IS NOT NULL ORDER BY substr(COALESCE(NULLIF(o.date, ''), o.created_at), 1, 10) DESC, o.id DESC LIMIT 1",
                );
                sp.options_from = Some(("orders", "salesperson"));
                sp
            },
            formula("last_purchase", "Letzter Kauf", Date, client_last),
            formula(
                "days_since",
                "Tage seit letztem Verkauf",
                Number,
                &format!("CAST(julianday('now', 'localtime') - julianday(({client_last})) AS INTEGER)"),
            ),
            formula(
                "revenue",
                "Umsatz",
                Money,
                "SELECT ROUND(SUM(COALESCE(i.quantity, 1) * COALESCE(i.sale_price, i.list_price, 0)), 2) FROM orders o JOIN order_items i ON i.order_id = o.id WHERE o.client_id = t.id AND o.deleted_at IS NULL AND i.deleted_at IS NULL",
            ),
            formula("order_count", "Anzahl Aufträge", Number, "SELECT COUNT(*) FROM orders o WHERE o.client_id = t.id AND o.deleted_at IS NULL"),
            col("order_kinds", "Art des Auftrags", Multi),
            col("good_customer", "good_customer", Checkbox),
            col("mail_sent", "mail_sent", Checkbox),
            col("sought_products", "Gesuchte Produkte", Text),
            col("notes", "Notizen", Text),
            col("found_us", "Wie kam er/sie auf uns?", Text),
            col("kunden_nr", "Kunden-Nr.", Number),
            col("last_purchase_legacy", "Letzter Kauf (Notion)", Date),
            col("created", "Erstellungsdatum", Created),
            col("edited", "Last Edited", Edited),
        ],
    };

    let orders = Entity {
        key: "orders",
        label: "Aufträge",
        singular: "Auftrag",
        table: "orders",
        title_tpl: title_tpl("orders"),
        title_field: "title",
        icon: "🧾",
        has_images: true,
        fields: vec![
            auto("order_no", "Nr.", "OR-"),
            formula("title", "Auftrag", Title, &title_tpl("orders").replace("{a}", "t")),
            formula(
                "cover",
                "Bild",
                Image,
                // the first Position's photo snapshot (the product's first image at the time of sale)
                // own image first (0.10.40), else the first Position's photo
                &format!("SELECT COALESCE(({COVER_ORDER}), (SELECT COALESCE(i.cover, ({COVER_ITEM_LIVE})) FROM order_items i WHERE i.order_id = t.id AND i.deleted_at IS NULL ORDER BY i.id LIMIT 1))"),
            ),
            rel_fk("client", "Kunde", "client_id", "clients"),
            col("date", "Datum", Date),
            col("status", "Lieferstatus", Status),
            col("kind", "Art", Multi),
            col("channel", "Kanal", Select),
            col("salesperson", "Ansprechpartner", Select),
            formula("total", "Summe", Money, order_total),
            rel_ro("products", "Produkte", "products", "SELECT i.product_id FROM order_items i WHERE i.order_id = t.id AND i.deleted_at IS NULL"),
            rel_ro("items", "Positionen", "order_items", "SELECT i.id FROM order_items i WHERE i.order_id = t.id"),
            col("delivery_address", "Liefer-Adresse", Text),
            col("external_ref", "Externe Ref.", Text),
            col("discount", "Rabatt", Money),
            col("payment_state", "Zahlung", Select),
            col("carrier", "Versand", Text),
            col("tracking", "Tracking", Text),
            col("pickup", "Abholung", Checkbox),
            col("invoice_ref", "Rechnung", Text),
            col("origin", "Herkunft", Select),
            col("created", "Created", Created),
            col("edited", "Last Edited", Edited),
        ],
    };

    let order_items = Entity {
        key: "order_items",
        label: "Positionen",
        singular: "Position",
        table: "order_items",
        title_tpl: title_tpl("order_items"),
        title_field: "title",
        icon: "▤",
        has_images: false,
        fields: vec![
            formula("title", "Position", Title, &title_tpl("order_items").replace("{a}", "t")),
            formula(
                "cover",
                "Bild",
                Image,
                // the photo snapshotted at the sale; the product's current first image when there is none
                &format!("COALESCE(t.cover, ({}))", COVER_ITEM_LIVE.replace("= i.product_id", "= t.product_id")),
            ),
            rel_fk("order", "Auftrag", "order_id", "orders"),
            rel_fk("product", "Produkt", "product_id", "products"),
            // snapshot of what was sold (written by the sale, never by product edits)
            formula("artikel_no", "AD-Nr. (Verkauf)", Text, "CASE WHEN t.artikel_no IS NOT NULL THEN 'AD-' || t.artikel_no END"),
            col("name", "Name (Verkauf)", Text),
            col("details", "Details", Text),
            col("quantity", "Menge", Number),
            col("list_price", "Listenpreis", Money),
            col("sale_price", "Verkaufspreis", Money),
            col("note", "Notiz", Text),
            col("created", "Created", Created),
            col("edited", "Last Edited", Edited),
        ],
    };

    let parts = Entity {
        key: "parts",
        label: "Einzelteile",
        singular: "Einzelteil",
        table: "parts",
        title_tpl: title_tpl("parts"),
        title_field: "name",
        icon: "🔩",
        has_images: false,
        fields: vec![
            col("name", "Name", Title),
            col("description", "Beschreibung", Text),
            col("dimensions", "Maße", Text),
            col("quantity", "Anzahl", Number),
            col("unit_price", "Preis pro Stück", Money),
            rel_join("products", "Produkt", "products", ("part_products", "part_id", "product_id")),
            col("created", "Created", Created),
            col("edited", "Last Edited", Edited),
        ],
    };

    let partners = Entity {
        key: "partners",
        label: "Partner",
        singular: "Partner",
        table: "partners",
        title_tpl: title_tpl("partners"),
        title_field: "name",
        icon: "🤝",
        has_images: false,
        fields: vec![
            col("name", "Name", Title),
            rel_join("products", "Produkte", "products", ("partner_products", "partner_id", "product_id")),
            col("created", "Created", Created),
            col("edited", "Last Edited", Edited),
        ],
    };

    Registry { entities: vec![products, clients, orders, order_items, parts, partners] }
}

static REG: OnceLock<Registry> = OnceLock::new();

/// The six Zeitwerk entities as built here (what `CoreModule::entities()` declares). Not the registry:
/// the registry is whatever the binary assembled from its modules with [`init`].
pub fn core_entities() -> &'static [Entity] {
    static CORE: OnceLock<Vec<Entity>> = OnceLock::new();
    CORE.get_or_init(|| build().entities)
}

/// Fill the registry once at startup with the entities of every registered module (in module order).
/// Errors on a duplicate entity key or when it was already filled with a different entity list.
pub fn init(entities: Vec<Entity>) -> anyhow::Result<()> {
    let mut seen = std::collections::HashSet::new();
    for e in &entities {
        anyhow::ensure!(seen.insert(e.key), "duplicate entity key {}", e.key);
    }
    let keys: Vec<&str> = entities.iter().map(|e| e.key).collect();
    let reg = REG.get_or_init(|| Registry { entities });
    let have: Vec<&str> = reg.entities.iter().map(|e| e.key).collect();
    anyhow::ensure!(have == keys, "registry already initialised with {have:?}, not {keys:?}");
    Ok(())
}

/// Tests: fill the registry with the core entities (idempotent, any thread).
pub fn test_registry() {
    REG.get_or_init(|| Registry { entities: core_entities().to_vec() });
}

/// The entity registry. Panics when called before [`init`].
pub fn registry() -> &'static Registry {
    REG.get().expect("registry not initialised — call schema::init at startup")
}
