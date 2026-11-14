-- 2026-11-14: view positions become dense per entity (0..n by the old position, then id), so reordering
-- (zwerk_core::views::reorder) has no ties to resolve. The on-screen order does not change.
CREATE TEMP TABLE _view_pos AS
  SELECT id, ROW_NUMBER() OVER (PARTITION BY entity ORDER BY position, id) - 1 AS p FROM views;
UPDATE views SET position = (SELECT p FROM _view_pos WHERE _view_pos.id = views.id);
DROP TABLE _view_pos;
