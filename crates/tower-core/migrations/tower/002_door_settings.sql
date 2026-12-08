-- App-wide settings of one door (a module's entity or page, Start = 'home'), set in its settings overlay (right-click
-- on the door). One row per (door, key); value_json is the setting's JSON value. Not business data, not audited.
CREATE TABLE IF NOT EXISTS door_settings (
  door TEXT NOT NULL, key TEXT NOT NULL, value_json TEXT NOT NULL, updated_by TEXT NOT NULL, updated_at TEXT NOT NULL,
  PRIMARY KEY (door, key)
);
