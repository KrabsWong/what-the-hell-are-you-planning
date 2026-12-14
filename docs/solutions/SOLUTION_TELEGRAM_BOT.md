# Solution: Telegram Bot interactive runtime for `planning-server`

**Status:** Implemented · 2026-12-07 · Telegram Bot adapter inside `planning-server` so an operator can initiate, clarify, approve, monitor, and receive Research reports from Telegram alongside the thin macOS UI
**Related:** `AGENTS.md`, `docs/solutions/SOLUTION_CENTRAL_SERVER.md`, `docs/specs/RESEARCH_WORKFLOW_STRATEGY.md`

## Background

`docs/solutions/SOLUTION_CENTRAL_SERVER.md` establishes `planning-server` as the single authoritative Research daemon on Tencent Cloud Lighthouse, with the macOS desktop app acting as a thin HTTPS/WebSocket client (`storage_mode: "server"`).

While the macOS app is ideal for deep reading and reviewing long reports, an operator frequently wants to:

1. Kick off a new Research topic on the go from a phone without opening a laptop.
2. Answer understanding clarification questions, confirm plans, and approve generated goals asynchronously.
3. Monitor active Research progress, cancel or retry runs, and receive completed reports or GitHub Pages links directly in chat.

Because `planning-server` already owns the authoritative `Store`, `Engine`, `EventsHub`, and `SqliteV4` database, adding a Telegram Bot adapter directly inside `crates/planning-server` reuses the exact same domain guards, `browser_enabled = false` execution pipeline, and `StorePatched` event stream with zero extra services or synchronization layers.

## Goals / Non-goals

### Goals

- **Interactive Research lifecycle via Telegram**: Support creating Research topics (`/research <prompt>` or plain text), answering understanding clarifications, confirming plans, approving and starting goals, checking status (`/status`), cancelling/retrying tasks, and fetching reports (`/report`) via Telegram messages and inline keyboard callbacks.
- **Real-time milestone notifications**: Subscribe to `EventsHub` inside `planning-server` so understanding completions, plan-ready prompts, task completions/failures, and published report URLs are pushed to the bound Telegram chat with contextual inline action buttons.
- **Zero-inbound-port default (Long Polling)**: Use Telegram Bot API `getUpdates` long polling by default so `planning-server` works behind NAT, firewalls, or Tailscale without exposing a public webhook endpoint, while supporting an optional secret-verified webhook route (`POST /v1/telegram/webhook`).
- **Strict single-operator allowlist**: Authenticate every incoming Telegram update against configured `allowed_chat_ids` (and optional `allowed_user_ids`) before touching `Engine` or returning workspace metadata.
- **Full compatibility with macOS thin client**: Any topic, request, or run mutated from Telegram emits standard `StorePatched` revisions on `EventsHub`, so connected macOS clients stay in sync automatically.

### Non-goals

- Multi-user/multi-tenant bot hosting, public group-chat moderation, or per-user OAuth.
- Streaming every `RunTextDelta` token to Telegram (which would hit Telegram Bot API rate limits); Telegram receives milestone state transitions and concise summaries, with full output available via `/report` (`sendDocument`) or the macOS UI.
- Enabling `ego(lite)` browser execution from Telegram; server runs always keep `browser_enabled = false`.

## Design

### System topology

```mermaid
flowchart LR
    User["Operator (Telegram App)"] <-->|"Bot API (HTTPS)"| TG["Telegram Cloud API"]
    TG <-->|"Long Polling getUpdates (default) or Webhook"| Adapter["TelegramBotWorker (crates/planning-server/src/telegram.rs)"]

    subgraph Server["planning-server"]
        Adapter -->|"Allowlist Check + Command Dispatch"| Engine["Engine (Mutex&lt;Engine&gt;)"]
        Hub["EventsHub (broadcast&lt;ServerEvent&gt;)"] -->|"StorePatched Milestones"| Adapter
        Engine --> DB[("workspace.sqlite3 (WAL)")]
        Engine --> Hub
        Engine --> Attachments["attachments/{sha256}"]
    end

    Mac["macOS Thin UI (optional)"] <-->|"HTTPS / WSS"| Hub
```

### Interactive Research sequence

```mermaid
sequenceDiagram
    participant U as Operator (Telegram)
    participant B as TelegramBotWorker
    participant E as Engine
    participant H as EventsHub

    U->>B: "/research Analyze Q4 cloud GPU pricing"
    B->>B: Verify chat_id in allowed_chat_ids
    B->>E: create_topic + understand_topic
    E->>H: StorePatched (understanding run queued)
    B-->>U: "Started understanding for topic #12..."
    E->>H: StorePatched (understanding ready with questions)
    H-->>B: Event received
    B-->>U: Summary + Clarification Questions + [Confirm Plan] button
    U->>B: Reply "Focus on H100 and B200 spot rates"
    B->>E: refine_topic(12, feedback)
    E->>H: StorePatched (updated understanding)
    B-->>U: Updated Summary + [Confirm Plan] button
    U->>B: Tap [Confirm Plan] (callback_data: "confirm:12")
    B->>E: confirm_plan(12)
    E->>H: StorePatched (goals generated)
    H-->>B: Event received
    B-->>U: Goal list + [Approve & Start] [Approve Only]
    U->>B: Tap [Approve & Start] (callback_data: "approve_start:12")
    B->>E: approve_goals(12) + start_goal(...)
    E->>H: StorePatched (tasks running -> succeeded)
    H-->>B: Task/Topic completion
    B-->>U: Final summary + [Get Report] button / document
```

### 1. Module structure in `crates/planning-server`

- `crates/planning-server/src/telegram.rs` (or `telegram/` submodule if split into client, state, and formatter):
  - **`TelegramApi` trait**: Abstracts Bot API calls (`get_updates`, `send_message`, `edit_message_text`, `answer_callback_query`, `send_document`, `get_file`, `download_file`) with a `ReqwestTelegramApi` implementation for production and a `MockTelegramApi` for deterministic integration tests.
  - **`TelegramState`**: Tracks per-chat active `project_id`, active `topic_id`, pending clarification `topic_id`, and `message_id -> topic_id` reply mapping. Persisted lightly in `<data_dir>/telegram-state.json` (or SQLite `meta` keys) so chat context survives server restarts.
  - **`TelegramWorker`**: Runs inside `ServerRuntime::boot` when `config.telegram.enabled` is true:
    1. Polls `getUpdates` with a 30s long-poll timeout (with exponential backoff `1s..30s` on transient network errors) or receives updates from `POST /v1/telegram/webhook`.
    2. Listens to `hub.subscribe()` in `tokio::select!` to detect `StorePatched` transitions for Research requests, tasks, runs, and publications, formatting and pushing updates to bound chats.

### 2. Chat commands and natural reply routing

| Input / Callback | Engine Action | Behavior |
| :--- | :--- | :--- |
| `/start`, `/help` | None | Displays available commands, active project, and active topic. |
| `/projects` or `cb:nav:projects` | Read `store.projects()` | Lists only non-archived `ProjectKind::User` projects with one inline button per project (`project:<id>`). When triggered from a callback (`nav:projects`), edits the current message in place like `@BotFather`. |
| `/project <id>` or `cb:project:<id>` | Update `TelegramState` & read `store.topics()` | Sets the active project and lists its topics (`topic:<id>` buttons) with a `« Back to Projects` (`nav:projects`) button. Edits in place on callback. |
| `/topics` or `cb:nav:topics:<project_id>` | Read `store.topics()` | Lists topics in the active/selected project with `topic:<id>` buttons and `« Back to Projects`. Edits in place on callback. |
| `/topic <id>` or `cb:topic:<id>` | Update `TelegramState` & read reports/publications | Binds the active topic and displays its available reports (`report:<run_id>` buttons) and publication URLs, plus `« Back to Topics` (`nav:topics:<project_id>`) and `« Back to Projects` (`nav:projects`). Edits in place on callback. |
| `/research <prompt>` | `create_topic` + `understand_topic` | Creates a topic in the active project (auto-creating `"Telegram Research"` if none exists) and starts understanding. |
| Plain text (no `/`) | Context-dependent | If replying to a clarification message or `awaiting_clarification` is active for a topic, calls `refine_topic`; otherwise behaves like `/research <text>`. |
| `/refine <feedback>` | `refine_topic` | Refines the active topic's understanding with the supplied feedback. |
| `/confirm` or `cb:confirm:<topic_id>` | `confirm_plan` | Confirms understanding and starts goal-plan generation. |
| `/approve` or `cb:approve:<topic_id>` | `approve_goals` | Approves generated goals (`Stage::Backlog`). |
| `cb:approve_start:<topic_id>` | `approve_goals` + `start_goal` | Approves generated goals and immediately starts eligible backlog goals. |
| `/start_goals` or `cb:start:<topic_id>` | `start_goal` | Starts all backlog goals in the active topic. |
| `/status` | Read `store` | Summarizes active/queued runs and goal/task counts for the active topic (or server-wide). |
| `/cancel <task_id>` | `cancel_task` | Cancels an active or queued task. |
| `/retry <task_id>` | `retry_task` | Retries a failed/stopped task. |
| `/report [run_id]` or `cb:report:<run_id>` | `engine.run_body(run_id)` & `store.publications()` | Sends the topic's published URL (`Publication::url()`, if published) along with the report summary; if output exceeds 3,800 chars, uploads `report-<run_id>.md` via `sendDocument`. The delivery message carries a `« Back to Topic` (`topic:<topic_id>`) button when a topic context exists. |
| Document / Photo upload | `attachments::write` | Downloads Telegram file, computes SHA-256, stores under `<data_dir>/attachments/`, and attaches it when starting `/research` or `/refine` with caption. |

### 3. Notification & rate-limit discipline

- `TelegramWorker` tracks the last notified state per `(topic_id, request_id)` and `(task_id, run_id, status)` so duplicate `StorePatched` events never send duplicate messages.
- Long messages are chunked cleanly on line boundaries (<= 3,800 UTF-8 characters per Telegram message) or sent as `.md` files via `sendDocument` for full reports.
- `TelegramApi` uses `reqwest::Client` (async) with explicit timeouts (`45s` for `getUpdates` with `timeout=30`, `30s` for standard API calls).

## Interface contract

### 1. Telegram Bot API integration

- Outbound HTTPS calls target `https://api.telegram.org/bot<TELEGRAM_BOT_TOKEN>/<method>` (configurable `api_base_url` in `TelegramConfig` for local mock servers / testing).
- Incoming webhook route (enabled only when `telegram.mode = "webhook"`):
  - `POST /v1/telegram/webhook`
  - Exempt from `Authorization: Bearer <server_token>` middleware, and instead authenticated strictly by comparing `X-Telegram-Bot-Api-Secret-Token` against `TELEGRAM_WEBHOOK_SECRET` in constant time (`401 Unauthorized` on mismatch).

### 2. Server capabilities extension

- Extend `ServerCapabilities` in `crates/planning-core/src/server_protocol.rs` (with `#[serde(default)]` for backwards compatibility):
  - `telegram_enabled: bool`
- `GET /v1/health` continues to omit user/chat details.

### 3. Security contract

- Every `Update` (`message` or `callback_query`) must match `telegram.allowed_chat_ids` (non-empty when `telegram.enabled = true`; startup validation rejects `enabled = true` with an empty `allowed_chat_ids` unless explicitly bypassed in unit tests).
- Never log `TELEGRAM_BOT_TOKEN`, `TELEGRAM_WEBHOOK_SECRET`, or full update payloads containing sensitive user content at `INFO` level.

## Deployment and configuration

Extend `/etc/planning/server.toml` (`crates/planning-server/src/config.rs`):

```toml
[telegram]
enabled = true
mode = "polling" # "polling" (default) or "webhook"
bot_token_env = "TELEGRAM_BOT_TOKEN"
webhook_secret_env = "TELEGRAM_WEBHOOK_SECRET" # required only when mode = "webhook"
allowed_chat_ids = [123456789]
default_project_name = "Telegram Research"
notify_all_topics = false # true to push updates for desktop-initiated topics too
```

Environment overrides for the same section: `PLANNING_TELEGRAM_ENABLED`, `PLANNING_TELEGRAM_MODE`, `PLANNING_TELEGRAM_BOT_TOKEN_ENV`, `PLANNING_TELEGRAM_WEBHOOK_SECRET_ENV`, `PLANNING_TELEGRAM_ALLOWED_CHAT_IDS` (comma-separated), `PLANNING_TELEGRAM_DEFAULT_PROJECT_NAME`, `PLANNING_TELEGRAM_NOTIFY_ALL_TOPICS`, and `PLANNING_TELEGRAM_API_BASE_URL`.

Secrets in `/etc/planning/server.env` (mode `0600`):

```bash
TELEGRAM_BOT_TOKEN=123456:ABC-DEF...
# Optional if mode = "webhook":
# TELEGRAM_WEBHOOK_SECRET=random-secret-string
```

No firewall port needs to be opened when `mode = "polling"`.

## Rollout plan

Implemented in this order:

1. **Config & protocol**: Added `TelegramConfig` to `crates/planning-server/src/config.rs` (validated on boot and on every `ServerConfig::normalize`) and `#[serde(default)] pub telegram_enabled: bool` to `ServerCapabilities` in `crates/planning-core/src/server_protocol.rs`.
2. **Engine helpers**: No new `Engine` mutation helpers were required. The adapter resolves reports through `Engine::run_body` and reads topic/project/run state through `Engine::store`, so `Store` business rules remain in one place.
3. **Telegram adapter & worker**: Implemented `crates/planning-server/src/telegram.rs` with the `TelegramApi` trait, `ReqwestTelegramApi`, `TelegramState`, command parser, inline callback handlers, `EventsHub` milestone subscriber, long polling with backoff, and the secret-verified `/v1/telegram/webhook` route. `ServerRuntime::boot_with_telegram_api` injects a mock transport for deterministic tests.
4. **Verification**: Added `crates/planning-server/tests/telegram_bot.rs` with a `MockTelegramApi` driving:
   - Unauthorized chat rejection (with a store snapshot check)
   - `/research` -> understanding ready notification -> text reply `refine` -> inline `confirm` -> `approve_start` -> completion push -> `/report` document delivery
   - Restart persistence of chat-to-topic bindings
   - Attachment storage, webhook secret rejection, and the capability flag
   - `cargo test --workspace --quiet` and `cargo test --features qa --quiet` pass.

## Risks and boundaries

- **Telegram message size & formatting**: Telegram caps messages at 4,096 characters and rejects malformed MarkdownV2 entities. Send plain text or safe HTML-escaped snippets for summaries and deliver full reports as `.md` attachments via `sendDocument` so formatting errors never drop notifications.
- **Accidental topic creation from casual text**: If the operator sends plain text while a topic is awaiting clarification, routing it to `refine_topic` avoids creating spurious topics; when no clarification is pending, creating a new Research topic matches chat-first ergonomics, with `/cancel` available immediately.
- **Token & allowlist safety**: Requiring a non-empty `allowed_chat_ids` at server startup prevents accidentally running an open bot that lets any Telegram user trigger LLM runs on the operator's Lighthouse server.
- **Upstream `planning-server` isolation**: `TelegramWorker` interacts with `Engine` under the same `Arc<Mutex<Engine>>` lock as HTTP handlers; network I/O to `api.telegram.org` must always happen outside the `Engine` lock so slow Telegram API calls never block HTTP/WebSocket clients or the scheduler tick.

## Update log

- **2026-12-07**: Initial proposed solution (`docs/solutions/SOLUTION_TELEGRAM_BOT.md`) for interactive Telegram Bot support in `planning-server`.
- **2026-12-07**: Implemented the runtime. `ServerCapabilities.telegram_enabled` and `ServerConfig.telegram` (`[telegram]` plus `PLANNING_TELEGRAM_*` overrides) are wired; `telegram.rs` provides the `TelegramApi` trait, `ReqwestTelegramApi`, persisted `TelegramState`, command/callback routing, milestone pushes, attachments, polling, and the secret-verified webhook. `ServerRuntime::boot_with_telegram_api` injects a deterministic transport for tests. `tests/telegram_bot.rs` covers the allowlist rejection, the full research lifecycle through report delivery, restart persistence, attachment storage, and webhook authentication.
- **2026-12-07 (drill-down UX)**: Enhanced `/projects` to display each project's topics inline (with direct topic buttons), enhanced `/topic <id>` and `cb:topic:<topic_id>` to automatically display available reports and publication metadata below, and enhanced `/report [run_id]` / `cb:report:<run_id>` to include the corresponding publication delivery URL (`Publication::url()`).
- **2026-12-07 (`@BotFather`-style menu navigation)**: Simplified `/projects` to list only projects (no inline topics clutter); clicking a project edits the menu in place (`edit_message_text`) to show its topics with a `« Back to Projects` (`nav:projects`) button; clicking a topic edits the menu in place to show its reports with `« Back to Topics` (`nav:topics:<project_id>`) and `« Back to Projects` buttons.
- **2026-12-08**: Completed the drill-down contract: the topic overview now includes the topic status, `/report` delivery carries a `« Back to Topic` button, and `tests/telegram_bot.rs` asserts projects-only `/projects`, in-place project/topic edits, both back-navigation paths, and report delivery navigation.
- **2026-12-14**: Removed the scheduled-task non-goal because the product no longer models scheduled tasks. The bot remains limited to ordinary Research lifecycle operations.
