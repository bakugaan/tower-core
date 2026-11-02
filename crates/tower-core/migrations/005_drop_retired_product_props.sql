-- 2026-11-02: retired product properties !export, !sign, Selency Ready?, Alte Nr. — removed from data, views and import.
UPDATE views SET config = json_set(config, '$.columns', (SELECT json_group_array(json(value)) FROM json_each(views.config, '$.columns')
  WHERE json_extract(value, '$.field') NOT IN ('old_nr', 'flag_export', 'flag_sign', 'selency_ready')))
  WHERE entity = 'products' AND json_type(config, '$.columns') = 'array';
UPDATE views SET config = json_set(config, '$.sorts', (SELECT json_group_array(json(value)) FROM json_each(views.config, '$.sorts')
  WHERE json_extract(value, '$.field') NOT IN ('old_nr', 'flag_export', 'flag_sign', 'selency_ready')))
  WHERE entity = 'products' AND json_type(config, '$.sorts') = 'array';
UPDATE views SET config = json_set(config, '$.filter.items', (SELECT json_group_array(json(value)) FROM json_each(views.config, '$.filter.items')
  WHERE coalesce(json_extract(value, '$.field'), '') NOT IN ('old_nr', 'flag_export', 'flag_sign', 'selency_ready')))
  WHERE entity = 'products' AND json_type(config, '$.filter.items') = 'array';
UPDATE views SET config = json_set(config, '$.group', json('null'))
  WHERE entity = 'products' AND json_extract(config, '$.group.field') IN ('old_nr', 'flag_export', 'flag_sign', 'selency_ready');
DELETE FROM prop_options WHERE entity = 'products' AND field IN ('old_nr', 'flag_export', 'flag_sign', 'selency_ready');
DELETE FROM audit_log WHERE entity = 'products' AND field IN ('old_nr', 'flag_export', 'flag_sign', 'selency_ready');
ALTER TABLE products DROP COLUMN old_nr;
ALTER TABLE products DROP COLUMN flag_export;
ALTER TABLE products DROP COLUMN flag_sign;
ALTER TABLE products DROP COLUMN selency_ready;
