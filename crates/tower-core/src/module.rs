//! The module contract (ADR 0006 "modules are compile-time bricks"): a zwerk module is a crate that
//! implements [`Module`] and is switched into the one `zwerk` binary by a Cargo feature. Everything a
//! module contributes is declared here as DATA (migrations, job kinds, row actions, MCP tools, its UI
//! script) or as one narrow code hook (its axum routes under `/api/m/<id>/…`, the sale event).
//!
//! Dependency rule: a module crate depends on `zwerk-core` + helper crates (`zwerk-files`, `zwerk-print`)
//! only — never on another module crate and never on `zwerk-server`.
//!
//! The server keeps a `Vec<Arc<dyn Module>>` (assembled from Cargo features in its `main.rs`), runs each
//! module's migrations at start, nests its routes under `/api/m/<id>`, serves its UI script in
//! `/modules.js` and lists modules + row actions in `/api/meta`. `zwerk-mcp` collects [`McpTool`]s the
//! same way without linking the server.

use crate::{Db, Entity, Migration};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::broadcast;

/// A background job kind a module runs (`POST /api/m/<id>/jobs {kind, ids}`).
#[derive(Serialize, Clone, Copy, Debug)]
pub struct JobKind {
    pub kind: &'static str,
    pub label: &'static str,
}

/// Where a row action shows: on one row's detail page, or in the bar of a multi-row selection.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ActionScope {
    Row,
    Selection,
}

/// What a row action does: start a job of its module (`target` = job kind), call a module route
/// (`target` = path below `/api/m/<module>`), or run module UI code only (`target` names it).
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ActionKind {
    Job,
    Route,
    Ui,
}

/// A button on a row / a selection, declared as data. The UI renders it generically (label, title,
/// visibility); the click runs the handler the module's UI script registered under `id`
/// (`zw.registerModule({id, actions: {<action id>: ctx => …}})`), or — escape hatch for a bespoke
/// widget — `render: {<action id>: ctx => element}`.
#[derive(Serialize, Clone, Copy, Debug)]
pub struct RowAction {
    /// Unique per module; the UI handler key.
    pub id: &'static str,
    pub module: &'static str,
    pub entity: &'static str,
    pub scope: ActionScope,
    /// Leading icon (may be empty); shown before the label.
    pub icon: &'static str,
    /// Button text; `{n}` = number of selected rows (selection scope).
    pub label: &'static str,
    /// Tooltip.
    pub title: &'static str,
    pub kind: ActionKind,
    pub target: &'static str,
    /// Permission needed (None = everyone who can see the entity).
    pub permission: Option<&'static str>,
    /// Visibility condition evaluated by the UI. Known: `live` (row not in the trash / not the trash view).
    pub visible_if: Option<&'static str>,
    /// UI: collapse this button into the shared "Aktionen ▾" dropdown instead of a standalone button
    /// (only meaningful when several actions on one entity set this; a lone group action renders plain).
    pub group: bool,
    /// UI: do not render the button at all (feature retired but its job kind stays callable, e.g. via MCP).
    #[serde(default)]
    pub hidden: bool,
}

/// What a module's code gets from the host: the database, the data dir, the live-refresh channel.
pub struct Host {
    pub db: Arc<Db>,
    /// `<data>` — root of the file store (`files/`, `thumbs/`, `jobs/`, `exports/`, …).
    pub data: PathBuf,
    pub events: broadcast::Sender<String>,
}

impl Host {
    /// Live refresh: tell every open tab that rows of `entity` changed (same message as the core routes send).
    pub fn emit(&self, entity: &str, ids: &[i64], actor: &str, batch: Option<i64>) {
        emit(&self.events, entity, ids, actor, batch);
    }
}

/// The SSE `rows` event every write sends.
pub fn emit(events: &broadcast::Sender<String>, entity: &str, ids: &[i64], actor: &str, batch: Option<i64>) {
    let _ = events.send(json!({"kind": "rows", "entity": entity, "ids": ids, "actor": actor, "batch": batch}).to_string());
}

/// Context of one MCP tool call.
pub struct ToolCtx<'a> {
    pub db: &'a Db,
    /// `<data>` dir (file store root).
    pub data: &'a Path,
    /// Audit-log actor of this MCP session, e.g. `mcp:default`.
    pub actor: &'a str,
}

/// One MCP tool a module contributes to `zwerk-mcp`. `def` returns `{name, description, inputSchema}`.
/// `writer` tools are listed and callable only with `ZWERK_MCP_ROLE=writer`.
#[derive(Clone, Copy)]
pub struct McpTool {
    pub name: &'static str,
    pub writer: bool,
    pub def: fn() -> Value,
    pub call: fn(&ToolCtx, &Value) -> anyhow::Result<Value>,
}

/// One insight mark of the X-ray view (hold Opt/Alt in the UI, ADR 0008). `field` = a field key of the
/// entity (the cell / property gets the colour + tooltip), or `""` = a row-level line in the detail's
/// insight panel. Readiness states (drawn as a cell frame): `missing` (red) · `warn` (amber) · `ok` (green).
/// Origin states (cell fill; core emits them for the last writer of each field): `info` (a person, no fill) ·
/// `research` (blue) · `enrich` (violet) · `legacy` (grey: old mapping tool / Notion import) · `agent` (brown).
/// `group` names the aspect (e.g. "Pamono", "Enrich") — the panel groups row lines by it.
#[derive(Serialize, Clone, Debug)]
pub struct Mark {
    pub row: i64,
    pub field: String,
    pub state: &'static str,
    pub group: &'static str,
    pub note: String,
}

impl Mark {
    pub fn new(row: i64, field: &str, state: &'static str, group: &'static str, note: impl Into<String>) -> Self {
        Mark { row, field: field.to_string(), state, group, note: note.into() }
    }
}

/// A zwerk module. Every method but `id`/`label` has an empty default, so a module declares only what it has.
pub trait Module: Send + Sync {
    /// Stable id: URL segment (`/api/m/<id>`), `_migrations.module`, UI module id.
    fn id(&self) -> &'static str;
    fn label(&self) -> &'static str;
    /// Permission a user needs to see the module at all (None = everyone).
    fn permission(&self) -> Option<&'static str> {
        None
    }
    /// Entities the module adds to the registry. The binary assembles the registry from every module's
    /// entities at startup ([`init_registry`]); entity keys must be unique across modules.
    fn entities(&self) -> &'static [Entity] {
        &[]
    }
    /// Schema migrations, recorded as `_migrations(<id>, name)`; run in order at server start.
    fn migrations(&self) -> &'static [Migration] {
        &[]
    }
    /// The module's HTTP routes, relative paths (`/jobs`, `/{id}`); the server nests them under
    /// `/api/m/<id>` behind the same auth/CSRF layer as the core routes.
    #[cfg(feature = "web")]
    fn routes(&self, _host: Arc<Host>) -> Option<axum::Router> {
        None
    }
    fn row_actions(&self) -> &'static [RowAction] {
        &[]
    }
    fn job_kinds(&self) -> &'static [JobKind] {
        &[]
    }
    fn mcp_tools(&self) -> Vec<McpTool> {
        vec![]
    }
    /// The module's UI script (plain JS, ADR 0003), embedded from the crate; served in `/modules.js`.
    fn ui_js(&self) -> Option<&'static str> {
        None
    }
    /// X-ray marks for these rows of `entity` (read-only, called by `POST /api/insight/{entity}` when the
    /// user holds Opt/Alt). Must be cheap: it runs for every row of the open table view. Core adds the
    /// per-field provenance (last writer) itself; a module adds what only it knows (channel readiness, …).
    fn insights(&self, _c: &rusqlite::Connection, _entity: &str, _ids: &[i64]) -> anyhow::Result<Vec<Mark>> {
        Ok(vec![])
    }
    /// Event: a sale committed for these products (after commit, detached from the request).
    fn on_sale(&self, _host: &Arc<Host>, _product_ids: &[i64]) {}
}

/// zwerk-core as a module: the six Zeitwerk entities and migrations 001–009. Its routes are the core
/// REST API of `zwerk-server` (`/api/rows`, `/api/query`, …), not nested ones.
pub struct CoreModule;

impl Module for CoreModule {
    fn id(&self) -> &'static str {
        crate::CORE
    }
    fn label(&self) -> &'static str {
        "Zeitwerk"
    }
    fn entities(&self) -> &'static [Entity] {
        crate::schema::core_entities()
    }
    fn migrations(&self) -> &'static [Migration] {
        crate::MIGRATIONS
    }
}

/// Assemble the registry from the modules' entities (in module order) and fill it — once, at startup,
/// before anything reads `registry()`. Errors on a duplicate entity key across modules.
pub fn init_registry<'a>(mods: impl IntoIterator<Item = &'a dyn Module>) -> anyhow::Result<()> {
    let mut all: Vec<Entity> = Vec::new();
    for m in mods {
        for e in m.entities() {
            anyhow::ensure!(all.iter().all(|x| x.key != e.key), "module {}: entity {} is already registered", m.id(), e.key);
            all.push(e.clone());
        }
    }
    crate::schema::init(all)
}

/// Permission check. Roles are not modelled yet (philip / artur hold `*`), so every logged-in user
/// passes; this is the one place a real check lands when the first non-global permission exists.
pub fn permits(_user: &str, _permission: Option<&str>) -> bool {
    true
}

/// HTTP glue shared by the server and module routes (axum types; only with feature `web`).
#[cfg(feature = "web")]
pub mod web {
    use crate::write::Conflict;
    use axum::Json;
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use serde_json::json;

    /// The logged-in user; the auth middleware puts it into the request extensions.
    #[derive(Clone)]
    pub struct User {
        pub name: String,
        pub csrf: String,
    }

    /// JSON error `{"error": …}`: a version conflict → 409, "not found" → 404, anything else → 400.
    pub struct ApiError(pub StatusCode, pub String);
    impl IntoResponse for ApiError {
        fn into_response(self) -> Response {
            (self.0, Json(json!({"error": self.1}))).into_response()
        }
    }
    impl From<anyhow::Error> for ApiError {
        fn from(e: anyhow::Error) -> Self {
            if let Some(c) = e.downcast_ref::<Conflict>() {
                return ApiError(StatusCode::CONFLICT, c.to_string());
            }
            let s = format!("{e:#}");
            let code = if s.contains("not found") { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST };
            ApiError(code, s)
        }
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    struct Dup;
    impl Module for Dup {
        fn id(&self) -> &'static str {
            "dup"
        }
        fn label(&self) -> &'static str {
            "Dup"
        }
        fn entities(&self) -> &'static [Entity] {
            &crate::schema::core_entities()[..1]
        }
    }

    #[test]
    fn duplicate_entity_key_across_modules_is_refused() {
        let mods: [&dyn Module; 2] = [&CoreModule, &Dup];
        let e = init_registry(mods).unwrap_err().to_string();
        assert!(e.contains("module dup: entity products is already registered"), "{e}");
    }
}
