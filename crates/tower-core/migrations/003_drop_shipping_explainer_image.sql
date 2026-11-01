-- 2026-11-01: Notion "Verpackungsmaße" explainer screenshot (2da118ca76b1e6b47890143f462d8888e89819b0fa4c5d384f5467269e01b6da.png) was embedded in ~230 product
-- bodies and became their thumbnail. Removed from every product (images + note). Importer skips it (BLOCKED_IMAGES).
DELETE FROM product_images WHERE file_id IN (SELECT id FROM files WHERE sha256 = '2da118ca76b1e6b47890143f462d8888e89819b0fa4c5d384f5467269e01b6da');
UPDATE products SET note_md = replace(note_md, '![](/f/2da118ca76b1e6b47890143f462d8888e89819b0fa4c5d384f5467269e01b6da.png)' || char(10) || char(10), '') WHERE note_md LIKE '%2da118ca76b1e6b47890143f462d8888e89819b0fa4c5d384f5467269e01b6da%';
UPDATE products SET note_md = replace(note_md, '![](/f/2da118ca76b1e6b47890143f462d8888e89819b0fa4c5d384f5467269e01b6da.png)', '') WHERE note_md LIKE '%2da118ca76b1e6b47890143f462d8888e89819b0fa4c5d384f5467269e01b6da%';
