-- Remove automation and occurrence state from an existing remote workspace.
--
-- Older releases stored automations, their bounded occurrence history and the
-- owning task/run columns in D1. The domain no longer models any of it, so this
-- migration deletes automation-owned rows and rebuilds `tasks` and `runs`
-- without the removed columns. Rebuilding instead of `ALTER TABLE ... DROP
-- COLUMN` keeps the result compatible with SQLite and D1.

-- ---------------------------------------------------------------------------
-- Automation-owned runs, bodies, tasks, topics and requests
-- ---------------------------------------------------------------------------

-- Automation projects are identified by the container row and by its payload.
-- Matching is case-insensitive so both historical spellings are removed.

DELETE FROM run_bodies
WHERE run_id IN (
    SELECT id FROM runs
    WHERE occurrence_id IS NOT NULL
       OR task_id IN (
           SELECT id FROM tasks
           WHERE automation_id IS NOT NULL
              OR json_extract(payload, '$.automation_id') IS NOT NULL
              OR project_id IN (
                  SELECT id FROM projects
                  WHERE lower(kind) IN ('automation', 'automations')
                     OR lower(COALESCE(json_extract(payload, '$.kind'), '')) IN ('automation', 'automations')
              )
       )
);

DELETE FROM runs
WHERE occurrence_id IS NOT NULL
   OR task_id IN (
       SELECT id FROM tasks
       WHERE automation_id IS NOT NULL
          OR json_extract(payload, '$.automation_id') IS NOT NULL
          OR project_id IN (
              SELECT id FROM projects
              WHERE lower(kind) IN ('automation', 'automations')
                 OR lower(COALESCE(json_extract(payload, '$.kind'), '')) IN ('automation', 'automations')
          )
   );

DELETE FROM tasks
WHERE automation_id IS NOT NULL
   OR json_extract(payload, '$.automation_id') IS NOT NULL
   OR project_id IN (
       SELECT id FROM projects
       WHERE lower(kind) IN ('automation', 'automations')
          OR lower(COALESCE(json_extract(payload, '$.kind'), '')) IN ('automation', 'automations')
   );

DELETE FROM research_requests
WHERE json_extract(payload, '$.automation_id') IS NOT NULL
   OR CAST(json_extract(payload, '$.project_id') AS INTEGER) IN (
       SELECT id FROM projects
       WHERE lower(kind) IN ('automation', 'automations')
          OR lower(COALESCE(json_extract(payload, '$.kind'), '')) IN ('automation', 'automations')
   )
   OR CAST(json_extract(payload, '$.topic_id') AS INTEGER) IN (
       SELECT id FROM topics
       WHERE json_extract(payload, '$.automation_id') IS NOT NULL
          OR project_id IN (
              SELECT id FROM projects
              WHERE lower(kind) IN ('automation', 'automations')
                 OR lower(COALESCE(json_extract(payload, '$.kind'), '')) IN ('automation', 'automations')
          )
   );

DELETE FROM topics
WHERE json_extract(payload, '$.automation_id') IS NOT NULL
   OR project_id IN (
       SELECT id FROM projects
       WHERE lower(kind) IN ('automation', 'automations')
          OR lower(COALESCE(json_extract(payload, '$.kind'), '')) IN ('automation', 'automations')
   );

DELETE FROM projects
WHERE lower(kind) IN ('automation', 'automations')
   OR lower(COALESCE(json_extract(payload, '$.kind'), '')) IN ('automation', 'automations');

DELETE FROM run_bodies WHERE run_id NOT IN (SELECT id FROM runs);

-- ---------------------------------------------------------------------------
-- Automation-only metadata keys
-- ---------------------------------------------------------------------------

DELETE FROM meta
WHERE key IN (
    'max_concurrent_automations',
    'automation_schema_version',
    'automations',
    'automation_occurrences',
    'occurrence_snapshots',
    'automation_leases'
);

-- ---------------------------------------------------------------------------
-- Automation-only indexes and tables
-- ---------------------------------------------------------------------------

DROP INDEX IF EXISTS idx_occ_trigger;
DROP INDEX IF EXISTS idx_occ_activity;
DROP INDEX IF EXISTS idx_occ_auto_unread;
DROP INDEX IF EXISTS idx_runs_occurrence;

DROP TABLE IF EXISTS automation_occurrences;
DROP TABLE IF EXISTS occurrence_snapshots;
DROP TABLE IF EXISTS automations;
DROP TABLE IF EXISTS automation_leases;

-- ---------------------------------------------------------------------------
-- Rebuild `tasks` without `automation_id`
-- ---------------------------------------------------------------------------

DROP TABLE IF EXISTS tasks_rebuilt;

CREATE TABLE tasks_rebuilt (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    topic_id INTEGER,
    stage TEXT NOT NULL,
    archived INTEGER NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

INSERT INTO tasks_rebuilt (position, id, project_id, topic_id, stage, archived, payload, rev)
SELECT position, id, project_id, topic_id, stage, archived, payload, rev
FROM tasks;

DROP TABLE tasks;

ALTER TABLE tasks_rebuilt RENAME TO tasks;

CREATE INDEX IF NOT EXISTS idx_tasks_project ON tasks(project_id, stage, archived);

-- ---------------------------------------------------------------------------
-- Rebuild `runs` without `occurrence_id`
-- ---------------------------------------------------------------------------

DROP TABLE IF EXISTS runs_rebuilt;

CREATE TABLE runs_rebuilt (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    research_kind TEXT,
    has_body INTEGER NOT NULL,
    body_bytes INTEGER NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

INSERT INTO runs_rebuilt (position, id, task_id, status, research_kind, has_body, body_bytes, payload, rev)
SELECT position, id, task_id, status, research_kind, has_body, body_bytes, payload, rev
FROM runs;

DROP TABLE runs;

ALTER TABLE runs_rebuilt RENAME TO runs;

CREATE INDEX IF NOT EXISTS idx_runs_task ON runs(task_id, status);
