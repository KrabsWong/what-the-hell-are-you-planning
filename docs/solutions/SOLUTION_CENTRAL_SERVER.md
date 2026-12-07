# Solution: Centralized Research server on Tencent Cloud Lighthouse with thin macOS UI

**Status:** Proposed · 2026-12-07 · Phases 1 (workspace extraction), 2 (`planning-server`), and 4 (macOS thin client, `storage_mode: "server"`) implemented; Phase 3 deployment validation and Phase 5 cleanup remain. Architecture and phased implementation plan for centralizing Ordinary Research agent execution, SQLite v4 persistence, GitHub report publishing, and notifications onto a single Tencent Cloud Lighthouse Linux server while keeping the macOS desktop app as a thin Research UI plus standalone local Automations
**Related:** `PRODUCT.md`, `AGENTS.md`, `docs/solutions/SOLUTION_REMOTE_DB.md`, `docs/solutions/SOLUTION_EXECUTION_STATE_MACHINE.md`, `docs/solutions/SOLUTION_SEARCH_MCP.md`, `docs/specs/RESEARCH_WORKFLOW_STRATEGY.md`

## Background

The application currently runs in two modes described in `docs/solutions/SOLUTION_REMOTE_DB.md`:

1. **Local mode (`storage_mode: "local"`)**: all Research and Automation state, SQLite v4 storage, attachments, and `opencode` / `codex` child processes run inside the macOS desktop process (`src/app/runtime.rs`, `src/dispatch_admission.rs`, `src/persistence_worker.rs`).
2. **Remote D1 hybrid mode (`storage_mode: "remote"`)**: Ordinary Research state syncs over HTTPS (`src/remote_api.rs`, `src/remote_storage.rs`) to Cloudflare D1 + R2 behind Tencent Cloud EdgeOne, while Automations stay exclusively in device-local `<data_dir>/automations.sqlite3`.

In both existing modes, **agent execution is still client-driven**:

- `TaskApp` (`src/app/mod.rs` and `src/app/runtime.rs`) spawns local `opencode` / `codex` processes, drains `opencode::Event` streams in `poll_runtime`, enforces concurrency slots, triggers automatic retries (`src/retries.rs`), runs GitHub Pages publishing (`src/report_publish.rs`, `src/report_git.rs`), and sends completion notifications (`src/notification.rs`).
- Closing or sleeping the Mac pauses or interrupts active Research runs, and cross-device visibility relies on 30-second idle polling (`src/remote_refresh.rs`) plus optimistic-concurrency conflict handling (`409`) against Cloudflare D1.
- Meanwhile, the operator plans to keep **Automations** on macOS and eventually split it out into a separate standalone macOS application.

Moving Ordinary Research execution and storage onto a single dedicated **Tencent Cloud Lighthouse** Linux server removes multi-writer synchronization, decouples Research lifetime from the Mac lid/power state, and keeps the macOS desktop application thin on the Research path without entangling Automations.

## Goals / Non-goals

### Goals

- **Centralized Research execution on Linux**: Run a headless Rust daemon (`planning-server`) on a single Tencent Cloud Lighthouse server that owns Ordinary Research (`ProjectKind::User`) state, `workspace.sqlite3` (SQLite v4 WAL), attachments, working directories, `opencode` / `codex` subprocess execution, retries, recovery, GitHub report publishing, and completion notifications.
- **Thin macOS Research UI**: Keep the existing `gpui-kit` + `gpui-fast` macOS UI (`views/`, `rich_markdown.rs`, `diagram_viewer.rs`, `native_glass.rs`) as a pure presentation, command-dispatch, and real-time event-stream client for Ordinary Research—spawning zero local Research agent processes.
- **Browser disabled by default on the server**: Never invoke `ego(lite)` / `planning_ego` MCP or inject `ego::instructions` on server-executed runs (`browser_executable = None`). Rely on each model's native search capability (with optional `gateway_url` remote Search MCP).
- **Automations remain macOS-local and separable**: Keep `automations.sqlite3`, `automation_runtime.rs`, `automation_execution.rs`, `scheduler.rs`, and `automation_views/` running locally on macOS via the existing `Store::merge_local_automations` boundary so Automations can be extracted into a standalone macOS app later with zero server dependency.
- **Real-time streaming & single-writer simplicity**: Replace 30-second idle polling and D1 `409` conflict resolution on the Research path with a single authoritative server SQLite database, command APIs, and WebSocket/SSE live streaming to connected macOS clients.
- **Clean Cargo workspace extraction**: Factor shared pure-Rust domain and runtime modules into workspace crates (`crates/planning-core`, `crates/agent-runtime`) while preserving all existing local/remote tests and QA suites during migration.

### Non-goals

- Running Automations on the central Linux server or synchronizing Automation definitions/occurrences/attachments across devices.
- Running headless Chrome, `ego(lite)`, or remote VNC/noVNC browser handoff on the Tencent Cloud Lighthouse server.
- Multi-tenant accounts, RBAC, or public user registration; the deployment targets a single operator connecting from one or more personal macOS devices using a shared bearer token.
- Rewriting `u64` domain IDs, changing Research workflow semantics in `docs/specs/RESEARCH_WORKFLOW_STRATEGY.md`, or migrating the desktop UI away from `gpui-kit`.
- Removing local SQLite mode (`storage_mode: "local"`) or immediately deleting legacy Cloudflare D1 sync code before cutover verification completes.

## Design

### System topology

```mermaid
flowchart LR
    subgraph Mac["macOS Desktop App (gpui-kit + gpui-fast)"]
        UI["TaskApp UI (Thin Research Client + Local Automations)"]
        RC["ServerResearchClient (HTTP Commands + WS/SSE Stream)"]
        Cache["Local Read Cache (attachments/ & machine-local.json)"]
        AutoLocal["Local Automations Engine (automations.sqlite3 + local CLI/ego)"]
        UI --> RC
        UI --> AutoLocal
        Cache -.-> UI
    end

    subgraph Edge["TLS Reverse Proxy / Tunnel"]
        Proxy["Caddy / Nginx (HTTPS + WSS, Bearer Token / Tailscale)"]
    end

    subgraph Server["Tencent Cloud Lighthouse (Linux)"]
        Srv["planning-server (systemd daemon)"]
        DB[("Authoritative workspace.sqlite3 (WAL, schema v4)")]
        Files["Server Disk (/var/lib/planning/: attachments/, projects/, run-events/)"]
        Agents["Agent Runners (opencode / codex CLI, browser_executable = None)"]
        Delivery["report_git (git + node) & notification (yooooo)"]
        Srv --> DB
        Srv --> Files
        Srv --> Agents
        Srv --> Delivery
    end

    RC -->|"HTTPS / WSS + Bearer Token"| Proxy
    Proxy --> Srv
```

### Runtime command & streaming sequence

```mermaid
sequenceDiagram
    participant UI as macOS Thin UI
    participant API as planning-server (axum)
    participant DB as Server SQLite v4
    participant CLI as opencode / codex (Linux)

    Note over UI,API: Startup & Live Subscription
    UI->>API: GET /v1/bootstrap
    API->>DB: Load Research Store snapshot (no run_bodies)
    DB-->>API: Store + server_rev
    API-->>UI: { server_rev, snapshot, server_capabilities }
    UI->>API: WSS /v1/events?since_rev=N (or GET /v1/events SSE)

    Note over UI,CLI: User triggers understanding / planning / run
    UI->>API: POST /v1/commands/tasks/{id}/start (Idempotency-Key)
    API->>API: Validate eligibility & admission slot
    API->>DB: Persist Queued run + bump server_rev
    API-->>UI: 202 Accepted { server_rev, run_id }
    API-->>UI: WS Event: StorePatched / RunUpdated (Queued -> Running)
    API->>CLI: Spawn opencode/codex (browser_executable = None)
    loop Streaming execution
        CLI-->>API: Event::Text / Event::Session / Event::Log
        API-->>UI: WS Event: RunTextDelta { run_id, chunk }
    end
    CLI-->>API: Event::Finished
    API->>DB: Persist validated output, run_bodies, sources, next step
    API-->>UI: WS Event: StorePatched { server_rev, delta }
    opt GitHub publishing & notification enabled
        API->>API: report_git::publish() & notification::send()
        API-->>UI: WS Event: StorePatched (publication / notification status)
    end

    Note over UI,API: Lazy report / attachment read
    UI->>API: GET /v1/runs/{id}/body
    API-->>UI: { run_id, output }
```

### 1. Workspace crate decomposition

Looking at existing imports across `src/`, more than 70 domain, persistence, and CLI modules already compile without `gpui_kit`, while five hybrid files (`src/notification.rs`, `src/report_publish.rs`, `src/automation_runtime.rs`, `src/goal_steps.rs`, and `src/recovery.rs`) combine pure logic with `impl TaskApp` glue (`recovery.rs` also uses `gpui_kit::Context<Self>`). In addition, `ego::instructions(...)` prompt assembly currently lives inside `src/research_app.rs` rather than pure domain modules. Splitting along these seams avoids rewriting business rules:

| Crate / Target | Ownership | Extracted / Owned Modules |
| :--- | :--- | :--- |
| `crates/planning-core` | Shared pure domain, schemas, SQLite v4, protocol DTOs (no `gpui_kit`, no `axum`) | `domain/`, `domain_command`, `domain_tracked`, `scoped_domain`, `scoped_edit`, `scoped_material`, `scoped_settings`, `automation`, `automation_schedule`, `research`, `research_input`, `request_planning`, `project_planning`, pure core of `goal_steps`, `execution_eligibility`, `retries`, `workflow`, `display_order`, `result_presentation`, `archive_delete`, `archive_presentation`, `attachments`, `material_verify`, `model_profiles`, `run_errors`, `sqlite_v4`, `sqlite_storage`, `persistence`, `persistence_journal`, `persistence_live`, `persistence_metrics`, `persistence_worker`, `legacy_execution_migration`, `fixtures`, plus extracted Research prompt builder and new `server_protocol` DTOs |
| `crates/agent-runtime` | Server/local agent execution, model discovery, publishing, notifications (`#[cfg(unix)]`, no `gpui_kit`) | `opencode`, `codex`, `search`, `report_git`, `report_html`, pure cores of `report_publish`, `notification`, and `recovery`, `dispatch_admission`, `dispatch_intent`, and extracted Research execution loop from `src/app/runtime.rs` |
| `crates/planning-server` | Headless Linux daemon binary for Tencent Cloud Lighthouse | `axum` HTTP + WebSocket/SSE router, bearer-token auth middleware, in-memory `Store` + single-writer `SqliteV4` coordination, Research slot scheduler, shutdown/recovery probes, server config loader |
| Root crate (`what-the-hell-are-you-planning`) | macOS desktop app (`gpui-kit` + `gpui-fast`) | `main.rs`, `app/`, `views/`, `controls.rs`, `appearance.rs`, `native_glass.rs`, `shell_surfaces.rs`, `rich_markdown.rs`, `diagram_viewer.rs`, `brand.rs`, `ui_assets.rs`, `i18n*`, `navigation*`, `remote_*`, `server_client` (new), `TaskApp` glue for `goal_steps`/`recovery`/`report_publish`/`notification`, `automation*` (kept local until split), and all `*_qa.rs` UI test suites |

### 2. Data ownership & macOS merge model (`storage_mode: "server"`)

Add a third storage mode alongside `"local"` and `"remote"` (`src/remote_config.rs`):

- **Server-owned (Ordinary Research)**:
  - `ProjectKind::User` projects, topics, research requests, tasks, runs, `run_bodies`, stage policies, ordinary publications, notification jobs, and shared Research settings (`model_profiles`, `active_model_profile`, `research_config`, `report_publishing`, `notification_config`, `max_concurrent_runs`).
  - **Pluggable server storage backend (`storage_backend = "sqlite" | "cloudflare"`)**:
    - `"sqlite"` (default): persists authoritative Ordinary Research state in `<data_dir>/workspace.sqlite3` (WAL, schema v4) and attachments in `<data_dir>/attachments/`.
    - `"cloudflare"`: keeps **Cloudflare D1 + R2** (`services/remote-sync/` via `planning_core::remote_api::RemoteApi` and `planning_core::remote_storage::RemoteStorage`) as the durable authoritative store so `planning-server` acts as a stateless/ephemeral-cache compute node. On boot, `planning-server` hydrates the Research `Store` from Cloudflare D1 (`GET /v1/bootstrap`), persists every mutation/completion back to D1 (retrying transient network errors via a bounded retry/outbox path rather than losing state), routes `GET /v1/runs/{id}/body` through D1 (`GET /v1/runs/{id}/body` on the Worker), and stores/fetches attachments on Cloudflare R2 (`HEAD`/`PUT`/`GET /v1/attachments/{sha256}`) with an optional bounded local disk cache (`attachment_cache_max_bytes`, e.g. 2 GiB LRU eviction) so server disk usage stays bounded and server replacement/reinstall loses zero Research data.
  - Server project working directories live on the Lighthouse disk (e.g. `/var/lib/planning/workspaces/project-<id>`), completely independent of macOS paths. Deleting a project cleans up `/var/lib/planning/workspaces/project-<id>` only when it is a server-managed directory (never deleting user-supplied external paths), while `report_git` clones/worktrees live separately under `/var/lib/planning/report-git/`.
- **macOS-local (Automations & machine preferences)**:
  - `<local_workspace_dir>/workspace/automations.sqlite3` remains owned by the Mac client for all `ProjectKind::Automation` entities, merged in memory via the existing `Store::merge_local_automations` contract (`src/remote_storage.rs:103`).
  - Mac-local UI preferences (`appearance`, `liquid_glass`, `interface_language`, `last_active_project`, `opencode_path` / `codex_path` for local Automations) remain in `cache/machine-local.json`.
  - When `storage_mode: "server"`, `HistoryReader` routes ordinary Research `BodyTarget::Remote` reads to `GET /v1/runs/{id}/body` on `planning-server`, while Automation body reads continue hitting local `automations.sqlite3` (`BodyTarget::Local`).
  - **Attachments**: when attaching local macOS files to a Research topic/request in `server` mode, `ServerClient` computes the SHA-256 digest and deduplicates/uploads missing blobs via `HEAD /v1/attachments/{sha256}` + `PUT /v1/attachments/{sha256}` before issuing the mutating command; reads fetch missing blobs on demand into `cache/attachments/` via `GET /v1/attachments/{sha256}`.
- **ID allocation**:
  - `planning-server` is the single writer for Ordinary Research and allocates IDs from a dedicated server-owned monotonic allocator (or `RemoteIdAllocator` with a reserved `device_id = 0` / high-bit server bucket), while Mac-local Automations keep their existing local `automations.sqlite3` ID space (`device_id >= 1`), validated by `Store::merge_local_automations` collision checks.

### 3. Execution, browser disabling, and model discovery

1. **Research runtime loop moved to server**:
   - Extract the Research portions of `TaskApp::poll_runtime`, `prepare_run_dispatch`, `commit_prepared_dispatch`, `launch_run_with_intent`, `research_slots_used`, `recover_research`, `maybe_publish_completed_topics`, and notification dispatch from `src/app/runtime.rs`, `src/recovery.rs`, `src/report_publish.rs`, and `src/notification.rs` into a UI-free `ResearchRuntime` struct in `crates/agent-runtime`.
   - `ResearchRuntime` runs inside `planning-server` on a Tokio/std worker loop: every tick (or channel wakeup) drains `opencode::Event`, updates the authoritative `Store`, commits atomically to `SqliteV4`, advances dependent steps/goals, and broadcasts deltas to connected WebSocket clients.
2. **Browser disabled on the server (`browser_executable = None`)**:
   - `planning-server` initializes `ResearchRuntime` with `browser_enabled = false`.
   - `Request.browser_executable` is always `None` (`src/opencode.rs:36`, `src/codex.rs:84`), preventing `planning_ego` MCP injection.
   - Extract the Research prompt builder currently inside `src/research_app.rs:753-791` into `crates/planning-core` with explicit `allow_browser: bool` and `allow_model_native_search: bool` flags. When running in server mode (`allow_browser = false`, `allow_model_native_search = true`), `ego::instructions(...)` is never appended and the `"COLLECTION RUNTIME UNAVAILABLE"` fallback warning (which triggers on macOS when both `search_mcp` and `ego(lite)` are absent) is suppressed so agents use model-native web search cleanly.
   - Agents use model-native web search capabilities (e.g., Codex / OpenCode model search) and optionally `SEARCH_GATEWAY_URL` + `SEARCH_GATEWAY_TOKEN` (`src/search.rs`, `docs/solutions/SOLUTION_SEARCH_MCP.md`) if configured on the server.
   - In the macOS UI, when `storage_mode == "server"`, the Research settings page hides or disables local `ego(lite)` controls with an explicit explanation (`"Browser integration is disabled in central server mode; Research runs use model-native search."`).
3. **Server-side model discovery & project directory UX**:
   - `Settings -> Agent & models` triggers `POST /v1/agents/discover` on `planning-server` rather than probing `/opt/homebrew/bin/opencode` on macOS.
   - When creating a new Research project in `server` mode, the Mac UI omits the local Finder directory picker and lets the server allocate a managed project directory under `/var/lib/planning/workspaces/project-<id>` (or accept an explicit server-side path if the operator maintains cloned repositories on the Lighthouse machine).

### 4. Separation boundary for future standalone Automations app

- Keep `src/automation*.rs` and `src/automation_views/` strictly local-only in the root macOS crate, communicating only through `Store::merge_local_automations` and `HistoryReader::start_hybrid`.
- Never add server API routes for Automations in `planning-server` during this project.
- When splitting Automations into a separate macOS application later, the standalone app only needs `crates/planning-core` (automation models + `sqlite_v4`), `crates/agent-runtime` (local `opencode`/`codex` runners), and the `automation*` modules—leaving the thin Research client completely untouched.

## Interface contract

All server endpoints require `Authorization: Bearer <auth_token>` (except `GET /v1/health`) and `Content-Type: application/json` unless streaming binary attachments.

### 1. Health, bootstrap, and lazy reads

- `GET /v1/health` → `200 { "ok": true, "version": "...", "server_rev": u64, "browser_enabled": false, "active_runs": usize }` (unauthenticated liveness probe; omits workspace details).
- `GET /v1/bootstrap` → `200 { "server_rev": u64, "snapshot": BootstrapPayload, "server_capabilities": ServerCapabilities }`
  - `BootstrapPayload` uses the same table projection as existing `sqlite_v4::store_from_remote_bootstrap` (excluding `run_bodies`, including `projects`, `topics`, `research_requests`, `tasks`, `runs`, `policies`, `publications`, `notification_jobs`, `meta`).
  - `ServerCapabilities` reports `{ "browser_enabled": false, "opencode_available": bool, "codex_available": bool, "search_gateway_configured": bool, "publishing_configured": bool, "notifications_configured": bool }`.
- `GET /v1/runs/{id}/body` → `200 { "run_id": u64, "output": Option<String> }` (`404` if run does not exist).
- `GET /v1/events?since_rev=<u64>` (WebSocket upgrade preferred; SSE fallback optional) → stream of `ServerEvent` backed by a bounded in-memory delta ring (e.g. last 1,024 revisions):
  - `SnapshotRequired { server_rev: u64, reason: String }` (sent on connect if `since_rev` is evicted from the ring or server restarted)
  - `StorePatched { server_rev: u64, upserts: Vec<EntityPayload>, deletions: Vec<EntityKey>, meta: Vec<(String, Value)> }`
  - `RunTextDelta { run_id: u64, task_id: u64, seq: u64, chunk: String }` (transient live streaming output for the active run viewer; not persisted until completion/flush)
  - `RunDiagnostic { run_id: u64, line: String }`
  - `AgentDiscoveryUpdated { opencode: DiscoveryResult, codex: DiscoveryResult }`
  - `Heartbeat { server_rev: u64, ts_ms: i64 }`

### 2. Command endpoints (authoritative server mutations)

Every mutating endpoint accepts an optional `Idempotency-Key` header (deduplicated in a bounded TTL/LRU cache—e.g. 24h in memory or SQLite—for safe client retries on flaky mobile/Wi-Fi networks) and returns `{ "server_rev": u64, "result": ... }`:

| Endpoint | Responsibility |
| :--- | :--- |
| `POST /v1/projects` / `PATCH /v1/projects/{id}` / `DELETE /v1/projects/{id}` | Create/rename/pause/archive/delete Research projects (server allocates working directory) |
| `POST /v1/topics` / `PATCH /v1/topics/{id}` / `POST /v1/topics/{id}/copy` / `DELETE /v1/topics/{id}` | Topic CRUD, copy, archive, restore, permanent delete |
| `POST /v1/topics/{id}/understand` | Create/resume understanding request and enqueue understanding run |
| `POST /v1/topics/{id}/refine` | Submit clarification answers/feedback and re-run understanding |
| `POST /v1/topics/{id}/confirm-plan` | Persist confirmed understanding and launch goal-plan generation |
| `POST /v1/topics/{id}/approve-goals` | Approve generated goals (`Stage::Backlog` → eligible) |
| `POST /v1/tasks/{id}/start` / `POST /v1/tasks/{id}/cancel` / `POST /v1/tasks/{id}/retry` | Enqueue, stop, or retry task execution |
| `POST /v1/goals/{id}/start` / `POST /v1/goals/{id}/pause` / `POST /v1/goals/{id}/stop` / `POST /v1/goals/{id}/archive` | Goal-level batch actions |
| `POST /v1/tasks/{id}/regenerate-report` | Rewrite final report from saved evidence snapshot |
| `POST /v1/publications/{id}/publish` | Trigger/retry `report_git` GitHub Pages publication |
| `POST /v1/notifications/{id}/retry` | Retry failed notification job on the server |
| `PUT /v1/settings` | Persist shared Research settings (`model_profiles`, `research_config`, `report_publishing`, `notification_config`, `max_concurrent_runs`) |
| `POST /v1/agents/discover` | Discover installed `opencode` / `codex` versions and model catalogs on the server |
| `HEAD /v1/attachments/{sha256}` / `PUT /v1/attachments/{sha256}` / `GET /v1/attachments/{sha256}` | Content-addressed attachment upload/dedup/download for Research materials |

### 3. Error & reconnection contract

- `401 Unauthorized`: invalid or missing bearer token.
- `409 Conflict` / `422 Unprocessable Entity`: domain guard failure (for example, unconfirmed understanding, active run blocking deletion, invalid model format), returned with `{ "error": String, "code": String }` so the macOS UI displays the exact actionable message without mutating local Research cache optimistically.
- **Disconnect handling**: on WebSocket drop, the macOS client marks the Research connection banner as `Reconnecting to server…` (read-only cache remains browsable, local Automations remain unaffected, Research mutation buttons show a temporary offline guard), reconnects with exponential backoff (`1s..30s`), and resyncs via `since_rev` or `/v1/bootstrap`.

## Deployment and configuration

### 1. Tencent Cloud Lighthouse server prerequisites (Linux)

Provision an Ubuntu 24.04 LTS (or Debian 12) Tencent Cloud Lighthouse instance (recommended >= 2 vCPU, 4 GB RAM, 60 GB SSD to comfortably hold Rust builds or cross-compiled binaries, SQLite WAL, attachments, and Git checkouts):

- **System packages**: `git`, `nodejs` (v20+, required by `src/report_git.rs` index generation), `ca-certificates`, `caddy` (or `nginx`).
- **Agent CLIs**:
  - `opencode` installed under `/usr/local/bin/opencode` (or configured path) with provider credentials configured under the dedicated service user (`planning`).
  - `codex` installed under `/usr/local/bin/codex` with OpenAI/Codex auth configured and verified with `--sandbox workspace-write`.
- **Publishing & notifications**:
  - Dedicated SSH deploy key (`~/.ssh/id_ed25519`) configured for the target GitHub reports repository (`report_git.rs`).
  - Notification environment variables (`yooooo` endpoint/credentials) loaded via systemd `EnvironmentFile=/etc/planning/server.env` (`0600`).
- **Optional Search MCP**:
  - If retaining the SCF search gateway (`docs/solutions/SOLUTION_SEARCH_MCP.md`), set `SEARCH_GATEWAY_URL` and `SEARCH_GATEWAY_TOKEN` in `/etc/planning/server.env`; otherwise leave unset to rely strictly on model-native search.

### 2. Server directory & `systemd` configuration

- Data root: `/var/lib/planning/` (owned by `planning:planning`, mode `0750`):
  - `/var/lib/planning/workspace.sqlite3` (+ `-wal`, `-shm`)
  - `/var/lib/planning/attachments/{sha256}.{ext}`
  - `/var/lib/planning/workspaces/project-<id>/`
  - `/var/lib/planning/session-leases/` and `/var/lib/planning/run-events/`
- Config file `/etc/planning/server.toml` (mode `0600`):

```toml
listen_addr = "127.0.0.1:8787"
data_dir = "/var/lib/planning"
auth_token_env = "PLANNING_SERVER_TOKEN"
browser_enabled = false
opencode_path = "/usr/local/bin/opencode"
codex_path = "/usr/local/bin/codex"
max_concurrent_runs = 3
storage_backend = "sqlite" # "sqlite" (default) or "cloudflare"
# attachment_cache_max_bytes = 2147483648 # optional LRU cap for local attachment cache (2 GiB)

# Optional when storage_backend = "cloudflare":
# [cloudflare]
# api_base_url = "https://sync.example.com"
# auth_token_env = "CLOUDFLARE_SYNC_TOKEN"
# device_id = 1
# device_name = "lighthouse-server"
```

- Reverse proxy (`/etc/caddy/Caddyfile`):
  - Terminates TLS for `https://planning.example.com` and forwards HTTP + WebSocket upgrades (`reverse_proxy 127.0.0.1:8787` with long read/write timeouts for streaming/uploads).
  - Alternatively, expose `127.0.0.1:8787` (or Tailscale IP) strictly over Tailscale with zero public firewall ports open.

### 3. macOS desktop client configuration

Extend `~/Library/Application Support/What the hell are you planning/remote-config.json` (`src/remote_config.rs`, mode `0600`):

```json
{
  "api_base_url": "https://planning.example.com",
  "auth_token": "<secret-bearer-token>",
  "storage_mode": "server",
  "device_id": 1,
  "device_name": "MacBook Pro",
  "local_workspace_dir": "/Users/<user>/Personal/workspace-what-the-hell-are-you-planning"
}
```

- `storage_mode: "server"` uses `api_base_url` + `auth_token` for all Ordinary Research operations and WebSocket streaming, while opening `<local_workspace_dir>/workspace/automations.sqlite3` locally for Automations.

### 4. One-time migration from current D1 or local SQLite

- Export/import existing Ordinary Research rows from either local `workspace.sqlite3` or live Cloudflare D1 + R2 (reusing `script/migrate_remote_db.py` export logic or a small `planning-server import-d1` / `import-sqlite` subcommand):
  1. Strip any residual automation rows (`ProjectKind::Automation`), leaving Automations solely in the user's macOS `automations.sqlite3`.
  2. Download R2 attachment blobs (`attachments/{sha256}.{ext}`) into `/var/lib/planning/attachments/` and verify SHA-256 checksums.
  3. Verify row counts (`projects`, `topics`, `research_requests`, `tasks`, `runs`, `run_bodies`, `publications`) and set initial `server_rev`.

## Rollout plan

This plan is decomposed into five incremental phases so each milestone compiles, passes tests, and can be verified independently before moving to the next.

### Phase 1 — Workspace extraction (`crates/planning-core` & `crates/agent-runtime`)

**Goal:** Separate pure domain/persistence/execution code from `gpui_kit` UI code without changing any runtime behavior.

1. **Split mixed files along the `impl TaskApp` seam**:
   - Extract the pure notification delivery/outbox logic from `src/notification.rs` (above line 686), publication snapshot/sync logic from `src/report_publish.rs` (above line 669), pure step-state helpers from `src/goal_steps.rs` (above line 179), and pure session/transcript recovery logic from `src/recovery.rs` (above line 302), keeping `impl TaskApp` glue in the desktop crate.
   - Extract the Research prompt builder from `src/research_app.rs` (lines 753–791) into `crates/planning-core` with explicit `allow_browser: bool` and `allow_model_native_search: bool` flags so server runs never inject `ego::instructions` or the `"COLLECTION RUNTIME UNAVAILABLE"` warning.
2. **Create `crates/planning-core`**:
   - Move pure domain, `automation` / `automation_schedule` domain types, state-machine, and `sqlite_v4` modules listed in the crate table above into `crates/planning-core/src/`.
   - Define `crates/planning-core/src/server_protocol.rs` containing shared request/response and `ServerEvent` DTOs (`serde`).
   - Re-export moved modules in root `src/` (or update crate paths) so existing UI and QA modules compile unchanged.
3. **Create `crates/agent-runtime`**:
   - Move `opencode.rs`, `codex.rs`, `search.rs`, `report_git.rs`, `report_html.rs`, `dispatch_admission.rs`, `dispatch_intent.rs`, and pure `recovery`, `report_publish`, and `notification` cores into `crates/agent-runtime`.
   - Extract the Research-only execution loop (`ResearchRuntime`: slot admission, `opencode::Event` draining, step advancement, auto-retry, recovery, publishing trigger) out of `src/app/runtime.rs` into `crates/agent-runtime` with zero `gpui_kit` types, driven by a callback/channel sink for streaming text and `Store` mutations.
4. **Verification gate**:
   - `python3 script/check_icons.py` passes.
   - `cargo test --workspace --quiet` and `cargo test --features qa --quiet` pass with zero regressions.

### Phase 2 — Build `crates/planning-server` (headless Linux daemon)

**Goal:** Produce a standalone `planning-server` binary running end-to-end Research workflows via HTTP + WebSocket without a GUI.

1. **Server skeleton & persistence host**:
   - Add `crates/planning-server` (`axum`, `tokio`, `tower-http`, `tracing`).
   - Initialize `SqliteV4` at `<data_dir>/workspace.sqlite3` (WAL mode), load Research `Store`, and run startup `recover_research` on boot.
   - Implement bearer-token auth middleware, `Idempotency-Key` cache, and `/v1/health`, `/v1/bootstrap`, `/v1/runs/{id}/body`, `/v1/attachments/{sha256}` routes.
2. **Command handlers & live scheduler loop**:
   - Wire all Research command endpoints (`understand`, `refine`, `confirm-plan`, `approve-goals`, `tasks/start|cancel|retry`, `goals/*`, `publications/publish`, `notifications/retry`, `settings`, `agents/discover`).
   - Connect `ResearchRuntime` (`browser_enabled = false`) to the server's Tokio task / background loop so `opencode::Event::Text` emits `RunTextDelta` over a `tokio::sync::broadcast` channel and state changes commit to `SqliteV4` + broadcast `StorePatched`.
3. **WebSocket / SSE event stream**:
   - Implement `GET /v1/events?since_rev=<u64>` with an in-memory bounded ring buffer of recent `StorePatched` revisions (`SnapshotRequired` fallback when `since_rev` is evicted) plus throttled `RunTextDelta` streaming.
4. **Verification gate**:
   - Integration test suite in `crates/planning-server` driving a fake/fixture agent CLI through: `bootstrap -> understand -> confirm-plan -> approve -> start -> WS streaming -> body read -> restart recovery`.
   - Verify cross-compilation or native Linux build (`cargo build --release -p planning-server`).

### Phase 3 — Deploy and validate on Tencent Cloud Lighthouse

**Goal:** Prove Linux runtime compatibility (`opencode`, `codex`, `git`, `node`, TLS) before wiring the desktop UI.

1. **Server provisioning**:
   - Install `opencode`, `codex`, `git`, `node`, `caddy` (or configure Tailscale), deploy `planning-server` + systemd unit (`/etc/systemd/system/planning-server.service`), and verify `GET /v1/health`.
2. **Codex & OpenCode Linux smoke tests**:
   - Run `POST /v1/agents/discover` against the live server.
   - Run one real Research topic end-to-end via API/curl with `browser_enabled = false`, confirming:
     - Codex `--sandbox workspace-write` works cleanly on the Lighthouse Linux kernel (no user-namespace/bubblewrap errors).
     - Model-native search succeeds without `ego(lite)`.
     - `report_git` pushes to GitHub Pages and `notification` delivers completion alerts while no Mac client is connected.
3. **Data import**:
   - Import existing Ordinary Research rows from Cloudflare D1 + R2 (or local SQLite) into `/var/lib/planning/`, keeping Automations out, and verify row counts and attachment SHA-256 integrity.

### Phase 4 — Wire macOS desktop thin client (`storage_mode: "server"`)

**Goal:** Allow the macOS app to operate purely as a UI + local Automations host when pointed at `planning-server`.

1. **Extend `RemoteConfig` & client transport**:
   - Add `MODE_SERVER = "server"` in `src/remote_config.rs` and implement `src/server_client.rs` (async/background HTTP client for commands + WebSocket subscriber delivering `ServerEvent` into `TaskApp` via `mpsc` + `cx.notify()`).
2. **Route Ordinary Research actions to `ServerClient`**:
   - Gate `TaskApp` Research commands (`src/app/runtime.rs`, `src/research_app.rs`, `src/research_input_app.rs`, `src/project_app.rs`, `src/batch_app.rs`, `src/task_edit_app.rs`, `src/report_publish.rs`, `src/notification.rs`) behind a clean Research backend enum (`Local` | `RemoteD1` | `Server`), so in `Server` mode all mutations issue HTTP commands instead of writing local `Store` / spawning Research CLIs.
   - Keep `automations.sqlite3` and `automation_runtime.rs` completely local via `Store::merge_local_automations` whenever `Server` mode bootstraps or receives `StorePatched` / `SnapshotRequired`.
3. **Adapt UI details for server mode**:
   - Settings page: discover/display server models, show `"Managed by server"` connection status, and disable local `ego(lite)` toggle for Research with a clear explanation.
   - Project creation in `server` mode: omit macOS local directory picker for Research projects.
   - Connection banner: show live WebSocket status (`Connected` / `Reconnecting…`) and block only Research mutations while disconnected (local Automations stay interactive).
4. **Verification gate**:
   - Run `cargo test --quiet`, `cargo test --features qa --quiet`, `python3 script/check_icons.py`, and macOS live smoke test against the Tencent Cloud Lighthouse server (close Mac mid-run, reopen, verify streaming/completed state and lazy report body load).

### Phase 5 — Post-cutover cleanup & preparing Automations split

**Goal:** Retire redundant D1 infrastructure if no longer needed and leave clean boundaries for splitting Automations into a standalone app.

1. Once `storage_mode: "server"` is verified in daily production, archive/decommission the Cloudflare D1/R2 Research sync Worker (`services/remote-sync/`) while keeping GitHub Pages report hosting and Search MCP gateway (if used) active.
2. Keep `automation_*` and `automation_views/` isolated from `server_client`, making future extraction into a standalone macOS Automations binary a straightforward Cargo target split.

## Risks and boundaries

- **Codex Linux sandbox compatibility**: `src/codex.rs` uses `--sandbox workspace-write` with `sandbox_workspace_write.network_access=true`. Some Linux VPS kernels or container images restrict unprivileged user namespaces (`kernel.unprivileged_userns_clone`). Phase 3 validates this on the actual Lighthouse image before macOS cutover; if restricted, adjust OS sysctl/AppArmor profile or configure Codex sandbox policy explicitly on the server.
- **No browser handoff on Research runs**: With `browser_executable = None`, Research tasks cannot open `ego(lite)` for login-walled or heavy JS-rendered pages. Paywalled or login-gated sources will surface as evidence gaps per existing `docs/specs/RESEARCH_WORKFLOW_STRATEGY.md` rules unless fetched through model-native search or `SEARCH_GATEWAY_URL`.
- **Server-local workspace paths vs. Mac files**: Server-side Research agents cannot read arbitrary local folders on the user's Mac (for example local Git repositories) unless those files are uploaded as task attachments or cloned onto the Lighthouse server.
- **Single-operator credential boundary**: `auth_token` grants full control over Research execution and server commands. Store it with `0600` permissions in `remote-config.json` and `/etc/planning/server.env`, never log it, and serve only over HTTPS/WSS or Tailscale.
- **Live streaming vs. `RunTextDelta` durability**: `RunTextDelta` events carry transient streaming tokens for UI responsiveness. If the Mac disconnects mid-stream and reconnects, intermediate unpersisted tokens are not replayed unless `planning-server` periodically checkpoints partial output or the client waits for final `StorePatched` persistence on step completion.
- **Automations remain machine-bound**: By design, Automations only run while the Mac is awake and the macOS app (or future standalone Automations app) is open; Research completions on the server never wake or interact with local Automations.

## Update log

- **2026-12-07 (Phase 1 implementation)**: Created `crates/planning-core` (no `gpui_kit`, no `axum`) and `crates/agent-runtime` (`#![cfg(unix)]`, no `gpui_kit`), added them to the workspace, and re-exported every moved module at the previous root paths. Split `notification`, `report_publish`, `goal_steps`, and `recovery` along the `impl TaskApp` seam; shared records and `Store` predicates stayed in `planning-core` because Rust does not permit inherent impls on a foreign type. Extracted the Research prompt builder into `planning_core::research_prompt` with `allow_browser` and `allow_model_native_search` flags, so a server run suppresses `ego` instructions and the `COLLECTION RUNTIME UNAVAILABLE` warning while a desktop run preserves both. Extracted `ResearchRuntime` (active/queued run ownership, slot accounting, bounded event draining, completion callbacks, request construction, auto-retry entry point, and the shared slim-log/event recorder) into `agent-runtime`, and routed `TaskApp::poll_runtime` and dispatch through it. The dispatch-intent DTOs live in `planning-core` because the core persistence worker serializes them; `agent-runtime` re-exports them. Verification: `python3 script/check_icons.py`, `cargo check --workspace`, `cargo test --workspace --quiet`, and `cargo test --features qa --quiet` all pass.
- **2026-12-07 (review & codebase alignment)**: Corrected crate extraction boundaries (`goal_steps.rs` and `recovery.rs` also contain `impl TaskApp` glue, `automation`/`automation_schedule` domain types belong in `planning-core`, and `ego::instructions` prompt assembly lives in `src/research_app.rs` including the `COLLECTION RUNTIME UNAVAILABLE` branch). Added attachment upload/dedup flow, server project directory cleanup rules, explicit ID bucket isolation, and bounded WS delta ring / idempotency cache specifications.
- **2026-12-07**: Initial proposed solution (`docs/solutions/SOLUTION_CENTRAL_SERVER.md`) for deploying `planning-server` on a Tencent Cloud Lighthouse Linux server, keeping Automations local on macOS for future standalone extraction, disabling server-side `ego(lite)` browser execution in favor of model-native search, and detailing the 5-phase implementation and rollout plan.
- **2026-12-07 (Phase 4 implementation)**: Added `MODE_SERVER` / `is_server` validation to `RemoteConfig`, requiring a bearer token and an absolute `local_workspace_dir` for the local `automations.sqlite3` and attachment cache. Added `src/server_client.rs` with a blocking HTTPS command client (`Idempotency-Key` on every mutation, `401`/`409`/`422` error decoding), SHA-256 content-addressed attachment HEAD/PUT/GET transport, a WebSocket subscriber for `GET /v1/events?since_rev=` with `1s..30s` exponential backoff and `Connected` / `Reconnecting` status, and an ordered command worker. Server mode bootstraps Ordinary Research from `/v1/bootstrap`, applies `StorePatched` deltas and `SnapshotRequired` resyncs through `Store::merge_local_automations`, and stores Automations only in the device-local database. Added `ServerStorage` plus `PersistenceWorker::start_server` / `DispatchAdmissionAdapter::open_server` so Automations stay local and interactive. Research commands in `app/runtime.rs`, `research_app.rs`, `research_input_app.rs`, `project_app.rs`, `batch_app.rs`, `task_edit_app.rs`, `report_publish.rs`, and `notification.rs` now dispatch HTTPS commands in server mode instead of mutating the local Research cache or spawning local agents. `HistoryReader` gained a server body source, so Research report bodies load from `GET /v1/runs/{id}/body` while Automation bodies stay local. Settings shows `Managed by server`, discovers models through `POST /v1/agents/discover`, and disables `ego(lite)` with the required explanation; Research project creation and working-folder controls are hidden; a live connection banner guards Research mutations while leaving Automations usable. Hardened the server router so the idempotency cache is an inner layer below bearer authentication, preventing unauthenticated replay of cached mutating responses, with a regression assertion in the integration flow. Verification: `python3 script/check_icons.py`, `cargo test --workspace --quiet`, and `cargo test --features qa --quiet` pass.
- **2026-12-07 (Phase 2 implementation)**: Added `crates/planning-server` with a library app and the `planning-server` binary. The server loads TOML configuration (`--config`, `PLANNING_SERVER_CONFIG`, environment overrides, defaults), opens `<data_dir>/workspace.sqlite3` through `SqliteV4` (WAL), strips Automation-owned rows from the in-memory Research store, seeds server paths/model settings, installs the reserved `device_id = 0` server ID allocator, and runs startup recovery (interrupted runs, active-goal settling, approval reconciliation, publication and notification recovery) before the first commit. Added bearer-token middleware on every route except `GET /v1/health`, a bounded 24-hour TTL/LRU `Idempotency-Key` cache on mutating requests, and `ErrorResponse` bodies for `401`, `409`, and `422`. Implemented the complete Interface contract: health, bootstrap, lazy run bodies, SHA-256-verified content-addressed attachments, project/topic CRUD and copy, understanding/refine/confirm/approve commands, task and goal execution controls, report regeneration, publication/notification retries, settings, and server-side agent discovery, with managed project directories removed only when they are the server's own `workspaces/project-<id>` path. Added a background scheduler thread that drains `opencode::Event` through `ResearchRuntime` (`browser_executable = None`, model-native search), emits throttled `RunTextDelta`/`RunDiagnostic` events through a bounded broadcast hub, commits every state transition to `SqliteV4`, advances ready steps and active goals, performs bounded auto-retries, and triggers report publishing and notification delivery outside the engine lock. `GET /v1/events?since_rev=` serves WebSocket upgrades and an SSE fallback over a 1,024-revision `StorePatched` ring, with `SnapshotRequired` when a cursor is evicted or the server restarted, plus periodic heartbeats. Integration tests drive a fixture agent CLI end to end through bootstrap, project/topic CRUD, understanding, plan confirmation, goal approval, task start, WebSocket streaming, attachment round-trips, idempotent replay, settings/discovery, body reads, restart of a completed workspace, and interrupted-run recovery with an SSE `SnapshotRequired`. Verification: `cargo test -p planning-server --quiet`, `cargo test --workspace --quiet`, and `cargo build -p planning-server` pass. Real `opencode`/`codex` Linux binaries and GitHub/notification side effects remain Phase 3 deployment validation.
- **2026-12-07 (Cloudflare D1+R2 server storage backend design)**: Added optional `storage_backend = "cloudflare"` to `planning-server` so operators can keep durable Ordinary Research storage (D1) and attachments/run-bodies (R2) on Cloudflare via `RemoteApi`/`RemoteStorage` while running `planning-server` as a stateless/bounded-cache compute runtime on Lighthouse.
- **2026-12-07 (Cloudflare storage backend implementation)**: Implemented `storage_backend = "cloudflare"` end to end. `ServerConfig` gained `StorageBackend` (`sqlite` default / `cloudflare`), `attachment_cache_max_bytes`, and a `[cloudflare]` section (`api_base_url`, `auth_token_env`, programmatic `auth_token_value`, `device_id` default `1`, `device_name` default `planning-server`), with TOML plus `PLANNING_STORAGE_BACKEND`, `PLANNING_ATTACHMENT_CACHE_MAX_BYTES`, and `PLANNING_CLOUDFLARE_*` overrides and URL/token/device validation. Added `planning-server::storage::Persistence` (`Sqlite(SqliteV4)` | `Cloudflare`) so the unchanged SQLite path still uses `ChangeJournal` + `SqliteV4`, while Cloudflare boot hydrates from `/v1/bootstrap` through `RemoteRuntime::hydrate_from_server`, strips Automation rows, and installs the configured `device_id` allocator at `REMOTE_ID_EPOCH_MS`. Every atomic store group (including `run_bodies` and metadata) commits through `RemoteStorage` with bounded retry; lazy run bodies read from `GET /v1/runs/{id}/body`; HTTP and Telegram attachments route through R2 `HEAD`/`PUT`/`GET` with an optional mtime-LRU cache under `<data_dir>/attachments/` capped by `attachment_cache_max_bytes`. Added `RemoteRuntime::for_server` and a `run_blocking` bridge so the blocking `reqwest::blocking` client never builds or runs inside an async Tokio context. `GET /v1/runs/{id}/body` and Telegram report delivery release the `Mutex<Engine>` before remote body fetches. Added `crates/planning-server/tests/cloudflare_backend.rs` with an in-process mock Worker covering total local data-directory wipe/restart restoration (projects, topics, runs, run bodies, attachments) and attachment-cache LRU eviction. Verification: `cargo test -p planning-server --quiet`, `cargo test --workspace --quiet`, `cargo test --features qa --quiet`, and `python3 script/check_icons.py` pass.
