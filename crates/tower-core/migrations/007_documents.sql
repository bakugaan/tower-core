-- 2026-11-04: Dokumente — files of any type attached to a row (Kunden, Produkte, Aufträge), shown as a strip on the
-- detail page below the linked views. The bytes live in `files` (content-addressed); removal is soft (deleted_at).
CREATE TABLE documents (
  id INTEGER PRIMARY KEY, entity TEXT NOT NULL, row_id INTEGER NOT NULL, file_id INTEGER NOT NULL REFERENCES files(id),
  name TEXT NOT NULL, position INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, created_by TEXT, deleted_at TEXT
);
CREATE INDEX ix_documents_row ON documents(entity, row_id, position);
