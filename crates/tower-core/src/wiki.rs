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
use crate::wiki_i18n::{Lang, tr};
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
    Category { id: "guides", label: "Guides", ready: true },
    Category { id: "data", label: "Data", ready: true },
    Category { id: "fields", label: "Fields", ready: true },
    Category { id: "actions", label: "Actions & jobs", ready: true },
    Category { id: "mcp", label: "MCP", ready: true },
    Category { id: "modules", label: "Modules", ready: true },
    Category { id: "ui", label: "UI", ready: true },
    Category { id: "platform", label: "Platform", ready: true },
    Category { id: "adr", label: "Decisions", ready: true },
    Category { id: "terms", label: "Glossary", ready: true },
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

/// The category tabs with labels in `lang` (source = English).
pub fn categories(lang: Lang) -> Vec<Category> {
    CATEGORIES.iter().map(|c| Category { label: tr(lang, c.label), ..*c }).collect()
}

/// The wiki of one viewer: modules + actions filtered by `permits()` like `/api/meta`.
pub struct Wiki {
    pub mods: Vec<ModInfo>,
    /// The prose layer (zwerk-doc, read at runtime); [`Docs::empty`] = facts only.
    pub docs: Docs,
    /// Language of the generated text (personal pref `wiki_lang`; source text = English).
    pub lang: Lang,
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
struct Sections(Vec<(&'static str, &'static str, Vec<Value>)>, Lang);
impl Sections {
    fn new() -> Self {
        Sections(
            [
                ("anleitung", "Guide"),
                ("bestandteile", "Components"),
                ("ergebnis", "Result"),
                ("gebaut_in", "Built in"),
                ("verwendet_in", "Used in"),
                ("andere_wege", "Other ways"),
                ("rueckgaengig", "Undo"),
                ("voraussetzungen", "Prerequisites"),
                ("mcp", "MCP"),
                ("architektur", "Architecture"),
                ("hintergrund", "Background"),
                ("erwaehnt_in", "Mentioned in"),
            ]
            .into_iter()
            .map(|(i, t)| (i, t, vec![]))
            .collect(),
            Lang::En,
        )
    }
    fn add(&mut self, id: &str, v: Value) {
        if let Some(s) = self.0.iter_mut().find(|s| s.0 == id) {
            s.2.push(v);
        }
    }
    fn json(self) -> Value {
        let lang = self.1;
        json!(self.0.into_iter().filter(|s| !s.2.is_empty()).map(|(id, title, items)| json!({"id": id, "title": tr(lang, title), "items": items})).collect::<Vec<_>>())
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
        Wiki { mods: out, docs: Docs::empty(), lang: Lang::En }
    }

    /// Attach the prose layer (`Docs::load(&wiki_docs::default_root())` on the server).
    pub fn with_docs(mut self, docs: Docs) -> Wiki {
        self.docs = docs;
        self
    }

    /// Generated text in `lang` (and guides from `guides/de/` when the docs were loaded with it).
    pub fn with_lang(mut self, lang: Lang) -> Wiki {
        self.lang = lang;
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
                v.push(e(format!("rel:{}.{}", ent.key, f.key), format!("{} → {}", ent.singular, t), "⇄", "data", tr(self.lang, "Relations").into()));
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
            v.push(e(format!("module:{}", m.id), m.label.to_string(), "🧩", "modules", tr(self.lang, "Modules").into()));
        }
        for c in CONCEPTS {
            let cat = if c.key.starts_with("ui:") { "ui" } else { "platform" };
            v.push(e(c.key.to_string(), c.name.to_string(), c.icon, cat, c.group.to_string()));
        }
        for a in &self.docs.adrs {
            v.push(e(format!("adr:{}", a.num), format!("{} · {}", a.num, a.title), "⚖", "adr", if a.archived { tr(self.lang, "Implemented (archive)").into() } else { tr(self.lang, "Open / in progress").into() }));
        }
        for t in &self.docs.terms {
            v.push(e(format!("term:{}", t.slug), t.name.replace('`', ""), "📖", "terms", t.group.clone()));
        }
        // guides lead the index (first tab), in their numbered order
        let mut g: Vec<IndexEntry> = self.docs.guides.iter().map(|x| e(format!("guide:{}", x.slug), x.title.clone(), "📘", "guides", tr(self.lang, "Guides").into())).collect();
        g.append(&mut v);
        g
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
            "ui" | "platform" => match concept(key) {
                Some(cn) => self.concept_page(cn),
                None => return Ok(None),
            },
            "adr" => match self.docs.adr(rest) {
                Some(a) => self.adr_page(a),
                None => return Ok(None),
            },
            "term" => match self.docs.term(rest) {
                Some(t) => self.term_page(t),
                None => return Ok(None),
            },
            "guide" => match self.docs.guide(rest) {
                Some(g) => self.guide_page(g),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        page["key"] = json!(key);
        let index = self.index();
        if let Some(e) = index.iter().find(|e| e.key == key) {
            page["category"] = json!(e.category);
            page["subgroup"] = json!(e.subgroup);
        }
        // Part 3 sections, always last in template order: Architektur (Tiefe only), Hintergrund, Erwähnt in
        let names: HashMap<&str, (&str, &str)> = index.iter().map(|e| (e.key.as_str(), (e.icon.as_str(), e.name.as_str()))).collect();
        let name_of = |k: &str| names.get(k).map(|(i, n)| (i.to_string(), n.to_string()));
        let mut extra = vec![];
        let arch = self.architektur(key, kind, rest);
        if !arch.is_empty() {
            extra.push(json!({"id": "architektur", "title": tr(self.lang, "Architecture"), "items": arch}));
        }
        let bg = self.hintergrund(key, kind, &name_of);
        if !bg.is_empty() {
            extra.push(json!({"id": "hintergrund", "title": tr(self.lang, "Background"), "items": bg}));
        }
        if kind != "guide" {
            let mut seen = vec![];
            let mut ein = vec![];
            for l in self.docs.guide_links().into_iter().filter(|l| l.kind == "wiki" && l.target == key) {
                if seen.contains(&(l.guide.clone(), l.step.clone())) {
                    continue;
                }
                seen.push((l.guide.clone(), l.step.clone()));
                let g = self.docs.guide(&l.guide).map(|g| format!("{}. {}", g.n, g.title)).unwrap_or(l.guide.clone());
                ein.push(slot(format!("guide:{}", l.guide), g, "📘", Some(l.step)));
            }
            if !ein.is_empty() {
                extra.push(json!({"id": "erwaehnt_in", "title": tr(self.lang, "Mentioned in"), "items": ein}));
            }
        }
        if let Some(a) = page["sections"].as_array_mut() {
            a.extend(extra);
        }
        Ok(Some(page))
    }

    /// Staleness guard (ADR 0014 §3a): every `[[wiki:…]]` / `[[open:…]]` in guides and marker prose that does
    /// not resolve, plus markers for unknown keys. The server's test runs it over the real zwerk-doc and FAILS.
    pub fn dead_links(&self) -> Vec<String> {
        let mut dead = vec![];
        let ok = |kind: &str, t: &str| if kind == "wiki" { self.page(None, t, None).ok().flatten().is_some() } else { self.address_ok(t) };
        for l in self.docs.guide_links() {
            if !ok(l.kind, &l.target) {
                dead.push(format!("guide {} › {}: [[{}:{}]]", l.guide, l.step, l.kind, l.target));
            }
        }
        let mut keys: Vec<&String> = self.docs.prose.keys().collect();
        keys.sort();
        for k in keys {
            for (src, md) in &self.docs.prose[k] {
                for (kind, t, _) in wiki_docs::links_in(md) {
                    if !ok(kind, &t) {
                        dead.push(format!("{src} ({k}): [[{kind}:{t}]]"));
                    }
                }
            }
            // module leads are automatic (modules/<id>.md): a doc for a module this build does not link is fine
            let auto = k.strip_prefix("module:").is_some_and(|id| self.docs.prose[k].iter().all(|(src, _)| *src == format!("modules/{id}.md")));
            if !auto && self.page(None, k, None).ok().flatten().is_none() {
                dead.push(format!("marker for unknown key {k} ({})", self.docs.prose[k][0].0));
            }
        }
        dead
    }

    /// Report (never an error): index keys without authored prose, per category.
    pub fn prose_missing(&self) -> Vec<(&'static str, Vec<String>)> {
        let mut miss: Vec<(&'static str, Vec<String>)> = vec![];
        for e in self.index() {
            let has = matches!(e.key.split(':').next(), Some("guide" | "adr" | "term")) || !self.docs.prose_of(&e.key).is_empty();
            if !has {
                match miss.iter_mut().find(|m| m.0 == e.category) {
                    Some(m) => m.1.push(e.key),
                    None => miss.push((e.category, vec![e.key])),
                }
            }
        }
        miss
    }

    /// Is `addr` a zwerk address the UI can open (`[[open:…]]` targets)? Same grammar as app.js' hash router:
    /// `start` · `history` · `review` · `e=<entity>[&v=<view id>][&row=<id>&re=<entity>]` · `wiki=<key>`.
    pub fn address_ok(&self, addr: &str) -> bool {
        let a = addr.trim_start_matches('#');
        if a.is_empty() {
            return false;
        }
        let reg = registry();
        let mut any = false;
        for part in a.split('&') {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            let ok = match k {
                "start" | "history" | "review" => v.is_empty(),
                "e" | "re" => reg.get(v).is_some(),
                "v" | "row" => v.is_empty() || v.parse::<i64>().is_ok(),
                "wiki" => self.page(None, v, None).ok().flatten().is_some(),
                _ => false,
            };
            if !ok {
                return false;
            }
            any = any || matches!(k, "start" | "history" | "review" | "e" | "wiki");
        }
        any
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
        s.1 = self.lang;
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
        s.1 = self.lang;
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
        s.1 = self.lang;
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
        s.1 = self.lang;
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
        s.1 = self.lang;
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
        s.1 = self.lang;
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
        s.1 = self.lang;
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

// ── UI concepts + platform (Part 3) ─────────────────────────────────────────

/// One UI concept (`ui:`) or platform piece (`platform:`). These are not in the registry, so they are a small
/// table here — every claim names the code that does it (file + function), and a test checks the refs.
/// Prose comes from zwerk-doc markers `<!-- wiki:<key> -->` (see `wiki_docs`).
pub struct Concept {
    pub key: &'static str,
    pub name: &'static str,
    pub icon: &'static str,
    pub group: &'static str,
    pub kinds: &'static [&'static str],
    /// Shaping decisions (`adr:<nnnn>` pages, shown when zwerk-doc is present).
    pub adrs: &'static [&'static str],
    pub stats: &'static [(&'static str, &'static str)],
    /// How to use it (Anleitung section): (what, how).
    pub how: &'static [(&'static str, &'static str)],
    /// Request path / mechanics (Architektur section, Tiefe only): (slot, what happens).
    pub chain: &'static [(&'static str, &'static str)],
    /// Source files (Gebaut in, Tiefe only).
    pub src: &'static [(&'static str, &'static str)],
    /// Related entries (Verwendet in / Gehört zu); dropped when the key does not exist for this viewer.
    pub refs: &'static [&'static str],
}

pub const CONCEPTS: &[Concept] = &[
    Concept {
        key: "ui:alt-view", name: "Alt-View", icon: "🔍", group: "Ansehen", kinds: &["Oberfläche", "Einblick"], adrs: &["0008"],
        stats: &[("Taste", "Alt/Opt kurz tippen (an/aus)"), ("Code-Name", "xray")],
        how: &[("Einschalten", "Alt (Mac: Opt) allein kurz drücken und loslassen; noch einmal = aus"), ("Lesen", "Feldschlüssel, Versionen, Herkunft und Markierungen erscheinen; Zellen/Eigenschaften sind eingefärbt"), ("Zum Wiki", "Detailseite: „→ Wiki“ neben einem Feldschlüssel")],
        chain: &[("app.js xrayKeys()", "Alt-Tipp ohne andere Taste dazwischen → xraySet() schaltet body.xray"), ("POST /api/insight/{entity}", "Kern-Herkunft + Module::insights() jedes Moduls → Marks {row, field, state, group, note}"), ("app.js XR.cache", "Marks je entity:id; SSE rows löscht den Eintrag"), ("CSS .xr-only", "Elemente, die nur in der Alt-View sichtbar sind")],
        src: &[("crates/zwerk-server/ui/app.js", "xrayKeys · xraySet · xrayPaint"), ("crates/zwerk-core/src/module.rs", "Module::insights · Mark")],
        refs: &["ui:wiki", "platform:modules"],
    },
    Concept {
        key: "ui:wiki", name: "Wiki", icon: "📖", group: "Ansehen", kinds: &["Oberfläche", "Nachschlagewerk"], adrs: &["0014"],
        stats: &[("Öffnen", "📖 oben · Strg/⌘ + Mittelklick auf etwas · Strg/⌘+K · Rechtsklick „Im Wiki erklären“"), ("Adresse", "#wiki=<key>")],
        how: &[("Erklären lassen", "Strg (Mac: ⌘) halten und mit der mittleren Maustaste auf eine Zelle, Eigenschaft, Aktion klicken"), ("Blättern", "◀ ▶ · Alt+←/→ (Mac ⌘[ ⌘]) · Maus zurück/vor"), ("Tiefe", "an = Tabellen, Quelldateien, Schemas, Architektur-Kette; aus = nur Bedienung"), ("Anheften", "Seitenleiste rechts, folgt dem geöffneten Datensatz")],
        chain: &[("ui/wiki.js wikiRef(el)", "Element → Eintrag: data-wiki › data-act › data-q › Beziehungs-Chip › data-f/.pk[data-fk] › data-href"), ("GET /api/wiki/{key}?record=", "api.rs wiki_page → zwerk_core::wiki::Wiki::page"), ("zwerk_core::wiki", "Fakten aus registry() + Modul-Durchlauf (Aktionen, Jobs, MCP-Werkzeuge)"), ("zwerk_core::wiki_docs", "Prosa zur Laufzeit aus ZWERK_DOC (ohne Deploy änderbar)")],
        src: &[("crates/zwerk-core/src/wiki.rs", "Seitenbau"), ("crates/zwerk-core/src/wiki_docs.rs", "Prosa + Anleitungen"), ("crates/zwerk-server/ui/wiki.js", "Fenster + Klick-Verb")],
        refs: &["platform:docs", "ui:alt-view", "ui:search"],
    },
    Concept {
        key: "ui:search", name: "Schnellsuche (Strg/⌘+K)", icon: "⌕", group: "Navigieren", kinds: &["Oberfläche"], adrs: &[],
        stats: &[("Taste", "Strg+K / ⌘K")],
        how: &[("Suchen", "Strg/⌘+K, tippen: Datensätze, Datenbanken, Ansichten und Wiki-Einträge in Gruppen"), ("Öffnen", "↑/↓ und Enter, oder Klick")],
        chain: &[("app.js openQS() / qsSearch()", "Datenbanken + Ansichten aus /api/meta, Datensätze aus GET /api/search?q="), ("zwerk_core::query::search", "Volltext über die Titel-/Suchfelder"), ("zw.wiki.search", "Wiki-Index als Gruppe „Wiki“")],
        src: &[("crates/zwerk-server/ui/app.js", "openQS · qsSearch · drawQS")],
        refs: &["ui:wiki", "ui:detail"],
    },
    Concept {
        key: "ui:views", name: "Ansichten", icon: "▦", group: "Ansehen", kinds: &["Oberfläche", "Daten"], adrs: &["0009", "0010"],
        stats: &[("Tabelle", "views"), ("Layouts", "Tabelle · Galerie · Liste · Board")],
        how: &[("Wechseln", "Tabs oben; 1–9 springt zur n-ten Ansicht"), ("Einstellen", "⚙: Filter, Sortierung, Gruppen, Spalten, Layout — speichert sich selbst"), ("Nur für mich", "private Ansicht (owner = du)")],
        chain: &[("app.js load()", "POST /api/query {entity, config, trash}"), ("zwerk_core::query::Query::build", "ViewConfig → ein SELECT mit gebundenen Werten"), ("zwerk_core::views", "einzige Schreibtür der views-Tabelle; create/delete/reorder auditiert (Pseudo-Entität _views)"), ("SSE views", "andere Tabs laden /api/meta neu")],
        src: &[("crates/zwerk-core/src/views.rs", "create · update · delete · reorder"), ("crates/zwerk-core/src/query.rs", "ViewConfig · Query::build"), ("crates/zwerk-server/ui/views.js", "⚙ Ansichtseinstellungen")],
        refs: &["ui:start", "platform:write-path"],
    },
    Concept {
        key: "ui:detail", name: "Detailseite", icon: "🗎", group: "Ansehen", kinds: &["Oberfläche"], adrs: &[],
        stats: &[("Öffnen als", "Seite (rechts) · Mitte · Vollbild — je Ansicht")],
        how: &[("Öffnen", "Klick auf eine Zeile/Karte"), ("Bearbeiten", "Eigenschaft anklicken; Seiteninhalt (Notiz) unten"), ("Aktionen", "Knöpfe der Module oben (RowAction, Bereich Zeile)")],
        chain: &[("app.js openDetail(ek, id)", "GET /api/rows/{entity}/{id} → Werte, Bilder, Dokumente, note_html"), ("SSE rows", "ändert jemand anderes den Datensatz, lädt die Seite neu (Hinweis)")],
        src: &[("crates/zwerk-server/ui/app.js", "openDetail · saveField")],
        refs: &["platform:write-path", "ui:context-menu"],
    },
    Concept {
        key: "ui:worktabs", name: "Arbeitstabs & Fenster", icon: "🗂", group: "Navigieren", kinds: &["Oberfläche"], adrs: &["0012"],
        stats: &[("Neuer Tab", "Strg+Klick (Mac-App ⌘+Klick) · Mittelklick"), ("Neues Fenster", "⌘+Klick (Mac-App ⌘⇧+Klick)")],
        how: &[("Öffnen", "Mit Modifikator auf alles klicken, das eine Adresse hat (data-href)"), ("Desktop-Tasten", "Strg/⌘+T neu · +W schließen · +Tab weiter · +1…9 springen"), ("Merken", "die Tabs eines Fensters überleben das Neuladen (sessionStorage, user_prefs worktabs)")],
        chain: &[("app.js openIn(href, target)", "eine Engstelle: here · tab · window · system"), ("app.js wtAdd / wtActivate", "Tab = eine zwerk-Adresse (#e=…, #doc=…, #wiki=…)"), ("Desktop on_new_window", "neues Fenster mit &wt=new")],
        src: &[("crates/zwerk-server/ui/app.js", "openIn · wtInit · wtAdd · wtRender")],
        refs: &["ui:context-menu", "ui:wiki"],
    },
    Concept {
        key: "ui:context-menu", name: "Rechtsklick-Menü", icon: "☰", group: "Navigieren", kinds: &["Oberfläche"], adrs: &["0013"],
        stats: &[("Wo", "jedes Element mit data-href")],
        how: &[("Öffnen", "Rechtsklick auf Zeile, Karte, Link, Dokument"), ("Einträge", "In neuem Tab / Fenster öffnen · Link kopieren · Mit Programm öffnen / Herunterladen · Im Wiki erklären")],
        chain: &[("app.js ctxMenu(el, x, y)", "ein capture-contextmenu-Listener auf [data-href]"), ("openIn(…, 'system')", "Desktop: open_system (Tauri) · Browser: Download")],
        src: &[("crates/zwerk-server/ui/app.js", "ctxMenu · ctxHints · openSystem")],
        refs: &["ui:worktabs", "ui:wiki"],
    },
    Concept {
        key: "ui:start", name: "Startseite", icon: "⌂", group: "Navigieren", kinds: &["Oberfläche"], adrs: &["0010"],
        stats: &[("Adresse", "#start"), ("Speicher", "user_prefs dashboard (je Benutzer)")],
        how: &[("Anheften", "⚙ → Auf Startseite"), ("Ordnen", "Karten ziehen; ⚙ auf einer Karte: Inline anzeigen, An Seitenleiste anheften")],
        chain: &[("app.js showStart()", "Karten aus user_prefs dashboard"), ("PUT /api/prefs/{key}", "zwerk_core::prefs::set (feste Schlüsselliste prefs::KEYS)")],
        src: &[("crates/zwerk-core/src/prefs.rs", "KEYS · set"), ("crates/zwerk-server/ui/app.js", "showStart")],
        refs: &["ui:views"],
    },
    Concept {
        key: "ui:undo", name: "Rückgängig", icon: "↶", group: "Bearbeiten", kinds: &["Oberfläche", "Audit"], adrs: &[],
        stats: &[("Taste", "Strg/⌘+Z"), ("Einheit", "ein Batch (eine Schreib-Transaktion)")],
        how: &[("Letzte Änderung", "Strg/⌘+Z oder „Rückgängig“ im Hinweis"), ("Ältere", "Verlauf (#history) — jeder Batch einzeln")],
        chain: &[("app.js doUndo(batch)", "POST /api/undo {batch}"), ("zwerk_core::write::undo", "spielt die audit_log-Zeilen des Batches rückwärts ab — als neuer Batch"), ("SSE rows", "betroffene Entitäten laden neu")],
        src: &[("crates/zwerk-core/src/write.rs", "undo"), ("crates/zwerk-server/src/api.rs", "undo")],
        refs: &["platform:write-path"],
    },
    Concept {
        key: "ui:quickbar", name: "Schnellleiste", icon: "▭", group: "Geplant (ADR 0011)", kinds: &["Oberfläche", "Geplant"], adrs: &["0011"],
        stats: &[("Stand", "geplant — noch nicht gebaut"), ("Form", "2×8 Plätze, nur Navigationsziele")],
        how: &[("Idee", "feste Plätze für Ansichten/Datensätze, per Benutzer in user_prefs; mit der Pipette belegt")],
        chain: &[],
        src: &[],
        refs: &["ui:pipette", "ui:start"],
    },
    Concept {
        key: "ui:pipette", name: "Pipette (Q)", icon: "💧", group: "Geplant (ADR 0011)", kinds: &["Oberfläche", "Geplant"], adrs: &["0011"],
        stats: &[("Stand", "geplant — noch nicht gebaut"), ("Taste", "Q")],
        how: &[("Idee", "Q greift, was unter dem Mauszeiger liegt ({entity, id} …); das Ziel entscheidet, was passiert (Platz belegen, verknüpfen, @entity:id an Hermes)")],
        chain: &[("ui/wiki.js wikiRef(el)", "derselbe Auflöser wird der Pipette dienen: data-q-Nutzlasten sind schon vorbereitet")],
        src: &[],
        refs: &["ui:quickbar", "ui:wiki"],
    },
    Concept {
        key: "platform:write-path", name: "Schreibweg", icon: "✎", group: "Daten", kinds: &["Plattform", "Architektur"], adrs: &["0001", "0009"],
        stats: &[("Tür", "zwerk_core::write (einzige)"), ("Einheit", "Batch = Transaktion = ein Rückgängig-Schritt"), ("Konflikt", "veraltete version → Conflict → HTTP 409")],
        how: &[("Regel", "Geschäftsdaten nie direkt per SQL ändern — immer über zwerk_core::write (oder sale.rs)")],
        chain: &[("Oberfläche", "app.js saveField() → PATCH /api/rows/{entity}/{id} {version, changes}"), ("Route", "api.rs patch_row (auth_mw: Cookie zw + Header x-csrf)"), ("Schreibtür", "zwerk_core::write::update → new_batch + update_in (Version prüfen, Werte normalisieren)"), ("Audit", "audit_log: eine Zeile je geändertem Feld (old/new, actor, batch_id)"), ("SSE", "emit → {kind:\"rows\", entity, ids, actor, batch} an /api/events (+ related_emit)"), ("Andere Tabs", "app.js sse() → load(true) der offenen Ansicht"), ("Rückgängig", "POST /api/undo {batch} → write::undo")],
        src: &[("crates/zwerk-core/src/write.rs", "new_batch · update_in · create_in · set_trashed · undo"), ("crates/zwerk-server/src/api.rs", "patch_row · create_row · trash · undo · emit")],
        refs: &["platform:sse", "platform:database", "ui:undo", "platform:mcp"],
    },
    Concept {
        key: "platform:sse", name: "Live-Aktualisierung (SSE)", icon: "📡", group: "Daten", kinds: &["Plattform"], adrs: &[],
        stats: &[("Endpunkt", "GET /api/events"), ("Ereignisse", "rows · views")],
        how: &[("Wirkung", "eine Änderung in einem Tab erscheint in allen anderen offenen Tabs/Fenstern")],
        chain: &[("zwerk_core::module::emit", "broadcast-Kanal im Server-Prozess (AppState.events)"), ("api.rs events()", "Server-Sent Events je verbundenem Tab"), ("app.js sse()", "rows → Ansicht neu laden (150 ms entprellt), offene Detailseite eines anderen Autors neu laden"), ("Grenze", "zwerk-mcp ist ein eigener Prozess ohne Broadcast: MCP-Schreibzugriffe lösen KEIN SSE aus — offene Tabs zeigen sie erst beim nächsten Laden")],
        src: &[("crates/zwerk-core/src/module.rs", "emit"), ("crates/zwerk-server/src/api.rs", "events · related_emit")],
        refs: &["platform:write-path", "platform:mcp"],
    },
    Concept {
        key: "platform:database", name: "Datenbank", icon: "🗄", group: "Daten", kinds: &["Plattform"], adrs: &["0001"],
        stats: &[("Engine", "SQLite, WAL"), ("Datei", "data/zwerk.db"), ("Verbindungen", "1 Schreiber (BEGIN IMMEDIATE, busy_timeout 5 s) + 4 Leser")],
        how: &[("Sicherung", "nie zwerk.db ohne -wal kopieren; Backup-API benutzen (Betrieb)")],
        chain: &[("zwerk_core::Db::write", "Schreiber hinter einem Mutex — Server und zwerk-mcp schreiben beide"), ("zwerk_core::Db::read", "4 Lese-Verbindungen reihum"), ("Migrationen", "eingebettetes SQL, _migrations(module, name); Module bringen eigene")],
        src: &[("crates/zwerk-core/src/lib.rs", "Db · migrate · migrate_module")],
        refs: &["platform:write-path", "platform:deploy"],
    },
    Concept {
        key: "platform:mcp", name: "MCP-Server (zwerk-mcp)", icon: "🔌", group: "Zugänge", kinds: &["Plattform", "MCP"], adrs: &["0006"],
        stats: &[("Transport", "stdio, JSON-RPC 2.0 (kein Netz)"), ("Rollen", "reader (Standard) · writer"), ("Env", "ZWERK_MCP_ROLE · ZWERK_MCP_ACTOR · ZWERK_DATA · ZWERK_DB")],
        how: &[("Aus Hermes", "Werkzeuge heißen mcp__zwerk__<name>"), ("Erst lesen", "list_databases zeigt Felder und Optionen")],
        chain: &[("Hermes", "startet zwerk-mcp als Kindprozess"), ("tools/list", "core_tools() + mcp_tools() der verlinkten Module; writer-Werkzeuge nur mit Rolle writer"), ("tools/call → Server::call", "Rolle prüfen, Werkzeug ausführen"), ("zwerk_core::write / sale", "gleiche Versionsprüfung, Audit, Batches wie die Oberfläche"), ("kein SSE", "eigener Prozess ohne Broadcast — offene Tabs sehen MCP-Änderungen erst beim Neuladen")],
        src: &[("crates/zwerk-mcp/src/lib.rs", "core_tools · all_tools · Server::handle"), ("crates/zwerk-mcp/src/main.rs", "stdio-Schleife")],
        refs: &["platform:write-path", "platform:sse"],
    },
    Concept {
        key: "platform:modules", name: "Module", icon: "🧩", group: "Bauen", kinds: &["Plattform", "Vertrag"], adrs: &["0006"],
        stats: &[("Vertrag", "zwerk_core::module::Module"), ("Einschalten", "Cargo-Feature in zwerk-server (+ zwerk-mcp für Werkzeuge)")],
        how: &[("Neues Modul", "templates/module/ kopieren; an 3 Stellen verdrahten (Cargo.toml, zwerk-server/Cargo.toml, main.rs modules())")],
        chain: &[("main.rs modules()", "Liste aus Cargo-Features"), ("init_modules", "Migrationen je Modul (_migrations)"), ("Module::routes", "unter /api/m/<id> verschachtelt, gleiche Auth/CSRF"), ("/api/meta", "row_actions + job_kinds als Daten an die Oberfläche"), ("/modules.js", "ui_js() aller Module, zusammengefügt"), ("zwerk-mcp all_tools()", "mcp_tools() der dort verlinkten Module")],
        src: &[("crates/zwerk-core/src/module.rs", "Module · RowAction · JobKind · McpTool"), ("crates/zwerk-server/src/main.rs", "modules · init_modules")],
        refs: &["platform:mcp", "platform:jobs"],
    },
    Concept {
        key: "platform:jobs", name: "Jobs", icon: "⚙", group: "Bauen", kinds: &["Plattform"], adrs: &["0006"],
        stats: &[("Start", "Aktion vom Typ Job oder MCP"), ("Neustart", "beendet laufende Jobs")],
        how: &[("Vor jedem Neustart", "grep -l '\"status\":\"running\"' data/jobs/*.json — Treffer = warten")],
        chain: &[("RowAction kind Job", "Knopf → Modul-UI-Handler → Modul-Route"), ("Modul-Worker", "läuft im Server-Prozess, schreibt über zwerk_core::write"), ("Status", "Mapping: data/jobs/<id>.json; beim Serverstart werden hängende „running“ als unterbrochen markiert")],
        src: &[("crates/zwerk-core/src/module.rs", "JobKind")],
        refs: &["platform:modules", "platform:deploy"],
    },
    Concept {
        key: "platform:auth", name: "Anmeldung & Sicherheit", icon: "🔐", group: "Zugänge", kinds: &["Plattform"], adrs: &["0004", "0003"],
        stats: &[("Passwort", "argon2id"), ("Sitzung", "Cookie zw (HttpOnly, SameSite=Lax), nur SHA-256 gespeichert"), ("CSRF", "Header x-csrf bei jedem Nicht-GET"), ("Netz", "127.0.0.1; außen nur über tailscale serve")],
        how: &[("Benutzer anlegen", "zwerk-server user <name> --password …")],
        chain: &[("api.rs auth_mw", "öffentliche Pfade (/health, /login, /app.js, /wiki.js …) frei; sonst Cookie + CSRF"), ("security_headers", "CSP script-src 'self' (kein Inline-JS), nosniff, X-Frame-Options")],
        src: &[("crates/zwerk-server/src/api.rs", "auth_mw · security_headers · login")],
        refs: &["platform:deploy"],
    },
    Concept {
        key: "platform:docs", name: "Dokumentation (ZWERK_DOC)", icon: "📚", group: "Bauen", kinds: &["Plattform", "Wiki"], adrs: &["0014"],
        stats: &[("Ort", "ZWERK_DOC, sonst ~/cmd-center/projects/zwerk-doc"), ("Gelesen", "zur Laufzeit, je Anfrage — ohne Deploy")],
        how: &[("Prosa an einen Eintrag hängen", "Zeile <!-- wiki:<key> --> über eine Überschrift in einer Doc-Datei"), ("Modul", "Einleitung von modules/<id>.md"), ("Anleitung", "guides/<nn>-<slug>.md mit verified: <Version>")],
        chain: &[("Docs::load", "liest modules/, platform/, zwerk/, decisions/, glossary.md, guides/"), ("wiki_docs::render", "Markdown → bereinigtes HTML; [[wiki:…]] → Slot, [[open:…]] → Ausprobieren")],
        src: &[("crates/zwerk-core/src/wiki_docs.rs", "Docs · render · plain")],
        refs: &["ui:wiki"],
    },
    Concept {
        key: "platform:deploy", name: "Deploy & Betrieb", icon: "🚀", group: "Betrieb", kinds: &["Plattform", "Betrieb"], adrs: &[],
        stats: &[("Dienst", "systemd --user zwerk.service, Port 8797"), ("Binärdatei", "data/bin/zwerk-server (Kopie)"), ("Prüfen", "curl -s 127.0.0.1:8797/health")],
        how: &[("Bauen", "cargo build --release"), ("Tauschen", "target/release/zwerk-server → data/bin/zwerk-server (cp + mv), zwerk-mcp ebenso"), ("Neustart", "erst laufende Jobs prüfen, dann systemctl --user restart zwerk.service"), ("Testen vorher", "Sandbox auf :8899 mit einer DB-Kopie")],
        chain: &[("cargo build --release", "default-members: Server-Crates, nie die Desktop-App"), ("data/bin/", "laufender Dienst nutzt eine Kopie — Bauen tauscht nichts unter ihm"), ("/health", "{ok, app, version}")],
        src: &[],
        refs: &["platform:jobs", "platform:database"],
    },
];

pub fn concept(key: &str) -> Option<&'static Concept> {
    CONCEPTS.iter().find(|c| c.key == key)
}

/// `ADR 0011` / `ADR-0011` / `adr:0011` mentions in a text → the numbers, in order, once each.
fn adr_mentions(md: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let b = md.as_bytes();
    for (i, _) in md.match_indices("ADR") {
        let j = i + 3;
        let k = if b.get(j).is_some_and(|c| *c == b' ' || *c == b'-') { j + 1 } else { continue };
        if k + 4 <= b.len() && b[k..k + 4].iter().all(u8::is_ascii_digit) && !b.get(k + 4).is_some_and(u8::is_ascii_digit) {
            let n = md[k..k + 4].to_string();
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

fn prose_item(src: &str, html: String, md: &str, lang: crate::wiki_i18n::Lang) -> Value {
    json!({"name": src, "html": html, "md": wiki_docs::plain(md, lang)})
}

impl Wiki {
    fn has(&self, key: &str) -> bool {
        self.index().iter().any(|e| e.key == key)
    }

    fn concept_page(&self, c: &Concept) -> Value {
        let mut stats: Vec<Value> = c.stats.iter().map(|(l, v)| stat(l, *v)).collect();
        if !c.adrs.is_empty() {
            stats.push(stat("Entscheidungen", c.adrs.iter().map(|a| format!("ADR {a}")).collect::<Vec<_>>().join(", ")));
        }
        let mut s = Sections::new();
        s.1 = self.lang;
        for (w, h) in c.how {
            s.add("anleitung", line(*w, Some(h.to_string())));
        }
        for (f, w) in c.src {
            s.add("gebaut_in", deep(line(*f, Some(w.to_string()))));
        }
        for r in c.refs.iter().filter(|r| self.has(r)) {
            let (icon, name) = self.index().into_iter().find(|e| e.key == *r).map(|e| (e.icon, e.name)).unwrap_or_default();
            s.add("verwendet_in", slot(*r, name, &icon, None));
        }
        json!({"kind": c.key.split(':').next().unwrap_or("ui"), "kinds": c.kinds, "name": c.name, "icon": c.icon, "stats": stats, "sections": s.json()})
    }

    fn adr_page(&self, a: &wiki_docs::Adr) -> Value {
        let stats = vec![stat("Nummer", a.num.as_str()), stat("Status", a.status.as_str()), stat("Stand", if a.archived { "umgesetzt (Archiv)" } else { "offen / in Arbeit" }), deep_stat("Datei", a.file.as_str())];
        let mut s = Sections::new();
        s.1 = self.lang;
        for c in CONCEPTS.iter().filter(|c| c.adrs.contains(&a.num.as_str())) {
            s.add("verwendet_in", slot(c.key, c.name, c.icon, Some("geprägt von dieser Entscheidung".into())));
        }
        json!({"kind": "adr", "kinds": ["Entscheidung"], "name": format!("ADR {} — {}", a.num, a.title), "icon": "⚖", "stats": stats, "sections": s.json()})
    }

    fn term_page(&self, t: &wiki_docs::Term) -> Value {
        let mut s = Sections::new();
        s.1 = self.lang;
        // a term that names a registry entity or a concept links there
        // the term's name words + every `code` span of its meaning that is an entity key
        let low = t.name.to_lowercase().replace('`', "");
        let mut words: Vec<String> = low.split(|c: char| !c.is_alphanumeric() && c != '_').map(str::to_string).collect();
        words.extend(t.md.split('`').skip(1).step_by(2).flat_map(|c| c.split([',', ' ']).map(|w| w.trim().to_string()).collect::<Vec<_>>()));
        for e in &registry().entities {
            if words.iter().any(|w| w == e.key) {
                s.add("verwendet_in", slot(format!("entity:{}", e.key), e.label, e.icon, None));
            }
        }
        let stats = vec![stat("Begriff", t.name.replace('`', "")), stat("Gruppe", t.group.as_str())];
        json!({"kind": "term", "kinds": ["Begriff"], "name": t.name.replace('`', ""), "icon": "📖", "stats": stats, "sections": s.json()})
    }

    fn guide_page(&self, g: &wiki_docs::Guide) -> Value {
        let mut stats = vec![stat("Anleitung", format!("{} von {}", g.n, self.docs.guides.len()))];
        if !g.verified.is_empty() {
            stats.push(stat("Geprüft mit", format!("zwerk {}", g.verified)));
        }
        stats.push(deep_stat("Datei", g.file.as_str()));
        let mut s = Sections::new();
        s.1 = self.lang;
        let idx = self.index();
        let names: HashMap<&str, (&str, &str)> = idx.iter().map(|e| (e.key.as_str(), (e.icon.as_str(), e.name.as_str()))).collect();
        let name_of = |k: &str| names.get(k).map(|(i, n)| (i.to_string(), n.to_string()));
        s.add("anleitung", prose_item(&g.file, wiki_docs::render(&g.md, &name_of, self.lang), &g.md, self.lang));
        // neighbours: previous / next guide
        if let Some(p) = self.docs.guides.iter().rev().find(|x| x.n < g.n) {
            s.add("andere_wege", slot(format!("guide:{}", p.slug), format!("{}. {}", p.n, p.title), "📘", Some(tr(self.lang, "previous").into())));
        }
        if let Some(n) = self.docs.guides.iter().find(|x| x.n > g.n) {
            s.add("andere_wege", slot(format!("guide:{}", n.slug), format!("{}. {}", n.n, n.title), "📘", Some(tr(self.lang, "next").into())));
        }
        json!({"kind": "guide", "kinds": ["Anleitung"], "name": format!("{}. {}", g.n, g.title), "icon": "📘", "stats": stats, "sections": s.json(), "verified": g.verified})
    }

    /// Hintergrund: the authored prose of a key + slots to the ADRs it names (or that shaped a concept).
    fn hintergrund(&self, key: &str, kind: &str, name_of: &dyn Fn(&str) -> Option<(String, String)>) -> Vec<Value> {
        let mut items = vec![];
        let mut text = String::new();
        let mut push = |src: &str, md: &str, items: &mut Vec<Value>| {
            if !md.trim().is_empty() {
                text.push_str(md);
                text.push('\n');
                items.push(prose_item(src, wiki_docs::render(md, name_of, self.lang), md, self.lang));
            }
        };
        match kind {
            "adr" => {
                if let Some(a) = self.docs.adr(key.trim_start_matches("adr:")) {
                    push(&a.file, &a.md, &mut items);
                }
            }
            "term" => {
                if let Some(t) = self.docs.term(key.trim_start_matches("term:")) {
                    push("glossary.md", &t.md, &mut items);
                }
            }
            "guide" => {}
            _ => {
                for (src, md) in self.docs.prose_of(key) {
                    push(&src, &md, &mut items);
                }
            }
        }
        let mut adrs: Vec<String> = concept(key).map(|c| c.adrs.iter().map(|a| a.to_string()).collect()).unwrap_or_default();
        for n in adr_mentions(&text) {
            if !adrs.contains(&n) {
                adrs.push(n);
            }
        }
        for n in adrs {
            if kind == "adr" && key == format!("adr:{n}") {
                continue;
            }
            if let Some(a) = self.docs.adr(&n) {
                items.push(slot(format!("adr:{n}"), format!("ADR {n} — {}", a.title), "⚖", Some("Entscheidung".into())));
            }
        }
        items
    }

    /// Architektur (Tiefe only): the request path of this entry as a chain of slots.
    fn architektur(&self, key: &str, kind: &str, rest: &str) -> Vec<Value> {
        let step = |n: usize, at: &str, what: String| deep(line(format!("{n} · {at}"), Some(what)));
        let mut v = vec![];
        let reg = registry();
        match kind {
            "field" | "rel" => {
                let Some((ek, fk)) = rest.split_once('.') else { return v };
                let Some(f) = reg.get(ek).and_then(|e| e.field(fk)) else { return v };
                if f.editable {
                    v.push(step(1, "Oberfläche", format!("app.js saveField() → PATCH /api/rows/{ek}/<id> {{version, changes: {{{fk}: …}}}}")));
                    v.push(step(2, "Route", "api.rs patch_row (Cookie + x-csrf)".into()));
                    v.push(step(3, "Schreibtür", format!("zwerk_core::write::update → update_in normalisiert „{}“ und prüft version", kind_name(f.kind))));
                    v.push(step(4, "Audit", format!("audit_log (entity {ek}, field {fk}, old/new, batch_id)")));
                    v.push(step(5, "SSE", format!("emit → {{kind:\"rows\", entity:\"{ek}\", ids, actor, batch}}")));
                    v.push(step(6, "Andere Tabs", "app.js sse() → load(true)".into()));
                    v.push(deep(slot("platform:write-path", "Schreibweg", "✎", Some("ganze Kette".into()))));
                } else {
                    v.push(step(1, "Oberfläche", "app.js load() → POST /api/query".into()));
                    v.push(step(2, "Abfrage", if f.computed { format!("query.rs Query::build: SELECT … ({}) AS {fk}", f.expr) } else { format!("query.rs Query::build liest {}", f.col.unwrap_or(fk)) }));
                    v.push(step(3, "Schreiben", if f.computed { "nie — berechnet bei jedem Lesen".into() } else { "nur automatisch (zwerk_core::write)".into() }));
                }
            }
            "entity" => {
                let Some(e) = reg.get(rest) else { return v };
                v.push(step(1, "Lesen", format!("app.js load() → POST /api/query {{entity:\"{}\", config}} → Query::build → SELECT … FROM {} t", e.key, e.table)));
                v.push(step(2, "Anlegen", format!("POST /api/rows/{} → api.rs create_row → write::create", e.key)));
                v.push(step(3, "Ändern", format!("PATCH /api/rows/{}/<id> → write::update", e.key)));
                v.push(step(4, "Löschen", format!("POST /api/trash/{} → write::set_trashed (deleted_at)", e.key)));
                v.push(step(5, "Live", "jede Änderung: audit_log + SSE rows".into()));
                v.push(deep(slot("platform:write-path", "Schreibweg", "✎", None)));
            }
            "action" => {
                let Some((mid, aid)) = rest.split_once('.') else { return v };
                let Some(a) = self.module(mid).and_then(|m| m.actions.iter().find(|a| a.id == aid)) else { return v };
                v.push(step(1, "Daten", format!("/api/meta liefert die RowAction {mid}.{aid} (Rust, Modul {mid})")));
                v.push(step(2, "Knopf", format!("app.js actionButtons() → <button data-act=\"{mid}.{aid}\">")));
                v.push(step(3, "Handler", format!("zw.modules['{mid}'].actions['{aid}'] im Modul-Skript (/modules.js)")));
                v.push(step(4, "Ziel", match a.kind {
                    ActionKind::Job => format!("Job {} des Moduls (Modul-Route unter /api/m/{mid}/…)", a.target),
                    ActionKind::Route => format!("POST /api/m/{mid}/{}", a.target.trim_start_matches('/')),
                    ActionKind::Ui => format!("nur Oberfläche ({})", a.target),
                }));
                v.push(deep(slot("platform:modules", "Module", "🧩", None)));
            }
            "job" => {
                let Some((mid, jk)) = rest.split_once('.') else { return v };
                v.push(step(1, "Start", format!("POST /api/m/{mid}/jobs {{kind:\"{jk}\", ids}} (Aktion oder MCP)")));
                v.push(step(2, "Worker", "im Server-Prozess; schreibt über zwerk_core::write".into()));
                v.push(deep(slot("platform:jobs", "Jobs", "⚙", None)));
            }
            "mcp" => {
                let Some(t) = self.tool(rest) else { return v };
                v.push(step(1, "Hermes", format!("mcp__zwerk__{} → zwerk-mcp (stdio JSON-RPC tools/call)", t.name)));
                v.push(step(2, "Rolle", if t.writer { "Server::call: nur mit ZWERK_MCP_ROLE=writer".into() } else { "Server::call: reader genügt".into() }));
                v.push(step(3, "Handler", if t.module == crate::CORE { format!("zwerk-mcp core_tools() → {}", t.name) } else { format!("Module::mcp_tools() von {}", t.module) }));
                if t.writer {
                    v.push(step(4, "Schreiben", "zwerk_core::write / sale → audit_log unter dem MCP-Actor".into()));
                    v.push(step(5, "Kein SSE", "eigener Prozess ohne Broadcast: offene Tabs sehen es beim nächsten Laden".into()));
                }
                v.push(deep(slot("platform:mcp", "MCP-Server (zwerk-mcp)", "🔌", None)));
            }
            "module" => {
                v.push(step(1, "Einschalten", "zwerk-server main.rs modules() (Cargo-Feature)".into()));
                v.push(step(2, "Migrationen", format!("init_modules → _migrations(module = \"{rest}\")")));
                v.push(step(3, "Routen", if rest == crate::CORE { "Kern-REST /api/…".into() } else { format!("/api/m/{rest}/… (gleiche Auth/CSRF)") }));
                v.push(step(4, "Oberfläche", "/api/meta (Aktionen, Jobs) + /modules.js".into()));
                v.push(deep(slot("platform:modules", "Module", "🧩", None)));
            }
            "ui" | "platform" => {
                if let Some(c) = concept(key) {
                    for (i, (at, what)) in c.chain.iter().enumerate() {
                        v.push(step(i + 1, at, what.to_string()));
                    }
                }
            }
            _ => {}
        }
        v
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

    fn docs_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("zwwiki-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["modules", "platform", "decisions/archive", "guides"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("modules/fake.md"), "# Module fake\n\nFake does things (ADR 0006).\n\n<!-- wiki:action:fake.go -->\n### Go\nStarts [[wiki:job:fake.go-job]].\n").unwrap();
        std::fs::write(dir.join("platform/architecture.md"), "# A\n<!-- wiki:platform:sse -->\n## SSE\nRows <script>x</script>.\n").unwrap();
        std::fs::write(dir.join("decisions/archive/0006-modules.md"), "# ADR 0006 — Modules\n\nStatus: accepted\n\nBricks.\n").unwrap();
        std::fs::write(dir.join("decisions/0011-quickbar.md"), "# ADR 0011 — Quickbar\n\nStatus: proposed\n\nQ.\n").unwrap();
        std::fs::write(dir.join("glossary.md"), "## Data\n\n| Term | Meaning |\n|---|---|\n| **entity** | One of the `products` tables. |\n").unwrap();
        std::fs::write(dir.join("guides/01-start.md"), "---\ntitle: Start\nverified: 0.11.0\n---\n# Start\n\n## Erster Schritt\nÖffne [[wiki:entity:products]] und [[open:e=products]].\n\n> [!tip]\n> Alt tippen.\n").unwrap();
        std::fs::write(dir.join("guides/02-mehr.md"), "# Mehr\n\n## Weiter\n[[wiki:platform:sse]]\n").unwrap();
        dir
    }

    #[test]
    fn prose_kinds_and_back_links() {
        let dir = docs_dir();
        let w = wiki().with_docs(Docs::load(&dir));
        let c = db();
        let keys = w.keys();
        assert_eq!(&keys[..2], ["guide:start", "guide:mehr"], "guides lead, in order");
        for k in ["adr:0006", "adr:0011", "term:entity", "ui:alt-view", "ui:pipette", "platform:write-path", "platform:sse"] {
            assert!(keys.contains(&k.to_string()), "{k}");
        }
        // every key (incl. the new kinds) builds, no dead ref
        for k in &keys {
            let p = w.page(Some(&c), k, None).unwrap().unwrap_or_else(|| panic!("no page for {k}"));
            for s in p["sections"].as_array().unwrap() {
                for it in s["items"].as_array().unwrap() {
                    if let Some(r) = it["ref"].as_str() {
                        assert!(w.page(None, r, None).unwrap().is_some(), "dead ref {r} on {k}");
                    }
                }
            }
        }
        let sec = |p: &Value, id: &str| p["sections"].as_array().unwrap().iter().find(|s| s["id"] == id).cloned();
        // module lead → Hintergrund, its ADR mention → slot
        let m = w.page(None, "module:fake", None).unwrap().unwrap();
        let bg = sec(&m, "hintergrund").expect("hintergrund");
        assert!(bg["items"][0]["html"].as_str().unwrap().contains("Fake does things"));
        assert!(bg.to_string().contains("\"ref\":\"adr:0006\""));
        // marker prose with a wiki link renders as a slot link; sanitised
        let a = w.page(None, "action:fake.go", None).unwrap().unwrap();
        assert!(sec(&a, "hintergrund").unwrap().to_string().contains("data-wiki=\\\"job:fake.go-job\\\""));
        let sse = w.page(None, "platform:sse", None).unwrap().unwrap();
        let h = sec(&sse, "hintergrund").unwrap()["items"][0]["html"].as_str().unwrap().to_string();
        assert!(!h.contains("<script") && h.contains("&lt;script&gt;"), "{h}");
        // Architektur = deep only, chain matches the concept table
        let arch = sec(&sse, "architektur").unwrap();
        assert!(arch["items"].as_array().unwrap().iter().all(|i| i["deep"] == true));
        assert!(arch.to_string().contains("zwerk-mcp ist ein eigener Prozess ohne Broadcast"));
        let f = w.page(None, "field:products.price", None).unwrap().unwrap();
        assert!(sec(&f, "architektur").unwrap().to_string().contains("PATCH /api/rows/products/<id>"));
        // Erwähnt in: back-links from guide steps
        let e = w.page(None, "entity:products", None).unwrap().unwrap();
        let ein = sec(&e, "erwaehnt_in").expect("erwaehnt_in");
        assert_eq!(ein["items"][0]["ref"], "guide:start");
        assert_eq!(ein["items"][0]["note"], "Erster Schritt");
        // guide page: rendered body, verified, neighbours
        let g = w.page(None, "guide:start", None).unwrap().unwrap();
        assert!(g["stats"].to_string().contains("zwerk 0.11.0"));
        let body = sec(&g, "anleitung").unwrap()["items"][0]["html"].as_str().unwrap().to_string();
        assert!(body.contains("data-wiki=\"entity:products\"") && body.contains("data-open=\"#e=products\"") && body.contains("markdown-alert-tip"), "{body}");
        assert_eq!(sec(&g, "andere_wege").unwrap()["items"][0]["ref"], "guide:mehr");
        // adr + term pages carry their prose
        assert!(sec(&w.page(None, "adr:0006", None).unwrap().unwrap(), "hintergrund").unwrap().to_string().contains("Bricks"));
        let t = w.page(None, "term:entity", None).unwrap().unwrap();
        assert!(sec(&t, "hintergrund").is_some() && sec(&t, "verwendet_in").unwrap().to_string().contains("entity:products"));
        // addresses for [[open:]]
        assert!(w.address_ok("e=products&v=3") && w.address_ok("#start") && w.address_ok("wiki=entity:products"));
        assert!(!w.address_ok("e=nope") && !w.address_ok("foo=1") && !w.address_ok("wiki=entity:nope"));
        // no docs = facts only, never an error
        assert!(w.page(None, "adr:9999", None).unwrap().is_none());
        assert!(wiki().page(None, "platform:sse", None).unwrap().unwrap()["sections"].to_string().find("hintergrund").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn english_by_default_german_with_lang_de() {
        let c = db();
        let en = wiki().page(Some(&c), "entity:products", None).unwrap().unwrap();
        assert_eq!(en["sections"][0]["title"], "Components");
        let de = wiki().with_lang(Lang::De).page(Some(&c), "entity:products", None).unwrap().unwrap();
        assert_eq!(de["sections"][0]["title"], "Bestandteile");
        assert_eq!(categories(Lang::En)[0].label, "Guides");
        assert_eq!(categories(Lang::De)[0].label, "Anleitungen");
        // guides: de dir first, English fallback, same keys
        let dir = docs_dir();
        std::fs::create_dir_all(dir.join("guides/de")).unwrap();
        std::fs::write(dir.join("guides/de/01-start.md"), "---\ntitle: Anfang\n---\n# Anfang\n\n## Schritt\n[[wiki:entity:products]]\n").unwrap();
        let wd = wiki().with_lang(Lang::De).with_docs(Docs::load_lang(&dir, Lang::De));
        assert_eq!(wd.docs.guide("start").unwrap().title, "Anfang");
        assert_eq!(wd.docs.guide("mehr").unwrap().title, "Mehr", "fallback to English");
        assert_eq!(wiki().with_docs(Docs::load(&dir)).docs.guide("start").unwrap().title, "Start");
        assert!(wd.dead_links().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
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
