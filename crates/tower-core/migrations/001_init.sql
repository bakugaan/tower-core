-- zwerk schema v1. Every entity row: id, version (bumped on each write), created_at, updated_at,
-- deleted_at (trash), note_md (Markdown body), notion_id (re-import key).
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);

CREATE TABLE clients (
  id INTEGER PRIMARY KEY, notion_id TEXT UNIQUE, notion_edited TEXT,
  version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  display_no INTEGER UNIQUE, name TEXT NOT NULL DEFAULT '', email TEXT, phone TEXT, address TEXT,
  kunden_nr REAL, found_us TEXT, sought_products TEXT, notes TEXT,
  order_kinds TEXT NOT NULL DEFAULT '[]', good_customer INTEGER NOT NULL DEFAULT 0,
  mail_sent INTEGER NOT NULL DEFAULT 0, last_purchase_legacy TEXT,
  icon TEXT, note_md TEXT NOT NULL DEFAULT ''
);

CREATE TABLE products (
  id INTEGER PRIMARY KEY, notion_id TEXT UNIQUE, notion_edited TEXT,
  version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  artikel_no INTEGER UNIQUE, name TEXT NOT NULL DEFAULT '', old_nr TEXT, description TEXT, extra_info TEXT,
  category TEXT, style TEXT NOT NULL DEFAULT '[]', color TEXT, material TEXT, dimensions TEXT, weight_kg REAL,
  designer TEXT, manufacturer TEXT, origin TEXT, state TEXT NOT NULL DEFAULT '[]', kind TEXT NOT NULL DEFAULT '[]',
  ek REAL, price REAL, discount_price REAL, uvp REAL, compare_price REAL, quantity REAL, pieces_per_unit REAL,
  lead_time TEXT, progress TEXT, posted_to TEXT NOT NULL DEFAULT '[]', location TEXT NOT NULL DEFAULT '[]',
  date_of_upload TEXT, label INTEGER NOT NULL DEFAULT 0, flag_export INTEGER NOT NULL DEFAULT 0,
  flag_sign INTEGER NOT NULL DEFAULT 0, selency_ready INTEGER NOT NULL DEFAULT 0,
  parent_id INTEGER REFERENCES products(id),
  icon TEXT, note_md TEXT NOT NULL DEFAULT ''
);
CREATE INDEX ix_products_parent ON products(parent_id);

CREATE TABLE orders (
  id INTEGER PRIMARY KEY, notion_id TEXT UNIQUE, source_product_notion_id TEXT UNIQUE,
  version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  order_no INTEGER UNIQUE, client_id INTEGER REFERENCES clients(id), date TEXT, status TEXT, kind TEXT,
  salesperson TEXT, channel TEXT, external_ref TEXT, delivery_address TEXT, discount REAL, payment_state TEXT,
  carrier TEXT, tracking TEXT, pickup INTEGER NOT NULL DEFAULT 0, invoice_ref TEXT, origin TEXT,
  icon TEXT, note_md TEXT NOT NULL DEFAULT ''
);
CREATE INDEX ix_orders_client ON orders(client_id);

CREATE TABLE order_items (
  id INTEGER PRIMARY KEY, version INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  order_id INTEGER REFERENCES orders(id), product_id INTEGER REFERENCES products(id),
  quantity REAL, list_price REAL, sale_price REAL, note TEXT, note_md TEXT NOT NULL DEFAULT ''
);
CREATE INDEX ix_items_order ON order_items(order_id);
CREATE INDEX ix_items_product ON order_items(product_id);

CREATE TABLE parts (
  id INTEGER PRIMARY KEY, notion_id TEXT UNIQUE, notion_edited TEXT,
  version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  name TEXT NOT NULL DEFAULT '', description TEXT, dimensions TEXT, quantity REAL, unit_price REAL,
  icon TEXT, note_md TEXT NOT NULL DEFAULT ''
);
CREATE TABLE part_products (part_id INTEGER NOT NULL, product_id INTEGER NOT NULL, PRIMARY KEY (part_id, product_id));
CREATE INDEX ix_part_products_p ON part_products(product_id);

CREATE TABLE partners (
  id INTEGER PRIMARY KEY, notion_id TEXT UNIQUE, notion_edited TEXT,
  version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  name TEXT NOT NULL DEFAULT '', icon TEXT, note_md TEXT NOT NULL DEFAULT ''
);
CREATE TABLE partner_products (partner_id INTEGER NOT NULL, product_id INTEGER NOT NULL, PRIMARY KEY (partner_id, product_id));
CREATE INDEX ix_partner_products_p ON partner_products(product_id);

CREATE TABLE upload_durations (
  id INTEGER PRIMARY KEY, notion_id TEXT UNIQUE, notion_edited TEXT,
  version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  name TEXT NOT NULL DEFAULT '', kind TEXT, product_id INTEGER REFERENCES products(id), notiz TEXT,
  duration_min_legacy REAL, icon TEXT, note_md TEXT NOT NULL DEFAULT ''
);

CREATE TABLE files (
  id INTEGER PRIMARY KEY, sha256 TEXT NOT NULL UNIQUE, ext TEXT NOT NULL, mime TEXT NOT NULL,
  bytes INTEGER NOT NULL, width INTEGER, height INTEGER, orig_name TEXT, source_url_key TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX ix_files_srckey ON files(source_url_key);

CREATE TABLE product_images (
  id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL REFERENCES products(id), file_id INTEGER NOT NULL REFERENCES files(id),
  position INTEGER NOT NULL DEFAULT 0, alt TEXT, notion_block_id TEXT UNIQUE, created_at TEXT NOT NULL
);
CREATE INDEX ix_pimg_product ON product_images(product_id, position);

-- select / multi-select / status options per field, with colour and status group
CREATE TABLE prop_options (
  entity TEXT NOT NULL, field TEXT NOT NULL, name TEXT NOT NULL, color TEXT NOT NULL DEFAULT 'default',
  grp TEXT, position INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (entity, field, name)
);

CREATE TABLE views (
  id INTEGER PRIMARY KEY, entity TEXT NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL DEFAULT 'table',
  position INTEGER NOT NULL DEFAULT 0, config TEXT NOT NULL DEFAULT '{}', notion_view_id TEXT UNIQUE,
  import_note TEXT, version INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);

CREATE TABLE batches (
  id INTEGER PRIMARY KEY, actor TEXT NOT NULL, ts TEXT NOT NULL, label TEXT NOT NULL, undone INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE audit_log (
  id INTEGER PRIMARY KEY, batch_id INTEGER REFERENCES batches(id), ts TEXT NOT NULL, actor TEXT NOT NULL,
  entity TEXT NOT NULL, row_id INTEGER NOT NULL, action TEXT NOT NULL, field TEXT, old TEXT, new TEXT
);
CREATE INDEX ix_audit_row ON audit_log(entity, row_id);

CREATE TABLE import_review (
  id INTEGER PRIMARY KEY, product_notion_id TEXT NOT NULL UNIQUE, product_id INTEGER REFERENCES products(id),
  reason TEXT NOT NULL, raw TEXT NOT NULL, created_at TEXT NOT NULL,
  resolved_at TEXT, resolved_by TEXT, resolution TEXT
);

CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, pw_hash TEXT NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE sessions (
  token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id), csrf TEXT NOT NULL,
  created_at TEXT NOT NULL, expires_at TEXT NOT NULL
);
CREATE TABLE login_failures (key TEXT NOT NULL, ts INTEGER NOT NULL);
CREATE INDEX ix_login_failures ON login_failures(key, ts);
