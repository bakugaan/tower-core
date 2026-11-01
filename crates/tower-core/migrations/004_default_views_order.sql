-- 2026-11-01: Lieferstatus is the first/default Aufträge view; zwerk's own unfiltered products "Galerie" is removed
-- (it sat in front of the Notion "Galerie" view and showed sold products; the Notion one filters Lead Time).
UPDATE views SET position = 0 WHERE entity = 'orders' AND name = 'Lieferstatus' AND notion_view_id IS NULL;
UPDATE views SET position = 1 WHERE entity = 'orders' AND name = 'Alle Aufträge' AND notion_view_id IS NULL;
DELETE FROM views WHERE entity = 'products' AND name = 'Galerie' AND notion_view_id IS NULL;
