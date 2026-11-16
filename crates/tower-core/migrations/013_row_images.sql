-- 2026-11-16 (0.10.40): Kunden and Aufträge get their own image strip like products (was: images inside the
-- note body). Same shape as product_images; the owner column differs. Existing note images are moved in by
-- the one-off `zwerk-server migrate-note-images` (not here: it rewrites note_md and is audited).
CREATE TABLE client_images (
  id INTEGER PRIMARY KEY, client_id INTEGER NOT NULL REFERENCES clients(id), file_id INTEGER NOT NULL REFERENCES files(id),
  position INTEGER NOT NULL DEFAULT 0, alt TEXT, notion_block_id TEXT UNIQUE, created_at TEXT NOT NULL
);
CREATE INDEX ix_cimg_client ON client_images(client_id, position);
CREATE TABLE order_images (
  id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL REFERENCES orders(id), file_id INTEGER NOT NULL REFERENCES files(id),
  position INTEGER NOT NULL DEFAULT 0, alt TEXT, notion_block_id TEXT UNIQUE, created_at TEXT NOT NULL
);
CREATE INDEX ix_oimg_order ON order_images(order_id, position);
