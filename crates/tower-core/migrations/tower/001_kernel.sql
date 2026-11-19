-- Kernel baseline (ADR 0016 step 2): every table the kernel itself reads and writes, in its final shape.
-- Runs AFTER the modules' migrations: on a DB whose domain migrations already built these tables (the first
-- app's historic 001–013) every statement is a no-op; on a fresh DB of an app without them it creates the kernel.
-- Column definitions match the first app's tables exactly (`pragma table_info`), so both paths give the same schema.
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);

CREATE TABLE IF NOT EXISTS users (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, pw_hash TEXT NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS sessions (
  token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id), csrf TEXT NOT NULL,
  created_at TEXT NOT NULL, expires_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS login_failures (key TEXT NOT NULL, ts INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_login_failures ON login_failures(key, ts);

CREATE TABLE IF NOT EXISTS files (
  id INTEGER PRIMARY KEY, sha256 TEXT NOT NULL UNIQUE, ext TEXT NOT NULL, mime TEXT NOT NULL,
  bytes INTEGER NOT NULL, width INTEGER, height INTEGER, orig_name TEXT, source_url_key TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_files_srckey ON files(source_url_key);

-- select / multi-select / status options per field, with colour and status group
CREATE TABLE IF NOT EXISTS prop_options (
  entity TEXT NOT NULL, field TEXT NOT NULL, name TEXT NOT NULL, color TEXT NOT NULL DEFAULT 'default',
  grp TEXT, position INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (entity, field, name)
);

-- saved views; owner NULL = shared, <user name> = private (ADR 0010)
CREATE TABLE IF NOT EXISTS views (
  id INTEGER PRIMARY KEY, entity TEXT NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL DEFAULT 'table',
  position INTEGER NOT NULL DEFAULT 0, config TEXT NOT NULL DEFAULT '{}', notion_view_id TEXT UNIQUE,
  import_note TEXT, version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  owner TEXT
);

CREATE TABLE IF NOT EXISTS batches (
  id INTEGER PRIMARY KEY, actor TEXT NOT NULL, ts TEXT NOT NULL, label TEXT NOT NULL, undone INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS audit_log (
  id INTEGER PRIMARY KEY, batch_id INTEGER REFERENCES batches(id), ts TEXT NOT NULL, actor TEXT NOT NULL,
  entity TEXT NOT NULL, row_id INTEGER NOT NULL, action TEXT NOT NULL, field TEXT, old TEXT, new TEXT
);
CREATE INDEX IF NOT EXISTS ix_audit_row ON audit_log(entity, row_id);

-- personal arrangement (Start page layout, …): not business data, not audited
CREATE TABLE IF NOT EXISTS user_prefs (
  user_id INTEGER NOT NULL REFERENCES users(id), key TEXT NOT NULL, value_json TEXT NOT NULL, updated_at TEXT NOT NULL,
  PRIMARY KEY (user_id, key)
);

-- files of any type attached to a row of any entity; removal is soft (deleted_at)
CREATE TABLE IF NOT EXISTS documents (
  id INTEGER PRIMARY KEY, entity TEXT NOT NULL, row_id INTEGER NOT NULL, file_id INTEGER NOT NULL REFERENCES files(id),
  name TEXT NOT NULL, position INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, created_by TEXT, deleted_at TEXT
);
CREATE INDEX IF NOT EXISTS ix_documents_row ON documents(entity, row_id, position);
