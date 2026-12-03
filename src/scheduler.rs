//! Execution resources and resume eligibility, independent of the UI event loop.
use crate::{
    domain::{AgentRun, Store},
    research::ResearchKind,
};
use std::path::{Path, PathBuf};

pub const DEFAULT_CONCURRENT_RUNS: usize = 3;
/// Automation periods get their own pool so a busy research queue never blocks
/// them and vice versa. Two is the safe default for full research pipelines.
pub const DEFAULT_CONCURRENT_AUTOMATIONS: usize = 2;
pub const MAX_CONCURRENT_RUNS: usize = 10;

pub fn default_concurrent_runs() -> usize {
    DEFAULT_CONCURRENT_RUNS
}
pub fn default_concurrent_automations() -> usize {
    DEFAULT_CONCURRENT_AUTOMATIONS
}

impl Store {
    pub fn concurrency_limit(&self) -> usize {
        self.max_concurrent_runs().clamp(1, MAX_CONCURRENT_RUNS)
    }
    /// Running automation periods are limited independently from research tasks.
    pub fn automation_concurrency_limit(&self) -> usize {
        self.max_concurrent_automations()
            .clamp(1, MAX_CONCURRENT_RUNS)
    }

    /// New one-sentence plans isolate each step; legacy goals retain their shared workspace.
    pub fn uses_step_workspace(&self, task_id: u64) -> bool {
        self.task(task_id)
            .and_then(|t| t.research.as_ref())
            .is_some_and(|r| {
                r.kind != ResearchKind::Goal
                    && self
                        .research_requests()
                        .iter()
                        .any(|request| request.goal_ids.contains(&r.goal_id))
            })
    }

    pub fn research_space(&self, task_id: u64) -> Option<String> {
        let research = self.task(task_id)?.research.as_ref()?;
        Some(if self.uses_step_workspace(task_id) {
            format!("{} · step {task_id}", research.space_name)
        } else {
            research.space_name.clone()
        })
    }
    /// Keep an existing research workspace stable; isolate new goals from one another.
    pub fn previous_execution_directory(&self, task_id: u64) -> Result<PathBuf, String> {
        let task = self.task(task_id).ok_or("Task not found.")?;
        let project = self
            .projects()
            .iter()
            .find(|p| p.id == task.project_id)
            .ok_or("Project not found.")?;
        if project.directory.is_empty() {
            return Err("Set this project's working folder before running.".into());
        }
        let Some(research) = &task.research else {
            return Ok(PathBuf::from(&project.directory));
        };
        if self.uses_step_workspace(task_id) {
            if let Some(run) = self.runs().iter().rev().find(|r| {
                r.task_id == task_id
                    && r.project_plan.is_none()
                    && r.status != "Simulated"
                    && !r.directory.is_empty()
            }) {
                return Ok(PathBuf::from(
                    run.workspace_source.as_ref().unwrap_or(&run.directory),
                ));
            }
            return self.execution_directory(task_id);
        }
        let same_goal = |run: &&AgentRun| {
            run.project_plan.is_none()
                && run.status != "Simulated"
                && !run.directory.is_empty()
                && self
                    .task(run.task_id)
                    .and_then(|t| t.research.as_ref())
                    .is_some_and(|r| r.goal_id == research.goal_id)
        };
        // Evidence/analysis outputs own the goal's directory. A successful planner
        // returns JSON only, so its old project-root directory need not lock new steps.
        let previous = self
            .runs()
            .iter()
            .rev()
            .filter(same_goal)
            .find(|r| r.research_kind != Some(ResearchKind::Goal))
            .or_else(|| {
                self.runs()
                    .iter()
                    .rev()
                    .filter(same_goal)
                    .find(|r| research.kind == ResearchKind::Goal || r.status != "Succeeded")
            });
        if let Some(previous) = previous {
            return Ok(PathBuf::from(
                previous
                    .workspace_source
                    .as_ref()
                    .unwrap_or(&previous.directory),
            ));
        }
        Ok(PathBuf::from(&project.directory)
            .join(".research")
            .join(format!("goal-{}", research.goal_id)))
    }

    pub fn execution_directory(&self, task_id: u64) -> Result<PathBuf, String> {
        let task = self.task(task_id).ok_or("Task not found.")?;
        let project = self
            .projects()
            .iter()
            .find(|p| p.id == task.project_id)
            .ok_or("Project not found.")?;
        if project.directory.is_empty() {
            return Err("Set this project's working folder before running.".into());
        }
        Ok(match &task.research {
            Some(research) => {
                let directory = PathBuf::from(&project.directory)
                    .join(".research")
                    .join(format!("goal-{}", research.goal_id));
                if self.uses_step_workspace(task_id) {
                    directory.join(format!("step-{task_id}"))
                } else {
                    directory
                }
            }
            None => PathBuf::from(&project.directory),
        })
    }

    pub fn workspace_source(&self, task_id: u64) -> Result<Option<String>, String> {
        let target = self.execution_directory(task_id)?;
        // A queued/failed migration still owns its original source, even after restart,
        // as long as that source directory still exists on disk.
        if let Some(run) = self
            .runs()
            .iter()
            .rev()
            .find(|r| r.task_id == task_id && r.project_plan.is_none())
        {
            if let Some(source) = &run.workspace_source
                && Path::new(source).is_dir()
            {
                return Ok(Some(source.clone()));
            }
        }
        let previous = self.previous_execution_directory(task_id)?;
        Ok((normalized_path(&previous.to_string_lossy())
            != normalized_path(&target.to_string_lossy())
            && previous.is_dir())
        .then(|| previous.to_string_lossy().into_owned()))
    }

    /// Only the latest attempt may resume: never reach past a completed or stale attempt.
    pub fn resume_candidate(&self, request: &AgentRun) -> Option<&AgentRun> {
        let previous = self
            .runs()
            .iter()
            .rev()
            .find(|run| run.status != "Simulated" && same_task(run, request))?;
        (matches!(
            previous.status.as_str(),
            "Interrupted" | "Failed" | "Cancelled" | "Blocked"
        ) && previous
            .session_id
            .as_ref()
            .is_some_and(|s| !s.trim().is_empty())
            && previous.agent == request.agent
            && previous.model == request.model
            && (request.project_plan.is_none()
                || (previous.input_signature == request.input_signature
                    && crate::request_planning::is_understanding_run(previous)
                        == crate::request_planning::is_understanding_run(request)))
            && previous.research_kind == request.research_kind
            && (request.research_kind.is_some() || previous.stage == request.stage)
            && (normalized_path(&previous.directory) == normalized_path(&request.directory)
                || request.workspace_source.as_ref().is_some_and(|source| {
                    normalized_path(source) == normalized_path(&previous.directory)
                })
                || migrated_workspace_source(Path::new(&request.directory)).is_some_and(
                    |source| normalized_path(&source) == normalized_path(&previous.directory),
                )))
        .then_some(previous)
    }

    pub fn run_conflicts(&self, candidate: &AgentRun, active: &AgentRun) -> bool {
        self.run_conflict_reason(candidate, active).is_some()
    }

    pub fn run_conflict_reason(
        &self,
        candidate: &AgentRun,
        active: &AgentRun,
    ) -> Option<&'static str> {
        if same_task(candidate, active) {
            return Some("same task");
        }
        if let (Some(a), Some(b)) = (&candidate.session_id, &active.session_id) {
            if candidate.agent == active.agent && a == b {
                return Some("same agent session");
            }
        }
        if candidate.project_plan.is_none() && active.project_plan.is_none() {
            if let (Some(a), Some(b)) = (
                self.task(candidate.task_id)
                    .and_then(|t| t.research.as_ref()),
                self.task(active.task_id).and_then(|t| t.research.as_ref()),
            ) {
                if a.goal_id == b.goal_id
                    && !(self.uses_step_workspace(candidate.task_id)
                        && self.uses_step_workspace(active.task_id))
                {
                    return Some("same research goal");
                }
                if !a.space_name.is_empty()
                    && self.research_space(candidate.task_id) == self.research_space(active.task_id)
                {
                    return Some("same browser Space");
                }
            }
        }
        let overlaps = |a: &str, b: &str| {
            let a = normalized_path(a);
            let b = normalized_path(b);
            a.starts_with(&b) || b.starts_with(&a)
        };
        if let Some(source) = &candidate.workspace_source {
            if overlaps(source, &active.directory) {
                return Some(
                    "waiting to copy legacy research files: the original folder is still in use",
                );
            }
        }
        if overlaps(&candidate.directory, &active.directory) {
            return Some("overlapping working folders");
        }
        None
    }
}

pub(crate) fn same_task(a: &AgentRun, b: &AgentRun) -> bool {
    match (a.project_plan, b.project_plan) {
        (Some(project_a), Some(project_b)) => {
            project_a == project_b && a.planning_owner == b.planning_owner
        }
        (None, None) => a.task_id == b.task_id,
        _ => false,
    }
}

fn normalized_path(path: &str) -> PathBuf {
    let path = Path::new(path);
    // Resolve existing ancestors too: an isolated goal directory may not exist yet.
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    let mut existing = path;
    let mut suffix = Vec::new();
    while let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) {
        suffix.push(name.to_owned());
        existing = parent;
        if let Ok(mut canonical) = existing.canonicalize() {
            for name in suffix.iter().rev() {
                canonical.push(name);
            }
            return canonical;
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::ResearchKind;

    #[test]
    fn concurrency_setting_preserves_legacy_defaults_and_bounds() {
        let mut legacy = serde_json::to_value(Store::empty()).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("max_concurrent_runs");
        legacy
            .as_object_mut()
            .unwrap()
            .remove("max_concurrent_automations");
        let mut store: Store = serde_json::from_value(legacy).unwrap();
        assert_eq!(store.concurrency_limit(), 3);
        assert_eq!(store.automation_concurrency_limit(), 2);
        for (configured, effective) in [(0, 1), (1, 1), (5, 5), (10, 10), (11, 10)] {
            store.set_max_concurrent_runs(configured);
            store.set_max_concurrent_automations(configured);
            let restored: Store =
                serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
            assert_eq!(restored.concurrency_limit(), effective);
            assert_eq!(restored.automation_concurrency_limit(), effective);
        }
    }

    fn setup() -> (Store, u64, u64) {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        store.set_default_model("fixture/model".into());
        let project = store.project_at_mut(0).unwrap().id;
        let a = store
            .create_research_goal("A".into(), "Scope A".into(), project)
            .unwrap();
        let b = store
            .create_research_goal("B".into(), "Scope B".into(), project)
            .unwrap();
        (store, a, b)
    }
    fn request(store: &Store, id: u64) -> AgentRun {
        let mut run = store.prepare_run(id).unwrap();
        run.directory = store
            .execution_directory(id)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        run
    }
    #[test]
    fn request_steps_have_independent_resources_and_keep_retry_paths() {
        let (mut store, goal, _) = setup();
        let steps = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Official","instructions":"Find filings","kind":"collect","depends_on":[]},{"title":"Market","instructions":"Find market evidence","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Compare","kind":"analyze","depends_on":[0,1]},{"title":"Report","instructions":"Conclude","kind":"advise","depends_on":[2]}]}"#).unwrap();
        let request_id = store
            .create_research_request(1, None, "Analyze earnings")
            .unwrap();
        store.request_mut(request_id).unwrap().goal_ids.push(goal);
        let first = request(&store, steps[0]);
        let second = request(&store, steps[1]);
        assert_ne!(first.directory, second.directory);
        assert_ne!(
            store.research_space(steps[0]),
            store.research_space(steps[1])
        );
        assert!(!store.run_conflicts(&first, &second));
        assert_eq!(store.workspace_source(steps[0]).unwrap(), None);
        let mut failed = first.clone();
        failed.status = "Failed".into();
        failed.session_id = Some("isolated-retry".into());
        store.push_run(failed);
        assert_eq!(
            store.previous_execution_directory(steps[0]).unwrap(),
            PathBuf::from(&first.directory)
        );
        assert_eq!(
            store
                .resume_candidate(&first)
                .unwrap()
                .session_id
                .as_deref(),
            Some("isolated-retry")
        );
        assert!(!store.run_conflicts(&first, &second));
    }

    #[test]
    fn legacy_migration_waits_for_source_then_allows_independent_goals() {
        let (mut store, a, b) = setup();
        let mut legacy = request(&store, a);
        legacy.directory = store.project_at_mut(0).unwrap().directory.clone();
        legacy.research_kind = Some(ResearchKind::Collect);
        legacy.status = "Interrupted".into();
        legacy.session_id = Some("existing-session".into());
        store.push_run(legacy.clone());
        let mut next = legacy.clone();
        next.directory = store
            .execution_directory(a)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        next.workspace_source = store.workspace_source(a).unwrap();
        assert_eq!(next.workspace_source.as_ref(), Some(&legacy.directory));
        assert!(store.resume_candidate(&next).is_some());
        let independent = request(&store, b);
        assert!(
            store
                .run_conflict_reason(&next, &independent)
                .unwrap()
                .contains("copy legacy")
        );
        next.workspace_source = None;
        assert!(!store.run_conflicts(&next, &independent));
        // Pending migration remains discoverable after persistence/restart.
        next.workspace_source = Some(legacy.directory.clone());
        store.push_run(next);
        let restored: Store =
            serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        assert_eq!(
            restored.workspace_source(a).unwrap(),
            Some(legacy.directory)
        );
    }

    #[test]
    fn migration_preserves_originals_excludes_goal_folders_and_is_idempotent() {
        let root = std::env::temp_dir().join(crate::opencode::new_session_id());
        std::fs::create_dir_all(root.join("evidence")).unwrap();
        std::fs::write(root.join("evidence/source.txt"), "verified evidence").unwrap();
        std::fs::create_dir_all(root.join(".research/goal-other")).unwrap();
        std::fs::write(root.join(".research/goal-other/report.md"), "other goal").unwrap();
        let target = root.join(".research/goal-new");
        migrate_workspace(root.to_str().unwrap(), target.to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("evidence/source.txt")).unwrap(),
            "verified evidence"
        );
        assert!(root.join("evidence/source.txt").exists());
        assert!(!target.join(".research").exists());
        std::fs::write(target.join("evidence/source.txt"), "continued research").unwrap();
        migrate_workspace(root.to_str().unwrap(), target.to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("evidence/source.txt")).unwrap(),
            "continued research"
        );
        let collision = root.join(".research/collision");
        std::fs::create_dir_all(&collision).unwrap();
        assert!(migrate_workspace(root.to_str().unwrap(), collision.to_str().unwrap()).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn migration_skips_virtualenv_and_external_or_broken_symlinks() {
        let root = std::env::temp_dir().join(crate::opencode::new_session_id());
        std::fs::create_dir_all(root.join(".venv/bin")).unwrap();
        std::os::unix::fs::symlink(
            "/nonexistent/python3",
            root.join(".venv/bin/python3"),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("notes/data.txt"), "research data").unwrap();
        std::os::unix::fs::symlink(
            root.join("notes/data.txt"),
            root.join("notes/local-link.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink("/tmp", root.join("notes/external-link")).unwrap();
        std::os::unix::fs::symlink("/nonexistent/file", root.join("notes/broken-link")).unwrap();

        let target = root.join(".research/goal-venv");
        migrate_workspace(root.to_str().unwrap(), target.to_str().unwrap()).unwrap();
        assert!(!target.join(".venv").exists());
        assert_eq!(
            std::fs::read_to_string(target.join("notes/data.txt")).unwrap(),
            "research data"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("notes/local-link.txt")).unwrap(),
            "research data"
        );
        assert!(
            std::fs::symlink_metadata(target.join("notes/external-link")).is_err()
        );
        assert!(
            std::fs::symlink_metadata(target.join("notes/broken-link")).is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn migration_rejects_broken_symlink_destination() {
        let root = std::env::temp_dir().join(crate::opencode::new_session_id());
        std::fs::create_dir_all(root.join(".research")).unwrap();
        std::fs::write(root.join("note.txt"), "hello").unwrap();
        let target = root.join(".research/dangling-dest");
        std::os::unix::fs::symlink("/nonexistent/destination", &target).unwrap();

        let err = migrate_workspace(root.to_str().unwrap(), target.to_str().unwrap()).unwrap_err();
        assert!(err.contains("already exists"), "got: {err}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_legacy_workspace_source_does_not_block_retry() {
        let (mut store, goal, _) = setup();
        let steps = store
            .apply_research_plan(
                goal,
                r#"{"tasks":[{"title":"Collect","instructions":"Find sources","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Compare","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Write report","kind":"advise","depends_on":[1]}]}"#,
            )
            .unwrap();
        let missing = std::env::temp_dir().join(format!(
            "missing-legacy-{}",
            crate::opencode::new_session_id()
        ));
        let mut previous = request(&store, steps[0]);
        previous.directory = missing.to_string_lossy().into_owned();
        previous.workspace_source = Some(missing.to_string_lossy().into_owned());
        previous.status = "Blocked".into();
        store.push_run(previous);
        assert_eq!(store.workspace_source(steps[0]).unwrap(), None);
    }

    #[test]
    fn migration_into_child_directory_skips_staging_dir() {
        let root = std::env::temp_dir().join(crate::opencode::new_session_id());
        let source = root.join(".research/goal-1");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("notes.md"), "findings").unwrap();
        let target = source.join("step-2");
        migrate_workspace(source.to_str().unwrap(), target.to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("notes.md")).unwrap(),
            "findings"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn new_goals_are_isolated_but_legacy_directory_is_retained() {
        let (mut store, a, b) = setup();
        let first = request(&store, a);
        let second = request(&store, b);
        assert!(!store.run_conflicts(&first, &second));
        assert!(store.run_conflicts(&first, &first));
        let mut legacy = first.clone();
        legacy.directory = store.project_at_mut(0).unwrap().directory.clone();
        legacy.status = "Succeeded".into();
        legacy.research_kind = Some(ResearchKind::Collect);
        store.push_run(legacy.clone());
        assert_eq!(
            store.previous_execution_directory(a).unwrap(),
            PathBuf::from(&legacy.directory)
        );
        assert!(store.run_conflicts(&legacy, &second));
    }
    #[test]
    fn completed_planning_does_not_pin_new_steps_to_shared_root() {
        let (mut store, goal, _) = setup();
        let mut planning = store.prepare_run(goal).unwrap();
        planning.status = "Succeeded".into();
        store.push_run(planning.clone());
        let steps = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect","instructions":"Find sources","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#).unwrap();
        let isolated = PathBuf::from(&store.project_at_mut(0).unwrap().directory)
            .join(".research")
            .join(format!("goal-{goal}"));
        assert_eq!(store.execution_directory(steps[0]).unwrap(), isolated);
        // The planner itself retains its directory for a failed-plan resume.
        store.run_at_mut(0).unwrap().status = "Interrupted".into();
        assert_eq!(
            store.previous_execution_directory(goal).unwrap(),
            PathBuf::from(&planning.directory)
        );
        assert_eq!(
            store.previous_execution_directory(steps[0]).unwrap(),
            PathBuf::from(&planning.directory)
        );
        store.run_at_mut(0).unwrap().status = "Succeeded".into();
        let mut evidence = store.prepare_run(steps[0]).unwrap();
        evidence.directory = isolated.to_string_lossy().into_owned();
        store.push_run(evidence);
        assert_eq!(store.execution_directory(steps[1]).unwrap(), isolated);
    }

    #[test]
    fn understanding_resume_isolates_requests_revisions_inputs_and_phase() {
        let (mut store, _, _) = setup();
        let first = store
            .create_research_request(1, None, "Compare storage engines")
            .unwrap();
        let second = store
            .create_research_request(1, None, "Compare network protocols")
            .unwrap();
        let mut interrupted = store.prepare_request_plan(first).unwrap();
        interrupted.status = "Interrupted".into();
        interrupted.session_id = Some("first-understanding-session".into());
        store.push_run(interrupted.clone());
        let mut unrelated = store.prepare_request_plan(second).unwrap();
        unrelated.status = "Interrupted".into();
        unrelated.session_id = Some("second-understanding-session".into());
        store.push_run(unrelated);
        let next = store.prepare_request_plan(first).unwrap();
        assert_eq!(
            store.resume_candidate(&next).unwrap().session_id.as_deref(),
            Some("first-understanding-session")
        );
        let mut changed = next.clone();
        changed.planning_owner.as_mut().unwrap().revision += 1;
        assert!(store.resume_candidate(&changed).is_none());
        changed = next.clone();
        changed.input_signature.push_str("changed feedback");
        assert!(store.resume_candidate(&changed).is_none());
        changed = next.clone();
        changed.prompt = "Generate goals after confirmation".into();
        changed.logs.clear();
        assert!(store.resume_candidate(&changed).is_none());
        changed = next.clone();
        changed.agent = "Another agent".into();
        assert!(store.resume_candidate(&changed).is_none());
        changed = next.clone();
        changed.model = "other/model".into();
        assert!(store.resume_candidate(&changed).is_none());
        let mut completed = next.clone();
        completed.status = "Succeeded".into();
        store.push_run(completed);
        assert!(store.resume_candidate(&next).is_none());
    }

    #[test]
    fn only_latest_failed_attempt_with_matching_configuration_can_resume() {
        let (mut store, a, _) = setup();
        let next = request(&store, a);
        let mut previous = next.clone();
        previous.status = "Interrupted".into();
        previous.session_id = Some("ses_existing".into());
        store.push_run(previous.clone());
        assert_eq!(
            store.resume_candidate(&next).unwrap().session_id.as_deref(),
            Some("ses_existing")
        );
        for status in ["Failed", "Cancelled", "Blocked"] {
            store.last_run_mut().unwrap().status = status.into();
            assert!(store.resume_candidate(&next).is_some());
        }
        let mut changed = next.clone();
        changed.agent = "Codex".into();
        assert!(store.resume_candidate(&changed).is_none());
        changed = next.clone();
        changed.model = "fixture/other".into();
        assert!(store.resume_candidate(&changed).is_none());
        changed = next.clone();
        changed.directory.push_str("/different");
        assert!(store.resume_candidate(&changed).is_none());
        changed = next.clone();
        changed.research_kind = Some(ResearchKind::Analyze);
        assert!(store.resume_candidate(&changed).is_none());
        for status in ["Succeeded", "Stale", "Running", "Cancelling"] {
            previous.status = status.into();
            previous.id += 1;
            store.push_run(previous.clone());
            assert!(store.resume_candidate(&next).is_none());
        }
    }
    #[test]
    fn browser_space_and_session_are_exclusive_across_directories() {
        let (mut store, a, b) = setup();
        let first = request(&store, a);
        let mut second = request(&store, b);
        second.session_id = Some("ses_shared".into());
        let mut with_session = first.clone();
        with_session.session_id = second.session_id.clone();
        assert!(store.run_conflicts(&with_session, &second));
        let space = store
            .task(a)
            .unwrap()
            .research
            .as_ref()
            .unwrap()
            .space_name
            .clone();
        store
            .task_mut(b)
            .unwrap()
            .research
            .as_mut()
            .unwrap()
            .space_name = space;
        assert!(store.run_conflicts(&first, &second));
    }
    #[test]
    fn project_planning_identity_is_scoped_to_project() {
        let (store, a, b) = setup();
        let mut first = request(&store, a);
        let mut second = request(&store, b);
        first.project_plan = Some(1);
        second.project_plan = Some(2);
        first.task_id = 0;
        second.task_id = 0;
        assert!(!store.run_conflicts(&first, &second));
        second.project_plan = Some(1);
        assert!(store.run_conflicts(&first, &second));
    }
    #[test]
    fn migration_markers_survive_workspace_moves_and_keep_legacy_compatibility() {
        let base = std::env::temp_dir().join(crate::opencode::new_session_id());
        let original = base.join("original");
        let source = original.join("project");
        let destination = source.join(".research/goal-1");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("report.md"), "preserved").unwrap();
        migrate_workspace(source.to_str().unwrap(), destination.to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::read_to_string(destination.join(".workspace-migrated")).unwrap(),
            "../.."
        );
        migrate_workspace(source.to_str().unwrap(), destination.to_str().unwrap()).unwrap();
        let moved = base.join("moved");
        std::fs::rename(&original, &moved).unwrap();
        let source = moved.join("project");
        let destination = source.join(".research/goal-1");
        assert_eq!(
            migrated_workspace_source(&destination).unwrap(),
            source.canonicalize().unwrap().to_string_lossy()
        );
        migrate_workspace(source.to_str().unwrap(), destination.to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::read_to_string(destination.join("report.md")).unwrap(),
            "preserved"
        );
        std::fs::write(
            destination.join(".workspace-migrated"),
            source.to_string_lossy().as_bytes(),
        )
        .unwrap();
        migrate_workspace(source.to_str().unwrap(), destination.to_str().unwrap()).unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }
}

/// New markers are relative to their containing execution folder; old absolute markers remain readable.
pub fn migrated_workspace_source(directory: &Path) -> Option<String> {
    let source = std::fs::read_to_string(directory.join(".workspace-migrated")).ok()?;
    if source.is_empty() {
        return None;
    }
    let source = Path::new(&source);
    let resolved = if source.is_absolute() {
        source.to_path_buf()
    } else {
        directory.join(source)
    };
    Some(
        normalized_path(&resolved.to_string_lossy())
            .to_string_lossy()
            .into_owned(),
    )
}

pub(crate) fn relative_migration_source(source: &Path, destination: &Path) -> PathBuf {
    let source = normalized_path(&source.to_string_lossy());
    let destination = normalized_path(&destination.to_string_lossy());
    let source_parts: Vec<_> = source.components().collect();
    let destination_parts: Vec<_> = destination.components().collect();
    let shared = source_parts
        .iter()
        .zip(&destination_parts)
        .take_while(|(a, b)| a == b)
        .count();
    // Different volume roots cannot be represented by a relative path.
    if shared == 0 {
        return source;
    }
    let mut relative = PathBuf::new();
    for _ in shared..destination_parts.len() {
        relative.push("..");
    }
    for part in &source_parts[shared..] {
        relative.push(part.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        relative.push(".");
    }
    relative
}

pub(crate) fn is_ephemeral_environment_dir(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(
            ".venv"
                | "venv"
                | "node_modules"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
        )
    )
}

/// Copy once via a staging directory; never alter legacy files or merge partial snapshots.
pub fn migrate_workspace(source: &str, destination: &str) -> Result<(), String> {
    let source = Path::new(source);
    let destination = Path::new(destination);
    if migrated_workspace_source(destination).is_some_and(|previous| {
        normalized_path(&previous) == normalized_path(&source.to_string_lossy())
    }) {
        return Ok(());
    }
    if std::fs::symlink_metadata(destination).is_ok() {
        return Err("The isolated workspace already exists without a migration marker; original files were preserved. Review the folder before retrying.".into());
    }
    let parent = destination
        .parent()
        .ok_or("Invalid workspace destination")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let staging = parent.join(format!(
        ".migration-{}-{}",
        std::process::id(),
        crate::opencode::new_session_id()
    ));
    let canonical_source = source.canonicalize().ok();
    fn copy(
        source: &Path,
        target: &Path,
        canonical_source: Option<&Path>,
    ) -> std::io::Result<()> {
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let name = entry.file_name();
            // Do not recursively copy isolated workspaces, repository metadata, staging dirs, or tool environments.
            if name == ".research"
                || name == ".git"
                || name.to_str().is_some_and(|n| n.starts_with(".migration-"))
                || is_ephemeral_environment_dir(&name)
            {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                // Only materialize file symlinks whose target stays within the legacy source tree;
                // skip external/directory/broken symlinks so tool links cannot block migration.
                if let Some(root) = canonical_source
                    && let Ok(resolved) = entry.path().canonicalize()
                    && resolved.starts_with(root)
                    && resolved.is_file()
                {
                    std::fs::copy(&resolved, target.join(name))?;
                }
                continue;
            }
            if kind.is_dir() {
                copy(&entry.path(), &target.join(name), canonical_source)?;
            } else if kind.is_file() {
                std::fs::copy(entry.path(), target.join(name))?;
            }
        }
        Ok(())
    }
    let result = (|| -> std::io::Result<()> {
        copy(source, &staging, canonical_source.as_deref())?;
        std::fs::write(
            staging.join(".workspace-migrated"),
            relative_migration_source(source, destination)
                .to_string_lossy()
                .as_bytes(),
        )?;
        std::fs::rename(&staging, destination)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result.map_err(|e| {
        format!("Could not copy legacy workspace: {e}. Original files were preserved.")
    })
}
