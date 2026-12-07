//! Standalone, version-gated, one-shot startup migration for upgrading legacy
//! v0.3.x/v0.4.x workspace execution state to persisted `GoalExecutionState`.
//!
//! Pluggability contract:
//! - All legacy repair heuristics live exclusively in this module.
//! - Hooked at one call site in `src/persistence_live.rs` strictly AFTER
//!   `apply_recovery` flushes any pre-upgrade crash sidecar and BEFORE
//!   `PersistenceWorker` attaches.
//! - Retiring compatibility in a future major release requires only removing
//!   this module and its single call site (while keeping the version gate).

use crate::automation::OccurrenceStatus;
use crate::domain::{Stage, Store};
use crate::goal_steps::run_failure_detail;
use crate::research::{GoalExecutionState, GoalPauseReason, ResearchKind};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CURRENT_EXECUTION_STATE_VERSION: u64 = 3;
pub const EXECUTION_STATE_VERSION_META_KEY: &str = "execution_state_version";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrationOutcome {
    AlreadyCurrent,
    Migrated {
        backup_path: PathBuf,
        repaired_goals: usize,
        repaired_steps: usize,
        repaired_runs: usize,
        repaired_occurrences: usize,
        pruned_intents: usize,
        split_topics: usize,
    },
}

/// Inspect `meta['execution_state_version']` and, if needed, create a verified
/// pre-migration backup and atomically repair legacy execution state.
pub fn run_if_needed(
    db_path: &Path,
    workspace_root: &Path,
    incarnation: u64,
    store: &mut Store,
) -> Result<MigrationOutcome, String> {
    let conn = Connection::open(db_path)
        .map_err(|e| format!("Cannot open workspace database for state migration: {e}"))?;
    let current = read_version(&conn)?;
    if current == Some(CURRENT_EXECUTION_STATE_VERSION) {
        return Ok(MigrationOutcome::AlreadyCurrent);
    }
    if let Some(version) = current
        && version > CURRENT_EXECUTION_STATE_VERSION
    {
        return Err(format!(
            "This workspace uses execution state version {version}, which is newer than this version of the app supports ({CURRENT_EXECUTION_STATE_VERSION}). Update the app before opening this workspace."
        ));
    }
    drop(conn);

    // 1. Create a verified pre-migration backup before modifying any row.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let backup_name = format!(
        "before-execution-state-v{CURRENT_EXECUTION_STATE_VERSION}-{stamp}-{}.sqlite3",
        std::process::id()
    );
    let backup_path = db_path.parent().unwrap_or(workspace_root).join(backup_name);
    crate::sqlite_v4::backup_v4_verified(db_path, &backup_path, workspace_root, incarnation)?;

    // 2. Audit and repair legacy state in memory.
    let mut touched_tasks = BTreeSet::new();
    let mut touched_runs = BTreeSet::new();
    let mut touched_occurrences = BTreeSet::new();
    let mut repaired_goals = 0usize;
    let mut repaired_steps = 0usize;
    let mut repaired_runs = 0usize;
    let mut repaired_occurrences = 0usize;

    // 2a. Normalize orphaned Queued/Running/Cancelling runs into Interrupted,
    // preserving session_id and directory for detached session recovery.
    let active_run_ids: Vec<u64> = store
        .runs()
        .iter()
        .filter(|run| matches!(run.status.as_str(), "Running" | "Cancelling" | "Queued"))
        .map(|run| run.id)
        .collect();
    for run_id in active_run_ids {
        if let Some(run) = store.run_mut(run_id) {
            run.status = "Interrupted".into();
            if run.ended_at.is_none() {
                run.ended_at = Some(crate::opencode::timestamp());
            }
            let note = "[migration] Reconciled in-flight run from previous app version; session preserved for verification.";
            if !run.logs.iter().any(|line| line == note) {
                run.logs.push(note.into());
            }
            touched_runs.insert(run_id);
            repaired_runs += 1;
        }
    }

    // 2b. Reconcile research step Stage vs validated result availability.
    let step_ids: Vec<u64> = store
        .tasks()
        .iter()
        .filter(|task| {
            !task.archived
                && task
                    .research
                    .as_ref()
                    .is_some_and(|r| r.kind != ResearchKind::Goal)
        })
        .map(|task| task.id)
        .collect();
    for step_id in step_ids {
        let has_result = store.research_result_available_or_pending(step_id);
        let stage = store.task(step_id).map(|t| t.stage);
        match (stage, has_result) {
            (Some(Stage::InProgress), true) => {
                if let Some(task) = store.task_mut(step_id) {
                    task.stage = Stage::Done;
                    touched_tasks.insert(step_id);
                    repaired_steps += 1;
                }
            }
            (Some(Stage::Done), false) => {
                if let Some(task) = store.task_mut(step_id) {
                    task.stage = Stage::InProgress;
                    touched_tasks.insert(step_id);
                    repaired_steps += 1;
                }
            }
            _ => {}
        }
    }

    // 2c. Assign persisted `GoalExecutionState` for every ordinary research goal.
    let goal_ids: Vec<u64> = store
        .tasks()
        .iter()
        .filter(|task| {
            !task.archived
                && task.automation_id.is_none()
                && task
                    .research
                    .as_ref()
                    .is_some_and(|r| r.kind == ResearchKind::Goal)
        })
        .map(|task| task.id)
        .collect();
    for goal_id in goal_ids {
        let stage = store
            .task(goal_id)
            .map(|t| t.stage)
            .unwrap_or(Stage::Backlog);
        let approved = store.goal_execution_approved(goal_id);
        let complete = store.goal_tasks_complete(goal_id);
        let children = store.research_children(goal_id);

        let mut new_stage = stage;
        let mut clear_approval = false;
        let target_state = if stage == Stage::Done || complete {
            new_stage = Stage::Done;
            GoalExecutionState::Idle
        } else if stage == Stage::Cancelled {
            GoalExecutionState::Idle
        } else if stage == Stage::Backlog || !approved {
            if stage == Stage::InProgress && !approved {
                new_stage = Stage::Backlog;
                clear_approval = true;
            }
            GoalExecutionState::Idle
        } else {
            // Approved & InProgress goal: classify by child step attempts.
            let mut has_interrupted = false;
            let mut failed_info: Option<(u64, String)> = None;
            for child in &children {
                if let Some(latest) = store
                    .runs()
                    .iter()
                    .rev()
                    .find(|run| run.task_id == *child && run.project_plan.is_none())
                {
                    match latest.status.as_str() {
                        "Interrupted" | "Recovering" => has_interrupted = true,
                        "Failed" | "Blocked" | "Cancelled" if failed_info.is_none() => {
                            failed_info = Some((*child, run_failure_detail(latest)));
                        }
                        _ => {}
                    }
                }
            }
            if has_interrupted {
                GoalExecutionState::Paused {
                    reason: GoalPauseReason::Restarted,
                }
            } else if let Some((failed_step, reason)) = failed_info {
                GoalExecutionState::Attention {
                    failed_step: Some(failed_step),
                    reason,
                }
            } else {
                GoalExecutionState::Idle
            }
        };

        if let Some(task) = store.task_mut(goal_id) {
            let mut changed = false;
            if task.stage != new_stage {
                task.stage = new_stage;
                changed = true;
            }
            if clear_approval && task.approved_plan.is_some() {
                task.approved_plan = None;
                changed = true;
            }
            if let Some(research) = task.research.as_mut()
                && research.goal_execution != target_state
            {
                research.goal_execution = target_state;
                changed = true;
            }
            if changed {
                touched_tasks.insert(goal_id);
                repaired_goals += 1;
            }
        }
    }

    // 2d. Normalize non-terminal automation occurrences that had orphaned runs.
    let occ_ids: Vec<u64> = store
        .all_occurrences()
        .iter()
        .filter(|occ| {
            matches!(
                occ.status,
                OccurrenceStatus::Running
                    | OccurrenceStatus::Queued
                    | OccurrenceStatus::WaitingRetry
            )
        })
        .map(|occ| occ.id)
        .collect();
    for occ_id in occ_ids {
        let has_interrupted = store.runs().iter().any(|run| {
            run.automation_occurrence_id == Some(occ_id)
                && matches!(run.status.as_str(), "Interrupted" | "Recovering")
        });
        if has_interrupted
            && let Some(occ) = store.occurrence_mut(occ_id)
            && occ.status != OccurrenceStatus::Verifying
        {
            occ.status = OccurrenceStatus::Verifying;
            touched_occurrences.insert(occ_id);
            repaired_occurrences += 1;
        }
    }

    // 2e. Split legacy multi-goal topics into independent 1:1 topics.
    let mut split_topics = 0usize;
    let mut topics_changed = false;
    let mut requests_changed = false;
    let mut roots_by_topic: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for task in store.tasks() {
        if task.parent_id.is_none()
            && task.automation_id.is_none()
            && let Some(tid) = task.topic_id
        {
            roots_by_topic.entry(tid).or_default().push(task.id);
        }
    }
    for (topic_id, mut root_ids) in roots_by_topic {
        if root_ids.len() <= 1 {
            continue;
        }
        root_ids.sort_unstable();
        let Some(orig_topic) = store.topics().iter().find(|t| t.id == topic_id).cloned() else {
            continue;
        };
        for &goal_id in &root_ids[1..] {
            let Some(goal) = store.task(goal_id).cloned() else {
                continue;
            };
            let trimmed_title: String = goal.title.trim().chars().take(160).collect();
            let topic_name = if trimmed_title.is_empty() {
                orig_topic.name.clone()
            } else {
                trimmed_title
            };
            if let Ok(new_topic_id) = store.create_topic(orig_topic.project_id, topic_name) {
                if let Some(new_topic) = store.topic_mut(new_topic_id) {
                    new_topic.archived = goal.archived || orig_topic.archived;
                    new_topic.replanned_from = orig_topic.replanned_from;
                }
                if let Some(task) = store.task_mut(goal_id) {
                    task.topic_id = Some(new_topic_id);
                    touched_tasks.insert(goal_id);
                }
                let req_ids: Vec<u64> = store
                    .research_requests()
                    .iter()
                    .filter(|r| r.goal_ids.len() == 1 && r.goal_ids[0] == goal_id)
                    .map(|r| r.id)
                    .collect();
                for req_id in req_ids {
                    if let Some(req) = store.request_mut(req_id)
                        && req.topic_id != Some(new_topic_id)
                    {
                        req.topic_id = Some(new_topic_id);
                        requests_changed = true;
                    }
                }
                topics_changed = true;
                split_topics += 1;
            }
        }
    }

    // 3. Persist all repaired rows and version stamp in one atomic transaction.
    let mut conn = Connection::open(db_path)
        .map_err(|e| format!("Cannot reopen workspace database to commit migration: {e}"))?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("Cannot begin state migration transaction: {e}"))?;

    for task_id in &touched_tasks {
        if let Some(task) = store.task(*task_id) {
            let payload = serde_json::to_string(task)
                .map_err(|e| format!("Cannot serialize migrated task {task_id}: {e}"))?;
            let topic_col = task.topic_id.map(|id| id as i64);
            tx.execute(
                "UPDATE tasks SET topic_id = ?1, stage = ?2, payload = ?3 WHERE id = ?4",
                params![topic_col, task.stage.key(), payload, *task_id as i64],
            )
            .map_err(|e| format!("Cannot update migrated task {task_id}: {e}"))?;
        }
    }
    if topics_changed {
        let payload = serde_json::to_string(&store.topics())
            .map_err(|e| format!("Cannot serialize migrated topics: {e}"))?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, payload) VALUES ('topics', ?1)",
            params![payload],
        )
        .map_err(|e| format!("Cannot write migrated topics metadata: {e}"))?;
    }
    if requests_changed {
        let payload = serde_json::to_string(&store.research_requests())
            .map_err(|e| format!("Cannot serialize migrated research requests: {e}"))?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, payload) VALUES ('research_requests', ?1)",
            params![payload],
        )
        .map_err(|e| format!("Cannot write migrated requests metadata: {e}"))?;
    }
    for run_id in &touched_runs {
        if let Some(run) = store.runs().iter().find(|r| r.id == *run_id) {
            let payload = serde_json::to_string(run)
                .map_err(|e| format!("Cannot serialize migrated run {run_id}: {e}"))?;
            tx.execute(
                "UPDATE runs SET status = ?1, payload = ?2 WHERE id = ?3",
                params![run.status, payload, *run_id as i64],
            )
            .map_err(|e| format!("Cannot update migrated run {run_id}: {e}"))?;
        }
    }
    for occ_id in &touched_occurrences {
        if let Some(occ) = store.occurrence(*occ_id) {
            let payload = serde_json::to_string(occ)
                .map_err(|e| format!("Cannot serialize migrated occurrence {occ_id}: {e}"))?;
            let status = serde_json::to_string(&occ.status)
                .map_err(|e| format!("Cannot serialize status for occurrence {occ_id}: {e}"))?;
            tx.execute(
                "UPDATE automation_occurrences SET status = ?1, payload = ?2 WHERE id = ?3",
                params![status, payload, *occ_id as i64],
            )
            .map_err(|e| format!("Cannot update migrated occurrence {occ_id}: {e}"))?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, payload) VALUES (?1, ?2)",
        params![
            EXECUTION_STATE_VERSION_META_KEY,
            CURRENT_EXECUTION_STATE_VERSION.to_string()
        ],
    )
    .map_err(|e| format!("Cannot write execution state version metadata: {e}"))?;
    tx.commit()
        .map_err(|e| format!("Cannot commit state migration transaction: {e}"))?;

    // 4. Prune leaked `launch:*` markers for already-terminal runs in the intent file.
    let pruned_intents = prune_stale_launch_intents(db_path, store);

    // Clear dirty flags for migrated mutations since they are now durable in SQLite.
    if let Ok(delta) = store.drain_store_delta() {
        store.retire_store_delta(&delta);
    }

    Ok(MigrationOutcome::Migrated {
        backup_path,
        repaired_goals,
        repaired_steps,
        repaired_runs,
        repaired_occurrences,
        pruned_intents,
        split_topics,
    })
}

fn read_version(conn: &Connection) -> Result<Option<u64>, String> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT payload FROM meta WHERE key = ?1",
            params![EXECUTION_STATE_VERSION_META_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("Cannot read execution state version: {e}"))?;
    match raw {
        None => Ok(None),
        Some(text) => text
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|e| format!("Invalid execution state version '{text}': {e}")),
    }
}

fn prune_stale_launch_intents(db_path: &Path, store: &Store) -> usize {
    let intent_path = db_path.with_extension("dispatch-intents.json");
    let Ok(raw) = std::fs::read_to_string(&intent_path) else {
        return 0;
    };
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return 0;
    };
    let Some(items) = doc
        .get_mut("items")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return 0;
    };
    let before = items.len();
    items.retain(|entry| {
        let Some(key) = entry.get("key").and_then(serde_json::Value::as_str) else {
            return true;
        };
        if !key.starts_with("launch:") {
            return true;
        }
        let Some(run_id) = key
            .rsplit(":run:")
            .next()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            return true;
        };
        let is_terminal = store
            .runs()
            .iter()
            .find(|r| r.id == run_id)
            .is_some_and(|r| {
                matches!(
                    r.status.as_str(),
                    "Succeeded" | "Failed" | "Blocked" | "Cancelled" | "Stale"
                )
            });
        !is_terminal
    });
    let pruned = before.saturating_sub(items.len());
    if pruned > 0
        && let Ok(serialized) = serde_json::to_string(&doc)
    {
        let tmp = intent_path.with_extension("dispatch-intents.json.tmp");
        if std::fs::write(&tmp, serialized).is_ok() {
            let _ = std::fs::rename(&tmp, &intent_path);
        }
    }
    pruned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Stage, Store};

    fn temp_workspace(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wth-migration-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn migrates_legacy_goals_runs_and_prunes_terminal_launch_intents() {
        let root = temp_workspace("basic");
        let db = root.join("workspace.sqlite3");
        let incarnation = 42u64;

        let mut store = Store::empty();
        store.set_default_model("fixture/model".into());
        store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into();
        let goal_running = store
            .create_research_goal("Running Goal".into(), "Scope".into(), 1)
            .unwrap();
        let steps_a = store
            .apply_research_plan(
                goal_running,
                r#"{"tasks":[{"title":"E1","instructions":"Collect 1","kind":"collect","depends_on":[]},{"title":"E2","instructions":"Collect 2","kind":"collect","depends_on":[]},{"title":"A1","instructions":"Analyze","kind":"analyze","depends_on":[0,1]},{"title":"R1","instructions":"Report","kind":"advise","depends_on":[2]}]}"#,
            )
            .unwrap();
        store.approve_goal_plan(goal_running);
        store.set_stage(goal_running, Stage::InProgress).unwrap();

        let mut run = store.prepare_run(steps_a[0]).unwrap();
        run.status = "Running".into();
        run.session_id = Some("ses_tm_legacy_1".into());
        let run_id = run.id;
        store.push_run(run);

        let mut done_run = store.prepare_run(steps_a[1]).unwrap();
        done_run.status = "Succeeded".into();
        done_run.output = "valid".into();
        let done_run_id = done_run.id;
        store.push_run(done_run);

        crate::sqlite_v4::SqliteV4::create_seeded(&db, &root, incarnation, &store).unwrap();
        // Simulate a legacy v0.3.x/v0.4.x database that predates execution_state_version.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute(
                "DELETE FROM meta WHERE key = ?1",
                params![EXECUTION_STATE_VERSION_META_KEY],
            )
            .unwrap();
        }
        let intent_file = db.with_extension("dispatch-intents.json");
        std::fs::write(
            &intent_file,
            format!(
                r#"{{"items":[{{"key":"launch:dispatch:None:run:{done_run_id}","parts":null}},{{"key":"launch:dispatch:None:run:{run_id}","parts":null}}]}}"#
            ),
        )
        .unwrap();

        let mut loaded = crate::sqlite_v4::SqliteV4::open(&db, &root, incarnation)
            .unwrap()
            .load_store_lazy()
            .unwrap();
        let outcome = run_if_needed(&db, &root, incarnation, &mut loaded).unwrap();
        match outcome {
            MigrationOutcome::Migrated {
                backup_path,
                repaired_goals,
                repaired_runs,
                pruned_intents,
                ..
            } => {
                assert!(backup_path.is_file());
                assert_eq!(repaired_goals, 1);
                assert_eq!(repaired_runs, 1);
                assert_eq!(pruned_intents, 1);
            }
            other => panic!("expected Migrated, got {other:?}"),
        }

        // Goal settled to Paused(Restarted), run became Interrupted preserving session_id.
        let g = loaded.task(goal_running).unwrap();
        assert_eq!(
            g.research.as_ref().unwrap().goal_execution,
            GoalExecutionState::Paused {
                reason: GoalPauseReason::Restarted
            }
        );
        let r = loaded.runs().iter().find(|r| r.id == run_id).unwrap();
        assert_eq!(r.status, "Interrupted");
        assert_eq!(r.session_id.as_deref(), Some("ses_tm_legacy_1"));

        // Second invocation is an O(1) no-op.
        let second = run_if_needed(&db, &root, incarnation, &mut loaded).unwrap();
        assert_eq!(second, MigrationOutcome::AlreadyCurrent);

        // Future version refuses to open/mutate.
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta(key, payload) VALUES (?1, '99')",
            params![EXECUTION_STATE_VERSION_META_KEY],
        )
        .unwrap();
        drop(conn);
        assert!(run_if_needed(&db, &root, incarnation, &mut loaded).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn splits_legacy_multi_goal_topics_into_one_to_one_topics_while_preserving_runs() {
        let root = temp_workspace("split-topics");
        let db = root.join("workspace.sqlite3");
        let incarnation = 7u64;

        let mut store = Store::empty();
        store.set_default_model("fixture/model".into());
        store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into();
        let shared_topic = store.create_topic(1, "Semiconductor Research").unwrap();
        let mut goals = Vec::new();
        for idx in 1..=3 {
            let gid = store
                .create_research_goal_in_topic(
                    format!("Sub-topic Goal {idx}"),
                    "Scope".into(),
                    1,
                    Some(shared_topic),
                )
                .unwrap();
            let steps = store
                .apply_research_plan(
                    gid,
                    r#"{"tasks":[{"title":"Collect","instructions":"Collect data","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Final report","kind":"advise","depends_on":[1]}]}"#,
                )
                .unwrap();
            store.approve_goal_plan(gid);
            for sid in &steps {
                let mut run = store.prepare_run(*sid).unwrap();
                run.status = "Succeeded".into();
                run.output = format!("Result for step {sid}");
                store.push_run(run);
                store.set_stage(*sid, Stage::Done).unwrap();
            }
            store.set_stage(gid, Stage::Done).unwrap();
            goals.push(gid);
        }

        crate::sqlite_v4::SqliteV4::create_seeded(&db, &root, incarnation, &store).unwrap();
        // Downgrade version stamp to v2 to trigger v2 -> v3 topic-splitting migration.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO meta(key, payload) VALUES (?1, '2')",
                params![EXECUTION_STATE_VERSION_META_KEY],
            )
            .unwrap();
        }

        let mut loaded = crate::sqlite_v4::SqliteV4::open(&db, &root, incarnation)
            .unwrap()
            .load_store_lazy()
            .unwrap();
        let outcome = run_if_needed(&db, &root, incarnation, &mut loaded).unwrap();
        match outcome {
            MigrationOutcome::Migrated {
                backup_path,
                split_topics,
                ..
            } => {
                assert!(backup_path.is_file());
                assert_eq!(split_topics, 2);
            }
            other => panic!("expected Migrated, got {other:?}"),
        }

        // Verify persistence after reopening cleanly from SQLite.
        let mut reopened = crate::sqlite_v4::SqliteV4::open(&db, &root, incarnation)
            .unwrap()
            .load_store_lazy()
            .unwrap();
        assert_eq!(
            run_if_needed(&db, &root, incarnation, &mut reopened).unwrap(),
            MigrationOutcome::AlreadyCurrent
        );
        let distinct_topics: BTreeSet<u64> = goals
            .iter()
            .map(|gid| reopened.task(*gid).unwrap().topic_id.unwrap())
            .collect();
        assert_eq!(distinct_topics.len(), 3);
        for gid in &goals {
            assert!(reopened.goal_tasks_present(*gid));
            assert_eq!(
                reopened.task_topic(*gid).unwrap().id,
                reopened.task(*gid).unwrap().topic_id.unwrap()
            );
        }
        assert_eq!(
            reopened
                .topics()
                .iter()
                .find(|t| t.id == reopened.task(goals[1]).unwrap().topic_id.unwrap())
                .unwrap()
                .name,
            "Sub-topic Goal 2"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
