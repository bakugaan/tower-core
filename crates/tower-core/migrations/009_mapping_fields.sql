-- 2026-11-05: mapping fields (plan 2026-11-04_zwerk-mapping-integration, step 2). The texts the enrich pipeline
-- produces and Shopify shows (SEO meta description + English translations). Never in Notion (it would have
-- bloated the page); in zwerk they sit in the collapsed detail section "SEO & Übersetzung".
ALTER TABLE products ADD COLUMN meta_description TEXT;
ALTER TABLE products ADD COLUMN title_en TEXT;
ALTER TABLE products ADD COLUMN description_en TEXT;
ALTER TABLE products ADD COLUMN meta_description_en TEXT;
ALTER TABLE products ADD COLUMN material_en TEXT;
