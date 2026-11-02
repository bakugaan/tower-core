-- 2026-11-02: Kunden — zwerk's "Alle Kunden" table is removed (the defaults:clients:Alle Kunden meta key keeps it from
-- being re-created); the Notion "Gallery" view is the first/default Kunden view.
DELETE FROM views WHERE entity = 'clients' AND name = 'Alle Kunden' AND notion_view_id IS NULL;
INSERT OR IGNORE INTO meta (key, value) VALUES ('defaults:clients:Alle Kunden', '2026-11-02');
UPDATE views SET position = 0 WHERE entity = 'clients' AND name = 'Gallery' AND type = 'gallery';
