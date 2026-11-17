//! The Wiki (ADR 0014, Parts 1–2): an in-app encyclopedia whose facts are GENERATED from the registry
//! (`schema::registry()`) and a walk over the linked modules (`Module`: row actions, job kinds, MCP tools,
//! migrations, UI script). Nothing here is hand-written description: if the code changes, the page changes.
//!
//! Two products:
//! - [`Wiki::index`] — every entry `{key, name, icon, category, subgroup}` + the category list (grid + search).
//! - [`Wiki::page`] — one entry as JSON: header, `stats` (Kenndaten) and `sections` (§3 template, each only
//!   when non-empty). Opened from a record (`record = Some(id)`), the page carries that record's live values
//!   and copyable MCP calls with the real id.
//!
//! Entry keys (ADR 0014 §2): `entity:<ek>` · `field:<ek>.<fk>` · `rel:<ek>.<fk>` · `module:<id>` ·
//! `action:<module>.<id>` (row + selection scope of one id = one merged page) · `job:<module>.<kind>` ·
//! `mcp:<tool>`. Part 3 adds `ui:` / `platform:` / `adr:` / `term:` / guides: add a [`Category`] (already
//! listed, empty until then), an arm in [`Wiki::page`] and the entries in [`Wiki::index`].
//!
//! Page JSON:
//! ```text
//! {key, kind, kinds: [..merged kinds..], name, icon, category,
//!  stats: [{label, value, deep?}],
//!  sections: [{id, title, items: [{ref?, name, icon?, note?, value?, code?, deep?}]}],
//!  record?: {entity, id, title}}
//! ```
//! `ref` = another entry key (rendered as a clickable slot); `code` = copyable monospace text (MCP calls,
//! SQL, schemas); `deep` = architecture detail, hidden while the user's Tiefe toggle is off.

use crate::module::{ActionKind, ActionScope, JobKind, McpTool, Module, RowAction, permits};
use crate::schema::{Entity, Field, Kind, registry};
use crate::wiki_docs::{self, Docs};
use std::collections::HashMap;
use anyhow::Result;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// A tab of the wiki window. `ready = false` tabs are reserved for Part 3 (prose, guides) and stay empty.
#[derive(Serialize, Clone, Copy, Debug)]
pub struct Category {
    pub id: &'static str,
    pub label: &'static str,
    pub ready: bool,
}

/// The category tabs, in UI order (ADR 0014 §4). Anleitungen leads once Part 3b fills it.
pub const CATEGORIES: &[Category] = &[
    Category { id: "guides", label: "Anleitungen", ready: true },
    Category { id: "data", label: "Daten", ready: true },
    Category { id: "fields", label: "Felder", ready: true },
    Category { id: "actions", label: "Aktionen & Jobs", ready: true },
    Category { id: "mcp", label: "MCP", ready: true },
    Category { id: "modules", label: "Module", ready: true },
    Category { id: "ui", label: "Oberfläche", ready: true },
    Category { id: "platform", label: "Plattform", ready: true },
    Category { id: "adr", label: "Entscheidungen", ready: true },
    Category { id: "terms", label: "Glossar", ready: true },
];

/// One MCP tool as data: its real definition (`def()` = `{name, description, inputSchema}`).
#[derive(Clone, Debug)]
pub struct ToolInfo {
    pub name: &'static str,
    pub writer: bool,
    pub module: &'static str,
    pub def: Value,
}

/// What the wiki knows about one linked module (taken from its `Module` impl once, at build time).
#[derive(Clone, Debug)]
pub struct ModInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub permission: Option<&'static str>,
    pub actions: Vec<RowAction>,
    pub jobs: Vec<JobKind>,
    pub tools: Vec<ToolInfo>,
    pub migrations: Vec<&'static str>,
    pub has_ui: bool,
    pub entities: Vec<&'static str>,
}

/// The wiki of one viewer: modules + actions filtered by `permits()` like `/api/meta`.
pub struct Wiki {
    pub mods: Vec<ModInfo>,
    /// The prose layer (zwerk-doc, read at runtime); [`Docs::empty`] = facts only.
    pub docs: Docs,
}

#[derive(Serialize)]
pub struct IndexEntry {
    pub key: String,
    pub name: String,
    pub icon: String,
    pub category: &'static str,
    pub subgroup: String,
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Title => "Titel",
        Kind::Text => "Text",
        Kind::Number => "Zahl",
        Kind::Money => "Betrag (€)",
        Kind::Select => "Auswahl",
        Kind::Multi => "Mehrfachauswahl",
        Kind::Status => "Status",
        Kind::Checkbox => "Checkbox",
        Kind::Date => "Datum",
        Kind::Email => "E-Mail",
        Kind::Phone => "Telefon",
        Kind::Url => "URL",
        Kind::AutoId => "Laufende Nr.",
        Kind::Created => "Erstellt (automatisch)",
        Kind::Edited => "Geändert (automatisch)",
        Kind::Relation => "Beziehung",
        Kind::Image => "Bild",
    }
}

fn kind_key(k: Kind) -> String {
    serde_json::to_value(k).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

fn kind_icon(k: Kind) -> &'static str {
    match k {
        Kind::Title => "🏷",
        Kind::Text => "¶",
        Kind::Number => "#",
        Kind::Money => "€",
        Kind::Select | Kind::Status => "◉",
        Kind::Multi => "☷",
        Kind::Checkbox => "☑",
        Kind::Date | Kind::Created | Kind::Edited => "📅",
        Kind::Email => "✉",
        Kind::Phone => "☎",
        Kind::Url => "🔗",
        Kind::AutoId => "№",
        Kind::Relation => "⇄",
        Kind::Image => "🖼",
    }
}

fn field_icon(f: &Field) -> &'static str {
    f.icon.unwrap_or_else(|| kind_icon(f.kind))
}

fn action_name(a: &RowAction) -> String {
    a.label.replace("({n})", "").replace("{n}", "").replace("  ", " ").trim().trim_end_matches('…').trim().to_string()
}

/// Crate dir of a module (workspace convention `crates/zwerk-<id>`; core = zwerk-core).
fn crate_of(module: &str) -> String {
    format!("crates/zwerk-{module}")
}

fn module_name(id: &str) -> &str {
    if id == crate::CORE { "Zeitwerk (Kern)" } else { id }
}

/// Plain display text of a field value (what the UI shows, minus chips).
pub fn value_text(f: &Field, v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::Bool(b) => if *b { "Ja" } else { "Nein" }.into(),
        Value::Array(a) if f.kind == Kind::Relation => {
            if a.is_empty() {
                "—".into()
            } else {
                a.iter().map(|r| r["t"].as_str().map(str::to_string).unwrap_or_else(|| format!("#{}", r["id"]))).collect::<Vec<_>>().join(", ")
            }
        }
        Value::Array(a) => {
            if a.is_empty() {
                "—".into()
            } else {
                a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect::<Vec<_>>().join(", ")
            }
        }
        Value::Number(n) if f.kind == Kind::Checkbox => if n.as_i64() == Some(0) { "Nein" } else { "Ja" }.into(),
        Value::Number(n) => match (f.kind, f.prefix) {
            (Kind::AutoId, Some(p)) => format!("{p}{n}"),
            (Kind::Money, _) => format!("{n} €"),
            _ => n.to_string(),
        },
        Value::String(s) => {
            let one: String = s.chars().take(240).collect();
            if one.len() < s.len() { format!("{one}…") } else { one }
        }
        o => o.to_string(),
    }
}

fn stat(label: &str, value: impl Into<Value>) -> Value {
    json!({"label": label, "value": value.into()})
}
fn deep_stat(label: &str, value: impl Into<Value>) -> Value {
    json!({"label": label, "value": value.into(), "deep": true})
}
fn slot(key: impl Into<String>, name: impl Into<String>, icon: &str, note: Option<String>) -> Value {
    let mut v = json!({"ref": key.into(), "name": name.into(), "icon": icon});
    if let Some(n) = note {
        v["note"] = json!(n);
    }
    v
}
fn line(name: impl Into<String>, note: Option<String>) -> Value {
    let mut v = json!({"name": name.into()});
    if let Some(n) = note {
        v["note"] = json!(n);
    }
    v
}
fn code(name: impl Into<String>, code: impl Into<String>) -> Value {
    json!({"name": name.into(), "code": code.into()})
}
fn deep(mut v: Value) -> Value {
    v["deep"] = json!(true);
    v
}

/// Sections in template order; empty ones are dropped.
struct Sections(Vec<(&'static str, &'static str, Vec<Value>)>);
impl Sections {
    fn new() -> Self {
        Sections(
            [
                ("anleitung", "Anleitung"),
                ("bestandteile", "Bestandteile"),
                ("ergebnis", "Ergebnis"),
                ("gebaut_in", "Gebaut in"),
                ("verwendet_in", "Verwendet in"),
                ("andere_wege", "Andere Wege"),
                ("rueckgaengig", "Rückgängig"),
                ("voraussetzungen", "Voraussetzungen"),
                ("mcp", "MCP"),
                ("architektur", "Architektur"),
                ("hintergrund", "Hintergrund"),
                ("erwaehnt_in", "Erwähnt in"),
            ]
            .into_iter()
            .map(|(i, t)| (i, t, vec![]))
            .collect(),
        )
    }
    fn add(&mut self, id: &str, v: Value) {
        if let Some(s) = self.0.iter_mut().find(|s| s.0 == id) {
            s.2.push(v);
        }
    }
    fn json(self) -> Value {
        json!(self.0.into_iter().filter(|s| !s.2.is_empty()).map(|(id, title, items)| json!({"id": id, "title": title, "items": items})).collect::<Vec<_>>())
    }
}

/// One MCP call as copyable text: `tool {json args}`.
fn call(tool: &str, args: Value) -> String {
    format!("{tool} {args}")
}

impl Wiki {
    /// Walk the linked modules (core first). `core_tools` = the MCP tools zwerk-mcp defines for core itself
    /// (they live in zwerk-mcp, not in `CoreModule`); every module's own `mcp_tools()` is taken from the walk.
    pub fn new(mods: &[Arc<dyn Module>], core_tools: &[McpTool], user: &str) -> Wiki {
        let mut out = vec![];
        for m in mods.iter().filter(|m| permits(user, m.permission())) {
            let id = m.id();
            let mut tools: Vec<ToolInfo> = vec![];
            if id == crate::CORE {
                tools.extend(core_tools.iter().map(|t| ToolInfo { name: t.name, writer: t.writer, module: id, def: (t.def)() }));
            }
            tools.extend(m.mcp_tools().iter().map(|t| ToolInfo { name: t.name, writer: t.writer, module: id, def: (t.def)() }));
            out.push(ModInfo {
                id,
                label: m.label(),
                permission: m.permission(),
                actions: m.row_actions().iter().filter(|a| permits(user, a.permission)).copied().collect(),
                jobs: m.job_kinds().to_vec(),
                tools,
                migrations: m.migrations().iter().map(|x| x.name).collect(),
                has_ui: m.ui_js().is_some(),
                entities: m.entities().iter().map(|e| e.key).collect(),
            });
        }
        Wiki { mods: out, docs: Docs::empty() }
    }

    /// Attach the prose layer (`Docs::load(&wiki_docs::default_root())` on the server).
    pub fn with_docs(mut self, docs: Docs) -> Wiki {
        self.docs = docs;
        self
    }

    fn module(&self, id: &str) -> Option<&ModInfo> {
        self.mods.iter().find(|m| m.id == id)
    }
    fn tools(&self) -> impl Iterator<Item = &ToolInfo> {
        self.mods.iter().flat_map(|m| m.tools.iter())
    }
    fn tool(&self, name: &str) -> Option<&ToolInfo> {
        self.tools().find(|t| t.name == name)
    }
    /// Owning module of an entity (core's registry, or a module that declares it).
    fn entity_module(&self, ek: &str) -> &'static str {
        self.mods.iter().find(|m| m.entities.contains(&ek)).map(|m| m.id).unwrap_or(crate::CORE)
    }
    /// Actions of one module, merged by id (row + selection scope of the same id = one page), in declared order.
    fn action_groups<'a>(&self, m: &'a ModInfo) -> Vec<(&'static str, Vec<&'a RowAction>)> {
        let mut g: Vec<(&'static str, Vec<&RowAction>)> = vec![];
        for a in &m.actions {
            match g.iter_mut().find(|x| x.0 == a.id) {
                Some(x) => x.1.push(a),
                None => g.push((a.id, vec![a])),
            }
        }
        g
    }
    /// MCP tools whose inputSchema takes `database` with this entity in its enum (real schema read).
    fn tools_for_entity(&self, ek: &str) -> Vec<&ToolInfo> {
        self.tools()
            .filter(|t| {
                let p = &t.def["inputSchema"]["properties"];
                p["database"]["enum"].as_array().is_some_and(|a| a.iter().any(|x| x == ek))
                    || (ek == "products" && ["product_id", "product", "artikel_no", "lines"].iter().any(|k| !p[k].is_null()))
            })
            .collect()
    }

    // ── index ───────────────────────────────────────────────────────────────

    pub fn index(&self) -> Vec<IndexEntry> {
        let reg = registry();
        let mut v = vec![];
        let e = |key: String, name: String, icon: &str, category, subgroup: String| IndexEntry { key, name, icon: icon.to_string(), category, subgroup };
        for ent in &reg.entities {
            let m = self.entity_module(ent.key);
            v.push(e(format!("entity:{}", ent.key), ent.label.to_string(), ent.icon, "data", self.module(m).map(|x| x.label).unwrap_or(m).to_string()));
        }
        for ent in &reg.entities {
            for f in ent.fields.iter().filter(|f| f.rel.is_some()) {
                let t = reg.get(f.rel.as_ref().unwrap().target).map(|x| x.label).unwrap_or("?");
                v.push(e(format!("rel:{}.{}", ent.key, f.key), format!("{} → {}", ent.singular, t), "⇄", "data", "Beziehungen".into()));
            }
        }
        for ent in &reg.entities {
            for f in &ent.fields {
                v.push(e(format!("field:{}.{}", ent.key, f.key), f.label.to_string(), field_icon(f), "fields", format!("{} {}", ent.icon, ent.label)));
            }
        }
        for m in &self.mods {
            for (id, acts) in self.action_groups(m) {
                let a = acts[0];
                v.push(e(format!("action:{}.{id}", m.id), action_name(a), if a.icon.is_empty() { "⚡" } else { a.icon }, "actions", m.label.to_string()));
            }
            for j in &m.jobs {
                v.push(e(format!("job:{}.{}", m.id, j.kind), j.label.to_string(), "⚙", "actions", m.label.to_string()));
            }
        }
        for t in self.tools() {
            let ml = self.module(t.module).map(|m| m.label).unwrap_or(t.module);
            v.push(e(format!("mcp:{}", t.name), t.name.to_string(), if t.writer { "✎" } else { "🔌" }, "mcp", ml.to_string()));
        }
        for m in &self.mods {
            v.push(e(format!("module:{}", m.id), m.label.to_string(), "🧩", "modules", "Module".into()));
        }
        v
    }

    /// Every key of [`Wiki::index`] (the test walks them all).
    pub fn keys(&self) -> Vec<String> {
        self.index().into_iter().map(|e| e.key).collect()
    }

    // ── pages ───────────────────────────────────────────────────────────────

    /// One page; `c` reads live data (select options, the record's values); `record` = a row id of the
    /// page's entity. `Ok(None)` = unknown key.
    pub fn page(&self, c: Option<&Connection>, key: &str, record: Option<i64>) -> Result<Option<Value>> {
        let Some((kind, rest)) = key.split_once(':') else { return Ok(None) };
        let reg = registry();
        let mut page = match kind {
            "entity" => match reg.get(rest) {
                Some(e) => self.entity_page(c, e, record)?,
                None => return Ok(None),
            },
            "field" | "rel" => {
                let Some((ek, fk)) = rest.split_once('.') else { return Ok(None) };
                let Some(e) = reg.get(ek) else { return Ok(None) };
                let Some(f) = e.field(fk) else { return Ok(None) };
                if kind == "rel" {
                    if f.rel.is_none() {
                        return Ok(None);
                    }
                    self.rel_page(e, f)
                } else {
                    self.field_page(c, e, f, record)?
                }
            }
            "module" => match self.module(rest) {
                Some(m) => self.module_page(m),
                None => return Ok(None),
            },
            "action" => {
                let Some((mid, aid)) = rest.split_once('.') else { return Ok(None) };
                let Some(m) = self.module(mid) else { return Ok(None) };
                let acts: Vec<&RowAction> = m.actions.iter().filter(|a| a.id == aid).collect();
                if acts.is_empty() {
                    return Ok(None);
                }
                self.action_page(m, &acts, record)
            }
            "job" => {
                let Some((mid, jk)) = rest.split_once('.') else { return Ok(None) };
                let Some(m) = self.module(mid) else { return Ok(None) };
                let Some(j) = m.jobs.iter().find(|j| j.kind == jk) else { return Ok(None) };
                self.job_page(m, j)
            }
            "mcp" => match self.tool(rest) {
                Some(t) => self.mcp_page(t, record),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        page["key"] = json!(key);
        let entry = self.index().into_iter().find(|e| e.key == key);
        if let Some(e) = entry {
            page["category"] = json!(e.category);
            page["subgroup"] = json!(e.subgroup);
        }
        Ok(Some(page))
    }

    fn record_of(&self, c: Option<&Connection>, e: &Entity, record: Option<i64>) -> Result<Option<serde_json::Map<String, Value>>> {
        match (c, record) {
            (Some(c), Some(id)) => crate::query::get_row(c, e, id),
            _ => Ok(None),
        }
    }

    fn entity_page(&self, c: Option<&Connection>, e: &Entity, record: Option<i64>) -> Result<Value> {
        let reg = registry();
        let mid = self.entity_module(e.key);
        let row = self.record_of(c, e, record)?;
        let vals = row.as_ref().and_then(|r| r.get("values")).cloned().unwrap_or(Value::Null);
        let n_comp = e.fields.iter().filter(|f| f.computed).count();
        let mut stats = vec![
            stat("Schlüssel", e.key),
            stat("Einzahl", e.singular),
            stat("Felder", format!("{} ({} berechnet)", e.fields.len(), n_comp)),
            stat("Titel-Feld", e.title_field),
            stat("Modul", module_name(mid)),
            deep_stat("Tabelle", e.table),
        ];
        if let Some((it, own)) = crate::schema::image_table(e.key).filter(|_| e.has_images) {
            stats.push(stat("Bilder", "ja (Bildleiste)"));
            stats.push(deep_stat("Bild-Tabelle", format!("{it}.{own}")));
        }
        let mut s = Sections::new();
        for f in &e.fields {
            let mut it = slot(format!("field:{}.{}", e.key, f.key), f.label, field_icon(f), Some(format!("{}{}", kind_name(f.kind), if f.computed { " · berechnet" } else { "" })));
            if row.is_some() {
                it["value"] = json!(value_text(f, &vals[f.key]));
            }
            s.add("bestandteile", it);
        }
        s.add("gebaut_in", slot(format!("module:{mid}"), self.module(mid).map(|m| m.label).unwrap_or(mid), "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src/schema.rs", crate_of(mid)), Some("Registry: Entity + Felder".into()))));
        // incoming relations: fields of any entity that point here
        for o in &reg.entities {
            for f in o.fields.iter().filter(|f| f.rel.as_ref().is_some_and(|r| r.target == e.key)) {
                s.add("verwendet_in", slot(format!("rel:{}.{}", o.key, f.key), format!("{} · {}", o.label, f.label), "⇄", Some("Beziehung hierher".into())));
            }
        }
        for m in &self.mods {
            for (id, acts) in self.action_groups(m) {
                if acts.iter().any(|a| a.entity == e.key) {
                    let a = acts[0];
                    s.add("verwendet_in", slot(format!("action:{}.{id}", m.id), action_name(a), if a.icon.is_empty() { "⚡" } else { a.icon }, Some(format!("Aktion · {}", m.label))));
                }
            }
        }
        let tools = self.tools_for_entity(e.key);
        for t in &tools {
            s.add("verwendet_in", slot(format!("mcp:{}", t.name), t.name, if t.writer { "✎" } else { "🔌" }, Some(if t.writer { "MCP · schreibend" } else { "MCP · lesend" }.into())));
        }
        s.add("andere_wege", line("Oberfläche", Some(format!("Seitenleiste → {} {} (Tabelle, Galerie, Liste, Board) · Detailseite je Datensatz", e.icon, e.label))));
        if !tools.is_empty() {
            s.add("andere_wege", line("MCP (Hermes)", Some(tools.iter().map(|t| t.name).collect::<Vec<_>>().join(", "))));
        }
        s.add("rueckgaengig", line("Jede Änderung = ein Audit-Batch", Some("Rückgängig (Strg/⌘+Z) nimmt den letzten Batch zurück (zwerk_core::write::undo)".into())));
        s.add("rueckgaengig", line("Löschen = Papierkorb", Some("deleted_at wird gesetzt; Wiederherstellen aus dem Papierkorb (write::set_trashed)".into())));
        let id_ex = record.unwrap_or(1);
        if self.tool("get").is_some() {
            s.add("mcp", code(if record.is_some() { "Diesen Datensatz lesen" } else { "Einen Datensatz lesen (Beispiel-id)" }, call("get", json!({"database": e.key, "id": id_ex}))));
        }
        if self.tool("find").is_some() {
            s.add("mcp", code("Suchen", call("find", json!({"database": e.key, "query": "…", "limit": 10}))));
        }
        if let (Some(r), Some(_)) = (&row, self.tool("history")) {
            let _ = r;
            s.add("mcp", code("Verlauf dieses Datensatzes", call("history", json!({"database": e.key, "id": id_ex, "limit": 10}))));
        }
        Ok(self.wrap("entity", vec!["Entität", "Tabelle", "MCP"], e.label, e.icon, stats, s, e, row))
    }

    fn wrap(&self, kind: &str, kinds: Vec<&str>, name: &str, icon: &str, stats: Vec<Value>, s: Sections, e: &Entity, row: Option<serde_json::Map<String, Value>>) -> Value {
        let mut p = json!({"kind": kind, "kinds": kinds, "name": name, "icon": icon, "stats": stats, "sections": s.json()});
        if let Some(r) = row {
            p["record"] = json!({"entity": e.key, "id": r["id"], "title": r["title"], "version": r["version"]});
        }
        p
    }

    fn field_page(&self, c: Option<&Connection>, e: &Entity, f: &Field, record: Option<i64>) -> Result<Value> {
        let mid = self.entity_module(e.key);
        let row = self.record_of(c, e, record)?;
        let mut stats = vec![
            stat("Schlüssel", format!("{}.{}", e.key, f.key)),
            stat("Typ", kind_name(f.kind)),
            stat("Bearbeitbar", if f.editable { "ja" } else { "nein" }),
            stat("Herkunft", if f.computed { "berechnet (Formel)" } else if f.col.is_some() { "gespeichert (Spalte)" } else { "automatisch" }),
        ];
        if let Some(g) = f.group {
            stats.push(stat("Abschnitt", g));
        }
        if let Some(p) = f.prefix {
            stats.push(stat("Präfix", p));
        }
        stats.push(deep_stat("Kind (API)", kind_key(f.kind)));
        if let Some(cl) = f.col {
            stats.push(deep_stat("Spalte", format!("{}.{}", e.table, cl)));
        }
        if let Some(r) = &row {
            let v = &r["values"][f.key];
            stats.insert(0, stat("Wert (dieser Datensatz)", value_text(f, v)));
        }
        let mut s = Sections::new();
        s.add("bestandteile", slot(format!("entity:{}", e.key), e.label, e.icon, Some("Entität".into())));
        if let Some(rel) = &f.rel {
            if let Some(t) = registry().get(rel.target) {
                s.add("bestandteile", slot(format!("entity:{}", t.key), t.label, t.icon, Some(if rel.many { "Ziel · mehrere" } else { "Ziel · eines" }.into())));
            }
            s.add("bestandteile", slot(format!("rel:{}.{}", e.key, f.key), format!("{} → {}", e.singular, rel.target), "⇄", Some("Beziehung".into())));
        }
        if let Some((se, sf)) = f.options_from {
            s.add("bestandteile", slot(format!("field:{se}.{sf}"), format!("{se}.{sf}"), "◉", Some("Optionen kommen von dort".into())));
        }
        if matches!(f.kind, Kind::Select | Kind::Status | Kind::Multi) {
            if let Some(c) = c {
                let opts = crate::load_options(c)?;
                let k = f.options_from.map(|(a, b)| format!("{a}.{b}")).unwrap_or_else(|| format!("{}.{}", e.key, f.key));
                if let Some(list) = opts.get(&k) {
                    let names: Vec<&str> = list.iter().map(|o| o.name.as_str()).collect();
                    s.add("bestandteile", line(format!("Optionen ({})", names.len()), Some(names.join(" · "))));
                }
            }
        }
        if f.computed {
            s.add("bestandteile", deep(code("Formel (SQL über Zeile t)", f.expr.clone())));
        }
        s.add("gebaut_in", slot(format!("module:{mid}"), self.module(mid).map(|m| m.label).unwrap_or(mid), "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src/schema.rs", crate_of(mid)), Some(format!("Entity {} · Feld {}", e.key, f.key)))));
        if f.kind == Kind::Relation {
            // reverse direction: fields on the target that point back
            if let Some(t) = f.rel.as_ref().and_then(|r| registry().get(r.target)) {
                for b in t.fields.iter().filter(|b| b.rel.as_ref().is_some_and(|r| r.target == e.key)) {
                    s.add("verwendet_in", slot(format!("field:{}.{}", t.key, b.key), format!("{} · {}", t.label, b.label), "⇄", Some("Gegenrichtung".into())));
                }
            }
        }
        for o in &registry().entities {
            for x in o.fields.iter().filter(|x| x.options_from == Some((e.key, f.key))) {
                s.add("verwendet_in", slot(format!("field:{}.{}", o.key, x.key), format!("{} · {}", o.label, x.label), field_icon(x), Some("übernimmt die Optionen".into())));
            }
        }
        if f.editable {
            s.add("andere_wege", line("Oberfläche", Some("Zelle in der Tabelle oder Eigenschaft auf der Detailseite anklicken".into())));
            if self.tool("update").is_some() {
                s.add("andere_wege", slot("mcp:update", "update", "✎", Some("MCP, writer-Rolle".into())));
            }
            s.add("rueckgaengig", line("Änderung = Audit-Eintrag", Some("Strg/⌘+Z nimmt den Batch zurück (write::undo); alter Wert steht im History-Eintrag".into())));
        } else {
            s.add("rueckgaengig", line(if f.computed { "Berechnet — wird nie geschrieben" } else { "Automatisch gesetzt — nicht bearbeitbar" }, None));
        }
        let id_ex = record.unwrap_or(1);
        if self.tool("get").is_some() {
            s.add("mcp", code(if record.is_some() { "Diesen Datensatz lesen" } else { "Lesen (Beispiel-id)" }, call("get", json!({"database": e.key, "id": id_ex}))));
        }
        if self.tool("find").is_some() {
            s.add("mcp", code("Feld in einer Liste", call("find", json!({"database": e.key, "fields": [e.title_field, f.key], "limit": 10}))));
        }
        if f.editable && self.tool("update").is_some() {
            let cur = row.as_ref().map(|r| r["values"][f.key].clone()).unwrap_or(Value::Null);
            let mut args = json!({"database": e.key, "id": id_ex, "changes": {f.key: cur}});
            if let Some(r) = &row {
                args["version"] = r["version"].clone();
            }
            s.add("mcp", code("Ändern (writer; version aus get)", call("update", args)));
        }
        Ok(self.wrap("field", vec!["Feld", if f.computed { "Formel" } else { "Spalte" }], f.label, field_icon(f), stats, s, e, row))
    }

    fn rel_page(&self, e: &Entity, f: &Field) -> Value {
        let rel = f.rel.as_ref().expect("relation");
        let reg = registry();
        let t = reg.get(rel.target);
        let mut stats = vec![
            stat("Von", format!("{} · {}", e.label, f.label)),
            stat("Nach", t.map(|t| t.label).unwrap_or(rel.target)),
            stat("Anzahl", if rel.many { "mehrere" } else { "eines" }),
            stat("Bearbeitbar", if f.editable { "ja" } else { "nein (abgeleitet)" }),
        ];
        if let Some(fk) = rel.fk_col {
            stats.push(deep_stat("Speicher", format!("Fremdschlüssel {}.{fk}", e.table)));
        } else if let Some((jt, a, b)) = rel.join {
            stats.push(deep_stat("Speicher", format!("Join-Tabelle {jt}({a}, {b})")));
        } else {
            stats.push(deep_stat("Speicher", "keiner — aus anderen Tabellen berechnet"));
        }
        let mut s = Sections::new();
        s.add("bestandteile", slot(format!("entity:{}", e.key), e.label, e.icon, Some("Quelle".into())));
        s.add("bestandteile", slot(format!("field:{}.{}", e.key, f.key), f.label, "⇄", Some("Feld".into())));
        if let Some(t) = t {
            s.add("bestandteile", slot(format!("entity:{}", t.key), t.label, t.icon, Some("Ziel".into())));
            for b in t.fields.iter().filter(|b| b.rel.as_ref().is_some_and(|r| r.target == e.key)) {
                s.add("verwendet_in", slot(format!("rel:{}.{}", t.key, b.key), format!("{} · {}", t.label, b.label), "⇄", Some("Gegenrichtung".into())));
            }
        }
        s.add("bestandteile", deep(code("ids-SQL", rel.ids_sql.clone())));
        s.add("gebaut_in", deep(line(format!("{}/src/schema.rs", crate_of(self.entity_module(e.key))), Some(format!("{}(…) in Entity {}", if rel.fk_col.is_some() { "rel_fk" } else if rel.join.is_some() { "rel_join" } else { "rel_ro" }, e.key)))));
        if f.editable {
            s.add("rueckgaengig", line("Verknüpfen/Lösen = Audit-Eintrag", Some("Strg/⌘+Z (write::undo)".into())));
        }
        if f.editable && self.tool("update").is_some() {
            s.add("mcp", code("Verknüpfen (writer; ids)", call("update", json!({"database": e.key, "id": 1, "changes": {f.key: if rel.many { json!([2, 3]) } else { json!(2) }}}))));
        }
        let mut p = json!({"kind": "rel", "kinds": ["Beziehung"], "name": format!("{} → {}", e.singular, t.map(|t| t.label).unwrap_or(rel.target)), "icon": "⇄", "stats": stats, "sections": s.json()});
        p["entity"] = json!(e.key);
        p
    }

    fn module_page(&self, m: &ModInfo) -> Value {
        let n_tools = m.tools.len();
        let stats = vec![
            stat("Id", m.id),
            stat("Name", m.label),
            stat("Berechtigung", m.permission.unwrap_or("alle angemeldeten")),
            stat("Aktionen", self.action_groups(m).len() as i64),
            stat("Jobs", m.jobs.len() as i64),
            stat("MCP-Werkzeuge", n_tools as i64),
            deep_stat("Crate", crate_of(m.id)),
            deep_stat("Migrationen", m.migrations.len() as i64),
            deep_stat("Routen", if m.id == crate::CORE { "Kern-REST /api/…".to_string() } else { format!("/api/m/{}/…", m.id) }),
            deep_stat("UI-Skript", if m.has_ui { format!("{}/ui/{}.js (in /modules.js)", crate_of(m.id), m.id) } else { "—".into() }),
        ];
        let mut s = Sections::new();
        for ek in &m.entities {
            if let Some(e) = registry().get(ek) {
                s.add("bestandteile", slot(format!("entity:{ek}"), e.label, e.icon, Some("Entität".into())));
            }
        }
        for (id, acts) in self.action_groups(m) {
            let a = acts[0];
            s.add("bestandteile", slot(format!("action:{}.{id}", m.id), action_name(a), if a.icon.is_empty() { "⚡" } else { a.icon }, Some("Aktion".into())));
        }
        for j in &m.jobs {
            s.add("bestandteile", slot(format!("job:{}.{}", m.id, j.kind), j.label, "⚙", Some("Job".into())));
        }
        for t in &m.tools {
            s.add("bestandteile", slot(format!("mcp:{}", t.name), t.name, if t.writer { "✎" } else { "🔌" }, Some("MCP".into())));
        }
        if !m.migrations.is_empty() {
            s.add("bestandteile", deep(line(format!("Migrationen ({})", m.migrations.len()), Some(m.migrations.join(" · ")))));
        }
        s.add("gebaut_in", deep(line(format!("{}/", crate_of(m.id)), Some(format!("impl Module ({})", if m.id == crate::CORE { "CoreModule" } else { "zwerk_core::module::Module" })))));
        s.add("gebaut_in", deep(line("crates/zwerk-server/src/main.rs", Some("modules(): Cargo-Feature schaltet das Modul ein".into()))));
        if let Some(p) = m.permission {
            s.add("voraussetzungen", line(format!("Berechtigung {p}"), None));
        }
        json!({"kind": "module", "kinds": ["Modul", "Crate"], "name": m.label, "icon": "🧩", "stats": stats, "sections": s.json()})
    }

    fn action_page(&self, m: &ModInfo, acts: &[&RowAction], record: Option<i64>) -> Value {
        let a = acts[0];
        let scope = |x: &RowAction| if x.scope == ActionScope::Row { "Detailseite (eine Zeile)" } else { "Auswahl (mehrere Zeilen)" };
        let kind = |x: &RowAction| match x.kind {
            ActionKind::Job => "Job",
            ActionKind::Route => "Route",
            ActionKind::Ui => "nur UI",
        };
        let ent = registry().get(a.entity);
        let mut stats = vec![
            stat("Schlüssel", format!("{}.{}", m.id, a.id)),
            stat("Modul", m.label),
            stat("Entität", ent.map(|e| e.label).unwrap_or(a.entity)),
            stat("Wo", acts.iter().map(|x| scope(x)).collect::<Vec<_>>().join(" · ")),
            stat("Art", kind(a)),
            stat("Berechtigung", a.permission.unwrap_or("alle, die die Entität sehen")),
        ];
        if a.hidden {
            stats.push(stat("Sichtbar", "nein (ausgeblendet; per MCP/Job weiter aufrufbar)"));
        }
        stats.push(deep_stat("target", a.target));
        let mut s = Sections::new();
        for x in acts {
            s.add("bestandteile", line(format!("{} {}", x.icon, x.label).trim().to_string(), Some(format!("{} — {}", scope(x), x.title))));
        }
        for x in acts {
            match x.kind {
                ActionKind::Job => {
                    if m.jobs.iter().any(|j| j.kind == x.target) {
                        let j = m.jobs.iter().find(|j| j.kind == x.target).unwrap();
                        s.add("ergebnis", slot(format!("job:{}.{}", m.id, j.kind), j.label, "⚙", Some(format!("Job {}", j.kind))));
                    } else {
                        s.add("ergebnis", line(format!("Job {}", x.target), None));
                    }
                }
                ActionKind::Route => s.add("ergebnis", deep(line(format!("POST /api/m/{}/{}", m.id, x.target.trim_start_matches('/')), None))),
                ActionKind::Ui => s.add("ergebnis", line(format!("UI-Handler {}", x.target), Some("öffnet eine Oberfläche des Moduls".into()))),
            }
        }
        s.add("gebaut_in", slot(format!("module:{}", m.id), m.label, "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src", crate_of(m.id)), Some("ROW_ACTIONS (Rust, als Daten)".into()))));
        if m.has_ui {
            s.add("gebaut_in", deep(line(format!("{}/ui/{}.js", crate_of(m.id), m.id), Some(format!("Handler zw.registerModule → actions['{}']", a.id)))));
        }
        if let Some(e) = ent {
            s.add("verwendet_in", slot(format!("entity:{}", e.key), e.label, e.icon, None));
        }
        if a.visible_if == Some("live") {
            s.add("voraussetzungen", line("Datensatz nicht im Papierkorb", Some("visible_if = live".into())));
        }
        if let Some(p) = a.permission {
            s.add("voraussetzungen", line(format!("Berechtigung {p}"), None));
        }
        if a.kind == ActionKind::Job && m.tools.iter().any(|t| t.name.contains(a.target)) {
            for t in m.tools.iter().filter(|t| t.name.contains(a.target)) {
                s.add("andere_wege", slot(format!("mcp:{}", t.name), t.name, "🔌", None));
            }
        }
        if let Some(id) = record {
            s.add("mcp", line(format!("Aus Datensatz #{id} geöffnet"), None));
        }
        json!({"kind": "action", "kinds": ["Aktion", kind(a)], "name": action_name(a), "icon": if a.icon.is_empty() { "⚡" } else { a.icon }, "stats": stats, "sections": s.json()})
    }

    fn job_page(&self, m: &ModInfo, j: &JobKind) -> Value {
        let stats = vec![stat("Art", j.kind), stat("Name", j.label), stat("Modul", m.label), deep_stat("Start", format!("POST /api/m/{}/jobs {{kind: \"{}\", ids}}", m.id, j.kind))];
        let mut s = Sections::new();
        s.add("gebaut_in", slot(format!("module:{}", m.id), m.label, "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src", crate_of(m.id)), Some("JOB_KINDS + Worker".into()))));
        for (id, acts) in self.action_groups(m) {
            if acts.iter().any(|a| a.kind == ActionKind::Job && a.target == j.kind) {
                let a = acts[0];
                s.add("verwendet_in", slot(format!("action:{}.{id}", m.id), action_name(a), if a.icon.is_empty() { "⚡" } else { a.icon }, Some("startet diesen Job".into())));
            }
        }
        s.add("ergebnis", deep(line("Status-Datei data/jobs/<id>.json", Some("\"status\": running → done/error".into()))));
        json!({"kind": "job", "kinds": ["Job"], "name": j.label, "icon": "⚙", "stats": stats, "sections": s.json()})
    }

    fn mcp_page(&self, t: &ToolInfo, record: Option<i64>) -> Value {
        let schema = &t.def["inputSchema"];
        let req: Vec<&str> = schema["required"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        let ml = self.module(t.module).map(|m| m.label).unwrap_or(t.module);
        let stats = vec![
            stat("Name", t.name),
            stat("Rolle", if t.writer { "schreibend (ZWERK_MCP_ROLE=writer)" } else { "lesend (reader)" }),
            stat("Modul", ml),
            stat("Pflichtfelder", if req.is_empty() { "—".to_string() } else { req.join(", ") }),
        ];
        let mut s = Sections::new();
        if let Some(props) = schema["properties"].as_object() {
            for (k, p) in props {
                let ty = p["type"].as_str().map(str::to_string).or_else(|| p["anyOf"].as_array().map(|a| a.iter().filter_map(|x| x["type"].as_str()).collect::<Vec<_>>().join(" | "))).unwrap_or_else(|| "?".into());
                let mut note = ty;
                if req.contains(&k.as_str()) {
                    note.push_str(" · Pflicht");
                }
                if let Some(en) = p["enum"].as_array() {
                    note.push_str(&format!(" · {}", en.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("/")));
                }
                if let Some(d) = p["description"].as_str() {
                    note.push_str(&format!(" — {d}"));
                }
                s.add("bestandteile", line(k.clone(), Some(note)));
            }
        }
        s.add("bestandteile", deep(code("inputSchema", serde_json::to_string_pretty(schema).unwrap_or_default())));
        if let Some(d) = t.def["description"].as_str() {
            s.add("ergebnis", line(d, None));
        }
        s.add("gebaut_in", slot(format!("module:{}", t.module), ml, "🧩", None));
        s.add("gebaut_in", deep(line(if t.module == crate::CORE { "crates/zwerk-mcp/src/lib.rs".to_string() } else { format!("{}/src", crate_of(t.module)) }, Some(if t.module == crate::CORE { "core_tools()" } else { "Module::mcp_tools()" }.into()))));
        // which entities it touches (from the real `database` enum)
        if let Some(en) = schema["properties"]["database"]["enum"].as_array() {
            for ek in en.iter().filter_map(|x| x.as_str()) {
                if let Some(e) = registry().get(ek) {
                    s.add("verwendet_in", slot(format!("entity:{ek}"), e.label, e.icon, None));
                }
            }
        }
        if t.writer {
            s.add("rueckgaengig", line("Schreibt über zwerk_core::write", Some("Audit-Batch unter dem MCP-Actor; Rückgängig in der Web-UI (History)".into())));
            s.add("voraussetzungen", line("ZWERK_MCP_ROLE=writer", Some("sonst nicht gelistet und nicht aufrufbar".into())));
        }
        // example call: required args with placeholders (database / id filled sensibly)
        let mut args = serde_json::Map::new();
        if let Some(props) = schema["properties"].as_object() {
            for k in &req {
                let p = &props[*k];
                let v = match (*k, p["type"].as_str()) {
                    ("database", _) => p["enum"].get(0).cloned().unwrap_or(json!("products")),
                    ("id", _) | ("product_id", _) | ("run_id", _) => json!(record.unwrap_or(1)),
                    (_, Some("integer")) | (_, Some("number")) => json!(1),
                    (_, Some("boolean")) => json!(false),
                    (_, Some("array")) => json!([]),
                    (_, Some("object")) => json!({}),
                    _ => json!("…"),
                };
                args.insert(k.to_string(), v);
            }
        }
        s.add("mcp", code("Aufruf", call(t.name, Value::Object(args))));
        s.add("mcp", line("Aus Hermes", Some(format!("Werkzeug mcp__zwerk__{}", t.name))));
        json!({"kind": "mcp", "kinds": ["MCP", if t.writer { "Schreibend" } else { "Lesend" }], "name": t.name, "icon": if t.writer { "✎" } else { "🔌" }, "stats": stats, "sections": s.json()})
    }
}

/// The page key a UI element resolves to (one resolver for the click verb and, later, the pipette — ADR 0011).
/// Mirrors `wikiKeyOf()` in `ui/wiki.js`; kept here so tests pin the grammar.
pub fn key_for(entity: Option<&str>, field: Option<&str>, action: Option<(&str, &str)>) -> Option<String> {
    if let Some((m, a)) = action {
        return Some(format!("action:{m}.{a}"));
    }
    let e = registry().get(entity?)?;
    match field {
        Some(f) if e.field(f).is_some() => Some(format!("field:{}.{f}", e.key)),
        _ => Some(format!("entity:{}", e.key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{CoreModule, ToolCtx};

    struct Fake;
    const ACTS: &[RowAction] = &[
        RowAction { id: "go", module: "fake", entity: "products", scope: ActionScope::Row, icon: "🚀", label: "Go", title: "t", kind: ActionKind::Job, target: "go-job", permission: None, visible_if: Some("live"), group: false, hidden: false },
        RowAction { id: "go", module: "fake", entity: "products", scope: ActionScope::Selection, icon: "🚀", label: "Go {n}", title: "t", kind: ActionKind::Job, target: "go-job", permission: None, visible_if: None, group: false, hidden: false },
        RowAction { id: "ui", module: "fake", entity: "clients", scope: ActionScope::Row, icon: "", label: "Open…", title: "t", kind: ActionKind::Route, target: "/x", permission: None, visible_if: None, group: false, hidden: true },
    ];
    const JOBS: &[JobKind] = &[JobKind { kind: "go-job", label: "Go job" }];
    fn def_t() -> Value {
        json!({"name": "fake_go", "description": "d", "inputSchema": {"type": "object", "properties": {"database": {"type": "string", "enum": ["products"]}, "id": {"type": "integer"}, "x": {"anyOf": [{"type": "integer"}, {"type": "string"}]}}, "required": ["database", "id"]}})
    }
    fn call_t(_: &ToolCtx, _: &Value) -> Result<Value> {
        Ok(Value::Null)
    }
    impl Module for Fake {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn label(&self) -> &'static str {
            "Fake"
        }
        fn row_actions(&self) -> &'static [RowAction] {
            ACTS
        }
        fn job_kinds(&self) -> &'static [JobKind] {
            JOBS
        }
        fn mcp_tools(&self) -> Vec<McpTool> {
            vec![McpTool { name: "fake_go", writer: true, def: def_t, call: call_t }]
        }
        fn ui_js(&self) -> Option<&'static str> {
            Some("")
        }
    }

    fn wiki() -> Wiki {
        let mods: Vec<Arc<dyn Module>> = vec![Arc::new(CoreModule), Arc::new(Fake)];
        let core = [McpTool { name: "get", writer: false, def: || json!({"name": "get", "description": "g", "inputSchema": {"type": "object", "properties": {"database": {"type": "string", "enum": ["products", "clients"]}, "id": {"type": "integer"}}, "required": ["database", "id"]}}), call: call_t }];
        Wiki::new(&mods, &core, "philip")
    }

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        c.execute("INSERT INTO products (created_at, updated_at, artikel_no, name, price) VALUES ('2026-01-01', '2026-01-01', 77, 'Stuhl', 120.5)", []).unwrap();
        c
    }

    #[test]
    fn every_key_builds_a_page() {
        let w = wiki();
        let c = db();
        let keys = w.keys();
        // every registry entity + field + relation is in the index
        for e in &registry().entities {
            assert!(keys.contains(&format!("entity:{}", e.key)));
            for f in &e.fields {
                assert!(keys.contains(&format!("field:{}.{}", e.key, f.key)), "{}.{}", e.key, f.key);
                if f.rel.is_some() {
                    assert!(keys.contains(&format!("rel:{}.{}", e.key, f.key)));
                }
            }
        }
        for k in &keys {
            for rec in [None, Some(1)] {
                let p = w.page(Some(&c), k, rec).unwrap().unwrap_or_else(|| panic!("no page for {k}"));
                assert_eq!(p["key"], json!(k));
                assert!(p["name"].as_str().is_some_and(|s| !s.is_empty()), "{k}");
                // every ref on a page resolves to an existing page (no dead slot)
                for s in p["sections"].as_array().unwrap() {
                    assert!(!s["items"].as_array().unwrap().is_empty(), "empty section on {k}");
                    for it in s["items"].as_array().unwrap() {
                        if let Some(r) = it["ref"].as_str() {
                            assert!(w.page(None, r, None).unwrap().is_some(), "dead ref {r} on {k}");
                        }
                    }
                }
            }
            assert!(w.page(None, k, None).unwrap().is_some());
        }
        assert!(w.page(None, "entity:nope", None).unwrap().is_none());
        assert!(w.page(None, "rel:products.name", None).unwrap().is_none());
        assert!(w.page(None, "garbage", None).unwrap().is_none());
    }

    #[test]
    fn record_values_and_mcp_example() {
        let w = wiki();
        let c = db();
        let p = w.page(Some(&c), "field:products.price", Some(1)).unwrap().unwrap();
        assert_eq!(p["stats"][0]["label"], "Wert (dieser Datensatz)");
        assert_eq!(p["stats"][0]["value"], "120.5 €");
        assert_eq!(p["record"]["id"], 1);
        let mcp = p["sections"].as_array().unwrap().iter().find(|s| s["id"] == "mcp").unwrap();
        assert_eq!(mcp["items"][0]["code"], r#"get {"database":"products","id":1}"#);
        let e = w.page(Some(&c), "entity:products", Some(1)).unwrap().unwrap();
        let b = &e["sections"][0];
        assert_eq!(b["id"], "bestandteile");
        assert!(b["items"].as_array().unwrap().iter().any(|i| i["ref"] == "field:products.artikel_no" && i["value"] == "AD-77"));
    }

    #[test]
    fn modules_actions_tools_from_the_walk() {
        let w = wiki();
        let keys = w.keys();
        // row + selection of one id = one merged page
        assert_eq!(keys.iter().filter(|k| *k == "action:fake.go").count(), 1);
        assert!(keys.contains(&"job:fake.go-job".to_string()));
        assert!(keys.contains(&"mcp:fake_go".to_string()) && keys.contains(&"mcp:get".to_string()));
        let a = w.page(None, "action:fake.go", None).unwrap().unwrap();
        let erg = a["sections"].as_array().unwrap().iter().find(|s| s["id"] == "ergebnis").unwrap();
        assert_eq!(erg["items"][0]["ref"], "job:fake.go-job");
        let t = w.page(None, "mcp:fake_go", None).unwrap().unwrap();
        assert_eq!(t["kinds"][1], "Schreibend");
        let ex = t["sections"].as_array().unwrap().iter().find(|s| s["id"] == "mcp").unwrap();
        assert_eq!(ex["items"][0]["code"], r#"fake_go {"database":"products","id":1}"#);
        // products page lists the fake action and both tools that take products
        let e = w.page(None, "entity:products", None).unwrap().unwrap();
        let used = e["sections"].as_array().unwrap().iter().find(|s| s["id"] == "verwendet_in").unwrap().to_string();
        assert!(used.contains("action:fake.go") && used.contains("mcp:fake_go") && used.contains("rel:order_items.product"));
        assert_eq!(key_for(Some("products"), Some("price"), None).as_deref(), Some("field:products.price"));
        assert_eq!(key_for(Some("products"), Some("nope"), None).as_deref(), Some("entity:products"));
        assert_eq!(key_for(None, None, Some(("lab", "lab"))).as_deref(), Some("action:lab.lab"));
    }
}
