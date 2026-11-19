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
use crate::wiki_i18n::{fill, tr_soft, Lang, tr};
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

fn kind_name(k: Kind, lang: Lang) -> &'static str {
    match k {
        Kind::Title => tr(lang, "Title"),
        Kind::Text => tr(lang, "Text"),
        Kind::Number => tr(lang, "Number"),
        Kind::Money => tr(lang, "Amount (€)"),
        Kind::Select => tr(lang, "Select"),
        Kind::Multi => tr(lang, "Multi-select"),
        Kind::Status => tr(lang, "Status"),
        Kind::Checkbox => tr(lang, "Checkbox"),
        Kind::Date => tr(lang, "Date"),
        Kind::Email => tr(lang, "Email"),
        Kind::Phone => tr(lang, "Phone"),
        Kind::Url => tr(lang, "URL"),
        Kind::AutoId => tr(lang, "Running no."),
        Kind::Created => tr(lang, "Created (automatic)"),
        Kind::Edited => tr(lang, "Edited (automatic)"),
        Kind::Relation => tr(lang, "Relation"),
        Kind::Image => tr(lang, "Image"),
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

fn module_name(id: &str, lang: Lang) -> &str {
    if id == crate::CORE { tr(lang, "Zeitwerk (core)") } else { id }
}

/// Plain display text of a field value (what the UI shows, minus chips).
pub fn value_text(f: &Field, v: &Value, lang: Lang) -> String {
    match v {
        Value::Null => "—".into(),
        Value::Bool(b) => (if *b { tr(lang, "Yes") } else { tr(lang, "No") }).into(),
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
        Value::Number(n) if f.kind == Kind::Checkbox => (if n.as_i64() == Some(0) { tr(lang, "No") } else { tr(lang, "Yes") }).into(),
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
            stat(tr(self.lang, "Key"), e.key),
            stat(tr(self.lang, "Singular"), e.singular),
            stat(tr(self.lang, "Fields"), fill(tr(self.lang, "{0} ({1} computed)"), &[&e.fields.len(), &n_comp])),
            stat(tr(self.lang, "Title field"), e.title_field),
            stat(tr(self.lang, "Module"), module_name(mid, self.lang)),
            deep_stat(tr(self.lang, "Table"), e.table),
        ];
        if let Some((it, own)) = crate::schema::image_table(e.key).filter(|_| e.has_images) {
            stats.push(stat(tr(self.lang, "Images"), tr(self.lang, "yes (image strip)")));
            stats.push(deep_stat(tr(self.lang, "Image table"), format!("{it}.{own}")));
        }
        let mut s = Sections::new();
        s.1 = self.lang;
        for f in &e.fields {
            let mut it = slot(format!("field:{}.{}", e.key, f.key), f.label, field_icon(f), Some(format!("{}{}", kind_name(f.kind, self.lang), if f.computed { tr(self.lang, " · computed") } else { "" })));
            if row.is_some() {
                it["value"] = json!(value_text(f, &vals[f.key], self.lang));
            }
            s.add("bestandteile", it);
        }
        s.add("gebaut_in", slot(format!("module:{mid}"), self.module(mid).map(|m| m.label).unwrap_or(mid), "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src/schema.rs", crate_of(mid)), Some(tr(self.lang, "Registry: entity + fields").into()))));
        // incoming relations: fields of any entity that point here
        for o in &reg.entities {
            for f in o.fields.iter().filter(|f| f.rel.as_ref().is_some_and(|r| r.target == e.key)) {
                s.add("verwendet_in", slot(format!("rel:{}.{}", o.key, f.key), format!("{} · {}", o.label, f.label), "⇄", Some(tr(self.lang, "relation to here").into())));
            }
        }
        for m in &self.mods {
            for (id, acts) in self.action_groups(m) {
                if acts.iter().any(|a| a.entity == e.key) {
                    let a = acts[0];
                    s.add("verwendet_in", slot(format!("action:{}.{id}", m.id), action_name(a), if a.icon.is_empty() { "⚡" } else { a.icon }, Some(fill(tr(self.lang, "Action · {0}"), &[&m.label]))));
                }
            }
        }
        let tools = self.tools_for_entity(e.key);
        for t in &tools {
            s.add("verwendet_in", slot(format!("mcp:{}", t.name), t.name, if t.writer { "✎" } else { "🔌" }, Some(tr(self.lang, if t.writer { "MCP · writing" } else { "MCP · reading" }).into())));
        }
        s.add("andere_wege", line(tr(self.lang, "UI"), Some(fill(tr(self.lang, "Sidebar → {0} {1} (table, gallery, list, board) · detail page per record"), &[&e.icon, &e.label]))));
        if !tools.is_empty() {
            s.add("andere_wege", line(tr(self.lang, "MCP (Hermes)"), Some(tools.iter().map(|t| t.name).collect::<Vec<_>>().join(", "))));
        }
        s.add("rueckgaengig", line(tr(self.lang, "Every change = one audit batch"), Some(tr(self.lang, "Undo (Ctrl/⌘+Z) reverts the last batch (zwerk_core::write::undo)").into())));
        s.add("rueckgaengig", line(tr(self.lang, "Delete = trash"), Some(tr(self.lang, "deleted_at is set; restore from the trash (write::set_trashed)").into())));
        let id_ex = record.unwrap_or(1);
        if self.tool("get").is_some() {
            s.add("mcp", code(tr(self.lang, if record.is_some() { "Read this record" } else { "Read a record (example id)" }), call("get", json!({"database": e.key, "id": id_ex}))));
        }
        if self.tool("find").is_some() {
            s.add("mcp", code(tr(self.lang, "Search"), call("find", json!({"database": e.key, "query": "…", "limit": 10}))));
        }
        if let (Some(r), Some(_)) = (&row, self.tool("history")) {
            let _ = r;
            s.add("mcp", code(tr(self.lang, "History of this record"), call("history", json!({"database": e.key, "id": id_ex, "limit": 10}))));
        }
        Ok(self.wrap("entity", vec![tr(self.lang, "Entity"), tr(self.lang, "Table"), "MCP"], e.label, e.icon, stats, s, e, row))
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
            stat(tr(self.lang, "Key"), format!("{}.{}", e.key, f.key)),
            stat(tr(self.lang, "Type"), kind_name(f.kind, self.lang)),
            stat(tr(self.lang, "Editable"), tr(self.lang, if f.editable { "yes" } else { "no" })),
            stat(tr(self.lang, "Origin"), tr(self.lang, if f.computed { "computed (formula)" } else if f.col.is_some() { "stored (column)" } else { "automatic" })),
        ];
        if let Some(g) = f.group {
            stats.push(stat(tr(self.lang, "Section"), g));
        }
        if let Some(p) = f.prefix {
            stats.push(stat(tr(self.lang, "Prefix"), p));
        }
        stats.push(deep_stat("Kind (API)", kind_key(f.kind)));
        if let Some(cl) = f.col {
            stats.push(deep_stat(tr(self.lang, "Column"), format!("{}.{}", e.table, cl)));
        }
        if let Some(r) = &row {
            let v = &r["values"][f.key];
            stats.insert(0, stat(tr(self.lang, "Value (this record)"), value_text(f, v, self.lang)));
        }
        let mut s = Sections::new();
        s.1 = self.lang;
        s.add("bestandteile", slot(format!("entity:{}", e.key), e.label, e.icon, Some(tr(self.lang, "Entity").into())));
        if let Some(rel) = &f.rel {
            if let Some(t) = registry().get(rel.target) {
                s.add("bestandteile", slot(format!("entity:{}", t.key), t.label, t.icon, Some(tr(self.lang, if rel.many { "Target · many" } else { "Target · one" }).into())));
            }
            s.add("bestandteile", slot(format!("rel:{}.{}", e.key, f.key), format!("{} → {}", e.singular, rel.target), "⇄", Some(tr(self.lang, "Relation").into())));
        }
        if let Some((se, sf)) = f.options_from {
            s.add("bestandteile", slot(format!("field:{se}.{sf}"), format!("{se}.{sf}"), "◉", Some(tr(self.lang, "Options come from there").into())));
        }
        if matches!(f.kind, Kind::Select | Kind::Status | Kind::Multi) {
            if let Some(c) = c {
                let opts = crate::load_options(c)?;
                let k = f.options_from.map(|(a, b)| format!("{a}.{b}")).unwrap_or_else(|| format!("{}.{}", e.key, f.key));
                if let Some(list) = opts.get(&k) {
                    let names: Vec<&str> = list.iter().map(|o| o.name.as_str()).collect();
                    s.add("bestandteile", line(fill(tr(self.lang, "Options ({0})"), &[&names.len()]), Some(names.join(" · "))));
                }
            }
        }
        if f.computed {
            s.add("bestandteile", deep(code(tr(self.lang, "Formula (SQL over row t)"), f.expr.clone())));
        }
        s.add("gebaut_in", slot(format!("module:{mid}"), self.module(mid).map(|m| m.label).unwrap_or(mid), "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src/schema.rs", crate_of(mid)), Some(fill(tr(self.lang, "Entity {0} · field {1}"), &[&e.key, &f.key])))));
        if f.kind == Kind::Relation {
            // reverse direction: fields on the target that point back
            if let Some(t) = f.rel.as_ref().and_then(|r| registry().get(r.target)) {
                for b in t.fields.iter().filter(|b| b.rel.as_ref().is_some_and(|r| r.target == e.key)) {
                    s.add("verwendet_in", slot(format!("field:{}.{}", t.key, b.key), format!("{} · {}", t.label, b.label), "⇄", Some(tr(self.lang, "reverse direction").into())));
                }
            }
        }
        for o in &registry().entities {
            for x in o.fields.iter().filter(|x| x.options_from == Some((e.key, f.key))) {
                s.add("verwendet_in", slot(format!("field:{}.{}", o.key, x.key), format!("{} · {}", o.label, x.label), field_icon(x), Some(tr(self.lang, "takes over the options").into())));
            }
        }
        if f.editable {
            s.add("andere_wege", line(tr(self.lang, "UI"), Some(tr(self.lang, "Click the cell in the table or the property on the detail page").into())));
            if self.tool("update").is_some() {
                s.add("andere_wege", slot("mcp:update", "update", "✎", Some(tr(self.lang, "MCP, writer role").into())));
            }
            s.add("rueckgaengig", line(tr(self.lang, "Change = audit entry"), Some(tr(self.lang, "Ctrl/⌘+Z reverts the batch (write::undo); the old value is in the history entry").into())));
        } else {
            s.add("rueckgaengig", line(tr(self.lang, if f.computed { "Computed — never written" } else { "Set automatically — not editable" }), None));
        }
        let id_ex = record.unwrap_or(1);
        if self.tool("get").is_some() {
            s.add("mcp", code(tr(self.lang, if record.is_some() { "Read this record" } else { "Read (example id)" }), call("get", json!({"database": e.key, "id": id_ex}))));
        }
        if self.tool("find").is_some() {
            s.add("mcp", code(tr(self.lang, "Field in a list"), call("find", json!({"database": e.key, "fields": [e.title_field, f.key], "limit": 10}))));
        }
        if f.editable && self.tool("update").is_some() {
            let cur = row.as_ref().map(|r| r["values"][f.key].clone()).unwrap_or(Value::Null);
            let mut args = json!({"database": e.key, "id": id_ex, "changes": {f.key: cur}});
            if let Some(r) = &row {
                args["version"] = r["version"].clone();
            }
            s.add("mcp", code(tr(self.lang, "Change (writer; version from get)"), call("update", args)));
        }
        Ok(self.wrap("field", vec![tr(self.lang, "Field"), tr(self.lang, if f.computed { "Formula" } else { "Column" })], f.label, field_icon(f), stats, s, e, row))
    }

    fn rel_page(&self, e: &Entity, f: &Field) -> Value {
        let rel = f.rel.as_ref().expect("relation");
        let reg = registry();
        let t = reg.get(rel.target);
        let mut stats = vec![
            stat(tr(self.lang, "From"), format!("{} · {}", e.label, f.label)),
            stat(tr(self.lang, "To"), t.map(|t| t.label).unwrap_or(rel.target)),
            stat(tr(self.lang, "Count"), tr(self.lang, if rel.many { "many" } else { "one" })),
            stat(tr(self.lang, "Editable"), tr(self.lang, if f.editable { "yes" } else { "no (derived)" })),
        ];
        if let Some(fk) = rel.fk_col {
            stats.push(deep_stat(tr(self.lang, "Storage"), fill(tr(self.lang, "Foreign key {0}"), &[&format!("{}.{fk}", e.table)])));
        } else if let Some((jt, a, b)) = rel.join {
            stats.push(deep_stat(tr(self.lang, "Storage"), fill(tr(self.lang, "Join table {0}"), &[&format!("{jt}({a}, {b})")])));
        } else {
            stats.push(deep_stat(tr(self.lang, "Storage"), tr(self.lang, "none — computed from other tables")));
        }
        let mut s = Sections::new();
        s.1 = self.lang;
        s.add("bestandteile", slot(format!("entity:{}", e.key), e.label, e.icon, Some(tr(self.lang, "Source").into())));
        s.add("bestandteile", slot(format!("field:{}.{}", e.key, f.key), f.label, "⇄", Some(tr(self.lang, "Field").into())));
        if let Some(t) = t {
            s.add("bestandteile", slot(format!("entity:{}", t.key), t.label, t.icon, Some(tr(self.lang, "Target").into())));
            for b in t.fields.iter().filter(|b| b.rel.as_ref().is_some_and(|r| r.target == e.key)) {
                s.add("verwendet_in", slot(format!("rel:{}.{}", t.key, b.key), format!("{} · {}", t.label, b.label), "⇄", Some(tr(self.lang, "reverse direction").into())));
            }
        }
        s.add("bestandteile", deep(code(tr(self.lang, "ids SQL"), rel.ids_sql.clone())));
        s.add("gebaut_in", deep(line(format!("{}/src/schema.rs", crate_of(self.entity_module(e.key))), Some(fill(tr(self.lang, "{0}(…) in entity {1}"), &[&(if rel.fk_col.is_some() { "rel_fk" } else if rel.join.is_some() { "rel_join" } else { "rel_ro" }), &e.key])))));
        if f.editable {
            s.add("rueckgaengig", line(tr(self.lang, "Link/unlink = audit entry"), Some(tr(self.lang, "Ctrl/⌘+Z (write::undo)").into())));
        }
        if f.editable && self.tool("update").is_some() {
            s.add("mcp", code(tr(self.lang, "Link (writer; ids)"), call("update", json!({"database": e.key, "id": 1, "changes": {f.key: if rel.many { json!([2, 3]) } else { json!(2) }}}))));
        }
        let mut p = json!({"kind": "rel", "kinds": [tr(self.lang, "Relation")], "name": format!("{} → {}", e.singular, t.map(|t| t.label).unwrap_or(rel.target)), "icon": "⇄", "stats": stats, "sections": s.json()});
        p["entity"] = json!(e.key);
        p
    }

    fn module_page(&self, m: &ModInfo) -> Value {
        let n_tools = m.tools.len();
        let stats = vec![
            stat("Id", m.id),
            stat(tr(self.lang, "Name"), m.label),
            stat(tr(self.lang, "Permission"), m.permission.unwrap_or(tr(self.lang, "all signed-in users"))),
            stat(tr(self.lang, "Actions"), self.action_groups(m).len() as i64),
            stat(tr(self.lang, "Jobs"), m.jobs.len() as i64),
            stat(tr(self.lang, "MCP tools"), n_tools as i64),
            deep_stat(tr(self.lang, "Crate"), crate_of(m.id)),
            deep_stat(tr(self.lang, "Migrations"), m.migrations.len() as i64),
            deep_stat(tr(self.lang, "Routes"), if m.id == crate::CORE { tr(self.lang, "Core REST /api/…").to_string() } else { format!("/api/m/{}/…", m.id) }),
            deep_stat(tr(self.lang, "UI script"), if m.has_ui { format!("{}/ui/{}.js (in /modules.js)", crate_of(m.id), m.id) } else { "—".into() }),
        ];
        let mut s = Sections::new();
        s.1 = self.lang;
        for ek in &m.entities {
            if let Some(e) = registry().get(ek) {
                s.add("bestandteile", slot(format!("entity:{ek}"), e.label, e.icon, Some(tr(self.lang, "Entity").into())));
            }
        }
        for (id, acts) in self.action_groups(m) {
            let a = acts[0];
            s.add("bestandteile", slot(format!("action:{}.{id}", m.id), action_name(a), if a.icon.is_empty() { "⚡" } else { a.icon }, Some(tr(self.lang, "Action").into())));
        }
        for j in &m.jobs {
            s.add("bestandteile", slot(format!("job:{}.{}", m.id, j.kind), j.label, "⚙", Some(tr(self.lang, "Job").into())));
        }
        for t in &m.tools {
            s.add("bestandteile", slot(format!("mcp:{}", t.name), t.name, if t.writer { "✎" } else { "🔌" }, Some("MCP".into())));
        }
        if !m.migrations.is_empty() {
            s.add("bestandteile", deep(line(fill(tr(self.lang, "Migrations ({0})"), &[&m.migrations.len()]), Some(m.migrations.join(" · ")))));
        }
        s.add("gebaut_in", deep(line(format!("{}/", crate_of(m.id)), Some(format!("impl Module ({})", if m.id == crate::CORE { "CoreModule" } else { "zwerk_core::module::Module" })))));
        s.add("gebaut_in", deep(line("crates/zwerk-server/src/main.rs", Some(tr(self.lang, "modules(): a Cargo feature switches the module on").into()))));
        if let Some(p) = m.permission {
            s.add("voraussetzungen", line(fill(tr(self.lang, "Permission {0}"), &[&p]), None));
        }
        json!({"kind": "module", "kinds": [tr(self.lang, "Module"), tr(self.lang, "Crate")], "name": m.label, "icon": "🧩", "stats": stats, "sections": s.json()})
    }

    fn action_page(&self, m: &ModInfo, acts: &[&RowAction], record: Option<i64>) -> Value {
        let a = acts[0];
        let scope = |x: &RowAction| tr(self.lang, if x.scope == ActionScope::Row { "Detail page (one row)" } else { "Selection (several rows)" });
        let kind = |x: &RowAction| match x.kind {
            ActionKind::Job => "Job",
            ActionKind::Route => "Route",
            ActionKind::Ui => tr(self.lang, "UI only"),
        };
        let ent = registry().get(a.entity);
        let mut stats = vec![
            stat(tr(self.lang, "Key"), format!("{}.{}", m.id, a.id)),
            stat(tr(self.lang, "Module"), m.label),
            stat(tr(self.lang, "Entity"), ent.map(|e| e.label).unwrap_or(a.entity)),
            stat(tr(self.lang, "Where"), acts.iter().map(|x| scope(x)).collect::<Vec<_>>().join(" · ")),
            stat(tr(self.lang, "Kind"), kind(a)),
            stat(tr(self.lang, "Permission"), a.permission.unwrap_or(tr(self.lang, "everyone who sees the entity"))),
        ];
        if a.hidden {
            stats.push(stat(tr(self.lang, "Visible"), tr(self.lang, "no (hidden; still callable via MCP/job)")));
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
                ActionKind::Ui => s.add("ergebnis", line(fill(tr(self.lang, "UI handler {0}"), &[&x.target]), Some(tr(self.lang, "opens a UI of the module").into()))),
            }
        }
        s.add("gebaut_in", slot(format!("module:{}", m.id), m.label, "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src", crate_of(m.id)), Some(tr(self.lang, "ROW_ACTIONS (Rust, as data)").into()))));
        if m.has_ui {
            s.add("gebaut_in", deep(line(format!("{}/ui/{}.js", crate_of(m.id), m.id), Some(format!("Handler zw.registerModule → actions['{}']", a.id)))));
        }
        if let Some(e) = ent {
            s.add("verwendet_in", slot(format!("entity:{}", e.key), e.label, e.icon, None));
        }
        if a.visible_if == Some("live") {
            s.add("voraussetzungen", line(tr(self.lang, "Record not in the trash"), Some("visible_if = live".into())));
        }
        if let Some(p) = a.permission {
            s.add("voraussetzungen", line(fill(tr(self.lang, "Permission {0}"), &[&p]), None));
        }
        if a.kind == ActionKind::Job && m.tools.iter().any(|t| t.name.contains(a.target)) {
            for t in m.tools.iter().filter(|t| t.name.contains(a.target)) {
                s.add("andere_wege", slot(format!("mcp:{}", t.name), t.name, "🔌", None));
            }
        }
        if let Some(id) = record {
            s.add("mcp", line(fill(tr(self.lang, "Opened from record #{0}"), &[&id]), None));
        }
        json!({"kind": "action", "kinds": [tr(self.lang, "Action"), kind(a)], "name": action_name(a), "icon": if a.icon.is_empty() { "⚡" } else { a.icon }, "stats": stats, "sections": s.json()})
    }

    fn job_page(&self, m: &ModInfo, j: &JobKind) -> Value {
        let stats = vec![stat(tr(self.lang, "Kind"), j.kind), stat(tr(self.lang, "Name"), j.label), stat(tr(self.lang, "Module"), m.label), deep_stat(tr(self.lang, "Start"), format!("POST /api/m/{}/jobs {{kind: \"{}\", ids}}", m.id, j.kind))];
        let mut s = Sections::new();
        s.1 = self.lang;
        s.add("gebaut_in", slot(format!("module:{}", m.id), m.label, "🧩", None));
        s.add("gebaut_in", deep(line(format!("{}/src", crate_of(m.id)), Some(tr(self.lang, "JOB_KINDS + worker").into()))));
        for (id, acts) in self.action_groups(m) {
            if acts.iter().any(|a| a.kind == ActionKind::Job && a.target == j.kind) {
                let a = acts[0];
                s.add("verwendet_in", slot(format!("action:{}.{id}", m.id), action_name(a), if a.icon.is_empty() { "⚡" } else { a.icon }, Some(tr(self.lang, "starts this job").into())));
            }
        }
        s.add("ergebnis", deep(line(tr(self.lang, "Status file data/jobs/<id>.json"), Some("\"status\": running → done/error".into()))));
        json!({"kind": "job", "kinds": ["Job"], "name": j.label, "icon": "⚙", "stats": stats, "sections": s.json()})
    }

    fn mcp_page(&self, t: &ToolInfo, record: Option<i64>) -> Value {
        let schema = &t.def["inputSchema"];
        let req: Vec<&str> = schema["required"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        let ml = self.module(t.module).map(|m| m.label).unwrap_or(t.module);
        let stats = vec![
            stat(tr(self.lang, "Name"), t.name),
            stat(tr(self.lang, "Role"), tr(self.lang, if t.writer { "writing (ZWERK_MCP_ROLE=writer)" } else { "reading (reader)" })),
            stat(tr(self.lang, "Module"), ml),
            stat(tr(self.lang, "Required fields"), if req.is_empty() { "—".to_string() } else { req.join(", ") }),
        ];
        let mut s = Sections::new();
        s.1 = self.lang;
        if let Some(props) = schema["properties"].as_object() {
            for (k, p) in props {
                let ty = p["type"].as_str().map(str::to_string).or_else(|| p["anyOf"].as_array().map(|a| a.iter().filter_map(|x| x["type"].as_str()).collect::<Vec<_>>().join(" | "))).unwrap_or_else(|| "?".into());
                let mut note = ty;
                if req.contains(&k.as_str()) {
                    note.push_str(tr(self.lang, " · required"));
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
            s.add("rueckgaengig", line(tr(self.lang, "Writes via zwerk_core::write"), Some(tr(self.lang, "Audit batch under the MCP actor; undo in the web UI (history)").into())));
            s.add("voraussetzungen", line("ZWERK_MCP_ROLE=writer", Some(tr(self.lang, "otherwise not listed and not callable").into())));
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
        s.add("mcp", code(tr(self.lang, "Call"), call(t.name, Value::Object(args))));
        s.add("mcp", line(tr(self.lang, "From Hermes"), Some(fill(tr(self.lang, "Tool mcp__zwerk__{0}"), &[&t.name]))));
        json!({"kind": "mcp", "kinds": ["MCP", tr(self.lang, if t.writer { "Writing" } else { "Reading" })], "name": t.name, "icon": if t.writer { "✎" } else { "🔌" }, "stats": stats, "sections": s.json()})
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
        key: "ui:alt-view", name: "Alt-View", icon: "🔍", group: "View", kinds: &["UI", "Insight"], adrs: &["0008"],
        stats: &[("Key (keyboard)","Tap Alt/Opt briefly (on/off)"), ("Code name","xray")],
        how: &[("Switch on/off","Press Alt (Mac: Opt) alone briefly and release; again = off"), ("Read","Field keys, versions, origin and marks appear; cells/properties are tinted"), ("To the wiki","Detail page: „→ Wiki“ next to a field key")],
        chain: &[("app.js xrayKeys()","Alt tap without another key in between → xraySet() toggles body.xray"), ("POST /api/insight/{entity}","Core origin + Module::insights() of every module → marks {row, field, state, group, note}"), ("app.js XR.cache","Marks per entity:id; SSE rows clears the entry"), ("CSS .xr-only","Elements that are only visible in the Alt-View")],
        src: &[("crates/zwerk-server/ui/app.js","xrayKeys · xraySet · xrayPaint"), ("crates/zwerk-core/src/module.rs","Module::insights · Mark")],
        refs: &["ui:wiki", "platform:modules"],
    },
    Concept {
        key: "ui:wiki", name: "Wiki", icon: "📖", group: "View", kinds: &["UI", "Reference"], adrs: &["0014"],
        stats: &[("Open","📖 at the top · Ctrl/⌘ + middle click on something · Ctrl/⌘+K · right click „Im Wiki erklären“"), ("Address","#wiki=<key>")],
        how: &[("Explain something","Hold Ctrl (Mac: ⌘) and click a cell, property or action with the middle mouse button"), ("Browse","◀ ▶ · Alt+←/→ (Mac ⌘[ ⌘]) · mouse back/forward"), ("Depth","on = tables, source files, schemas, architecture chain; off = usage only"), ("Pin","Side panel on the right, follows the open record")],
        chain: &[("ui/wiki.js wikiRef(el)","Element → entry: data-wiki › data-act › data-q › relation chip › data-f/.pk[data-fk] › data-href"), ("GET /api/wiki/{key}?record=","api.rs wiki_page → zwerk_core::wiki::Wiki::page"), ("zwerk_core::wiki","Facts from registry() + module walk (actions, jobs, MCP tools)"), ("zwerk_core::wiki_docs","Prose at runtime from ZWERK_DOC (changeable without a deploy)")],
        src: &[("crates/zwerk-core/src/wiki.rs","Page building"), ("crates/zwerk-core/src/wiki_docs.rs","Prose + guides"), ("crates/zwerk-server/ui/wiki.js","Window + click verb")],
        refs: &["platform:docs", "ui:alt-view", "ui:search"],
    },
    Concept {
        key: "ui:search", name: "Quick search (Ctrl/⌘+K)", icon: "⌕", group: "Navigate", kinds: &["UI"], adrs: &[],
        stats: &[("Key (keyboard)","Ctrl+K / ⌘K")],
        how: &[("Search","Ctrl/⌘+K, type: records, databases, views and wiki entries in groups"), ("Open","↑/↓ and Enter, or click")],
        chain: &[("app.js openQS() / qsSearch()","Databases + views from /api/meta, records from GET /api/search?q="), ("zwerk_core::query::search","Full text over the title/search fields"), ("zw.wiki.search","Wiki index as the group „Wiki“")],
        src: &[("crates/zwerk-server/ui/app.js","openQS · qsSearch · drawQS")],
        refs: &["ui:wiki", "ui:detail"],
    },
    Concept {
        key: "ui:views", name: "Views", icon: "▦", group: "View", kinds: &["UI", "Data"], adrs: &["0009", "0010"],
        stats: &[("Table","views"), ("Layouts","Table · gallery · list · board")],
        how: &[("Switch","Tabs at the top; 1–9 jumps to the n-th view"), ("Configure","⚙: filter, sort, groups, columns, layout — saves itself"), ("Only for me","private view (owner = you), „Nur für mich“")],
        chain: &[("app.js load()","POST /api/query {entity, config, trash}"), ("zwerk_core::query::Query::build","ViewConfig → one SELECT with bound values"), ("zwerk_core::views","the only write door of the views table; create/delete/reorder audited (pseudo-entity _views)"), ("SSE views","other tabs reload /api/meta")],
        src: &[("crates/zwerk-core/src/views.rs","create · update · delete · reorder"), ("crates/zwerk-core/src/query.rs","ViewConfig · Query::build"), ("crates/zwerk-server/ui/views.js","⚙ view settings")],
        refs: &["ui:start", "platform:write-path"],
    },
    Concept {
        key: "ui:detail", name: "Detail page", icon: "🗎", group: "View", kinds: &["UI"], adrs: &[],
        stats: &[("Open as","Side (right) · centre · full screen — per view")],
        how: &[("Open","Click a row/card"), ("Edit","Click a property; page content (note) below"), ("Actions","Module buttons at the top (RowAction, scope row)")],
        chain: &[("app.js openDetail(ek, id)","GET /api/rows/{entity}/{id} → values, images, documents, note_html"), ("SSE rows","if someone else changes the record, the page reloads (notice)")],
        src: &[("crates/zwerk-server/ui/app.js","openDetail · saveField")],
        refs: &["platform:write-path", "ui:context-menu"],
    },
    Concept {
        key: "ui:worktabs", name: "Work tabs & windows", icon: "🗂", group: "Navigate", kinds: &["UI"], adrs: &["0012"],
        stats: &[("New tab","Ctrl+click (Mac app ⌘+click) · middle click"), ("New window","⌘+click (Mac app ⌘⇧+click)")],
        how: &[("Open","Click anything that has an address (data-href) with a modifier"), ("Desktop keys","Ctrl/⌘+T new · +W close · +Tab next · +1…9 jump"), ("Remembered","a window's tabs survive a reload (sessionStorage, user_prefs worktabs)")],
        chain: &[("app.js openIn(href, target)","one bottleneck: here · tab · window · system"), ("app.js wtAdd / wtActivate","Tab = one zwerk address (#e=…, #doc=…, #wiki=…)"), ("Desktop on_new_window","new window with &wt=new")],
        src: &[("crates/zwerk-server/ui/app.js","openIn · wtInit · wtAdd · wtRender")],
        refs: &["ui:context-menu", "ui:wiki"],
    },
    Concept {
        key: "ui:breadcrumbs", name: "Breadcrumbs", icon: "›", group: "Navigate", kinds: &["UI"], adrs: &["0015"],
        stats: &[("Where","after the page title at the top · after the record kind in the detail head")],
        how: &[("Jump back","Click a crumb: that level opens, Back returns to the deeper record"), ("Record chain","Relation chips and linked rows inside a record extend the chain; at most 6 shown, older ones behind „…“"), ("Elsewhere","Ctrl/⌘/middle/right click on a crumb as on any link")],
        chain: &[("app.js crumbsPage() / renderCrumbs()","Page trail derived from the open page (view, document → record)"), ("app.js nextTrail() → history.state.trail","Walked record chain, kept per history entry (Back/Forward/reload)"), ("app.js crumbsEl()","Each crumb carries data-href + data-title → openIn() / openDetail()")],
        src: &[("crates/zwerk-server/ui/app.js","crumbsEl · crumbsPage · renderCrumbs · nextTrail · crumbsRec")],
        refs: &["ui:worktabs", "ui:context-menu", "ui:detail"],
    },
    Concept {
        key: "ui:context-menu", name: "Right-click menu", icon: "☰", group: "Navigate", kinds: &["UI"], adrs: &["0013"],
        stats: &[("Where","every element with data-href")],
        how: &[("Open","Right-click a row, card, link, document"), ("Entries","„In neuem Tab / Fenster öffnen“ · „Link kopieren“ · „Mit Programm öffnen“ / „Herunterladen“ · „Im Wiki erklären“")],
        chain: &[("app.js ctxMenu(el, x, y)","one capture contextmenu listener on [data-href]"), ("openIn(…, 'system')","Desktop: open_system (Tauri) · browser: download")],
        src: &[("crates/zwerk-server/ui/app.js","ctxMenu · ctxHints · openSystem")],
        refs: &["ui:worktabs", "ui:wiki"],
    },
    Concept {
        key: "ui:start", name: "Start page", icon: "⌂", group: "Navigate", kinds: &["UI"], adrs: &["0010"],
        stats: &[("Address","#start"), ("Storage","user_prefs dashboard (per user)")],
        how: &[("Pin","⚙ → „Auf Startseite“"), ("Arrange","Drag cards; ⚙ on a card: „Inline anzeigen“, „An Seitenleiste anheften“")],
        chain: &[("app.js showStart()","Cards from user_prefs dashboard"), ("PUT /api/prefs/{key}","zwerk_core::prefs::set (fixed key list prefs::KEYS)")],
        src: &[("crates/zwerk-core/src/prefs.rs","KEYS · set"), ("crates/zwerk-server/ui/app.js","showStart")],
        refs: &["ui:views"],
    },
    Concept {
        key: "ui:undo", name: "Undo", icon: "↶", group: "Edit", kinds: &["UI", "Audit"], adrs: &[],
        stats: &[("Key (keyboard)","Strg/⌘+Z"), ("Unit","one batch (one write transaction)")],
        how: &[("Last change","Ctrl/⌘+Z or „Rückgängig“ in the notice"), ("Older ones","History (#history) — every batch on its own")],
        chain: &[("app.js doUndo(batch)","POST /api/undo {batch}"), ("zwerk_core::write::undo","replays the batch's audit_log rows backwards — as a new batch"), ("SSE rows","affected entities reload")],
        src: &[("crates/zwerk-core/src/write.rs","undo"), ("crates/zwerk-server/src/api.rs","undo")],
        refs: &["platform:write-path"],
    },
    Concept {
        key: "ui:quickbar", name: "Quick bar", icon: "▭", group: "Planned (ADR 0011)", kinds: &["UI", "Planned"], adrs: &["0011"],
        stats: &[("State","planned — not built yet"), ("Shape","2×8 slots, navigation targets only")],
        how: &[("Idea","fixed slots for views/records, per user in user_prefs; filled with the pipette")],
        chain: &[],
        src: &[],
        refs: &["ui:pipette", "ui:start"],
    },
    Concept {
        key: "ui:pipette", name: "Pipette (Q)", icon: "💧", group: "Planned (ADR 0011)", kinds: &["UI", "Planned"], adrs: &["0011"],
        stats: &[("State","planned — not built yet"), ("Key (keyboard)","Q")],
        how: &[("Idea","Q grabs what is under the mouse pointer ({entity, id} …); the target decides what happens (fill a slot, link, @entity:id to Hermes)")],
        chain: &[("ui/wiki.js wikiRef(el)","the same resolver will serve the pipette: data-q payloads are already prepared")],
        src: &[],
        refs: &["ui:quickbar", "ui:wiki"],
    },
    Concept {
        key: "platform:write-path", name: "Write path", icon: "✎", group: "Data", kinds: &["Platform", "Architecture"], adrs: &["0001", "0009"],
        stats: &[("Door","zwerk_core::write (the only one)"), ("Unit","Batch = transaction = one undo step"), ("Conflict","stale version → Conflict → HTTP 409")],
        how: &[("Rule","Never change business data directly via SQL — always through zwerk_core::write (or sale.rs)")],
        chain: &[("UI","app.js saveField() → PATCH /api/rows/{entity}/{id} {version, changes}"), ("Route","api.rs patch_row (auth_mw: cookie zw + header x-csrf)"), ("Write door","zwerk_core::write::update → new_batch + update_in (check version, normalise values)"), ("Audit","audit_log: one row per changed field (old/new, actor, batch_id)"), ("SSE","emit → {kind:\"rows\", entity, ids, actor, batch} an /api/events (+ related_emit)"), ("Other tabs","app.js sse() → load(true) of the open view"), ("Undo","POST /api/undo {batch} → write::undo")],
        src: &[("crates/zwerk-core/src/write.rs","new_batch · update_in · create_in · set_trashed · undo"), ("crates/zwerk-server/src/api.rs","patch_row · create_row · trash · undo · emit")],
        refs: &["platform:sse", "platform:database", "ui:undo", "platform:mcp"],
    },
    Concept {
        key: "platform:sse", name: "Live update (SSE)", icon: "📡", group: "Data", kinds: &["Platform"], adrs: &[],
        stats: &[("Endpoint","GET /api/events"), ("Events","rows · views")],
        how: &[("Effect","a change in one tab shows in all other open tabs/windows")],
        chain: &[("zwerk_core::module::emit","broadcast channel in the server process (AppState.events)"), ("api.rs events()","Server-sent events per connected tab"), ("app.js sse()","rows → reload the view (150 ms debounced), reload an open detail page of another author"), ("Limit","zwerk-mcp is a separate process without broadcast: MCP writes trigger NO SSE — open tabs show them only on the next load")],
        src: &[("crates/zwerk-core/src/module.rs","emit"), ("crates/zwerk-server/src/api.rs","events · related_emit")],
        refs: &["platform:write-path", "platform:mcp"],
    },
    Concept {
        key: "platform:database", name: "Database", icon: "🗄", group: "Data", kinds: &["Platform"], adrs: &["0001"],
        stats: &[("Engine","SQLite, WAL"), ("File","data/zwerk.db"), ("Connections","1 writer (BEGIN IMMEDIATE, busy_timeout 5 s) + 4 readers")],
        how: &[("Backup","never copy zwerk.db without -wal; use the backup API (operations)")],
        chain: &[("zwerk_core::Db::write","Writer behind a mutex — the server and zwerk-mcp both write"), ("zwerk_core::Db::read","4 read connections in turn"), ("Migrations","embedded SQL, _migrations(module, name); modules bring their own")],
        src: &[("crates/zwerk-core/src/lib.rs","Db · migrate · migrate_module")],
        refs: &["platform:write-path", "platform:deploy"],
    },
    Concept {
        key: "platform:mcp", name: "MCP server (zwerk-mcp)", icon: "🔌", group: "Access", kinds: &["Platform", "MCP"], adrs: &["0006"],
        stats: &[("Transport","stdio, JSON-RPC 2.0 (no network)"), ("Roles","reader (default) · writer"), ("Env","ZWERK_MCP_ROLE · ZWERK_MCP_ACTOR · ZWERK_DATA · ZWERK_DB")],
        how: &[("From Hermes","tools are named mcp__zwerk__<name>"), ("Read first","list_databases shows fields and options")],
        chain: &[("Hermes","starts zwerk-mcp as a child process"), ("tools/list","core_tools() + mcp_tools() of the linked modules; writer tools only with role writer"), ("tools/call → Server::call","check the role, run the tool"), ("zwerk_core::write / sale","same version check, audit, batches as the UI"), ("no SSE","own process without broadcast — open tabs see MCP changes only after a reload")],
        src: &[("crates/zwerk-mcp/src/lib.rs","core_tools · all_tools · Server::handle"), ("crates/zwerk-mcp/src/main.rs","stdio loop")],
        refs: &["platform:write-path", "platform:sse"],
    },
    Concept {
        key: "platform:modules", name: "Modules", icon: "🧩", group: "Build", kinds: &["Platform", "Contract"], adrs: &["0006"],
        stats: &[("Contract","zwerk_core::module::Module"), ("Switch on/off","Cargo feature in zwerk-server (+ zwerk-mcp for tools)")],
        how: &[("New module","copy templates/module/; wire it in 3 places (Cargo.toml, zwerk-server/Cargo.toml, main.rs modules())")],
        chain: &[("main.rs modules()","list from Cargo features"), ("init_modules","migrations per module (_migrations)"), ("Module::routes","nested under /api/m/<id>, same auth/CSRF"), ("/api/meta","row_actions + job_kinds as data to the UI"), ("/modules.js","ui_js() of all modules, joined"), ("zwerk-mcp all_tools()","mcp_tools() of the modules linked there")],
        src: &[("crates/zwerk-core/src/module.rs","Module · RowAction · JobKind · McpTool"), ("crates/zwerk-server/src/main.rs","modules · init_modules")],
        refs: &["platform:mcp", "platform:jobs"],
    },
    Concept {
        key: "platform:jobs", name: "Jobs", icon: "⚙", group: "Build", kinds: &["Platform"], adrs: &["0006"],
        stats: &[("Start","action of kind Job, or MCP"), ("Restart","ends running jobs")],
        how: &[("Before every restart","grep -l '\"status\":\"running\"' data/jobs/*.json — Treffer = warten")],
        chain: &[("RowAction kind Job","button → module UI handler → module route"), ("Module worker","runs in the server process, writes via zwerk_core::write"), ("Status","Mapping: data/jobs/<id>.json; on server start, stuck „running“ jobs are marked interrupted")],
        src: &[("crates/zwerk-core/src/module.rs","JobKind")],
        refs: &["platform:modules", "platform:deploy"],
    },
    Concept {
        key: "platform:auth", name: "Sign-in & security", icon: "🔐", group: "Access", kinds: &["Platform"], adrs: &["0004", "0003"],
        stats: &[("Password","argon2id"), ("Session","cookie zw (HttpOnly, SameSite=Lax), only SHA-256 stored"), ("CSRF","header x-csrf on every non-GET"), ("Network","127.0.0.1; from outside only via tailscale serve")],
        how: &[("Create a user","zwerk-server user <name> --password …")],
        chain: &[("api.rs auth_mw","public paths (/health, /login, /app.js, /wiki.js …) open; otherwise cookie + CSRF"), ("security_headers","CSP script-src 'self' (no inline JS), nosniff, X-Frame-Options")],
        src: &[("crates/zwerk-server/src/api.rs","auth_mw · security_headers · login")],
        refs: &["platform:deploy"],
    },
    Concept {
        key: "platform:docs", name: "Documentation (ZWERK_DOC)", icon: "📚", group: "Build", kinds: &["Platform", "Wiki"], adrs: &["0014"],
        stats: &[("Location","ZWERK_DOC, else ~/cmd-center/projects/zwerk-doc"), ("Gelesen","at runtime, per request — no deploy")],
        how: &[("Attach prose to an entry","line <!-- wiki:<key> --> above a heading in a doc file"), ("Module","lead of modules/<id>.md"), ("Guide","guides/<nn>-<slug>.md mit verified: <Version>")],
        chain: &[("Docs::load","liest modules/, platform/, zwerk/, decisions/, glossary.md, guides/"), ("wiki_docs::render","Markdown → sanitised HTML; [[wiki:…]] → slot, [[open:…]] → try-it button")],
        src: &[("crates/zwerk-core/src/wiki_docs.rs","Docs · render · plain")],
        refs: &["ui:wiki"],
    },
    Concept {
        key: "platform:deploy", name: "Deploy & operations", icon: "🚀", group: "Operations", kinds: &["Platform", "Operations"], adrs: &[],
        stats: &[("Service","systemd --user zwerk.service, port 8797"), ("Binary","data/bin/zwerk-server (copy)"), ("Check","curl -s 127.0.0.1:8797/health")],
        how: &[("Build","cargo build --release"), ("Swap","target/release/zwerk-server → data/bin/zwerk-server (cp + mv), zwerk-mcp likewise"), ("Restart","first check running jobs, then systemctl --user restart zwerk.service"), ("Test first","sandbox on :8899 with a DB copy")],
        chain: &[("cargo build --release","default-members: server crates, never the desktop app"), ("data/bin/","the running service uses a copy — building swaps nothing under it"), ("/health","{ok, app, version}")],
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
            stats.push(stat(tr(self.lang, "Decisions"), c.adrs.iter().map(|a| format!("ADR {a}")).collect::<Vec<_>>().join(", ")));
        }
        let mut s = Sections::new();
        s.1 = self.lang;
        for (w, h) in c.how {
            s.add("anleitung", line(tr(self.lang, w), Some(tr_soft(self.lang, h).to_string())));
        }
        for (f, w) in c.src {
            s.add("gebaut_in", deep(line(tr_soft(self.lang, f), Some(tr_soft(self.lang, w).to_string()))));
        }
        for r in c.refs.iter().filter(|r| self.has(r)) {
            let (icon, name) = self.index().into_iter().find(|e| e.key == *r).map(|e| (e.icon, e.name)).unwrap_or_default();
            s.add("verwendet_in", slot(*r, name, &icon, None));
        }
        json!({"kind": c.key.split(':').next().unwrap_or("ui"), "kinds": c.kinds, "name": c.name, "icon": c.icon, "stats": stats, "sections": s.json()})
    }

    fn adr_page(&self, a: &wiki_docs::Adr) -> Value {
        let stats = vec![stat(tr(self.lang, "ADR number"), a.num.as_str()), stat(tr(self.lang, "Status"), a.status.as_str()), stat(tr(self.lang, "State"), tr(self.lang, if a.archived { "implemented (archive)" } else { "open / in progress" })), deep_stat(tr(self.lang, "File"), a.file.as_str())];
        let mut s = Sections::new();
        s.1 = self.lang;
        for c in CONCEPTS.iter().filter(|c| c.adrs.contains(&a.num.as_str())) {
            s.add("verwendet_in", slot(c.key, tr(self.lang, c.name), c.icon, Some(tr(self.lang, "shaped by this decision").into())));
        }
        json!({"kind": "adr", "kinds": [tr(self.lang, "Decision")], "name": format!("ADR {} — {}", a.num, a.title), "icon": "⚖", "stats": stats, "sections": s.json()})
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
        let stats = vec![stat(tr(self.lang, "Term"), t.name.replace('`', "")), stat(tr(self.lang, "Group"), crate::wiki_i18n::de(t.group.as_str()).map(String::from).unwrap_or_else(|| t.group.as_str().to_string()))];
        json!({"kind": "term", "kinds": [tr(self.lang, "Term")], "name": t.name.replace('`', ""), "icon": "📖", "stats": stats, "sections": s.json()})
    }

    fn guide_page(&self, g: &wiki_docs::Guide) -> Value {
        let mut stats = vec![stat(tr(self.lang, "Guide"), fill(tr(self.lang, "{0} of {1}"), &[&g.n, &self.docs.guides.len()]))];
        if !g.verified.is_empty() {
            stats.push(stat(tr(self.lang, "Verified with"), format!("zwerk {}", g.verified)));
        }
        stats.push(deep_stat(tr(self.lang, "File"), g.file.as_str()));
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
        json!({"kind": "guide", "kinds": [tr(self.lang, "Guide")], "name": format!("{}. {}", g.n, g.title), "icon": "📘", "stats": stats, "sections": s.json(), "verified": g.verified})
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
                items.push(slot(format!("adr:{n}"), format!("ADR {n} — {}", a.title), "⚖", Some(tr(self.lang, "Decision").into())));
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
                    v.push(step(1, tr(self.lang, "UI"), format!("app.js saveField() → PATCH /api/rows/{ek}/<id> {{version, changes: {{{fk}: …}}}}")));
                    v.push(step(2, tr(self.lang, "Route"), tr(self.lang, "api.rs patch_row (cookie zw + header x-csrf)").into()));
                    v.push(step(3, tr(self.lang, "Write door"), fill(tr(self.lang, "zwerk_core::write::update → update_in normalises „{0}“ and checks version"), &[&kind_name(f.kind, self.lang)])));
                    v.push(step(4, tr(self.lang, "Audit"), format!("audit_log (entity {ek}, field {fk}, old/new, batch_id)")));
                    v.push(step(5, "SSE", format!("emit → {{kind:\"rows\", entity:\"{ek}\", ids, actor, batch}}")));
                    v.push(step(6, tr(self.lang, "Other tabs"), "app.js sse() → load(true)".into()));
                    v.push(deep(slot("platform:write-path", tr(self.lang, "Write path"), "✎", Some(tr(self.lang, "whole chain").into()))));
                } else {
                    v.push(step(1, tr(self.lang, "UI"), "app.js load() → POST /api/query".into()));
                    v.push(step(2, tr(self.lang, "Query"), if f.computed { format!("query.rs Query::build: SELECT … ({}) AS {fk}", f.expr) } else { fill(tr(self.lang, "query.rs Query::build reads {0}"), &[&f.col.unwrap_or(fk)]) }));
                    v.push(step(3, tr(self.lang, "Write"), tr(self.lang, if f.computed { "never — computed on every read" } else { "only automatically (zwerk_core::write)" }).into()));
                }
            }
            "entity" => {
                let Some(e) = reg.get(rest) else { return v };
                v.push(step(1, tr(self.lang, "Read"), format!("app.js load() → POST /api/query {{entity:\"{}\", config}} → Query::build → SELECT … FROM {} t", e.key, e.table)));
                v.push(step(2, tr(self.lang, "Create"), format!("POST /api/rows/{} → api.rs create_row → write::create", e.key)));
                v.push(step(3, tr(self.lang, "Change"), format!("PATCH /api/rows/{}/<id> → write::update", e.key)));
                v.push(step(4, tr(self.lang, "Delete"), format!("POST /api/trash/{} → write::set_trashed (deleted_at)", e.key)));
                v.push(step(5, tr(self.lang, "Live"), tr(self.lang, "every change: audit_log + SSE rows").into()));
                v.push(deep(slot("platform:write-path", tr(self.lang, "Write path"), "✎", None)));
            }
            "action" => {
                let Some((mid, aid)) = rest.split_once('.') else { return v };
                let Some(a) = self.module(mid).and_then(|m| m.actions.iter().find(|a| a.id == aid)) else { return v };
                v.push(step(1, tr(self.lang, "Data"), fill(tr(self.lang, "/api/meta delivers the RowAction {0}.{1} (Rust, module {0})"), &[&mid, &aid])));
                v.push(step(2, tr(self.lang, "Button"), format!("app.js actionButtons() → <button data-act=\"{mid}.{aid}\">")));
                v.push(step(3, tr(self.lang, "Handler"), fill(tr(self.lang, "zw.modules['{0}'].actions['{1}'] in the module script (/modules.js)"), &[&mid, &aid])));
                v.push(step(4, tr(self.lang, "Target"), match a.kind {
                    ActionKind::Job => fill(tr(self.lang, "Job {0} of the module (module route under /api/m/{1}/…)"), &[&a.target, &mid]),
                    ActionKind::Route => format!("POST /api/m/{mid}/{}", a.target.trim_start_matches('/')),
                    ActionKind::Ui => fill(tr(self.lang, "UI only ({0})"), &[&a.target]),
                }));
                v.push(deep(slot("platform:modules", tr(self.lang, "Modules"), "🧩", None)));
            }
            "job" => {
                let Some((mid, jk)) = rest.split_once('.') else { return v };
                v.push(step(1, tr(self.lang, "Start"), fill(tr(self.lang, "POST /api/m/{0}/jobs {kind:\"{1}\", ids} (action or MCP)"), &[&mid, &jk])));
                v.push(step(2, tr(self.lang, "Worker"), tr(self.lang, "in the server process; writes via zwerk_core::write").into()));
                v.push(deep(slot("platform:jobs", tr(self.lang, "Jobs"), "⚙", None)));
            }
            "mcp" => {
                let Some(t) = self.tool(rest) else { return v };
                v.push(step(1, tr(self.lang, "Hermes"), format!("mcp__zwerk__{} → zwerk-mcp (stdio JSON-RPC tools/call)", t.name)));
                v.push(step(2, tr(self.lang, "Role"), tr(self.lang, if t.writer { "Server::call: only with ZWERK_MCP_ROLE=writer" } else { "Server::call: reader is enough" }).into()));
                v.push(step(3, tr(self.lang, "Handler"), if t.module == crate::CORE { format!("zwerk-mcp core_tools() → {}", t.name) } else { fill(tr(self.lang, "Module::mcp_tools() of {0}"), &[&t.module]) }));
                if t.writer {
                    v.push(step(4, tr(self.lang, "Write"), tr(self.lang, "zwerk_core::write / sale → audit_log under the MCP actor").into()));
                    v.push(step(5, tr(self.lang, "No SSE"), tr(self.lang, "own process without broadcast: open tabs see it on the next load").into()));
                }
                v.push(deep(slot("platform:mcp", tr(self.lang, "MCP server (zwerk-mcp)"), "🔌", None)));
            }
            "module" => {
                v.push(step(1, tr(self.lang, "Switch on"), tr(self.lang, "zwerk-server main.rs modules() (Cargo feature)").into()));
                v.push(step(2, tr(self.lang, "Migrations"), format!("init_modules → _migrations(module = \"{rest}\")")));
                v.push(step(3, tr(self.lang, "Routes"), if rest == crate::CORE { tr(self.lang, "Core REST /api/…").into() } else { fill(tr(self.lang, "/api/m/{0}/… (same auth/CSRF)"), &[&rest]) }));
                v.push(step(4, tr(self.lang, "UI"), tr(self.lang, "/api/meta (actions, jobs) + /modules.js").into()));
                v.push(deep(slot("platform:modules", tr(self.lang, "Modules"), "🧩", None)));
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
        crate::schema::test_registry();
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
        crate::schema::test_registry();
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
        assert!(arch.to_string().contains("zwerk-mcp is a separate process without broadcast"));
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
        crate::schema::test_registry();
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
        crate::schema::test_registry();
        let w = wiki().with_lang(Lang::De);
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
        crate::schema::test_registry();
        let w = wiki().with_lang(Lang::De);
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
