# Solution: Remote cloud storage on Cloudflare D1 + R2 behind Tencent Cloud EdgeOne

**Status:** Implemented & Live · 2026-12-01 · Phases 1–4 complete; updated Worker deployed; local `Investment`, `Inspiration`, and `Automations` projects merged into D1 + R2 (`server_rev: 3`); live bootstrap/refresh verified on registered `device_id: 2`; `/Applications/Planning.app` updated and configured for `storage_mode: "remote"` (local SQLite untouched as read-only backup). Physical two-device concurrent validation remains optional follow-up  
**Related:** `PRODUCT.md`, `doc/ROUTE_ACTION_MATRIX.md`, `doc/RESEARCH_WORKFLOW_STRATEGY.md`, `AGENTS.md`

## Background

The desktop application supports a default local SQLite mode (`workspace/workspace.sqlite3`, schema v4) managed by `src/sqlite_v4.rs`, `src/persistence_journal.rs`, and `src/persistence_worker.rs`, alongside immutable local file copies in `attachments/` (`src/attachments.rs`). While this architecture works well on a single machine, switching between multiple macOS devices required manual folder copying or fragile file-sync tools that risk corrupting SQLite files and colliding entity IDs. The cloud-primary mode described here keeps the same ordered journal and receipt semantics but targets D1 + R2, and is selected with `storage_mode: "remote"`.

A read-only inspection of the live production workspace (`workspace/workspace.sqlite3`, schema v4, 62,201,856 bytes at design time) established the exact storage profile:

| Table | Rows | Payload size | Max row size | Share |
| :--- | ---: | ---: | ---: | ---: |
| `runs` | 380 | 50.92 MiB | 678.9 KiB | 85.8% |
| `run_bodies` | 279 | 4.69 MiB | 67.3 KiB | 7.9% |
| `tasks` | 259 | 1.15 MiB | 37.3 KiB | 1.9% |
| `meta` | 21 | 0.34 MiB | 207.9 KiB | 0.6% |
| `occurrence_snapshots` | 14 | 0.10 MiB | 12.7 KiB | 0.2% |
| `automation_occurrences` | 51 | 0.03 MiB | 0.7 KiB | < 0.1% |
| `automations`, `projects`, `policies`, `commits`, `database_identity` | 11,702 | ~0.04 MiB | 11.7 KiB | < 0.1% |
| **Total SQLite pages** | — | **59.33 MiB** | — | **100%** |

Three findings drive this design:

1. **Verbose streaming logs dominate database size**: `src/opencode.rs` and `src/codex.rs` emit `Event::Log` for every `tool_use` input/output (clipped at 8,000 chars), `reasoning` trace, duplicate `text` output, and `step_start`/`step_finish` marker, and `src/app/mod.rs::record_events` retains up to 2,000 log lines per `AgentRun`. As a result, `runs` consumes 50.92 MiB (85.8% of the entire database) and its largest row (678.9 KiB) already approaches Cloudflare D1's 1 MB row/parameter ceiling.
2. **Core domain state is manageable**: At design time, excluding streaming logs, the structured workspace—including 279 lazy-loaded report bodies in `run_bodies`—was estimated at roughly **7–8 MiB**. After merging the secondary Mac workspace and compacting terminal/superseded run prompts, the live production D1 `database_size` is **32,296,960 bytes (~30.8 MiB)** (with `runs` payload at 10,022,391 bytes), still well under Cloudflare D1's 500 MB free single-database limit.
3. **Direct cloud-primary fits the operator's workflow**: Rather than maintaining two diverging SQLite databases with offline conflict-resolution/CRDT sync (Local-First), the operator wants **Cloudflare D1 + R2 to be the single remote source of truth**, seeded via a one-time migration of existing local data. Because Cloudflare D1 exposes no raw TCP database port and is accessed exclusively over HTTPS through Cloudflare Workers, routing the Worker API behind **Tencent Cloud EdgeOne** provides low-latency dynamic acceleration for mainland China clients without custom TCP tunneling.

## Goals / Non-goals

### Goals

- **Cloud-primary structured storage on Cloudflare D1**: Use Cloudflare D1 (Free tier: 500 MB per database, up to 10 databases / 5 GB total, 5M row reads/day, 100k row writes/day) as the sole persisted source of truth for all ordinary Research data (`projects`, `topics`, `tasks`, `research_requests`, `runs`, `run_bodies`, `policies`, `publications`) and Automations data (`automations`, `automation_occurrences`, `occurrence_snapshots`, period outputs), plus shared workspace settings.
- **Attachment storage on Cloudflare R2**: Store all PDF, PNG, JPEG, and WebP attachments (`attachments/`, up to 25 MiB each) in Cloudflare R2 under content-addressed `content_sha256` object keys, with an on-demand local read cache for previewing and local agent execution.
- **Run storage slimming (logs + prompts)**: Strip noisy execution traces (`tool_use`, `reasoning`, duplicate `text`, `step_*`) from `AgentRun.logs`, keeping only compact lifecycle and failure diagnostics while preserving all four existing domain signals (`src/goal_steps.rs`, `src/retries.rs`, and `src/research.rs`). Keep the full agent prompt only while a run can still be dispatched, retried, resumed or used for report regeneration; terminal historical prompts are stored empty without removing run output, sources or input signatures.
- **Remove the Technical details UI**: Remove the **Technical details** button, menu item, modal section, and raw log viewer from the application UI (`src/controls.rs`, `src/run_views.rs`, `src/automation_views/render.rs`, `src/views/content.rs`, `src/run_errors.rs`, `src/archive_app.rs`, i18n catalogs, and related docs), leaving concise human-readable diagnostics on failed or blocked steps.
- **EdgeOne acceleration proxy**: Route desktop HTTPS API requests through Tencent Cloud EdgeOne to the Cloudflare Worker origin with strict cache bypass and tuned WAF/payload rules.
- **One-time verified migration**: Provide a safe, idempotent migration CLI that transforms local `workspace.sqlite3` (slimming logs and stripping machine-local paths) and uploads all database rows to D1 and all files in `attachments/` to R2, verifying row counts and byte-for-byte payloads while leaving the local directory untouched as a backup.

### Non-goals

- Local-First offline write queues, dual-SQLite bidirectional sync, or automated CRDT merge logic.
- Cross-device synchronization of ephemeral agent working directories (`projects/project-*/`, `automations/`), active CLI subprocesses, or ego(lite) browser sessions.
- Multi-user accounts, OAuth portals, or multi-tenant billing; the system targets a single operator across multiple personal devices using a shared bearer token.
- Rewriting `u64` domain identifiers across the codebase into UUID strings.

## Design

### System topology

```mermaid
flowchart LR
    subgraph DeviceA["Device A (macOS)"]
        UIA["TaskApp UI (gpui-kit)"] --> StoreA["In-memory Store"]
        StoreA --> PWA["Remote persistence worker"]
        ConfigA["Machine-local remote-config.json"] -.-> PWA
        CacheA["Local attachment cache (by sha256)"] -.-> UIA
    end

    subgraph Edge["Tencent Cloud EdgeOne"]
        EO["Acceleration domain api.example.com (Cache bypass, WAF tuned)"]
    end

    subgraph CF["Cloudflare"]
        CFW["Cloudflare Workers HTTPS API (/v1/*)"]
        RLY["Pages Function relay (wthayp-remote-relay.pages.dev)"]
        D1[("Cloudflare D1 (Primary DB, 500 MB free)")]
        D1A[("Optional future D1 shards (up to 10 DBs / 5 GB)")]
        R2[("Cloudflare R2 Bucket (attachments/)")]
        CFW --> D1
        CFW -.-> D1A
        CFW --> R2
        RLY -->|"service binding"| CFW
    end

    subgraph DeviceB["Device B (macOS)"]
        PWB["Remote persistence worker"] --> StoreB["In-memory Store"]
        StoreB --> UIB["TaskApp UI (gpui-kit)"]
    end

    PWA -->|"HTTPS + Bearer token"| EO
    PWB -->|"HTTPS + Bearer token"| EO
    EO -->|"HTTPS origin wthayp-remote-relay.pages.dev"| RLY
```

### Runtime request flows

```mermaid
sequenceDiagram
    participant App as Desktop App
    participant EO as Tencent EdgeOne
    participant W as Cloudflare Worker
    participant D1 as Cloudflare D1
    participant R2 as Cloudflare R2

    Note over App,D1: Startup hydration (no local SQLite DB)
    App->>EO: GET /v1/bootstrap (Bearer token)
    EO->>W: Forward (no cache)
    W->>D1: Batch read tables (excluding run_bodies)
    D1-->>W: Structured rows + server_rev
    W-->>App: Gzipped JSON snapshot

    Note over App,D1: Batched mutation commit from persistence_worker
    App->>EO: POST /v1/commit (device_id, client_gen, expected_rev, StoreDelta)
    EO->>W: Forward
    W->>D1: Idempotency check + D1.batch() atomic upsert/delete + bump server_rev
    D1-->>W: { server_rev, effects }
    W-->>App: Durable receipt

    Note over App,R2: Attachment import & lazy read
    App->>EO: HEAD /v1/attachments/{sha256}
    EO->>W: Forward
    alt Missing in R2
        App->>EO: PUT /v1/attachments/{sha256} (or PUT presigned R2 URL)
        W->>R2: put(key, stream)
    end

    Note over App,D1: Multi-device automation lease
    App->>EO: POST /v1/leases/acquire (automation_id, trigger_key, device_id)
    W->>D1: Conditional INSERT/UPDATE on automation_leases
    D1-->>W: Acquired / HeldByOther
    W-->>App: Lease decision
```

### 1. Data ownership boundary (Cloud vs. Machine-local)

| Category | Storage location | Scope & behavior |
| :--- | :--- | :--- |
| `projects`, `topics`, `tasks`, `research_requests`, `policies`, `publications` | **Cloudflare D1** | Shared across all devices; loaded at startup via `/v1/bootstrap`. |
| `automations`, `automation_occurrences`, `occurrence_snapshots` | **Cloudflare D1** | Shared across all devices; schedule triggers coordinate via D1 leases. |
| `runs` (metadata + slimmed logs) | **Cloudflare D1** | Shared metadata (`agent`, `model`, `stage`, `status`, timestamps, `session_id`, slimmed `logs`). |
| `run_bodies` (final reports, step outputs, automation outputs) | **Cloudflare D1** | Loaded lazily on demand (`GET /v1/runs/:id/body`) using the existing `lazy_bodies` mechanism in `Store`. |
| Shared `meta` (`model_profiles`, `active_model_profile`, `research_config`, `report_publishing`, `notification_config`, `notification_jobs`, `max_concurrent_runs`, `max_concurrent_automations`, counters) | **Cloudflare D1** | Shared across devices (with machine-local fields stripped). |
| PDF / PNG / JPEG / WebP attachments (`attachments/`) | **Cloudflare R2** | Content-addressed immutable blobs `attachments/{content_sha256}.{ext}`; `Attachment` metadata stays in D1 (`tasks` / `runs` / `research_requests`), keeping `legacy_signature_payload` and `signature_payload` in `src/attachments.rs` byte-identical. Cached locally under `cache/attachments/{sha256}.{ext}` on demand. |
| `api_base_url`, `auth_token`, `device_id`, local workspace working root | **Machine-local JSON** | Stored only in `~/Library/Application Support/What the hell are you planning/remote-config.json` with `0600` permissions; never uploaded to D1. |
| `opencode_path`, UI preferences (`appearance`, `liquid_glass`, `interface_language`, `last_active_project`) | **Machine-local sidecar** | Stored only in `<workspace>/cache/machine-local.json` and merged over bootstrap metadata locally; never uploaded to D1. |
| Agent working folders (`projects/project-*/`, `automations/`), running subprocesses, ego(lite) browser Spaces | **Machine-local disk** | Ephemeral per-device runtime folders created under the configured local working root; never synced. |

### 2. Run storage slimming (logs + prompts)

Code inspection across `src/` shows that `AgentRun.logs` mixes 99% verbose streaming output with 4 compact domain signals:

1. **Failure diagnostic extraction** (`src/goal_steps.rs:56-90`): scans `run.logs` in reverse for `[error] ` or diagnostic keywords (`error`, `fail`, `timeout`, `timed out`, `exceeded`, `denied`, `unavailable`, `could not`, `cannot`, `invalid`, `blocked`, `rejected`, `quota`, `rate limit`).
2. **Auto-retry validation & fallback** (`src/retries.rs:24-132`): checks `[error] [validation] ` to inject validation feedback into retry prompts, checks `run_errors::model_unavailable(line)` to switch to the fallback model, and preserves `[research] Regenerating report from run #` and `[retry]` lines.
3. **Browser handoff coordination** (`src/research.rs:895-908`): checks `run.logs` for `research::BROWSER_HANDOFF_LOG` so queued steps under the same Goal do not reopen the browser.
4. **Historical report regeneration** (`src/research.rs:1452-1456`): checks `[research] Regenerating report from run #`.

Log slimming preserves all four domain signals but does not make `runs` small enough by itself: the pre-merge production `runs` payload was 15,478,139 bytes, dominated by `prompt` (12,844,181), `input_signature` (1,157,513) and `sources` (816,939), while retained logs were only 123,070 bytes. Prompt compaction addresses the remaining dominant field while retaining the states that still need the exact agent input (reducing total prompt bytes in the merged production snapshot to 5,175,130 bytes and `runs` payload to 10,022,391 bytes).

#### Run log slimming

- **Adapter filtering (`src/opencode.rs`, `src/codex.rs`)**: Stop emitting `Event::Log` for `tool_use` / `tool` payloads, `reasoning` traces, `step_start` / `step_finish` markers, and raw `text` blocks (already carried in `Event::Text`).
- **Retention cap (`src/app/mod.rs::record_events`)**: Retain at most **16 log entries per run**, each clipped to **500 Unicode characters** (so the UTF-8 worst case exceeds 8 KiB; typical logs stay under 1 KiB). Accept only lifecycle, error and handoff prefixes: `[error]`, `[stream error]`, `[stderr]`, `[retry]`, `[fallback]`, `[browser]`, `[browser-handoff]`, `[research]`, `[automation]`, `[process]`, `[interrupted]`, `[recovery]`, `[workspace]`, `[run]`.
- **Deep local diagnostics (optional)**: Raw CLI transcripts remain owned by `opencode` / `codex` under `run.session_id` on the device that ran the step.

#### Run prompt retention policy

A run prompt is the exact context sent to the agent. It is required at dispatch, automatic retry, recovery and final-report regeneration, but it is not rendered in the UI. Once an upstream step is complete, its validated `output`, `sources` and `input_signature` are stored separately, so keeping the full prompt duplicates prior reports that already exist in `run_bodies`.

A `Failed` run is one execution attempt, not one task outcome. A task that fails repeatedly, or a step that later succeeds, leaves every attempt behind as history. Only the task's latest failed attempt can still be retried automatically; older attempts have no prompt reader.

| Stored run state | Full prompt | Rationale |
|---|---|---|
| `Queued`, `Running`, `Recovering`, `Cancelling` | Kept | Needed to dispatch or resume the attempt across an app restart. |
| `Failed`, latest non-planning attempt for its task, fewer than 3 automatic retries used | Kept | Auto-retry clones the failed attempt, prompt and session included, then appends validation feedback. |
| `Failed`, superseded by a later step run or task rerun | Empty | `Failed` rows are individual attempts. Manual retry rebuilds the prompt with `prepare_run`; auto-retry rejects any run that is not the task's latest attempt. |
| `Failed`, planning run or all 3 automatic retries used | Empty | Planning retries are manual and rebuild the prompt; an exhausted attempt can never auto-retry again. |
| `Interrupted` | Kept | Recovery probes and manual resume may reuse the attempt. |
| `Succeeded` + `Advise` | Kept | **Regenerate** rewrites the final report from the saved evidence snapshot in this prompt. |
| `Succeeded` + `Collect` / `Analyze` / `Goal` | Empty | The validated output, sources and input signature remain; the prompt is not needed for viewing, new runs or downstream prompts. |
| `Succeeded` with no research kind | Empty | Quick automation output is already stored separately. |
| `Cancelled`, `Stale`, `Blocked`, `Simulated` | Empty | No automatic retry runs; a manual rerun rebuilds the prompt from current inputs. |

Implementation:

- `AgentRun::retains_prompt` is the state-based policy predicate; `AgentRun::storage_value` serializes the prompt as an empty string when the predicate is false.
- `Store::push_run` clears the prompt of older `Failed` attempts for the same task as soon as a newer non-planning run is appended, marking those rows dirty for both local SQLite and D1. Dispatch, auto-retry and regeneration read the run before that point, so live behavior is unchanged.
- `Store::storage_projection` additionally keeps only the latest retryable failed prompt, which corrects stores hydrated from older databases or remote snapshots rather than relying on write order alone.
- Local SQLite (`upsert_run`) and remote D1 (`group_payload`) both use `AgentRun::storage_value`; neither writer has an independent prompt policy.
- `Store::storage_projection` applies the same rule when seeding a v4 database or comparing the result of a v3-to-v4 migration install.
- `script/migrate_remote_db.py` applies the same predicate, including the per-task latest-attempt lookup, so re-migration cannot reintroduce terminal or superseded prompts.
- Regression coverage lives in `src/domain/tests.rs`, `src/sqlite_v4.rs`, `src/remote_storage.rs` and `script/test_migrate_remote_db.py`, covering retained latest Failed/Interrupted/Queued/Running/Advise prompts and cleared terminal or superseded prompts.

### 3. Removal of the Technical details UI

Removing **Technical details** simplifies the interface in line with `PRODUCT.md` ("Default pages foreground tasks, progress, results and the next step"):

- **UI controls to remove**:
  - `src/controls.rs`: remove `technical_details` helper (`IconName::Code`, `"Technical details"`).
  - `src/run_views.rs`: remove the Technical details toggle button, drawer/panel, and raw `run.logs` list renderer; keep the concise one-line error/blocker summary on failed or blocked tasks (`src/goal_steps.rs` / `src/run_errors.rs`).
  - `src/automation_views/render.rs`: remove the collapsed Technical details block from the period result modal while preserving the reader, Sources, step list, and step diagnostics.
  - `src/views/content.rs`: remove the `"Technical details"` entry from the run actions popup menu.
- **Copy & documentation updates**:
  - `src/run_errors.rs`, `src/archive_app.rs`, `src/i18n_catalog*.rs`: remove references telling users to "Open Technical details" or "Check its technical details"; replace with direct retry/settings/session guidance.
  - Update `PRODUCT.md`, `doc/ROUTE_ACTION_MATRIX.md`, and QA suites (`src/research_qa.rs`, `src/affordance_qa.rs`, `src/recovery_qa.rs`, `src/simplify_qa.rs`) when implementing Phase 1.

### 4. Multi-device consistency & capacity growth

- **Refreshing state across devices**: D1 maintains a monotonic integer `server_rev` in `server_meta` and records every changed entity key in `server_commits`. While the workspace is idle (no uncommitted local edits, no active/queued runs, no open overlays or drafts), desktop clients poll `GET /v1/changes?since=<local_rev>` on a 30-second timer and when the window regains focus. A response containing only this device's commits advances the local revision via `fetch_max`; a peer commit, a metadata-only commit, or a truncated/empty-commit history triggers a clean `GET /v1/bootstrap` rehydrate. The snapshot is discarded if this device committed while it was downloading, and applying it sends `SyncRemoteState` to the persistence worker so `RemoteStorage.expected_rev` and `meta_cache` stay aligned with the UI `Store`. Remote startup also skips global destructive interruption/reconciliation of in-flight runs and occurrences so opening a second device does not clobber active work on a peer.
- **Collision-free 52-bit `u64` ID generation**: `POST /v1/devices/register` assigns each device a unique 10-bit `device_id` (`1..=1023`) via an atomic `UPDATE ... RETURNING` slot allocation and returns `id_epoch_ms` (`1_767_225_600_000`, `2026-01-01T00:00:00Z`). When `device_id > 0` (`storage_mode: "remote"`), `Store` activates `RemoteIdAllocator` (seeded above any existing same-device IDs on startup and idle refresh) and mints monotonic 52-bit JS-safe IDs (`<= 2^53 - 1`) for projects, topics, research requests, tasks, runs, automations, and automation occurrences using `((elapsed_sec_32 & 0xFFFF_FFFF) << 20) | ((device_id_10 & 0x3FF) << 10) | (seq_10 & 0x3FF)`. Local SQLite mode (`device_id == 0`) keeps sequential `next_id` / `max() + 1` counters unchanged.
- **Optimistic concurrency & idempotency**: `POST /v1/commit` carries `(device_id, client_gen, expected_rev)`. The Worker deduplicates retries via `server_commits(device_id, client_gen)`, wraps `D1.batch()` in a constraint-race recovery path that returns `200 already_durable` or `409 Conflict` instead of `500`, and lets the client refresh and retry cleanly.
- **Automation period deduplication & non-blocking UI**: Before starting a scheduled period, a device acquires a D1 lease via `POST /v1/leases/acquire` on a background executor thread (never blocking GPUI UI frames), renews active leases every 600 seconds while tracked (even if no future schedule is due), and releases leases when an occurrence finishes, is interrupted, or disappears. When another device already holds the lease, the peer skips local execution without writing a conflicting `automation` mutation to D1. A conditional `INSERT ... ON CONFLICT ... WHERE expires_at <= now OR device_id = self` guarantees a single holder, so two open laptops never execute the same scheduled occurrence twice.
- **Non-blocking attachment caching**: `upload_imported_attachment` checks `HEAD /v1/attachments/:sha256` before `PUT`, and `ensure_remote_attachment` checks both `attachments/<name>` and the content-addressed `cache/attachments/{sha256}.{ext}` cache before hitting R2. UI attachment preview rendering uses local-only disk/cache resolution (`resolve_local`) and spawns deduplicated background fetches with backoff when remote images are not yet cached locally.
- **Scaling past 500 MB (Cloudflare D1 Free Tier headroom)**:
  - After merging the secondary Mac workspace and compacting terminal/superseded run prompts, the live production D1 `database_size` is 32,296,960 bytes (~30.8 MiB), leaving more than 465 MB of headroom in one database.
  - If a single D1 database ever approaches ~400 MB, Cloudflare's Free tier permits **10 D1 databases (5 GB total)**. Workers can bind a secondary archive DB (`DB_ARCHIVE_1`) for older `run_bodies` and `server_commits` transparently behind `GET /v1/runs/:id/body`, or the operator can upgrade to Workers Paid ($5/month) for 10 GB per database with zero code changes.

## Interface contract

### Cloudflare D1 schema

Every hot lookup column is indexed so queries never perform full table scans (protecting D1's 5M daily row-read budget):

```sql
CREATE TABLE server_meta (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    server_rev INTEGER NOT NULL,
    next_device_id INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE devices (
    device_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    platform TEXT NOT NULL,
    last_seen_at INTEGER NOT NULL
);

CREATE TABLE server_commits (
    server_rev INTEGER PRIMARY KEY,
    device_id INTEGER NOT NULL,
    client_gen INTEGER NOT NULL,
    changed_keys TEXT NOT NULL,
    committed_at INTEGER NOT NULL,
    UNIQUE(device_id, client_gen)
);

CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE projects (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE topics (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);
CREATE INDEX idx_topics_project ON topics(project_id);

CREATE TABLE research_requests (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    owner_key TEXT NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE tasks (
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
CREATE INDEX idx_tasks_project ON tasks(project_id, stage, archived);

CREATE TABLE policies (
    position INTEGER NOT NULL,
    stage INTEGER PRIMARY KEY,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE automations (
    position INTEGER NOT NULL,
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE occurrence_snapshots (
    hash TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    refs INTEGER NOT NULL
);

CREATE TABLE automation_occurrences (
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
CREATE UNIQUE INDEX idx_occ_trigger ON automation_occurrences(automation_id, trigger_key);
CREATE INDEX idx_occ_activity ON automation_occurrences(activity_utc DESC, activity_rank DESC, id DESC);
CREATE INDEX idx_occ_auto_unread ON automation_occurrences(automation_id) WHERE unread = 1;

CREATE TABLE runs (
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
CREATE INDEX idx_runs_task ON runs(task_id, status);
CREATE INDEX idx_runs_occurrence ON runs(occurrence_id);

CREATE TABLE run_bodies (
    run_id INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE publications (
    position INTEGER NOT NULL,
    id TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    rev INTEGER NOT NULL
);

CREATE TABLE attachments_index (
    sha256 TEXT PRIMARY KEY,
    r2_key TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE automation_leases (
    automation_id INTEGER NOT NULL,
    trigger_key TEXT NOT NULL,
    device_id INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (automation_id, trigger_key)
);
```

`runs.payload.prompt` is optional and may be an empty string. Terminal runs that no longer need agent input store it empty; consumers must not treat an empty prompt as a missing or corrupt run. `status`, `output`/`run_bodies`, `sources` and `input_signature` remain authoritative for reading, retry eligibility and historical display.

### HTTP API contract (`/v1/*`)

All endpoints require `Authorization: Bearer <API_TOKEN>` (except `/v1/health` returning minimal status) and respond with `Cache-Control: no-store`, except attachment downloads, which are content-addressed and return `private, max-age=31536000, immutable`.

| Method & Path | Purpose | Request / Response Summary |
| :--- | :--- | :--- |
| `GET /v1/health` | Probe origin & EdgeOne path | `{ ok: true, server_rev }` |
| `POST /v1/devices/register` | Assign device slot | Req `{ name, platform }` → Resp `{ device_id, id_epoch_ms }` |
| `GET /v1/bootstrap` | Initial client hydration | Resp `{ server_rev, meta, projects, topics, research_requests, tasks, policies, automations, occurrence_snapshots, automation_occurrences, runs, publications }` (no `run_bodies`) |
| `GET /v1/changes?since=<rev>` | Cross-device change detection | Resp `{ server_rev, commits: [...], entities: [...], deleted_keys: [...] }` (falls back to `full_refresh: true` if `since` is older than retained `server_commits` window). The Rust client uses `commits[].device_id` to skip its own writes, then rehydrates from `/v1/bootstrap` when another device changed state. |
| `POST /v1/commit` | Persist one `StoreDelta` | Req `{ device_id, client_gen, expected_rev, changes, deletions, metadata }` → Worker runs `D1.batch()` atomically; Resp `{ server_rev, already_durable }` or `409` on conflict |
| `GET /v1/runs/:id/body` | Lazy-load report/output | Resp `{ run_id, body }` |
| `GET /v1/automations/:id/activity` | Indexed period history | Query `limit`, `watermark`, optional `cursor_utc` / `cursor_rank` / `cursor_id`; filters by `rev <= watermark` (so migrated rows with higher local `activity_seq` remain visible) with `limit + 1` pagination; Resp `{ contract, rows, next, total, unread, metrics }`, where `contract.kind` is `stable` or `invalidated` and `metrics` is currently a zero-valued placeholder |
| `HEAD /v1/attachments/:sha256` | Deduplication check before upload | `200` if present in `attachments_index` / R2, `404` otherwise |
| `PUT /v1/attachments/:sha256` | Upload PDF/image (<= 25 MiB) | Raw binary body + `Content-Type` + `X-Attachment-Ext`; verified SHA-256 on Worker before writing `R2.put` + `attachments_index` |
| `GET /v1/attachments/:sha256` | Download attachment to local cache | Streams object from R2 with `Content-Type` and `ETag` |
| `POST /v1/leases/acquire` | Claim automation occurrence slot | Req `{ automation_id, trigger_key, device_id, ttl_sec }` → Resp `{ acquired: bool, holder_device_id, expires_at }` |
| `POST /v1/leases/renew` / `release` | Renew or release lease | Extends `expires_at` or deletes lease row |
| `POST /v1/migrate/batch` | One-time bulk migration upsert | Chunked table batches (`<= 50` rows, `<= 400 KiB` payload per call), idempotent `INSERT OR REPLACE` |
| `GET /v1/migrate/verify` | Post-migration verification | Returns per-table rows and `payload_bytes`; the CLI additionally compares every row payload, run body and attachment byte-for-byte |

### One-time local-to-cloud migration contract

1. **Read-only local input**: Open `workspace/workspace.sqlite3` in read-only mode (refuse if an active app lock exists) and walk `attachments/`. Never modify or delete local files during migration.
2. **Attachment migration (R2 first)**: For every referenced attachment, read bytes, compute/verify `content_sha256`, call `HEAD /v1/attachments/:sha256`, and upload missing blobs via `PUT /v1/attachments/:sha256`.
3. **Payload sanitization, log slimming & prompt compaction**:
   - Strip machine-local settings (`opencode_path`, `last_active_project`, `appearance`, `liquid_glass`, `interface_language`) from `meta`.
   - Keep `run_bodies` intact; trim each `AgentRun.logs` in `runs` to the retained diagnostic/lifecycle prefixes (capped at 16 entries × 500 chars), and clear `runs.payload.prompt` for terminal or superseded runs per the retention policy.
   - Ensure attachment paths remain workspace-relative (`attachments/...`) and resolve by `content_sha256` in R2.
4. **Chunked upload & verification**: Send records in dependency order (`meta` → `projects` → `topics` → `research_requests` → `tasks` → `policies` → `automations` → `occurrence_snapshots` → `automation_occurrences` → `runs` → `run_bodies` → `publications`) via `POST /v1/migrate/batch` in chunks under 400 KiB. Call `GET /v1/migrate/verify` for row and payload-byte totals, then have the CLI re-read `/v1/bootstrap`, run bodies and attachments and assert byte-for-byte equality before marking migration complete.

## Deployment and configuration

### 1. Cloudflare Workers, D1, and R2

- Create one D1 database (`wthayp-prod`) and one R2 bucket (`wthayp-attachments`).
- Bind them in `wrangler.toml` (`DB` for D1, `ATTACHMENTS` for R2) and set `API_TOKEN` via `wrangler secret put API_TOKEN`.
- `*.workers.dev` is not reachable from mainland China, and this Cloudflare account has no active custom zone. Deploy the Pages Function relay in `services/remote-sync/pages-proxy/` (`wrangler.toml` binds `ORIGIN` to the `wthayp-remote-sync` Worker through a service binding, and `_worker.js` forwards only `/v1/*`). The relay is public at `https://wthayp-remote-relay.pages.dev`.
- Deploy the relay with `cd services/remote-sync/pages-proxy && npx wrangler pages deploy . --project-name wthayp-remote-relay`.

### 2. Tencent Cloud EdgeOne proxy configuration

- **Domain & Origin**: Add `sync.krabs.wang` on EdgeOne with origin `wthayp-remote-relay.pages.dev`, HTTPS back-to-origin, and SNI set to the origin hostname. Keep `sync.krabs.wang` on EdgeOne; do not point DNSPod directly at Cloudflare.
- **Caching rule (critical)**: Create a rule matching `/v1/*` with **Bypass Cache** (no caching) so D1 reads and commits never return stale responses. (Optionally allow long-TTL edge caching strictly for `GET /v1/attachments/*` since keys are immutable SHA-256 hashes.)
- **WAF / Security rule (critical)**: Disable SQL-injection and XSS body inspection rules for `/v1/*`—research prompts, reports, Markdown, and error messages routinely contain SQL/HTML/code snippets that trigger false-positive 403 blocks. Keep TLS 1.2+, DDoS protection, and rate limiting enabled, and rely on `Authorization: Bearer <API_TOKEN>` inside the Worker.
- **Upload body limit**: Verify EdgeOne's maximum request body size supports 25 MiB `PUT /v1/attachments/:sha256` uploads on your plan. If EdgeOne imposes a smaller proxy body limit, have `POST /v1/attachments/upload-url` return a short-lived R2 S3 presigned `PUT` URL as a direct fallback.

### 3. Desktop client configuration

Store machine-local settings in `~/Library/Application Support/What the hell are you planning/remote-config.json` (mode `0600`):

```json
{
  "api_base_url": "https://sync.krabs.wang",
  "auth_token": "<secret-bearer-token>",
  "storage_mode": "remote",
  "device_id": 1,
  "device_name": "MacBook Pro",
  "local_workspace_dir": "/Users/<user>/Personal/workspace-what-the-hell-are-you-planning"
}
```

`storage_mode` is `local` by default. Setting it to `remote` makes startup fetch
`/v1/bootstrap`, run the ordered persistence worker against `/v1/commit`, read
period history and report bodies from the Worker, and download attachments into
the local workspace on demand. The first remote start registers a device slot
and writes it back to this file atomically. Machine-local preferences such as
`opencode_path`, appearance, language and the last active project stay in
`workspace/cache/machine-local.json` and are never uploaded.

Use a single shared blocking `reqwest` client with connection pooling and gzip response decompression in the background persistence worker so UI scrolling remains non-blocking. The current feature set negotiates HTTP/1.1 unless HTTP/2 is explicitly enabled; zstd is not enabled.

### 4. Migration CLI

`script/migrate_remote_db.py` is read-only by default. It reads `api_base_url`
and `auth_token` from the private `remote-config.json`, accepts schema v3 or v4,
strips machine-local paths and metadata, slims run logs, compacts terminal and
superseded run prompts, moves run output into `run_bodies`, fills attachment
content hashes from local bytes, and applies the chunked migration contract.

```bash
python3 script/migrate_remote_db.py \
  --db "$HOME/workspaces/workspace-what-the-hell-are-you-planning/workspace/workspace/workspace.sqlite3" \
  --workspace-root "$HOME/workspaces/workspace-what-the-hell-are-you-planning/workspace/workspace"

python3 script/migrate_remote_db.py \
  --db "$HOME/workspaces/workspace-what-the-hell-are-you-planning/workspace/workspace/workspace.sqlite3" \
  --workspace-root "$HOME/workspaces/workspace-what-the-hell-are-you-planning/workspace/workspace" \
  --apply
```

`--apply` refuses a non-empty remote unless `--resume` is supplied, uploads
missing R2 objects, bumps `server_rev` once, then reads every table row, report
body, and attachment back for exact verification. `--verify-only` repeats that
verification without writing.

## Rollout plan

1. **Phase 1 — Log slimming & Technical details removal (local-safe)**:
   - Implement log filtering/capping in `src/opencode.rs`, `src/codex.rs`, and `src/app/mod.rs::record_events`.
   - Remove the Technical details UI controls, modal sections, and copy across `src/`, `PRODUCT.md`, and `doc/ROUTE_ACTION_MATRIX.md`.
   - Verify all unit tests (`cargo test`), icon checks (`python3 script/check_icons.py`), and UI QA suites pass locally.
2. **Phase 2 — Cloud backend & EdgeOne setup**:
   - Deploy the Cloudflare Worker + D1 schema + R2 bucket.
   - Configure Tencent Cloud EdgeOne acceleration domain (`Bypass Cache`, WAF content-rule exclusion for `/v1/*`) and verify `GET /v1/health` and round-trip latency from mainland China.
   - Current state: the Worker, D1 schema, R2 bucket, Pages relay, DNSPod CNAME, and EdgeOne HTTPS domain are live. EdgeOne origin was switched from `*.workers.dev` to `wthayp-remote-relay.pages.dev`; `https://sync.krabs.wang/v1/health` returns `200 {"ok":true,"server_rev":2}` from mainland China.
3. **Phase 3 — One-time data migration**:
   - Run the migration CLI (`--dry-run` first, then live) against `workspace/workspace.sqlite3` and `attachments/`.
   - Confirm `GET /v1/migrate/verify` reports exact row counts and payload sizes, the CLI's byte-for-byte comparison passes, and R2 object availability is verified for every attachment. Keep the local SQLite file intact as a read-only archive.
   - Current state: migrated the production v4 workspace and verified 1,210 table rows, 304 run bodies, and 2 R2 attachments byte-for-byte. The local database was not modified.
4. **Phase 4 — Remote storage cutover & multi-device validation**:
   - Wire the Rust `RemoteStorage` backend into startup hydration (`/v1/bootstrap`), `persistence_worker` (`/v1/commit`), lazy body reads, R2 attachment caching, and automation leases.
   - Verify end-to-end across two macOS devices: create/update research tasks, upload/open PDF & image attachments, trigger an automation occurrence with both devices online (confirming single-execution lease), and test mid-run recovery.
   - Current state: implemented, deployed, and cut over on this macOS device (`device_id: 2`). Merged the secondary Mac's `Investment`, `Inspiration`, and `Automations` projects (with `+10000` ID remapping, excluding obsolete empty local projects) into the live D1 + R2 workspace (`server_rev` 2 → 3): 6 projects, 125 topics, 31 research requests, 588 tasks, 8 automations, 30 occurrence snapshots, 90 occurrences, 785 runs, 585 run bodies, 54 publications, and 6 R2 attachments (all 4 newly uploaded attachments verified byte-for-byte). Hardened `RemoteApi` (`180s` bootstrap timeout, `120s` attachment timeout, and bounded retries for transient EdgeOne `429`/`502–504`/`520–526` and stream timeouts) and fixed `Store::normalize_topics()` to preserve topicless quick-automation root tasks. Verified live production bootstrap and refresh against `https://sync.krabs.wang`, passed the full Rust suite (855 unit + 2 integration tests), and installed the signed release build into `/Applications/Planning.app` with `storage_mode: "remote"` while preserving the local SQLite database as a read-only backup.

## Risks and boundaries

- **Network outage behavior (no offline writes)**: Because Local-First sync is explicitly excluded, if the network or EdgeOne/Cloudflare is unreachable, startup fails cleanly with a retry prompt (which retries remote mode when configured instead of falling back to local SQLite) and in-session mutations return a visible retryable error without corrupting remote state. In-memory read viewing remains unaffected while the app is open.
- **Concurrent ID allocation**: Remote mode (`device_id > 0`) uses a 52-bit JS-safe device-scoped allocator (`(elapsed_sec_32 << 20) | (device_id_10 << 10) | seq_10`, strictly `< 2^53 - 1`), seeded above existing same-device IDs on bootstrap and refresh. Remaining ID limits are standard operational bounds: at most 1,023 registered device slots, ~136 years of elapsed-second range from `2026-01-01`, and 1,024 IDs per second sustained per device before advancing the second field.
- **Migration with a running app**: The migration CLI now takes a non-blocking `flock` on `workspace.lock` and refuses to plan or apply while the desktop app holds it. The lock is held for the whole apply/verify run so the app cannot start mid-upload.
- **Cloudflare D1 Free Tier limits**:
  - **500 MB / DB**: after the workspace merge and prompt compaction, the live production D1 `database_size` is 32,296,960 bytes (~30.8 MiB, with `runs` payload at 10,022,391 bytes), leaving more than 465 MB of headroom. Long-term overflow is handled by sharding older `run_bodies` into additional free D1 databases (up to 10 DBs / 5 GB) or upgrading to Workers Paid ($5/month for 10 GB/DB).
  - **100,000 row writes/day & 5,000,000 row reads/day**: Batching commits, lazy-loading `run_bodies`, polling `/v1/changes` incrementally (every 30s + focus), and indexing all lookup columns keeps personal multi-device traffic orders of magnitude below daily caps.
  - **1 MB bound parameter/row limit**: Slimming `run.logs` eliminates 678 KiB+ rows; `run_bodies` exceeding 900 KiB can be spilled to R2 if ever encountered.
- **Cloudflare R2 billing setup**: While R2 offers a permanent free tier (10 GB-month storage, 1M Class A ops, 10M Class B ops, zero egress fees), Cloudflare requires a payment method (credit card or PayPal) on file to activate R2 on an account.
- **EdgeOne proxy quirks**: Incorrectly cached `/v1/*` responses or aggressive WAF rules blocking Markdown/SQL payloads in research prompts are the primary operational risks; both are mitigated by explicit path rules and verified in Phase 2 smoke tests.
- **EdgeOne origin reachability**: `*.workers.dev` is unreachable from mainland China, so EdgeOne now targets the Pages relay `wthayp-remote-relay.pages.dev`, which reaches the Worker through a service binding. A future custom Cloudflare zone could replace the relay, but the relay path is the supported configuration while this account has no active zone.
- **Credential security**: `auth_token` grants full read/write access to the workspace. Never log it, store `remote-config.json` with `0600` permissions, and rotate `API_TOKEN` via `wrangler secret` immediately if a device is lost.
- **Prompt compaction is one-way**: Cleared historical prompts are redundant agent input, not user-authored content, but they cannot be reconstructed from D1 after compaction. Rely on D1 Time Travel or a database export if forensic recovery is required. Retry, recovery and report-regeneration exceptions are covered by unit and migration tests.
- **Mixed-version clients**: A desktop build predating this policy can re-send full prompts for terminal runs it later saves. Deploy the updated client before treating the corrected `database_size` as a permanent baseline, and rerun the same compaction predicate if an old client writes again.

## Update log

- **2026-11-30 (v1)**: Initial proposed solution covering direct Cloudflare D1 single-source-of-truth storage, Cloudflare R2 attachment storage, run log slimming, Technical details UI removal, Tencent Cloud EdgeOne acceleration, and one-time local data migration.
- **2026-12-01**: Phase 1 log slimming and Technical details removal are implemented. The Worker, D1 schema, R2 bucket, DNSPod CNAME, and EdgeOne TLS domain exist, but EdgeOne returns HTTP 521/522 for the `workers.dev` origin; direct `/v1/health` succeeds. Added the dry-run-first, v3/v4-aware migration CLI. Migrated the production v4 workspace and verified 1,210 table rows, 304 report bodies, and 2 R2 attachments with exact read-back comparison. Phase 4 remains pending.
- **2026-12-01 (Phase 4)**: Added the Pages Function relay and switched the EdgeOne origin to `wthayp-remote-relay.pages.dev`; `https://sync.krabs.wang/v1/health` now returns 200 from the mainland network. Added the indexed `/v1/automations/:id/activity` endpoint with stable/invalidated watermark contracts and snapshot-reference maintenance in `POST /v1/commit`. Implemented the Rust remote client: machine-local config and device registration, bootstrap hydration through a disposable SQLite decoder, `RemoteStorage` commit mapping with automatic 409 refresh, remote history and lazy body reads, SHA-256 attachment upload/cache, machine-local settings sidecar, and D1 automation leases. Verified a real task commit through EdgeOne (`server_rev` 1 → 2) and the full suite (837 passed, 4 ignored). Remaining: two-device concurrent validation and `/v1/changes` focus polling.
- **2026-12-01 (Phase 4 refresh)**: Implemented idle cross-device refresh. A background watcher polls `/v1/changes?since=<rev>` every 30 seconds and wakes on window activation; it ignores commits authored by this device, then rehydrates through `/v1/bootstrap` when a peer, metadata-only change, or truncated history requires it. Snapshots carry their base revision and are discarded if this device commits during download. Opaque full-rehydrate is used deliberately so all existing SQLite row decoders and path transforms stay authoritative. Also made a cleared run output emit a `run_bodies` deletion instead of an empty-body upsert. Verified the live `/v1/changes` contract and the refresh hydration path against production (`server_rev` 2) through EdgeOne, Worker tests (6 passed), migration tests (7 passed), icon check, and the full Rust suite (843 passed, 5 ignored).
- **2026-12-01 (collection hydration fix)**: Fixed the remote snapshot decoder so the `topics`, `research_requests`, and `publications` tables are folded into the local v4 meta collections before `load_store`. `EnsureResearchRequest` now writes the request table instead of a partial meta list, `bootstrap_meta` seeds request revisions from the table, and a 409 conflict refreshes the bootstrap cache and revision before retrying the staged group. Added a regression test that hydrates one topic, request, and publication from tables and asserts the resulting Store collections. Live single-device hydration now matches D1 exactly: 55 topics, 19 requests, 48 publications, 317 tasks, and 393 runs.
- **2026-12-01 (publication write path)**: Made the `publications` table the single remote write path. `MetadataDelta::Publications` now emits table upserts for every publication and table deletions for ids that disappeared, instead of writing a meta list. `bootstrap_meta` seeds publication ids from the table, and hydration always prefers the table when present. Added regression coverage for table-authoritative hydration and for publication upsert/deletion mapping. D1 now holds 48 publications totaling 641,671 payload bytes (largest 43,269 bytes) and no `meta.publications` key; live hydration still reports 48.
- **2026-12-01 (review fixes)**: Fixed two retry-path data-loss defects. A commit payload is now built once from a private cache snapshot; a 409 refreshes only `expected_rev` and resends the same changes/deletions, so it cannot delete a peer's newly created publication. Non-409 failures leave `meta_cache` untouched, so the journal's retry re-emits `research_requests` rows and publication deletions. Added fake-transport regressions for both paths. Also added a non-blocking `flock` guard to the migration CLI so it refuses to run while the desktop app holds `workspace.lock`, with a regression test.
- **2026-12-01 (doc conformance review)**: Corrected the design document to match verified implementation: log slimming does not take `runs` below 1 MiB (current payload 15,478,139 bytes, logs 123,070); `/v1/migrate/verify` returns counts and payload bytes, with byte-for-byte comparison done by the CLI; the client is HTTP/1.1 + gzip, not HTTP/2 + zstd; attachment GET is long-lived immutable cache, not `no-store`; machine-local preferences live in `cache/machine-local.json`; the lease guarantee is a conditional upsert, not a three-query transaction. Marked collision-free ID allocation as planned/not implemented and added it as an explicit multi-device risk.
- **2026-12-01 (full review & multi-device hardening)**: Completed audit fixes across Phases 1–4:
  - Phase 1: Protected `run_errors::model_unavailable` lines from slim-log eviction (`src/app/mod.rs` and `script/migrate_remote_db.py`) and removed stale raw-log / technical-details references in `PRODUCT.md` and `doc/QA_COMMANDS.md`.
  - Phase 2 (Worker): Switched `/v1/automations/:id/activity` filtering to `rev <= watermark` with `limit + 1` pagination; made `POST /v1/devices/register` atomic via `UPDATE ... RETURNING`; wrapped `POST /v1/commit` `D1.batch()` in race-safe `409`/`already_durable` recovery; fixed `isSyncTable` with `Object.hasOwn`; batched `/v1/changes` lookups, fixed post-migration `full_refresh`, and deduplicated `deleted_keys`; hardened lease validation/batching, 400 KiB `/v1/migrate/batch` limit, and UTF-8 `CAST(... AS BLOB)` byte counts in `/v1/migrate/verify`.
  - Phase 3 (Migration CLI): Backfilled legacy attachments missing `content_sha256`, preserved non-empty `media_type` and normalized `relative_path`, filtered unreferenced files (`.DS_Store`), deduplicated SHA-256 uploads/verifications, added `GET /v1/attachments/{sha256}` byte-for-byte verification, fixed v3 snapshot ref double-counting, passed unresolved `--workspace-root` for symlink stripping, and created/locked `workspace.lock` on `--apply`.
  - Phase 4 (Rust client): Fixed remote startup retry to re-invoke `begin_remote_workspace_open`; fixed `merge_local_settings` to read `cache/machine-local.json` without `workspace.sqlite3`; added `HEAD` upload dedup, local SHA-256 cache reads, non-blocking off-thread attachment previews/opens, and off-thread automation lease acquire/renew/release without conflicting yield commits; synced `RemoteStorage` (`expected_rev` + `meta_cache`) on idle refresh; isolated remote startup from clobbering peer active runs/occurrences; implemented the 52-bit JS-safe device-scoped `RemoteIdAllocator` on `Store`.
  - Verified locally: `python3 script/check_icons.py` (50 icons), `python3 -m unittest script/test_migrate_remote_db.py -v` (12 passed), `node --test services/remote-sync/test/worker.test.ts` (10 passed), and `cargo test --quiet` (854 unit tests + 2 doc/integration tests passed, 5 ignored). Redeploying the updated Worker and physical two-device validation remain open.
- **2026-12-01 (production merge & macOS cutover)**:
  - Deployed the updated Worker and configured `~/Library/Application Support/What the hell are you planning/remote-config.json` (`mode: 0600`, `storage_mode: "remote"`, `https://sync.krabs.wang`).
  - Surgically merged the local `Investment`, `Inspiration`, and `Automations` projects (remapping IDs by `+10000`, merging `Inspiration` into project `2` and `Automations` into project `5`, and excluding obsolete empty local projects) into the existing remote D1 + R2 workspace (`server_rev` 2 → 3): 6 projects, 125 topics, 31 research requests, 588 tasks, 8 automations, 30 occurrence snapshots, 90 occurrences, 785 runs, 585 run bodies, 54 publications, and 6 R2 attachments (4 newly uploaded attachments verified byte-for-byte).
  - Hardened `script/migrate_remote_db.py` (`520–526` EdgeOne retries) and `src/remote_api.rs` (`180s` bootstrap timeout, `120s` attachment timeout, transient EdgeOne `429`/`502–504`/`520–526` and stream-timeout retries) after measuring the merged `/v1/bootstrap` payload at 12.52 MB gzipped (~27.8s over EdgeOne).
  - Fixed `Store::normalize_topics()` (`src/domain/mod.rs`) to preserve deliberately topicless quick-automation root tasks (`automation_id.is_some() && topic_id.is_none()`), with unit test coverage (`src/domain/tests.rs`).
  - Verified live `live_remote_bootstrap_hydrates_the_production_workspace` (registered `device_id: 2`, exact table count match) and `live_remote_refresh_hydrates_the_production_workspace` (`rev 3 -> 3`), passed `cargo test --quiet` (855 unit + 2 integration tests passed, 5 ignored), and built & ad-hoc signed the release binary into `/Applications/Planning.app` while leaving the local `workspace.sqlite3` intact as a read-only backup.
- **2026-12-01 (run prompt retention and production correction)**: Added a shared prompt storage projection for local SQLite and remote D1, documented in §2 as the **Run prompt retention policy**. Full prompts are retained only for Queued/Running/Failed/Interrupted attempts and Succeeded Advise reports needed by Regenerate; Succeeded Collect/Analyze/Goal, Cancelled, Stale, Blocked and Simulated prompts are stored empty. The migration CLI applies the same rule. Corrected the production D1 snapshot in place: 416 terminal rows lost their duplicated prompt, prompt payload fell from 30.8 MB to 15.1 MB, `database_size` fell from 55.7 MB to 40 MB, and all 585 run bodies and 132 Succeeded Advise prompts remained intact. `cargo test --quiet` passed 858 tests (5 ignored), migration tests passed 13, and the live remote bootstrap test passed against the corrected database.
- **2026-12-01 (failed-attempt prompt compaction)**: Split `Failed` retention by attempt. A prompt is kept only for the task's latest non-planning failed attempt while automatic retries remain; superseded attempts, planning failures and exhausted retries are stored empty because manual retry rebuilds the prompt and auto-retry only accepts the latest attempt. `Store::push_run` clears superseded prompts at append time, `Store::storage_projection` corrects hydrated stores, and the migration CLI mirrors the per-task latest-attempt lookup. Corrected production D1 in place: 190 `Failed` rows lost 5,529,865 prompt bytes, the run payload fell from 15,665,154 to 10,022,391 bytes, total prompt bytes fell from 10,704,995 to 5,175,130 (132 Succeeded Advise plus 47 Interrupted), and `database_size` fell from 39,976,960 to 32,296,960 bytes. All 785 runs and 585 bodies remained intact. `cargo test --quiet` passed 860 tests (5 ignored) and migration tests passed 13.
