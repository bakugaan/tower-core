//! Door settings: app-wide settings of one door — a module's entity or page (`AppSpec.nav` key, page id), `home` for
//! Start — edited in the door's settings overlay (right-click on the door in the nav or Start's module row) and in the
//! settings hub's Modules section. Not business data, not audited (like `prefs`, but shared by every user).
//! Delivered in `/api/meta.door_settings` as `{door: {key: value}}`. Keys are a closed list; v1: `icon` =
//! `"<sha>.<ext>"` of a file-store picture that replaces the door's own icon on every surface.

use crate::now;
use anyhow::{Result, bail};
use rusqlite::{Connection, params};
use serde_json::{Map, Value};

/// Keys a client may write.
pub const KEYS: &[&str] = &["icon"];

/// A door key: the identifier shape of entity keys and page ids (`[a-z0-9_-]`, 1–64 chars).
pub fn valid_door(door: &str) -> bool {
    (1..=64).contains(&door.len()) && door.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Every door setting as `{door: {key: value}}` (`{}` for none).
pub fn all(c: &Connection) -> Result<Value> {
    let mut st = c.prepare("SELECT door, key, value_json FROM door_settings ORDER BY door, key")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let mut m = Map::new();
    for row in rows {
        let (door, k, v) = row?;
        if let Value::Object(o) = m.entry(door).or_insert_with(|| Value::Object(Map::new())) {
            o.insert(k, serde_json::from_str(&v).unwrap_or(Value::Null));
        }
    }
    Ok(Value::Object(m))
}

/// Set (or with `Value::Null` clear) one setting of `door`; `actor` is recorded as the last writer.
pub fn set(c: &Connection, door: &str, key: &str, value: &Value, actor: &str) -> Result<()> {
    if !valid_door(door) {
        bail!("bad door {door:?}");
    }
    if !KEYS.contains(&key) {
        bail!("unknown door setting {key}");
    }
    if value.is_null() {
        c.execute("DELETE FROM door_settings WHERE door = ? AND key = ?", params![door, key])?;
        return Ok(());
    }
    c.execute(
        "INSERT INTO door_settings (door, key, value_json, updated_by, updated_at) VALUES (?,?,?,?,?)
         ON CONFLICT(door, key) DO UPDATE SET value_json = excluded.value_json, updated_by = excluded.updated_by, updated_at = excluded.updated_at",
        params![door, key, value.to_string(), actor, now()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn set_read_clear() {
        crate::test_support::init();
        let c = Connection::open_in_memory().unwrap();
        crate::migrate(&c).unwrap();
        assert_eq!(all(&c).unwrap(), json!({}));
        set(&c, "cases", "icon", &json!("a.png"), "philip").unwrap();
        set(&c, "cases", "icon", &json!("b.png"), "artur").unwrap(); // upsert
        set(&c, "home", "icon", &json!("c.png"), "philip").unwrap();
        assert_eq!(all(&c).unwrap(), json!({"cases": {"icon": "b.png"}, "home": {"icon": "c.png"}}));
        let by: String = c.query_row("SELECT updated_by FROM door_settings WHERE door = 'cases'", [], |r| r.get(0)).unwrap();
        assert_eq!(by, "artur");
        set(&c, "cases", "icon", &Value::Null, "philip").unwrap();
        assert_eq!(all(&c).unwrap(), json!({"home": {"icon": "c.png"}}));
        assert!(set(&c, "cases", "nope", &json!(1), "philip").is_err());
        for bad in ["", "Cases", "a/b", "../x", &"x".repeat(65)] {
            assert!(set(&c, bad, "icon", &json!("a.png"), "philip").is_err(), "{bad:?}");
        }
    }
}
