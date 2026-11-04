-- 2026-11-04: sale model (plan 2026-11-03_zwerk-sale-model). SCHEMA ONLY — the data comes from the clean import,
-- whose post-import step (zwerk-notion `post_import`) applies every data rule. A sale no longer edits the product:
-- Lead Time becomes a computed field over Bestand (quantity = units on hand) + the checkboxes Wiederholbar /
-- Eigenfertigung / Reserviert. Discount Price is retired (Preis* + Vergleichspreis; "🏷 Preis senken").
ALTER TABLE products ADD COLUMN repeatable INTEGER NOT NULL DEFAULT 0;
ALTER TABLE products ADD COLUMN own_make INTEGER NOT NULL DEFAULT 0;
ALTER TABLE products ADD COLUMN reserved INTEGER NOT NULL DEFAULT 0;
-- Lead Time is a formula from now on (its options stay in prop_options for the colours)
ALTER TABLE products DROP COLUMN lead_time;

-- Discount Price: column and every saved-view reference removed (pattern of migration 005)
UPDATE views SET config = json_set(config, '$.columns', (SELECT json_group_array(json(value)) FROM json_each(views.config, '$.columns')
  WHERE json_extract(value, '$.field') <> 'discount_price'))
  WHERE entity = 'products' AND json_type(config, '$.columns') = 'array';
UPDATE views SET config = json_set(config, '$.sorts', (SELECT json_group_array(json(value)) FROM json_each(views.config, '$.sorts')
  WHERE json_extract(value, '$.field') <> 'discount_price'))
  WHERE entity = 'products' AND json_type(config, '$.sorts') = 'array';
UPDATE views SET config = json_set(config, '$.filter.items', (SELECT json_group_array(json(value)) FROM json_each(views.config, '$.filter.items')
  WHERE coalesce(json_extract(value, '$.field'), '') <> 'discount_price'))
  WHERE entity = 'products' AND json_type(config, '$.filter.items') = 'array';
UPDATE views SET config = json_remove(config, '$.aggs.discount_price') WHERE entity = 'products' AND json_type(config, '$.aggs.discount_price') IS NOT NULL;
UPDATE views SET config = json_set(config, '$.group', json('null')) WHERE entity = 'products' AND json_extract(config, '$.group.field') = 'discount_price';
DELETE FROM prop_options WHERE entity = 'products' AND field = 'discount_price';
DELETE FROM audit_log WHERE entity = 'products' AND field = 'discount_price';
ALTER TABLE products DROP COLUMN discount_price;

-- Positionen: snapshot of what was sold (old Aufträge stay correct after the product is edited or deleted);
-- cover = the product's first image only
ALTER TABLE order_items ADD COLUMN artikel_no INTEGER;
ALTER TABLE order_items ADD COLUMN name TEXT;
ALTER TABLE order_items ADD COLUMN cover TEXT;
ALTER TABLE order_items ADD COLUMN details TEXT;

-- Prüfliste: a kind per entry (order · sold_no_order · sold_canceled_only · available_no_stock · no_lead_time ·
-- client_note_split), one entry per (Notion page, kind); client_id for client entries
CREATE TABLE import_review_new (
  id INTEGER PRIMARY KEY, product_notion_id TEXT NOT NULL, product_id INTEGER REFERENCES products(id),
  client_id INTEGER REFERENCES clients(id), kind TEXT NOT NULL DEFAULT 'order',
  reason TEXT NOT NULL, raw TEXT NOT NULL, created_at TEXT NOT NULL,
  resolved_at TEXT, resolved_by TEXT, resolution TEXT, UNIQUE (product_notion_id, kind)
);
INSERT INTO import_review_new (id, product_notion_id, product_id, reason, raw, created_at, resolved_at, resolved_by, resolution)
  SELECT id, product_notion_id, product_id, reason, raw, created_at, resolved_at, resolved_by, resolution FROM import_review;
DROP TABLE import_review;
ALTER TABLE import_review_new RENAME TO import_review;
