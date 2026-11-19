//! The app identity (ADR 0016, second-app plan step 5): which app this process is — its name, version, env
//! prefix, database file and default doc dir. The kernel reads every env name through [`var_os`]
//! (`<prefix>_DATA`, `<prefix>_DOC`, `<prefix>_MCP_ROLE`, …), so two apps share the kernel with their own
//! variables. The binary sets it once, first thing in `main` ([`set`]); unset = a neutral fallback (tests).

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

/// One app on the kernel.
#[derive(Clone, Copy, Debug)]
pub struct App {
    /// Short app name: `/health.app`, the brand, the MCP server name, the cookie / storage prefix.
    pub name: &'static str,
    /// The app's version (its workspace version, `env!("CARGO_PKG_VERSION")` of the binary crate).
    pub version: &'static str,
    /// Env prefix without the underscore, e.g. `APP` → `APP_DATA`, `APP_DOC`, `APP_MCP_ROLE`.
    pub env_prefix: &'static str,
    /// Database file inside the data dir.
    pub db_file: &'static str,
    /// Default doc dir (the wiki's prose), relative to `$HOME`, when `<prefix>_DOC` is unset.
    pub doc_home: &'static str,
    /// Prefix of the app's own crates and binaries: `crates/<bin>-server` → `<bin>-server`, `<bin>-mcp`, and the
    /// default crate dir `crates/<bin>-<module id>` of a feature module (see `Module::crate_dir`).
    pub bin: &'static str,
    /// Default HTTP port of `<bin>-server serve`.
    pub port: u16,
}

const FALLBACK: App = App { name: "app", version: "0.0.0", env_prefix: "APP", db_file: "app.db", doc_home: "docs", bin: "app", port: 8080 };

static APP: OnceLock<App> = OnceLock::new();

/// Set the app identity (first call wins; later calls with the same app are no-ops).
pub fn set(app: App) {
    let _ = APP.set(app);
}

/// The app identity of this process.
pub fn get() -> &'static App {
    APP.get().unwrap_or(&FALLBACK)
}

/// `<prefix>_<suffix>`, e.g. `env("DOC")` → `APP_DOC`.
pub fn env(suffix: &str) -> String {
    format!("{}_{suffix}", get().env_prefix)
}

/// The value of `<prefix>_<suffix>`.
pub fn var_os(suffix: &str) -> Option<OsString> {
    std::env::var_os(env(suffix))
}

/// The data dir: `<prefix>_DATA`, else found next to the binary (a `data/` dir beside the workspace's
/// `Cargo.toml`, or the `data/` dir the binary sits in), else `./data`.
pub fn data_dir() -> PathBuf {
    var_os("DATA").map(PathBuf::from).unwrap_or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| {
                let mut d = p.parent()?.to_path_buf();
                for _ in 0..4 {
                    if d.join("Cargo.toml").exists() {
                        return Some(d.join("data"));
                    }
                    if d.file_name().is_some_and(|n| n == "data") {
                        return Some(d);
                    }
                    d = d.parent()?.to_path_buf();
                }
                None
            })
            .unwrap_or_else(|| PathBuf::from("data"))
    })
}

/// Replace the app placeholders in a generated text: `{ENV}` → env prefix, `{DOC_HOME}` → default doc dir,
/// `{APP_NAME}` → name, `{APP_BIN}` → crate/binary prefix, `{APP_DB}` → database file, `{APP_PORT}` → port.
pub fn fill(s: &str) -> String {
    if !s.contains('{') {
        return s.to_string();
    }
    let a = get();
    s.replace("{ENV}", a.env_prefix)
        .replace("{DOC_HOME}", a.doc_home)
        .replace("{APP_NAME}", a.name)
        .replace("{APP_BIN}", a.bin)
        .replace("{APP_DB}", a.db_file)
        .replace("{APP_PORT}", &a.port.to_string())
}
