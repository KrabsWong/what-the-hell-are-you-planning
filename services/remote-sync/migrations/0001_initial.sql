-- Initial Cloudflare D1 schema for remote workspace storage.

CREATE TABLE IF NOT EXISTS server_meta (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    server_rev INTEGER NOT NULL,
    next_device_id INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

INSERT OR IGNORE INTO server_meta (id, server_rev, next_device_id, updated_at)
VALUES (1, 0, 1, 0);

CREATE TABLE IF NOT EXISTS devices (
    device_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    platform TEXT NOT NULL,
    last_seen_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS server_commits (
    server_rev INTEGER PRIMARY KEY,
    device_id INTEGER NOT NULL,
    client_gen INTEGER NOT NULL,
    changed_keys TEXT NOT NULL,
    committed_at INTEGER NOT NULL,
    UNIQUE(device_id, client_gen)
);

CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS projects (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS topics (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_topics_project ON topics(project_id);

CREATE TABLE IF NOT EXISTS research_requests (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    owner_key TEXT NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS tasks (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    topic_id INTEGER,
    stage TEXT NOT NULL,
    archived INTEGER NOT NULL,
    automation_id INTEGER,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tasks_project ON tasks(project_id, stage, archived);

CREATE TABLE IF NOT EXISTS policies (
    position INTEGER NOT NULL,
    stage INTEGER PRIMARY KEY,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS automations (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS occurrence_snapshots (
    hash TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    refs INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS automation_occurrences (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    automation_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    unread INTEGER NOT NULL,
    activity_utc INTEGER NOT NULL,
    activity_rank INTEGER NOT NULL,
    activity_seq INTEGER NOT NULL,
    reference_time INTEGER NOT NULL,
    trigger_key TEXT NOT NULL,
    snapshot_hash TEXT NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_occ_trigger ON automation_occurrences(automation_id, trigger_key);
CREATE INDEX IF NOT EXISTS idx_occ_activity ON automation_occurrences(activity_utc DESC, activity_rank DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_occ_auto_unread ON automation_occurrences(automation_id) WHERE unread = 1;

CREATE TABLE IF NOT EXISTS runs (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL,
    occurrence_id INTEGER,
    status TEXT NOT NULL,
    research_kind TEXT,
    has_body INTEGER NOT NULL,
    body_bytes INTEGER NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_runs_task ON runs(task_id, status);
CREATE INDEX IF NOT EXISTS idx_runs_occurrence ON runs(occurrence_id);

CREATE TABLE IF NOT EXISTS run_bodies (
    run_id INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS publications (
    position INTEGER NOT NULL,
    id TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS attachments_index (
    sha256 TEXT PRIMARY KEY,
    r2_key TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS automation_leases (
    automation_id INTEGER NOT NULL,
    trigger_key TEXT NOT NULL,
    device_id INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (automation_id, trigger_key)
);
