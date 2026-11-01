-- 2026-11-01: Upload-Dauer (Notion "Dauer Produkt Upload") had no use; removed with all references.
DROP TABLE IF EXISTS upload_durations;
DELETE FROM views WHERE entity = 'upload_durations';
DELETE FROM prop_options WHERE entity = 'upload_durations';
DELETE FROM audit_log WHERE entity = 'upload_durations';
