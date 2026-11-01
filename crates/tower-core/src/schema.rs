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
    }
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
    }
}

const TITLES: &[(&str, &str)] = &[
    ("products", "{a}.name"),
    ("clients", "{a}.name"),
    (
        "orders",
        "COALESCE((SELECT group_concat(p_.name, ' + ') FROM order_items i_ JOIN products p_ ON p_.id = i_.product_id WHERE i_.order_id = {a}.id AND i_.deleted_at IS NULL), 'Auftrag OR-' || {a}.order_no)",
    ),
    (
        "order_items",
        "COALESCE((SELECT p_.name FROM products p_ WHERE p_.id = {a}.product_id), 'Position ' || {a}.id)",
    ),
    ("parts", "{a}.name"),
    ("partners", "{a}.name"),
    ("upload_durations", "{a}.name"),
];

fn table_of(entity: &str) -> &'static str {
    match entity {
        "products" => "products",
        "clients" => "clients",
        "orders" => "orders",
        "order_items" => "order_items",
        "parts" => "parts",
        "partners" => "partners",
        "upload_durations" => "upload_durations",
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
    }
}

const COVER_PRODUCT: &str = "SELECT f.sha256 || '.' || f.ext FROM product_images pi JOIN files f ON f.id = pi.file_id WHERE pi.product_id = t.id ORDER BY pi.position, pi.id LIMIT 1";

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
            col("old_nr", "Alte Nr.", Text),
            col("lead_time", "Lead Time", Select),
            col("progress", "Progress", Status),
            col("price", "Preis*", Money),
            col("discount_price", "Discount Price", Money),
            col("ek", "EK", Money),
            col("uvp", "UVP", Money),
            col("compare_price", "Vergleichspreis", Money),
            formula("margin", "Marge", Money, "CASE WHEN t.price IS NOT NULL AND t.ek IS NOT NULL THEN t.price - t.ek END"),
            col("dimensions", "Maße (WxDxH)", Text),
            col("material", "Material", Text),
            col("weight_kg", "Gewicht (kg) ≈", Number),
            col("category", "Category", Select),
            col("style", "Style", Multi),
            col("color", "Color", Select),
            col("designer", "Designer", Select),
            col("manufacturer", "Manufacturer", Select),
            col("origin", "Origin", Select),
            col("state", "State", Multi),
            col("kind", "Produkt oder Dienstleistung", Multi),
            col("quantity", "Quantity", Number),
            col("pieces_per_unit", "Pieces per Unit", Number),
            col("posted_to", "Posted To", Multi),
            col("location", "Shop", Multi),
            col("date_of_upload", "Date of Upload", Date),
            col("label", "Label", Checkbox),
            col("flag_export", "!export", Checkbox),
            col("flag_sign", "!sign", Checkbox),
            col("selency_ready", "Selency Ready?", Checkbox),
            col("description", "Beschreibung", Text),
            col("extra_info", "Extra-Info", Text),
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
        has_images: false,
        fields: vec![
            auto("display_no", "ID", "KD-"),
            col("name", "Name", Title),
            col("email", "E-Mail", Email),
            col("phone", "Telefon", Phone),
            col("address", "Adresse", Text),
            rel_ro("orders", "Einkäufe", "orders", "SELECT o.id FROM orders o WHERE o.client_id = t.id"),
            activity,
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
        has_images: false,
        fields: vec![
            auto("order_no", "Nr.", "OR-"),
            formula("title", "Auftrag", Title, &title_tpl("orders").replace("{a}", "t")),
            formula(
                "cover",
                "Bild",
                Image,
                "SELECT f.sha256 || '.' || f.ext FROM order_items i JOIN product_images pi ON pi.product_id = i.product_id JOIN files f ON f.id = pi.file_id WHERE i.order_id = t.id AND i.deleted_at IS NULL ORDER BY i.id, pi.position, pi.id LIMIT 1",
            ),
            rel_fk("client", "Kunde", "client_id", "clients"),
            col("date", "Datum", Date),
            col("status", "Lieferstatus", Status),
            col("kind", "Art", Select),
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
                "SELECT f.sha256 || '.' || f.ext FROM product_images pi JOIN files f ON f.id = pi.file_id WHERE pi.product_id = t.product_id ORDER BY pi.position, pi.id LIMIT 1",
            ),
            rel_fk("order", "Auftrag", "order_id", "orders"),
            rel_fk("product", "Produkt", "product_id", "products"),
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

    let upload_durations = Entity {
        key: "upload_durations",
        label: "Upload-Dauer",
        singular: "Upload-Dauer",
        table: "upload_durations",
        title_tpl: title_tpl("upload_durations"),
        title_field: "name",
        icon: "⏱",
        has_images: false,
        fields: vec![
            col("name", "Name", Title),
            col("kind", "Art", Select),
            rel_fk("product", "Produkt", "product_id", "products"),
            col("notiz", "Notiz", Text),
            formula(
                "duration_min",
                "Dauer (min)",
                Number,
                "CAST((julianday(t.updated_at) - julianday(t.created_at)) * 1440 AS INTEGER)",
            ),
            col("duration_min_legacy", "Dauer alt", Number),
            col("created", "Created time", Created),
            col("edited", "Last edited time", Edited),
        ],
    };

    Registry { entities: vec![products, clients, orders, order_items, parts, partners, upload_durations] }
}

pub fn registry() -> &'static Registry {
    static REG: OnceLock<Registry> = OnceLock::new();
    REG.get_or_init(build)
}
