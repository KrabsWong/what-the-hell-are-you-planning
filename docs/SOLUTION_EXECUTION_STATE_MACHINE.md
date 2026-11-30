# Solution: Unified Execution State Machine and Detached Session Continuity

**Status:** Implemented · 2026-11-30
**Related:** `PRODUCT.md`, `doc/RESEARCH_WORKFLOW_STRATEGY.md`, `doc/AUTOMATION_PLAN.md`, `AGENTS.md`

## Background

The application manages two execution domains — **ordinary Research goals** and **recurring Automation periods** — under high daily concurrency where multiple tasks across topics may simultaneously be running, queued, paused, or blocked on errors.

Today, state ownership is split across five overlapping mechanisms:

1. **In-memory ordinary queue (`TodoBatch`) and `research_sequences`**: `src/batch.rs` and `src/batch_app.rs` manage ordinary multi-step execution in a single in-memory `TodoBatch` with one global `BatchState` (`Running` / `Paused(String)` / `Finished`), supplemented by `research_sequences` for retry continuation. A single global `Paused` state stalls unrelated goals, and restarting the application discards the entire queue.
2. **Separate automation state (`AutomationOccurrence`)**: `src/automation.rs` and `src/execution_eligibility.rs` persist per-period state and derive step eligibility via a pure evaluator (`ExecutionEligibility`), whereas ordinary Research goals and steps use separate ad-hoc branches in `src/execution_status.rs` and `src/workflow.rs`.
3. **Single-slot dispatch admission (`dispatch_awaiting` / `pending_dispatch`)**: `src/command_app.rs` and `src/app/runtime.rs` track only one in-flight admission (`Option<AdmissionId>`) and one waiting slot (`Option<PendingDispatch>`). When an ordinary goal fans out parallel steps without mutual dependencies (for example three `depends_on: []` evidence steps) or when an automation dispatches concurrently, `advance_todo_batch` re-enters after `Durable` before `Acknowledged`, creates an un-admitted `PendingAdmission` entry in `batch_pending_runs`, triggers `PendingDispatch` rejection on the next step, and falsely pauses the entire batch.
4. **Divergent UI vs scheduler projections**: `goal_run_state` (`src/goal_steps.rs`), `Store::execution_status` (`src/execution_status.rs`), and `Store::task_status_with_execution` (`src/workflow.rs`) interpret `Paused`, `Ready`, `Queued`, and `Blocked` differently, and `todo_batch_bar` is hidden on the goal detail view.
5. **Fragile crash/unexpected-exit recovery for external OpenCode/Codex sessions**: When the app exits unexpectedly, child agent processes (`opencode --standalone run --session <id>`) can keep running or finish independently. Currently:
   - Session locks live under `std::env::temp_dir()`, which is volatile and outside the workspace.
   - Runs that crashed after `LaunchClaimPersisted` but before `Running` / `started_at` persisted hit `run.started_at.is_empty()` in `src/recovery.rs` and skip active-session probing.
   - Cancelling a `Recovering` run marks it `Cancelled` in memory without reliably signalling the detached process group.
   - Transcript matching in `parse_transcript` compares against the full concatenated prompt and can fail to import completed outputs or verify partial exits cleanly.

## Goals / Non-goals

**Goals**

- Replace the single global in-memory `TodoBatch` and `research_sequences` with **persisted, per-goal execution control state** so multiple ordinary goals and automation periods run, queue, pause, or fail independently and survive restarts.
- Preserve the confirmed product semantics:
  1. **Cross-topic concurrency, intra-topic FIFO**: goals in different topics (or untopicked goals) execute concurrently up to the Research concurrency limit; goals inside the same topic execute strictly in FIFO submission order.
  2. **Steady failure isolation (Option A)**: when a step fails (after exhausting automatic retries) or hits a blocker, already-running sibling steps in the same goal finish cleanly, no new steps are dispatched for that goal, completed step results are preserved, and the goal enters `Attention` until the user retries or edits.
  3. **Safe restart pause**: after any app restart (clean or unexpected), previously `Queued` or `Running` ordinary goals settle into `Paused` and wait for explicit user resumption.
- Replace single-slot `dispatch_awaiting` / `pending_dispatch` with a **multi-entry ordered admission pipeline** so concurrent fan-out steps and parallel automations never collide or stall behind each other.
- Guarantee **detached OpenCode (and Codex) session continuity** across crashes and unexpected quits: never spawn a duplicate session while the previous process is alive; idempotently import completed output if it finished while the app was closed; otherwise preserve and resume the exact `session_id` (`--session <id>`) on user resume.
- Unify scheduler dispatch and UI status/action presentation behind **one pure `ExecutionEligibility` projection**.

**Non-goals**

- Changing the dual-pool concurrency isolation between Research (default 3) and Automations (default 2) specified in `PRODUCT.md`.
- Running background daemons while the app is closed (the app only monitors/reconciles surviving child sessions upon relaunch).
- Changing research prompt strategy, report schemas, GitHub publishing, or IM notification contracts.
- Breaking migration compatibility for existing SQLite v4 workspaces.

## Design

### 1. Four Orthogonal Persisted State Layers

State is separated into four independent, persisted layers plus one pure projection layer:

1. **L1 · Plan & Approval (`Task.stage` / `Task.approved_plan` / `DefinitionStatus`)**
   - Answers *whether work is structurally valid and authorized*.
   - Ordinary goals: `Planning` → `Backlog` (unapproved) → `Approved` (with `approved_plan` signature) → `Done` / `Cancelled` / `Archived`.
   - Automation definitions: `Draft` / `Enabled` / `Paused` / `NeedsAttention` / `Archived`.
2. **L2 · Execution Unit Control (`GoalExecutionState` on ordinary goals; `OccurrenceStatus` on automation periods)**
   - Answers *whether the user/scheduler currently intends to advance this unit*.
   - Replaces `TodoBatch` and `research_sequences`. Each ordinary Research goal persists **control intent only** (terminal `Done` and `Cancelled` remain solely authoritative on `Task.stage`, avoiding dual-write drift):
     - `Idle`: approved (or partially done from a single-step `Run step`), not auto-advancing.
     - `Active { queue_seq: u64 }`: user requested `Run goal` / `Resume goal` (or `Run topic` / `Run all`). Eligible to take slots in Topic FIFO order (`queue_seq` ascending).
     - `Paused { reason: PausedReason }`: gracefully paused by user action (already-running steps finish and keep their results; no new steps are dispatched), storage error, or **automatic restart settlement** (`Restarted`). Waits for explicit user `Resume`.
     - `Attention { failed_step: u64, reason: String }`: at least one step failed terminally (`Failed`/`Blocked`/`Cancelled`) and remaining active sibling steps have drained. Preserves completed work; user retries the failed step or resumes the goal.
   - Automation periods continue using `OccurrenceStatus` (`Scheduled` / `Queued` / `Running` / `WaitingRetry` / `Verifying` / `Succeeded` / `Failed` / `Skipped` / `Cancelled`).
3. **L3 · Step & Attempt (`AgentRun`)**
   - Steps (`collect`, `analyze`, `advise`) do not carry separate scheduling queues; their state is derived from L2 + dependency/phase barriers + latest non-superseded `AgentRun`.
   - `AgentRun` tracks durable session identity and process lease metadata:
     - `session_id: Option<String>` (pre-allocated before spawn; updated if CLI reports canonical `sessionID`)
     - `pid: Option<u32>` and `process_started_at: Option<i64>` (for safe PGID verification on cancel/reconcile)
     - `lease_key: Option<String>` (workspace-scoped lock path `<workspace>/session-leases/<hash>.lock`)
     - `event_log_path: Option<String>` (direct file-backed stdout/stderr stream `<workspace>/run-events/<run_id>.jsonl`)
     - `status`: `Admitting` → `Queued` → `Running` → `Cancelling` → (`Recovering` | `Checking`) → Terminal (`Succeeded` | `Failed` | `Blocked` | `Cancelled` | `Interrupted` | `Stale`).
4. **L4 · Multi-Entry Admission Pipeline & Dual Scheduler Pools**
   - `DispatchAdmissionAdapter` (`src/dispatch_admission.rs`) already supports multiple queued/active admissions internally (`unstaged`, `active`, `awaiting_ack`), while `TaskApp` (`src/command_app.rs`) artificially serializes everything behind a single `dispatch_awaiting: Option<AdmissionId>` and `pending_dispatch: Option<PendingDispatch>`.
   - Replace `TaskApp`'s single slot with a keyed admission map `admissions: BTreeMap<String, AdmissionEntry>` ordered by insertion sequence, and **atomically reserve monotonic `run_id`s** (`store.run_id_floor` / `allocate_run_id`) at preparation time so parallel fan-out steps (`E278`, `E279`, `E280`) never collide on the same `run.id` before `Durable` returns.
   - Fix `cleanup_launch_claims()` in `src/command_app.rs` so it retires `launch:` markers against durable live-store state (`self.store.runs()` + `on_live_durable`) rather than the stale `self.last_saved.runs()` snapshot, preventing permanent `workspace.dispatch-intents.json` growth.

### 2. Ordinary Goal & Topic Scheduling Semantics

```mermaid
stateDiagram-v2
    [*] --> Idle: Goal plan approved (Task.stage = InProgress)
    Idle --> Active: Run goal / Run topic (assign queue_seq)
    Active --> Active: Ready step finishes -> dispatch next ready steps
    Active --> Paused: User Pause (graceful) / Storage failure / App restart
    Paused --> Active: User Resume (keep or refresh queue_seq)
    Active --> Attention: Step terminal failure (drain running siblings first)
    Attention --> Active: User retries blocked step or clicks Resume goal
    Active --> [*]: All steps Done (Task.stage -> Done)
    Idle --> [*]: User Cancel (Task.stage -> Cancelled)
    Active --> [*]: User Stop & Cancel (terminate active children, Task.stage -> Cancelled)
    Paused --> [*]: User Cancel (Task.stage -> Cancelled)
    Attention --> [*]: User Cancel (Task.stage -> Cancelled)
```

- **Topic FIFO**: For any Topic `T`, only the `Active` goal in `T` with the smallest `queue_seq` is the **Topic Head** and may dispatch ready steps. Other `Active` goals in `T` project as `Queued ("Waiting for earlier goal in this topic")`.
- **Cross-topic concurrency**: All Topic Heads (plus untopicked `Active` goals) share the Research concurrency pool (default 3), subject only to `run_conflicts` (same task, same directory/migration source, same browser Space, same session).
- **Pause vs Stop/Cancel**:
  - **Pause goal** is graceful: already-running steps continue to completion and preserve their validated results; no new steps are dispatched until `Resume goal`.
  - **Stop / Cancel goal** actively terminates running/recovering child processes (via `opencode::interrupt_session` + verified PGID `killpg`) and moves `Task.stage` to `Cancelled`.
- **Single-step (`Run step`) vs Goal execution (`Run goal`)**:
  - Clicking `Run step` on an individual step dispatches **only that step** while leaving Goal `L2` in `Idle` (or `Paused`/`Attention`), so completing that step does not unexpectedly auto-launch the rest of the DAG.
  - Clicking `Run goal` / `Resume goal` transitions Goal `L2` to `Active` and lets the scheduler drive the entire remaining DAG.
- **Option A failure handling**: When step `S` reaches terminal `Failed` / `Blocked` while sibling steps `S2`, `S3` of the same `Active` goal are still `Running` (or `Recovering`):
  - The scheduler stops admitting *new* steps for that goal (`has_failed_step` barrier).
  - `S2` and `S3` continue running to completion so their evidence/work is not wasted.
  - Once no active/recovering attempts remain in that goal, the goal transitions cleanly from `Active` to `Attention`, surfacing the exact diagnostic from `S`.

### 3. Crash Recovery & Detached OpenCode Session Continuity

```mermaid
sequenceDiagram
    participant App as TaskApp (New Process)
    participant DB as SQLite v4 + Intents
    participant Lease as Workspace Session Lease
    participant Log as Direct Event File (.jsonl)
    participant OC as Detached OpenCode Process / CLI

    Note over App,DB: App starts after unexpected exit
    App->>DB: Open SQLite -> apply_recovery(sidecar) -> legacy_execution_migration
    App->>DB: Set previously Active goals -> Paused(Restarted)
    App->>DB: Mark non-terminal runs (Queued w/ claim, Running) -> Checking
    loop For each non-terminal run with session_id
        App->>Lease: Try non-blocking flock(<workspace>/session-leases/<key>.lock)
        alt flock FAILS (child PGID still alive) or session.active == true
            App-->>DB: Keep Attempt = Recovering (DetachedActive), Goal stays Paused
            App->>Log: Tail <workspace>/run-events/<run_id>.jsonl for live progress
            Note over App,OC: Poll until flock releases; NEVER spawn duplicate session
        else flock SUCCEEDS (external process exited)
            App->>Log: Parse <workspace>/run-events/<run_id>.jsonl (primary)
            App->>OC: Fallback `opencode session export <session_id>` if log incomplete
            alt Valid final assistant JSON output for this attempt
                App->>DB: Import output -> Attempt Succeeded -> Step Done
                Note over App,DB: Goal stays Paused until user clicks Resume
            else Incomplete / stopped mid-turn
                App->>DB: Attempt = Interrupted (preserve session_id + directory)
                Note over App,DB: On user Resume -> `opencode run --session <session_id>`
            else Corrupt / conflicting session transcript
                App->>DB: Attempt = Blocked (Unknown diagnostic, require user review)
            end
        end
    end
```

Key guarantees that eliminate app/OpenCode state inconsistency:

1. **Direct file-backed child stdout/stderr (no `SIGPIPE` on app crash)**:
   - Instead of `Stdio::piped()` (whose closed read-end sends `SIGPIPE` and kills a surviving `opencode` child as soon as the app crashes), spawn the child with stdout/stderr redirected directly to `<workspace>/run-events/<run_id>.jsonl` (`Stdio::from(file)`).
   - While the app is alive, its worker thread tails `<workspace>/run-events/<run_id>.jsonl` incrementally to stream UI logs and detect completion.
   - If the app crashes or is force-killed (`SIGKILL`), the detached `opencode` process keeps writing its complete JSON event stream to disk without `SIGPIPE`, and the restarted app can both tail a still-running detached child and parse its final output directly once it exits.
2. **Workspace-scoped durable lease & pre-spawn session binding**:
   - Move session lock files from `/tmp` to `<workspace>/session-leases/<sha256(dir, session_id)>.lock`. The spawned `opencode` / `codex` process group inherits the open `flock` descriptor (`O_NOFOLLOW`, cleared close-on-exec), so `flock(LOCK_NB)` accurately reflects process-group liveness across any crash, even before `started_at` or `session_id` is echoed.
   - Allocate `session_id` (`ses_tm...`) in `prepare_run_dispatch` and persist it *before* spawn via `DispatchAdmission`; capture canonical `sessionID` from the first JSON event if OpenCode remaps it; record `(pid, process_started_at)` immediately after `Command::spawn()`.
3. **Strict Startup Settlement**:
   - At startup, every ordinary goal that was `Active` is immediately transitioned to `Paused { reason: Restarted }` in one durable reconciliation pass, honoring the restart-pause rule.
   - Any run left in `Running` (or `Queued` with an existing `launch:` claim, even if `started_at` is empty) enters `Checking` and runs the probe above:
     - **Still running externally**: stays `Recovering` (no duplicate run can start; conflict checks treat its directory, Space, and `session_id` as occupied; UI can tail live output from `run-events/<run_id>.jsonl`). If the user clicks **Stop**, the app calls the existing `opencode::interrupt_session` (`src/opencode.rs`) and falls back to verified `(pid, process_started_at)` `killpg` (`SIGTERM` → `SIGKILL`) so it cannot finish silently behind the user's back.
     - **Already finished externally**: imports and validates the output from `run-events/<run_id>.jsonl` (primary) or `opencode session export <session_id>` (fallback), marks the step `Done`, and keeps the goal `Paused` until the user clicks `Resume goal` (which then immediately starts from the remaining downstream steps).
     - **Stopped incomplete externally**: marks the attempt `Interrupted` while retaining `session_id`; when the user clicks `Resume goal`, `resume_candidate` passes `--session <session_id>` with a continuation prompt so OpenCode picks up inside the exact same session.
4. **Reconciling prompt matching**: For the fallback `opencode session export` path, tag each attempt turn with a short deterministic attempt marker `[attempt:<run_id>]` so resumed sessions with continuation preambles reliably locate the right turn in `parse_transcript`.

### 4. Unified `ExecutionEligibility` & UI Mapping

Extend `src/execution_eligibility.rs` to become the single evaluator for **both** `AutomationPeriod` and `OrdinaryResearch`:

- Inputs: `Store` + pool occupancy (`research_slots_used`, `automation_slots_used`) + active resource locks (`directory`, `Space`, `session_id`).
- Output: `ExecutionEligibility` with `EligibilityDecision` (`Done`, `Running`, `Recovering`, `Cancelling`, `Retrying`, `Queued`, `Waiting`, `Paused`, `Blocked`, `Approval`, `Idle`, `Ready`) and a structured human-readable `reason`.
- Both the scheduler loop (`dispatch_ready_steps`) and every UI surface (sidebar tree, list rows, goal detail header, step rows, primary action button, disabled tooltips) read exclusively from `ExecutionEligibility`.

### 5. Standalone, Pluggable One-Shot Startup Migration

Because this change ships as a major version upgrade (`v0.3.x`/`v0.4.x` → `v0.5.0+`), existing workspaces contain legacy records created before `GoalExecutionState` existed (e.g., `Stage::InProgress` goals without `goal_execution`, stale `Running`/`Queued` runs from prior crashes, step `Stage` mismatches, or leaked `launch:` keys in `workspace.dispatch-intents.json`).

To keep compatibility **completely isolated, version-gated, and easy to unplug later**, all legacy state repair lives in **one self-contained module** (`src/legacy_execution_migration.rs`) invoked via a single startup hook **after `apply_recovery` flushes any pre-upgrade emergency recovery sidecar** (`src/persistence_live.rs`) and **before `PersistenceWorker` attaches**:

```mermaid
flowchart TD
    S[App Startup: open SQLite v4 & verify integrity] --> R[apply_recovery: replay & flush legacy crash sidecar]
    R --> V{Check meta.execution_state_version}
    V -->|"> CURRENT_VERSION"| E[Abort read-only with downgrade error]
    V -->|"== CURRENT_VERSION"| N[No-op: attach PersistenceWorker]
    V -->|"Absent or < CURRENT_VERSION"| B[Create verified SQLite backup]
    B --> T[Single atomic SQLite transaction: audit & normalize]
    T --> G[Repair goals, steps, runs, occurrences & stale intents]
    G --> W[Write meta.execution_state_version = CURRENT_VERSION]
    W --> N
```

Key design rules for the migration module:

1. **Strict ordering with crash sidecars (`apply_recovery`)**:
   - In `src/persistence_live.rs`, an unexpected crash on an older binary leaves unacknowledged tail mutations in the emergency recovery sidecar tied to `durable_generation`.
   - Running `apply_recovery` and flushing it to SQLite *before* `legacy_execution_migration` ensures those last-second changes are never dropped or overwritten by a generation mismatch.
2. **Strict version gating**:
   - Reads `meta['execution_state_version']` (integer, absent on all pre-upgrade workspaces).
   - If `version == CURRENT_EXECUTION_STATE_VERSION` (`2`), exits immediately in O(1) with zero writes.
   - If `version > CURRENT_EXECUTION_STATE_VERSION`, refuses to mutate the workspace and surfaces a clear version-mismatch error so an older app binary never corrupts newer state.
3. **Pre-migration verified backup**:
   - Following the existing `before-schema-v4-...sqlite3` pattern in `src/sqlite_v4.rs`, checkpoints WAL and writes a verified backup `before-execution-state-v2-<ts>-<pid>.sqlite3` next to `workspace.sqlite3` before touching any row.
4. **Deterministic, idempotent state repair (inside one atomic SQLite transaction)**:
   - **Ordinary Research Goals**:
     - `Stage::Done` (or all child steps `Done` with valid results) → normalize `Task.stage = Stage::Done`, `GoalExecutionState::Idle`.
     - `Stage::Cancelled` → keep `Task.stage = Stage::Cancelled`, `GoalExecutionState::Idle`.
     - `Stage::Backlog` or missing/stale `approved_plan` → `GoalExecutionState::Idle` (and normalize invalid `InProgress` without valid approval back to `Backlog`).
     - `Stage::InProgress` with valid `approved_plan`:
       - If any step has an active/interrupted run (`Queued`, `Running`, `Recovering`, `Interrupted`) → normalize orphaned `Queued`/`Running` attempts to `Interrupted` (preserving `session_id` and `directory` for session check/resume) and set Goal to `GoalExecutionState::Paused { reason: Restarted }`.
       - Else if any step's latest run is terminally `Failed`/`Blocked`/`Cancelled` → set Goal to `GoalExecutionState::Attention`.
       - Else (no active or failed attempts) → `GoalExecutionState::Idle`.
   - **Research Steps**:
     - Reconcile stage vs validated result: `Succeeded` run with valid result envelope but `Stage::InProgress` → `Stage::Done`; `Stage::Done` with missing/invalid result → `Stage::InProgress`.
   - **Automation Occurrences**:
     - Any pre-upgrade `Running` / `Queued` / `WaitingRetry` / `Verifying` occurrence whose runs were `Running`/`Queued` is normalized so its active runs enter `Interrupted` (preserving `session_id`) and the occurrence enters `Verifying` for startup session reconciliation.
   - **Stale dispatch intents**:
     - Prune leftover `launch:*` entries in `workspace.dispatch-intents.json` whose `run_id` already reached a terminal status (`Succeeded`, `Failed`, `Blocked`, `Cancelled`, `Stale`) in SQLite.
5. **Zero runtime coupling (easy plug-and-unplug)**:
   - Normal runtime modules (`scheduler`, `execution_eligibility`, `command_app`, `recovery`) only speak the clean new `GoalExecutionState` contract and never scatter legacy heuristics across the codebase.
   - In a future major release when old workspace versions are no longer supported, retiring the migration requires only removing `src/legacy_execution_migration.rs` and deleting its single call site during workspace open.

## Interface contract

- **Domain persistence (`Task` / `ResearchTask` & `AgentRun`)**:
  - `ResearchTask` gains persisted `goal_execution: GoalExecutionState` (`Idle` | `Active { queue_seq }` | `Paused { reason }` | `Attention { failed_step, reason }`, `#[serde(default)]` defaulting to `Idle`, upgraded explicitly on first launch by `legacy_execution_migration`).
  - `AgentRun` gains `pid: Option<u32>`, `process_started_at: Option<i64>`, `event_log_path: Option<String>`, and `attempt_marker: Option<String>` (all `#[serde(default)]` backwards-compatible).
- **Standalone startup migration (`src/legacy_execution_migration.rs`)**:
  - Exposes one public entry point: `pub(crate) fn run_if_needed(db_path: &Path, workspace_root: &Path, incarnation: u64, app_version: &str) -> Result<MigrationOutcome, String>` returning `AlreadyCurrent` or `Migrated { backup_path, repaired_goals, repaired_steps, repaired_runs, pruned_intents }`.
- **Dispatch admission (`TaskApp` + `DispatchAdmissionAdapter`)**:
  - Replaces single-slot `dispatch_awaiting` / `pending_dispatch` on `TaskApp` with `admissions: BTreeMap<String, AdmissionEntry>` and atomic pre-admission `run_id` reservation.
  - Fixes `cleanup_launch_claims()` to check durable live-store status instead of stale `self.last_saved`.
  - `submit_run_dispatch` returns `AdmissionHandle { operation_key, run_id }` without rejecting concurrent submissions when another run is awaiting `Acknowledged`.
- **UI actions**:
  - Goal detail header and list/topic surfaces expose consistent per-goal controls derived from `GoalExecutionState` + `Task.stage`:
    - `Idle` → `Run goal` (or `Resume goal` if prior step runs exist)
    - `Active` (running or queued) → `Pause goal` (graceful) / `Stop goal` (terminate children)
    - `Paused` → `Resume goal` / `Cancel goal`
    - `Attention` → inline failed-step diagnostic + `Retry failed step` / `Resume goal`
  - Step rows expose `Run step` / `Retry step` (single step) without mutating unrelated sibling goals.

## Deployment and configuration

- Local SQLite schema remains compatible with v4 workspaces (`#[serde(default)]` JSON payloads + `meta['execution_state_version']` + additive directories `<workspace>/session-leases/` and `<workspace>/run-events/`).
- Existing temp locks in `std::env::temp_dir()` are checked as a read-only fallback during recovery for any run spawned by an older binary before upgrade.
- No new external services, CLI flags, or Settings keys are required; existing `Research` (3) and `Automation` (2) concurrency limits continue to govern the two pools.

## Rollout plan

1. **Phase 1 — Multi-entry Dispatch Admission, Run-ID Reservation & Launch-Claim Leak Fix**
   - Replace single `dispatch_awaiting` / `pending_dispatch` on `TaskApp` with `BTreeMap<String, AdmissionEntry>` + atomic `run_id` reservation.
   - Fix `cleanup_launch_claims()` to stop leaking `launch:` markers in `workspace.dispatch-intents.json`.
   - Add headless QA tests for `INDEPENDENT_PLAN` (2 and 3 parallel `depends_on: []` steps) and concurrent Research + Automation dispatches running to completion.
2. **Phase 2 — Persisted `GoalExecutionState`, Startup Migration Module & Removal of `TodoBatch` / `research_sequences`**
   - Add `GoalExecutionState` (`Idle` / `Active` / `Paused` / `Attention`) to `ResearchTask` with Topic-FIFO `queue_seq`, graceful Pause vs hard Stop, Option A sibling-drain failure isolation, and startup settlement to `Paused(Restarted)`.
   - Implement the isolated `src/legacy_execution_migration.rs` module hooked after `apply_recovery`, with version gating, pre-migration verified backup, and atomic legacy repair tests.
   - Replace `batch.rs`, `batch_app.rs`, and `research_sequences` with the unified persisted scheduler loop; remove global `BatchState::Paused` side effects across independent topics.
3. **Phase 3 — Direct File-Backed Event Streams, Workspace Leases & Detached OpenCode Recovery**
   - Switch child stdout/stderr from `Stdio::piped()` to direct `<workspace>/run-events/<run_id>.jsonl` file descriptors tailed by the worker thread (eliminating `SIGPIPE` on app crash).
   - Move session locks to `<workspace>/session-leases/`, persist `pid`/`process_started_at` and attempt markers, wire `opencode::interrupt_session` + verified `killpg` on explicit Stop of `Recovering` runs, and idempotently import or `--session` resume across crashes.
   - Add integration tests simulating `SIGKILL` mid-run (detached fake OpenCode still running without `SIGPIPE`, finished after death, and exited incomplete) followed by restart + user Resume.
4. **Phase 4 — Unified `ExecutionEligibility` & UI Projection Cleanup**
   - Route `execution_status.rs`, `workflow.rs`, `goal_steps.rs`, and sidebar/detail views through the unified `ExecutionEligibility` projection.
   - Update `doc/RESEARCH_WORKFLOW_STRATEGY.md` and `doc/ROUTE_ACTION_MATRIX.md` to match the final behavior.

## Risks and boundaries

- **Migration of in-flight v0.3.x / v0.4.x workspaces**: `legacy_execution_migration` must run *after* `apply_recovery` flushes any emergency crash sidecar and *before* `PersistenceWorker` opens the database (while holding the workspace lock), creating a verified backup first so any migration error leaves the original database untouched.
- **Unplugging the migration later**: Removal in a future version must keep the `meta['execution_state_version']` check (or reject ancient un-migrated workspaces below minimum supported version) so silently skipping an un-migrated file cannot happen.
- **PID reuse on OS restart**: Process termination of a detached child must verify both the `flock` lease and `(pid, process_started_at)` (or process start time) before sending `killpg`, preventing accidental signals if the OS recycled a PID after a reboot.
- **Disk retention for `run-events/`**: Direct `.jsonl` event files for terminal runs should be cleaned up or compacted once their validated output and logs are durably stored in SQLite, preventing unbounded disk growth.
- **OpenCode CLI capabilities**: If an older `opencode` binary lacks `api session.active` or `session export` returns partial JSON, the workspace `flock` + direct `.jsonl` event file acts as the authoritative primary source so live detached processes are never duplicated and completed outputs are never lost.
- **Regression scope**: Removing `TodoBatch` requires updating QA suites (`batch_qa.rs`, `topic_queue_qa.rs`, `concurrency_qa.rs`, `recovery_qa.rs`, `workflow_qa.rs`) to assert against persisted `GoalExecutionState` rather than `app.todo_batch`.

## Update log

- **2026-11-30**: Initial proposal written after diagnosing multi-branch `TodoBatch` + single-slot `dispatch_admission` stall (`P6-G277`) and aligning product semantics (cross-topic concurrency with intra-topic FIFO, Option A steady failure isolation, restart-to-Paused policy, and detached OpenCode session continuity).
- **2026-11-30**: Added Section 5 for the standalone, version-gated, pluggable one-shot startup migration module (`src/legacy_execution_migration.rs`) with verified pre-migration backup and atomic legacy state repair.
- **2026-11-30**: Architecture review revisions — switched child stdout/stderr from `Stdio::piped()` to direct file-backed `<workspace>/run-events/<run_id>.jsonl` to prevent `SIGPIPE` kills on crash; added atomic pre-admission `run_id` reservation and `cleanup_launch_claims()` leak fix; ordered `legacy_execution_migration` strictly after `apply_recovery`; removed redundant `Completed`/`Cancelled` variants from `GoalExecutionState`; wired existing `opencode::interrupt_session` and clarified graceful Pause vs hard Stop.
- **2026-11-30**: Implemented Phases 1–4: multi-entry `dispatch_inflight` admission with monotonic run-ID reservation and live-store `cleanup_launch_claims()`; persisted `GoalExecutionState` (`Idle`/`Active`/`Paused`/`Attention`) with cross-Topic concurrency, intra-Topic FIFO, Option A sibling-drain failure isolation, and restart-to-Paused settlement; standalone version-gated startup migration (`src/legacy_execution_migration.rs`); direct file-backed event streams (`<workspace>/run-events/<run_id>.jsonl`), workspace session leases (`<workspace>/session-leases/`), and detached process group cleanup; and aligned UI projections (`execution_status.rs`, `goal_steps.rs`, `workflow.rs`).
