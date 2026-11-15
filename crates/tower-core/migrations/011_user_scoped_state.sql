-- 2026-11-15 (ADR 0010): user-scoped state.
-- views.owner: NULL = shared (every existing view), <user name> = private to that user. Positions stay dense
-- per owner scope (shared 0..n, each user's private views their own 0..n).
ALTER TABLE views ADD COLUMN owner TEXT;
-- personal arrangement (Start page layout, later quickbar slots): not business data, not audited.
CREATE TABLE user_prefs (
  user_id INTEGER NOT NULL REFERENCES users(id), key TEXT NOT NULL, value_json TEXT NOT NULL, updated_at TEXT NOT NULL,
  PRIMARY KEY (user_id, key)
);
