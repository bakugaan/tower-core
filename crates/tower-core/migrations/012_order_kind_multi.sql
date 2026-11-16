-- 2026-11-16: Auftrag "Art" (orders.kind) Select -> Multi: one order can be e.g. Verkauf + Restaurierung.
-- Values become JSON arrays; saved-view filters on it switch to the multi comparators.
UPDATE orders SET kind = CASE WHEN kind IS NULL OR trim(kind) = '' THEN NULL ELSE json_array(kind) END
  WHERE kind IS NULL OR NOT (json_valid(kind) AND json_type(kind) = 'array');
UPDATE views SET config = replace(replace(config,
    '{"field":"kind","cmp":"is_any"', '{"field":"kind","cmp":"has_any"'),
    '{"field":"kind","cmp":"is_none"', '{"field":"kind","cmp":"has_none"')
  WHERE entity = 'orders' AND config LIKE '%"field":"kind"%';
