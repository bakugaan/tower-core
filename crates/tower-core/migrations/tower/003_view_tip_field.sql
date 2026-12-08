-- The view's "Progress in tooltip" switch (`tip_progress: true`) becomes the general tooltip field setting
-- (`tip_field: "progress"`); a switched-off flag is simply dropped (absent = the entity's tip_fields rule).
UPDATE views SET config = json_remove(json_set(config, '$.tip_field', 'progress'), '$.tip_progress')
 WHERE json_valid(config) AND json_extract(config, '$.tip_progress') = 1;
UPDATE views SET config = json_remove(config, '$.tip_progress')
 WHERE json_valid(config) AND json_type(config, '$.tip_progress') IS NOT NULL;
