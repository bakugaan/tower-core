//! Per-user preferences (ADR 0010): personal arrangement, not business data — the Start page layout, the sidebar
//! pins and the quickbar slots. Values are JSON; slot objects `{kind: view|record|module|link|action|create, id, label?, icon?}` only
//! *reference* views / records, so nothing here knows about ownership: the renderer drops slots the viewer
//! cannot see. Not audited. Delivered in `/api/meta.me.prefs`.

use crate::now;
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

/// Keys a client may write (v1: the Start page; `worktabs` = the open work tabs, ADR 0012). Unknown keys are refused so the table stays a closed list.
pub const KEYS: &[&str] = &["dashboard", "worktabs", "sidebar", "wiki_depth", "wiki_lang", "quickbar"];
/// Upper bound of one value (bytes of JSON) — a layout, not a document store.
const MAX_LEN: usize = 64 * 1024;

fn user_id(c: &Connection, user: &str) -> Result<i64> {
    c.query_row("SELECT id FROM users WHERE name = ?", [user], |r| r.get(0)).optional()?.ok_or_else(|| anyhow!("user {user} not found"))
}

/// Every pref of `user` as one JSON object (`{}` for none or an unknown user, e.g. the MCP actor).
pub fn all(c: &Connection, user: &str) -> Result<Value> {
    let mut st = c.prepare("SELECT p.key, p.value_json FROM user_prefs p JOIN users u ON u.id = p.user_id WHERE u.name = ? ORDER BY p.key")?;
    let rows = st.query_map([user], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut m = Map::new();
    for row in rows {
        let (k, v) = row?;
        m.insert(k, serde_json::from_str(&v).unwrap_or(Value::Null));
    }
    Ok(Value::Object(m))
}

/// Set (or with `Value::Null` clear) one pref of `user`.
pub fn set(c: &Connection, user: &str, key: &str, value: &Value) -> Result<()> {
    if !KEYS.contains(&key) {
        bail!("unknown pref {key}");
    }
    let uid = user_id(c, user)?;
    if value.is_null() {
        c.execute("DELETE FROM user_prefs WHERE user_id = ? AND key = ?", params![uid, key])?;
        return Ok(());
    }
    let raw = value.to_string();
    if raw.len() > MAX_LEN {
        bail!("pref {key} too large");
    }
    c.execute(
        "INSERT INTO user_prefs (user_id, key, value_json, updated_at) VALUES (?,?,?,?)
         ON CONFLICT(user_id, key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![uid, key, raw, now()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn set_read_clear_per_user() {
        crate::test_support::init();
        let c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        for u in ["philip", "artur"] {
            c.execute("INSERT INTO users (name, pw_hash, created_at) VALUES (?, '', '')", [u]).unwrap();
        }
        let d = json!({"slots": [{"kind": "view", "id": 3}]});
        set(&c, "philip", "dashboard", &d).unwrap();
        set(&c, "philip", "dashboard", &d).unwrap(); // upsert
        assert_eq!(all(&c, "philip").unwrap(), json!({"dashboard": d}));
        assert_eq!(all(&c, "artur").unwrap(), json!({}));
        assert_eq!(all(&c, "mcp:x").unwrap(), json!({}));
        set(&c, "philip", "sidebar", &d).unwrap(); // ADR 0010 part 4: sidebar pins
        assert_eq!(all(&c, "philip").unwrap(), json!({"dashboard": d, "sidebar": d}));
        set(&c, "philip", "sidebar", &Value::Null).unwrap();
        // ADR 0011 C1: the 1×8 quickbar strip is a pref like the others
        let q = json!({"slots": [{"kind": "record", "id": "x:1"}, null, null, null, null, null, null, null]});
        set(&c, "philip", "quickbar", &q).unwrap();
        assert_eq!(all(&c, "philip").unwrap()["quickbar"], q);
        set(&c, "philip", "quickbar", &Value::Null).unwrap();
        assert!(set(&c, "philip", "nope", &d).is_err());
        assert!(set(&c, "ghost", "dashboard", &d).is_err());
        set(&c, "philip", "dashboard", &Value::Null).unwrap();
        assert_eq!(all(&c, "philip").unwrap(), json!({}));
    }
}
