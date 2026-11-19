//! View config -> SQL. Filtering, sorting, grouping happen in SQLite; aggregations are folded in
//! Rust over the fetched values (they are needed per group too).

use crate::schema::{Entity, Field, Kind, registry};
use anyhow::{Result, anyhow, bail};
use chrono::{Datelike, Duration, Local, NaiveDate};
use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ViewConfig {
    #[serde(default)]
    pub filter: Option<FilterNode>,
    #[serde(default)]
    pub sorts: Vec<Sort>,
    #[serde(default)]
    pub group: Option<Group>,
    #[serde(default)]
    pub columns: Vec<Column>,
    #[serde(default)]
    pub aggs: serde_json::Map<String, Value>,
    #[serde(default)]
    pub wrap: bool,
    #[serde(default)]
    pub frozen: Option<i64>,
    #[serde(default)]
    pub cover: Option<String>,
    #[serde(default)]
    pub card_size: Option<String>,
    /// board: the field whose options become columns
    #[serde(default)]
    pub board_by: Option<String>,
    #[serde(default)]
    pub chart: Option<Value>,
    // ── view settings panel (all optional; absent = behaviour before the panel existed) ──
    /// gallery/board card preview: "none" | "cover" (cover image) | "content" (page content).
    /// Absent: legacy rule (cover shown when `cover` is set or the entity has a cover field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// gallery/board: fit the preview image instead of cropping it. On by default (Philip, 2026-11-02);
    /// only an explicit `false` is stored.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub fit_image: bool,
    /// how a row opens: "side" | "center" | "full". Absent: side, gallery center (Notion defaults)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_in: Option<String>,
    /// second grouping level inside `group` (board: swimlanes)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_group: Option<Group>,
    /// group keys (or board column values) hidden in this view (applied in the UI)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_groups: Vec<Value>,
    /// sub-group keys hidden in this view (applied in the UI)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_sub_groups: Vec<Value>,
    /// table: columns whose text wraps (`wrap: true` still means every column)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wrap_cols: Vec<String>,
    /// show select/status options without rows as empty groups (default: hidden, as before)
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_empty_groups: bool,
    /// board: tint each column with its option colour
    #[serde(default, skip_serializing_if = "is_false")]
    pub color_groups: bool,
    /// board: hide empty columns. Absent: hidden only while a filter is active (legacy)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_hide_empty: Option<bool>,
    /// board: column order of this view (option values, null = "Ohne …"), set by dragging a column header.
    /// Absent/empty: the field's option order. Values not listed follow in option order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub board_order: Vec<Value>,
    /// conditional colour: first rule whose condition matches colours the row/card
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub colors: Vec<ColorRule>,
}

fn yes() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}
fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ColorRule {
    pub filter: FilterNode,
    /// Notion colour name (gray, brown, orange, yellow, green, blue, purple, pink, red)
    pub color: String,
}

const COLORS: &[&str] = &["default", "gray", "brown", "orange", "yellow", "green", "blue", "purple", "pink", "red"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Column {
    pub field: String,
    #[serde(default)]
    pub width: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sort {
    pub field: String,
    #[serde(default = "asc")]
    pub dir: String,
}
fn asc() -> String {
    "asc".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Group {
    pub field: String,
    /// option | month | year | day | value
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub hide_empty: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FilterNode {
    Group { op: String, items: Vec<FilterNode> },
    Cond { field: String, cmp: String, #[serde(default)] value: Value },
}

pub struct Built {
    pub sql: String,
    pub params: Vec<SqlValue>,
}

fn opt_pos(entity: &str, f: &Field) -> String {
    format!(
        "(SELECT position FROM prop_options WHERE entity = '{entity}' AND field = '{}' AND name = {})",
        f.key, f.expr
    )
}

fn date_range(rel: &str) -> Result<(NaiveDate, NaiveDate)> {
    let today = Local::now().date_naive();
    let wd = today.weekday().num_days_from_monday() as i64;
    let first_of = |y: i32, m: u32| NaiveDate::from_ymd_opt(y, m, 1).unwrap();
    let next_month = |d: NaiveDate| if d.month() == 12 { first_of(d.year() + 1, 1) } else { first_of(d.year(), d.month() + 1) };
    let tm = first_of(today.year(), today.month());
    Ok(match rel {
        "today" => (today, today),
        "yesterday" => (today - Duration::days(1), today - Duration::days(1)),
        "this_week" => (today - Duration::days(wd), today - Duration::days(wd) + Duration::days(6)),
        "last_week" => (today - Duration::days(wd + 7), today - Duration::days(wd + 1)),
        "next_week" => (today - Duration::days(wd) + Duration::days(7), today - Duration::days(wd) + Duration::days(13)),
        "this_month" => (tm, next_month(tm) - Duration::days(1)),
        "last_month" => {
            let lm = (tm - Duration::days(1)).with_day(1).unwrap();
            (lm, tm - Duration::days(1))
        }
        "this_year" => (first_of(today.year(), 1), NaiveDate::from_ymd_opt(today.year(), 12, 31).unwrap()),
        "last_year" => (first_of(today.year() - 1, 1), NaiveDate::from_ymd_opt(today.year() - 1, 12, 31).unwrap()),
        "past_7_days" => (today - Duration::days(7), today),
        "past_30_days" => (today - Duration::days(30), today),
        "past_year" => (today - Duration::days(365), today),
        "next_7_days" => (today, today + Duration::days(7)),
        "next_30_days" => (today, today + Duration::days(30)),
        _ => bail!("unknown relative date {rel}"),
    })
}

fn as_list(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        x => vec![x.clone()],
    }
}

fn to_sql(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(*b as i64),
        Value::Number(n) => n.as_i64().map(SqlValue::Integer).unwrap_or_else(|| SqlValue::Real(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => SqlValue::Text(s.clone()),
        x => SqlValue::Text(x.to_string()),
    }
}

fn placeholders(n: usize) -> String {
    vec!["?"; n.max(1)].join(",")
}

fn cond_sql(e: &Entity, field: &str, cmp: &str, value: &Value, p: &mut Vec<SqlValue>) -> Result<String> {
    if field == "_ids" {
        let ids: Vec<i64> = as_list(value).iter().filter_map(|v| v.as_i64()).collect();
        if ids.is_empty() {
            return Ok("0".into());
        }
        return Ok(format!("t.id IN ({})", ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")));
    }
    if field == "_search" {
        let s = value.as_str().unwrap_or("").trim().to_lowercase();
        if s.is_empty() {
            return Ok("1".into());
        }
        let mut parts = vec![format!("lower({}) LIKE ?", e.title_expr("t"))];
        p.push(SqlValue::Text(format!("%{s}%")));
        for f in &e.fields {
            if matches!(f.kind, Kind::Text | Kind::Email | Kind::Phone | Kind::Url) || (f.kind == Kind::Title && f.col.is_some()) {
                parts.push(format!("lower({}) LIKE ?", f.expr));
                p.push(SqlValue::Text(format!("%{s}%")));
            }
            if f.kind == Kind::AutoId {
                parts.push(format!("lower('{}' || {}) LIKE ?", f.prefix.unwrap_or("").to_lowercase(), f.expr));
                p.push(SqlValue::Text(format!("%{s}%")));
            }
        }
        parts.push("lower(t.note_md) LIKE ?".into());
        p.push(SqlValue::Text(format!("%{s}%")));
        return Ok(format!("({})", parts.join(" OR ")));
    }
    let f = e.field(field).ok_or_else(|| anyhow!("unknown field {field}"))?;
    let x = &f.expr;
    let empty_sql = match f.kind {
        Kind::Multi => format!("({x} IS NULL OR json_array_length({x}) = 0)"),
        Kind::Relation => format!("NOT EXISTS ({})", f.rel.as_ref().unwrap().ids_sql),
        Kind::Checkbox => format!("COALESCE({x}, 0) = 0"),
        _ => format!("({x} IS NULL OR {x} = '')"),
    };
    match cmp {
        "empty" => return Ok(empty_sql),
        "not_empty" => return Ok(format!("NOT {empty_sql}")),
        _ => {}
    }
    Ok(match f.kind {
        Kind::Title | Kind::Text | Kind::Email | Kind::Phone | Kind::Url => {
            let s = value.as_str().unwrap_or("").to_lowercase();
            match cmp {
                "contains" => { p.push(SqlValue::Text(format!("%{s}%"))); format!("lower(COALESCE({x}, '')) LIKE ?") }
                "not_contains" => { p.push(SqlValue::Text(format!("%{s}%"))); format!("lower(COALESCE({x}, '')) NOT LIKE ?") }
                "eq" => { p.push(SqlValue::Text(s)); format!("lower(COALESCE({x}, '')) = ?") }
                "neq" => { p.push(SqlValue::Text(s)); format!("lower(COALESCE({x}, '')) <> ?") }
                "starts" => { p.push(SqlValue::Text(format!("{s}%"))); format!("lower(COALESCE({x}, '')) LIKE ?") }
                _ => bail!("bad text cmp {cmp}"),
            }
        }
        Kind::Number | Kind::Money | Kind::AutoId => {
            let op = match cmp { "eq" => "=", "neq" => "<>", "gt" => ">", "gte" => ">=", "lt" => "<", "lte" => "<=", _ => bail!("bad number cmp {cmp}") };
            p.push(to_sql(value));
            format!("{x} {op} ?")
        }
        Kind::Checkbox => {
            let want = value.as_bool().unwrap_or(true);
            format!("COALESCE({x}, 0) = {}", want as i64)
        }
        Kind::Select | Kind::Status => {
            let list = as_list(value);
            match cmp {
                "is_any" | "eq" => { let n = list.len(); p.extend(list.iter().map(to_sql)); if n == 0 { "1".into() } else { format!("{x} IN ({})", placeholders(n)) } }
                "is_none" | "neq" => { let n = list.len(); p.extend(list.iter().map(to_sql)); if n == 0 { "1".into() } else { format!("({x} IS NULL OR {x} NOT IN ({}))", placeholders(n)) } }
                "group_is" | "group_is_not" => {
                    let n = list.len();
                    p.extend(list.iter().map(to_sql));
                    let inner = format!(
                        "(SELECT grp FROM prop_options WHERE entity = '{}' AND field = '{}' AND name = {x}) IN ({})",
                        e.key, f.key, placeholders(n)
                    );
                    if cmp == "group_is" { inner } else { format!("NOT COALESCE({inner}, 0)") }
                }
                _ => bail!("bad select cmp {cmp}"),
            }
        }
        Kind::Multi => {
            let list = as_list(value);
            let n = list.len();
            if n == 0 { return Ok("1".into()); }
            p.extend(list.iter().map(to_sql));
            let any = format!("EXISTS (SELECT 1 FROM json_each(COALESCE({x}, '[]')) WHERE value IN ({}))", placeholders(n));
            match cmp {
                "has_any" | "is_any" => any,
                "has_none" | "is_none" => format!("NOT {any}"),
                "has_all" => format!(
                    "(SELECT COUNT(DISTINCT value) FROM json_each(COALESCE({x}, '[]')) WHERE value IN ({})) = {n}",
                    placeholders(n)
                ),
                _ => bail!("bad multi cmp {cmp}"),
            }
        }
        Kind::Date | Kind::Created | Kind::Edited => {
            let d = format!("substr({x}, 1, 10)");
            if cmp == "relative" {
                let (a, b) = date_range(value.as_str().unwrap_or(""))?;
                p.push(SqlValue::Text(a.to_string()));
                p.push(SqlValue::Text(b.to_string()));
                return Ok(format!("{d} BETWEEN ? AND ?"));
            }
            let op = match cmp { "on" | "eq" => "=", "before" => "<", "after" => ">", "on_or_before" => "<=", "on_or_after" => ">=", _ => bail!("bad date cmp {cmp}") };
            p.push(to_sql(value));
            format!("{d} {op} ?")
        }
        Kind::Relation => {
            let ids_sql = &f.rel.as_ref().unwrap().ids_sql;
            match cmp {
                "rel_has" | "rel_has_none" => {
                    let list = as_list(value);
                    if list.is_empty() { return Ok("1".into()); }
                    let ors: Vec<String> = list.iter().map(|v| { p.push(to_sql(v)); format!("? IN ({ids_sql})") }).collect();
                    let s = format!("({})", ors.join(" OR "));
                    if cmp == "rel_has" { s } else { format!("NOT {s}") }
                }
                "contains" => {
                    p.push(SqlValue::Text(format!("%{}%", value.as_str().unwrap_or("").to_lowercase())));
                    format!("EXISTS (SELECT 1 FROM json_each(COALESCE({x}, '[]')) WHERE lower(json_extract(value, '$.t')) LIKE ?)")
                }
                _ => bail!("bad relation cmp {cmp}"),
            }
        }
        Kind::Image => bail!("cannot filter on images"),
    })
}

fn node_sql(e: &Entity, n: &FilterNode, p: &mut Vec<SqlValue>, depth: usize) -> Result<String> {
    match n {
        FilterNode::Cond { field, cmp, value } => cond_sql(e, field, cmp, value, p),
        FilterNode::Group { op, items } => {
            if depth > 3 {
                bail!("filter nested too deep");
            }
            if items.is_empty() {
                return Ok("1".into());
            }
            let j = if op.eq_ignore_ascii_case("or") { " OR " } else { " AND " };
            let parts: Result<Vec<String>> = items.iter().map(|i| node_sql(e, i, p, depth + 1)).collect();
            Ok(format!("({})", parts?.join(j)))
        }
    }
}

fn sort_key(e: &Entity, f: &Field) -> String {
    match f.kind {
        Kind::Select | Kind::Status => opt_pos(e.key, f),
        Kind::Title => format!("lower({})", f.expr),
        Kind::Relation => format!("lower(json_extract({}, '$[0].t'))", f.expr),
        _ => f.expr.clone(),
    }
}

/// Group key expression (single-valued) for a field.
fn group_key(f: &Field, by: &str) -> String {
    match (f.kind, by) {
        (Kind::Date | Kind::Created | Kind::Edited, "year") => format!("substr({}, 1, 4)", f.expr),
        (Kind::Date | Kind::Created | Kind::Edited, "day") => format!("substr({}, 1, 10)", f.expr),
        (Kind::Date | Kind::Created | Kind::Edited, _) => format!("substr({}, 1, 7)", f.expr),
        (Kind::Relation, _) => format!("json_extract({}, '$[0].id')", f.expr),
        (Kind::Checkbox, _) => format!("COALESCE({}, 0)", f.expr),
        _ => f.expr.clone(),
    }
}

pub struct Query<'a> {
    pub entity: &'a Entity,
    pub cfg: &'a ViewConfig,
    /// extra filter ANDed on top (linked views, quick search)
    pub extra: Option<FilterNode>,
    pub fields: Vec<&'a Field>,
}

impl<'a> Query<'a> {
    pub fn new(entity: &'a Entity, cfg: &'a ViewConfig, extra: Option<FilterNode>) -> Result<Self> {
        let mut fields: Vec<&Field> = Vec::new();
        let want: Vec<&str> = if cfg.columns.is_empty() {
            entity.fields.iter().filter(|f| f.kind != Kind::Image).take(8).map(|f| f.key).collect()
        } else {
            cfg.columns.iter().map(|c| c.field.as_str()).collect()
        };
        for k in want {
            if let Some(f) = entity.field(k) {
                if !fields.iter().any(|x| x.key == f.key) {
                    fields.push(f);
                }
            }
        }
        // fields needed for thumbnails / board / group even when hidden
        let thumb = entity.field("cover").map(|f| f.key);
        for k in [thumb, cfg.cover.as_deref(), cfg.board_by.as_deref(), cfg.group.as_ref().map(|g| g.field.as_str()), cfg.sub_group.as_ref().map(|g| g.field.as_str())]
            .into_iter()
            .flatten()
        {
            if let Some(f) = entity.field(k) {
                if !fields.iter().any(|x| x.key == f.key) {
                    fields.push(f);
                }
            }
        }
        Ok(Query { entity, cfg, extra, fields })
    }

    pub fn build(&self, trash: bool) -> Result<Built> {
        let e = self.entity;
        let mut p = Vec::new();
        let mut wheres = vec![if trash { "t.deleted_at IS NOT NULL".to_string() } else { "t.deleted_at IS NULL".to_string() }];
        if let Some(f) = &self.cfg.filter {
            wheres.push(node_sql(e, f, &mut p, 0)?);
        }
        if let Some(f) = &self.extra {
            wheres.push(node_sql(e, f, &mut p, 0)?);
        }
        let mut sel = vec!["t.id".to_string(), "t.version".to_string(), format!("{} AS _title", e.title_expr("t"))];
        for f in &self.fields {
            sel.push(f.expr.clone());
        }
        let mut order = Vec::new();
        // fixed extra columns after the fields: _gkey, _skey, _color, _content (always present
        // so `run` can read them by position; NULL when unused)
        for g in [&self.cfg.group, &self.cfg.sub_group] {
            if let Some(g) = g {
                let f = e.field(&g.field).ok_or_else(|| anyhow!("unknown group field {}", g.field))?;
                let by = g.by.as_deref().unwrap_or("option");
                let dir = if g.dir.as_deref() == Some("desc") { "DESC" } else { "ASC" };
                sel.push(group_key(f, by));
                let k = if matches!(f.kind, Kind::Select | Kind::Status) { opt_pos(e.key, f) } else { group_key(f, by) };
                order.push(format!("({k}) IS NULL, ({k}) {dir}"));
            } else {
                sel.push("NULL".into());
            }
        }
        // conditional colour: first matching rule wins. Incomplete rules (still being edited)
        // are skipped instead of failing the whole query. Params of the SELECT list come
        // before the WHERE params in the SQL text, so they are collected separately.
        let mut sel_p = Vec::new();
        let mut whens = Vec::new();
        for r in &self.cfg.colors {
            if !COLORS.contains(&r.color.as_str()) {
                continue;
            }
            let mut rp = Vec::new();
            if let Ok(s) = node_sql(e, &r.filter, &mut rp, 0) {
                whens.push(format!("WHEN {s} THEN '{}'", r.color));
                sel_p.extend(rp);
            }
        }
        sel.push(if whens.is_empty() { "NULL".into() } else { format!("CASE {} END", whens.join(" ")) });
        sel.push(if self.cfg.preview.as_deref() == Some("content") { "substr(t.note_md, 1, 600)".into() } else { "NULL".into() });
        sel_p.extend(p);
        let p = sel_p;
        for s in &self.cfg.sorts {
            if let Some(f) = e.field(&s.field) {
                let k = sort_key(e, f);
                let dir = if s.dir == "desc" { "DESC" } else { "ASC" };
                order.push(format!("({k}) IS NULL, ({k}) {dir}"));
            }
        }
        order.push("t.id DESC".into());
        let sql = format!(
            "SELECT {} FROM {} t WHERE {} ORDER BY {} LIMIT 20000",
            sel.join(", "),
            e.table,
            wheres.join(" AND "),
            order.join(", ")
        );
        Ok(Built { sql, params: p })
    }
}

pub fn sql_to_json(f: Option<&Field>, v: SqlValue) -> Value {
    match v {
        SqlValue::Null => match f.map(|f| f.kind) {
            Some(Kind::Multi | Kind::Relation) => json!([]),
            Some(Kind::Checkbox) => json!(false),
            _ => Value::Null,
        },
        SqlValue::Integer(i) => match f.map(|f| f.kind) {
            Some(Kind::Checkbox) => json!(i != 0),
            _ => json!(i),
        },
        SqlValue::Real(r) => json!(r),
        SqlValue::Text(s) => {
            if f.is_some_and(|f| f.json) {
                serde_json::from_str(&s).unwrap_or(Value::String(s))
            } else {
                Value::String(s)
            }
        }
        SqlValue::Blob(_) => Value::Null,
    }
}

#[derive(Serialize)]
pub struct RowOut {
    pub id: i64,
    pub v: i64,
    pub t: String,
    pub c: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub g: Option<Value>,
    /// sub-group key
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s: Option<Value>,
    /// conditional colour of the first matching rule
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col: Option<String>,
    /// page content snippet (preview = "content")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
}

#[derive(Serialize)]
pub struct GroupOut {
    pub key: Value,
    pub count: usize,
    pub aggs: serde_json::Map<String, Value>,
    /// sub-groups (only with `sub_group`), consecutive slices of this group's rows
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subs: Vec<GroupOut>,
}

#[derive(Serialize)]
pub struct Result_ {
    pub fields: Vec<&'static str>,
    pub rows: Vec<RowOut>,
    pub groups: Vec<GroupOut>,
    pub aggs: serde_json::Map<String, Value>,
    pub ms: f64,
}

fn fold(kind: Kind, agg: &str, vals: &[&Value]) -> Value {
    let n = vals.len();
    let is_empty = |v: &Value| match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Bool(b) => !b,
        _ => false,
    };
    let empties = vals.iter().filter(|v| is_empty(v)).count();
    let nums: Vec<f64> = vals.iter().filter_map(|v| v.as_f64()).collect();
    match agg {
        "count" => json!(n),
        "count_empty" => json!(empties),
        "count_not_empty" | "count_values" => json!(n - empties),
        "percent_empty" => json!(if n == 0 { 0.0 } else { 100.0 * empties as f64 / n as f64 }),
        "percent_not_empty" => json!(if n == 0 { 0.0 } else { 100.0 * (n - empties) as f64 / n as f64 }),
        "checked" => json!(vals.iter().filter(|v| v.as_bool() == Some(true)).count()),
        "percent_checked" => json!(if n == 0 { 0.0 } else { 100.0 * vals.iter().filter(|v| v.as_bool() == Some(true)).count() as f64 / n as f64 }),
        "sum" => json!((nums.iter().sum::<f64>() * 100.0).round() / 100.0),
        "avg" => json!(if nums.is_empty() { Value::Null } else { json!(((nums.iter().sum::<f64>() / nums.len() as f64) * 100.0).round() / 100.0) }),
        "min" => nums.iter().cloned().reduce(f64::min).map(|x| json!(x)).unwrap_or(Value::Null),
        "max" => nums.iter().cloned().reduce(f64::max).map(|x| json!(x)).unwrap_or(Value::Null),
        "date_range" => {
            let ds: Vec<&str> = vals.iter().filter_map(|v| v.as_str()).filter(|s| !s.is_empty()).collect();
            match (ds.iter().min(), ds.iter().max()) {
                (Some(a), Some(b)) => json!([&a[..a.len().min(10)], &b[..b.len().min(10)]]),
                _ => Value::Null,
            }
        }
        _ => {
            let _ = kind;
            Value::Null
        }
    }
}

pub fn run(c: &Connection, q: &Query, trash: bool) -> Result<Result_> {
    let t0 = std::time::Instant::now();
    let b = q.build(trash)?;
    let mut st = c.prepare_cached(&b.sql)?;
    let nf = q.fields.len();
    let grouped = q.cfg.group.is_some();
    let sub = q.cfg.sub_group.is_some();
    let mut rows = Vec::new();
    let mut it = st.query(rusqlite::params_from_iter(b.params.iter()))?;
    while let Some(r) = it.next()? {
        let mut cells = Vec::with_capacity(nf);
        for (i, f) in q.fields.iter().enumerate() {
            cells.push(sql_to_json(Some(f), r.get::<_, SqlValue>(3 + i)?));
        }
        let g = if grouped { Some(sql_to_json(None, r.get::<_, SqlValue>(3 + nf)?)) } else { None };
        let s = if sub { Some(sql_to_json(None, r.get::<_, SqlValue>(4 + nf)?)) } else { None };
        let col = r.get::<_, Option<String>>(5 + nf)?;
        let x = r.get::<_, Option<String>>(6 + nf)?;
        rows.push(RowOut { id: r.get(0)?, v: r.get(1)?, t: r.get::<_, Option<String>>(2)?.unwrap_or_default(), c: cells, g, s, col, x });
    }
    // aggregations
    let agg_list: Vec<(usize, &Field, String)> = q
        .cfg
        .aggs
        .iter()
        .filter_map(|(k, a)| {
            let i = q.fields.iter().position(|f| f.key == k)?;
            Some((i, q.fields[i], a.as_str()?.to_string()))
        })
        .collect();
    let agg_of = |subset: &[&RowOut]| {
        let mut m = serde_json::Map::new();
        for (i, f, a) in &agg_list {
            let vals: Vec<&Value> = subset.iter().map(|r| &r.c[*i]).collect();
            m.insert(f.key.to_string(), fold(f.kind, a, &vals));
        }
        m
    };
    let all: Vec<&RowOut> = rows.iter().collect();
    let aggs = agg_of(&all);
    // consecutive runs of equal keys (rows are ordered by group key, then sub-group key)
    let runs = |slice: &[RowOut], key: fn(&RowOut) -> &Option<Value>| {
        let mut out = Vec::new();
        let mut start = 0;
        while start < slice.len() {
            let mut end = start + 1;
            while end < slice.len() && key(&slice[end]) == key(&slice[start]) {
                end += 1;
            }
            out.push((start, end));
            start = end;
        }
        out
    };
    let mut groups = Vec::new();
    if grouped {
        for (a, b) in runs(&rows, |r| &r.g) {
            let subset: Vec<&RowOut> = rows[a..b].iter().collect();
            let subs = if sub {
                runs(&rows[a..b], |r| &r.s)
                    .into_iter()
                    .map(|(x, y)| {
                        let ss: Vec<&RowOut> = rows[a + x..a + y].iter().collect();
                        GroupOut { key: rows[a + x].s.clone().unwrap_or(Value::Null), count: y - x, aggs: agg_of(&ss), subs: vec![] }
                    })
                    .collect()
            } else {
                vec![]
            };
            groups.push(GroupOut { key: rows[a].g.clone().unwrap_or(Value::Null), count: b - a, aggs: agg_of(&subset), subs });
        }
    }
    Ok(Result_ {
        fields: q.fields.iter().map(|f| f.key).collect(),
        rows,
        groups,
        aggs,
        ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

/// One row with every field, for the detail page.
pub fn get_row(c: &Connection, entity: &Entity, id: i64) -> Result<Option<serde_json::Map<String, Value>>> {
    let mut sel = vec!["t.id".to_string(), "t.version".to_string(), format!("{} AS _title", entity.title_expr("t")), "t.note_md".into(), "t.deleted_at".into(), "t.created_at".into(), "t.updated_at".into()];
    for f in &entity.fields {
        sel.push(f.expr.clone());
    }
    let sql = format!("SELECT {} FROM {} t WHERE t.id = ?", sel.join(", "), entity.table);
    let mut st = c.prepare_cached(&sql)?;
    let mut it = st.query([id])?;
    let Some(r) = it.next()? else { return Ok(None) };
    let mut m = serde_json::Map::new();
    m.insert("id".into(), json!(r.get::<_, i64>(0)?));
    m.insert("version".into(), json!(r.get::<_, i64>(1)?));
    m.insert("title".into(), json!(r.get::<_, Option<String>>(2)?));
    m.insert("note_md".into(), json!(r.get::<_, Option<String>>(3)?));
    m.insert("deleted_at".into(), json!(r.get::<_, Option<String>>(4)?));
    m.insert("created_at".into(), json!(r.get::<_, Option<String>>(5)?));
    m.insert("updated_at".into(), json!(r.get::<_, Option<String>>(6)?));
    let mut vals = serde_json::Map::new();
    for (i, f) in entity.fields.iter().enumerate() {
        vals.insert(f.key.into(), sql_to_json(Some(f), r.get::<_, SqlValue>(7 + i)?));
    }
    m.insert("values".into(), Value::Object(vals));
    Ok(Some(m))
}

/// Relation picker: rows of one entity whose title matches.
pub fn candidates(c: &Connection, entity: &Entity, text: &str, limit: usize) -> Result<Vec<Value>> {
    let title = entity.title_expr("t");
    let mut p: Vec<SqlValue> = vec![SqlValue::Text(format!("%{}%", text.to_lowercase()))];
    let mut idw = String::new();
    if let Ok(n) = text.trim().trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '-').parse::<i64>() {
        if let Some(a) = entity.fields.iter().find(|f| f.kind == Kind::AutoId) {
            idw = format!(" OR {} = ?", a.expr);
            p.push(SqlValue::Integer(n));
        }
    }
    let cover = entity.field("cover").map(|f| f.expr.clone()).unwrap_or_else(|| "NULL".into());
    let sql = format!(
        "SELECT t.id, {title}, {cover} FROM {} t WHERE t.deleted_at IS NULL AND (lower({title}) LIKE ?{idw}) ORDER BY t.updated_at DESC LIMIT {limit}",
        entity.table
    );
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(p.iter()), |r| {
        Ok(json!({"id": r.get::<_, i64>(0)?, "t": r.get::<_, Option<String>>(1)?, "cover": r.get::<_, Option<String>>(2)?}))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Search across all entities: title + text fields + note. Returns (entity, id, title) hits.
pub fn search(c: &Connection, text: &str, limit: usize) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for e in &registry().entities {
        if e.key == "order_items" {
            continue;
        }
        let mut p = Vec::new();
        let w = cond_sql(e, "_search", "", &json!(text), &mut p)?;
        let cover = e.field("cover").map(|f| f.expr.clone()).unwrap_or_else(|| "NULL".into());
        let sql = format!(
            "SELECT t.id, {} , {cover} FROM {} t WHERE t.deleted_at IS NULL AND {w} ORDER BY ({}) LIKE ? DESC, t.updated_at DESC LIMIT {limit}",
            e.title_expr("t"),
            e.table,
            e.title_expr("t")
        );
        p.push(SqlValue::Text(format!("%{}%", text)));
        let mut st = c.prepare_cached(&sql)?;
        let rows = st.query_map(rusqlite::params_from_iter(p.iter()), |r| {
            Ok(json!({"entity": e.key, "id": r.get::<_, i64>(0)?, "title": r.get::<_, Option<String>>(1)?, "cover": r.get::<_, Option<String>>(2)?}))
        })?;
        for r in rows {
            out.push(r?);
        }
    }
    Ok(out)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::{migrate, now};

    /// In-memory db with the real schema and a few products.
    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        migrate(&c).unwrap();
        let t = now();
        // Lead Time is a formula: Available = Bestand > 0, Sold = Bestand 0, 2-4 Wochen = Wiederholbar
        for (name, progress, qty, repeatable, reserved, price) in [
            ("A", "Done", 1.0, 0, 0, 100.0),
            ("B", "Done", 0.0, 0, 0, 200.0),
            ("C", "Done", 2.0, 0, 0, 300.0),
            ("D", "Not started", 1.0, 0, 0, 400.0),
            ("E", "Not started", 0.0, 1, 0, 500.0),
            ("F", "Not started", 1.0, 0, 1, 600.0),
        ] {
            c.execute(
                "INSERT INTO products (name, progress, quantity, repeatable, reserved, price, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?)",
                rusqlite::params![name, progress, qty, repeatable, reserved, price, t, t],
            )
            .unwrap();
        }
        c
    }
    fn cfg(v: Value) -> ViewConfig {
        serde_json::from_value(v).unwrap()
    }
    fn run_cfg(c: &Connection, v: Value) -> Result_ {
        let e = registry().get("products").unwrap();
        let cfg = cfg(v);
        let q = Query::new(e, &cfg, None).unwrap();
        run(c, &q, false).unwrap()
    }

    #[test]
    fn old_config_round_trips_without_new_keys() {
        crate::schema::test_registry();
        // a saved pre-panel config: re-serialising must not add any of the new keys
        let old = json!({"columns": [{"field": "name", "width": 200}], "wrap": true, "frozen": 1, "group": {"field": "progress", "by": "option", "dir": null, "hide_empty": false}});
        let s = serde_json::to_value(cfg(old)).unwrap();
        for k in ["preview", "fit_image", "open_in", "sub_group", "hidden_groups", "hidden_sub_groups", "wrap_cols", "show_empty_groups", "color_groups", "board_hide_empty", "board_order", "colors"] {
            assert!(s.get(k).is_none(), "{k} leaked into an old config");
        }
        assert_eq!(s["wrap"], json!(true));
    }

    #[test]
    fn sub_groups_partition_each_group_and_carry_aggs() {
        crate::schema::test_registry();
        let c = db();
        let r = run_cfg(&c, json!({"columns": [{"field": "name"}, {"field": "price"}], "aggs": {"price": "sum"},
            "group": {"field": "progress"}, "sub_group": {"field": "lead_time"}}));
        assert!(!r.groups.is_empty());
        for g in &r.groups {
            assert_eq!(g.subs.iter().map(|s| s.count).sum::<usize>(), g.count);
            let sum: f64 = g.subs.iter().map(|s| s.aggs["price"].as_f64().unwrap()).sum();
            assert_eq!(sum, g.aggs["price"].as_f64().unwrap());
        }
        let done = r.groups.iter().find(|g| g.key == json!("Done")).unwrap();
        let avail = done.subs.iter().find(|s| s.key == json!("Available")).unwrap();
        assert_eq!(avail.count, 2);
        assert_eq!(avail.aggs["price"], json!(400.0));
    }

    #[test]
    fn colour_rules_first_match_wins_and_bad_rules_are_skipped() {
        crate::schema::test_registry();
        let c = db();
        let r = run_cfg(&c, json!({"columns": [{"field": "name"}], "sorts": [{"field": "name"}],
            "filter": {"op": "and", "items": [{"field": "price", "cmp": "gt", "value": 0}]},
            "colors": [
                {"color": "red", "filter": {"op": "and", "items": [{"field": "price", "cmp": "gte", "value": 400}]}},
                {"color": "green", "filter": {"field": "lead_time", "cmp": "is_any", "value": ["Available"]}},
                {"color": "blue", "filter": {"field": "no_such_field", "cmp": "eq", "value": 1}},
                {"color": "evil'); DROP TABLE products; --", "filter": {"field": "name", "cmp": "not_empty"}}
            ]}));
        let col: Vec<(String, Option<String>)> = r.rows.iter().map(|x| (x.t.clone(), x.col.clone())).collect();
        assert_eq!(col, vec![
            ("A".into(), Some("green".into())),
            ("B".into(), None),
            ("C".into(), Some("green".into())),
            ("D".into(), Some("red".into())),
            ("E".into(), Some("red".into())),
            ("F".into(), Some("red".into())),
        ]);
    }

    #[test]
    fn every_field_of_every_entity_compiles() {
        crate::schema::test_registry();
        // a broken formula SQL (e.g. a bad alias) only shows when the column is selected
        let c = db();
        for e in &registry().entities {
            let cols: Vec<Value> = e.fields.iter().map(|f| json!({"field": f.key})).collect();
            let cfg = cfg(json!({"columns": cols}));
            let q = Query::new(e, &cfg, None).unwrap();
            run(&c, &q, false).unwrap_or_else(|err| panic!("{}: {err:#}", e.key));
        }
    }

    #[test]
    fn formula_lead_time_filters_sorts_and_groups_like_a_stored_select() {
        crate::schema::test_registry();
        let c = db();
        let names = |r: &Result_| r.rows.iter().map(|x| x.t.clone()).collect::<Vec<_>>();
        let any = run_cfg(&c, json!({"columns": [{"field": "name"}], "sorts": [{"field": "name"}],
            "filter": {"op": "and", "items": [{"field": "lead_time", "cmp": "is_any", "value": ["Available", "2-4 Wochen", "Reserved"]}]}}));
        assert_eq!(names(&any), ["A", "C", "D", "E", "F"]);
        let none = run_cfg(&c, json!({"columns": [{"field": "name"}], "sorts": [{"field": "name"}],
            "filter": {"field": "lead_time", "cmp": "is_none", "value": ["Sold"]}}));
        assert_eq!(names(&none), ["A", "C", "D", "E", "F"]);
        // sort by option position (Available 0, 2-4 Wochen 1, Sold 2, Reserved 3)
        let sorted = run_cfg(&c, json!({"columns": [{"field": "name"}], "sorts": [{"field": "lead_time"}, {"field": "name"}]}));
        assert_eq!(names(&sorted), ["A", "C", "D", "E", "B", "F"]);
        // board / group by the formula
        let g = run_cfg(&c, json!({"columns": [{"field": "name"}], "group": {"field": "lead_time"}}));
        let keys: Vec<(Value, usize)> = g.groups.iter().map(|x| (x.key.clone(), x.count)).collect();
        assert_eq!(keys, vec![(json!("Available"), 3), (json!("2-4 Wochen"), 1), (json!("Sold"), 1), (json!("Reserved"), 1)]);
        // read-only
        let mut c = c;
        let mut m = serde_json::Map::new();
        m.insert("lead_time".into(), json!("Sold"));
        assert!(crate::write::update(&mut c, "t", "products", 1, None, &m).is_err());
    }

    #[test]
    fn content_preview_only_when_asked() {
        crate::schema::test_registry();
        let c = db();
        c.execute("UPDATE products SET note_md = 'hello ![](/f/x.jpg)' WHERE name = 'A'", []).unwrap();
        let off = run_cfg(&c, json!({"columns": [{"field": "name"}]}));
        assert!(off.rows.iter().all(|r| r.x.is_none()));
        let on = run_cfg(&c, json!({"columns": [{"field": "name"}], "preview": "content"}));
        assert_eq!(on.rows.iter().find(|r| r.t == "A").unwrap().x.as_deref(), Some("hello ![](/f/x.jpg)"));
    }

    #[test]
    fn filter_nests_three_levels_not_more() {
        crate::schema::test_registry();
        let c = db();
        let e = registry().get("products").unwrap();
        let leaf = json!({"field": "price", "cmp": "gt", "value": 0});
        let nest = |n: usize| (0..n).fold(leaf.clone(), |acc, _| json!({"op": "or", "items": [acc]}));
        // root group + 3 nested groups = what the UI allows
        let ok = cfg(json!({"filter": nest(4)}));
        assert!(run(&c, &Query::new(e, &ok, None).unwrap(), false).is_ok());
        let too_deep = cfg(json!({"filter": nest(6)}));
        assert!(Query::new(e, &too_deep, None).unwrap().build(false).is_err());
    }
}
