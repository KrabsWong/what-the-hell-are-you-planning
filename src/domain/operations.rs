use super::*;

impl Store {
    pub fn identifier(&self, task: &Task) -> String {
        let kind = task
            .research
            .as_ref()
            .map(|r| match r.kind {
                crate::research::ResearchKind::Goal => "G",
                crate::research::ResearchKind::Collect => "E",
                crate::research::ResearchKind::Analyze => "A",
                crate::research::ResearchKind::Advise => "R",
            })
            .unwrap_or("");
        if let Some(research) = &task.research
            && research.kind != crate::research::ResearchKind::Goal
            && research.goal_id != task.id
        {
            return format!(
                "{}-G{}-{kind}{}",
                self.project_key(task),
                research.goal_id,
                task.id
            );
        }
        format!("{}-{kind}{}", self.project_key(task), task.id)
    }
    fn project_key<'a>(&'a self, task: &Task) -> &'a str {
        self.projects
            .iter()
            .find(|p| p.id == task.project_id)
            .map(|p| p.key.as_str())
            .unwrap_or("TASK")
    }
    pub fn create_task(
        &mut self,
        title: impl Into<String>,
        project_id: u64,
        stage: Stage,
        parent_id: Option<u64>,
    ) -> Result<u64, String> {
        self.create_task_in_topic(title, project_id, stage, parent_id, None)
    }
    pub fn create_task_in_topic(
        &mut self,
        title: impl Into<String>,
        project_id: u64,
        stage: Stage,
        parent_id: Option<u64>,
        topic: Option<u64>,
    ) -> Result<u64, String> {
        let title = title.into().trim().to_string();
        if title.is_empty() {
            return Err("Enter a task title.".into());
        }
        if !self.projects.iter().any(|p| p.id == project_id) {
            return Err("Choose an existing project.".into());
        }
        if let Some(parent_id) = parent_id {
            let parent = self
                .task(parent_id)
                .ok_or("The parent task no longer exists.")?;
            if parent.archived || parent.project_id != project_id {
                return Err("Choose an active parent in the same project.".into());
            }
        }
        let topic_id = if parent_id.is_none() {
            Some(match topic {
                Some(id) => {
                    if !self
                        .topics
                        .iter()
                        .any(|t| t.id == id && t.project_id == project_id && !t.archived)
                    {
                        return Err("Choose an active topic in the same project.".into());
                    }
                    id
                }
                None => self.create_topic(project_id, title.clone())?,
            })
        } else {
            None
        };
        Ok(self.insert_task(title, project_id, stage, parent_id, topic_id))
    }
    /// Root tasks that belong to no topic. Automation quick tasks use this so a
    /// small recurring check never creates a topic per period.
    pub fn create_root_task_without_topic(
        &mut self,
        title: impl Into<String>,
        project_id: u64,
        stage: Stage,
    ) -> Result<u64, String> {
        let title = title.into().trim().to_string();
        if title.is_empty() {
            return Err("Enter a task title.".into());
        }
        if !self.projects.iter().any(|p| p.id == project_id) {
            return Err("Choose an existing project.".into());
        }
        Ok(self.insert_task(title, project_id, stage, None, None))
    }
    fn insert_task(
        &mut self,
        title: String,
        project_id: u64,
        stage: Stage,
        parent_id: Option<u64>,
        topic_id: Option<u64>,
    ) -> u64 {
        let id = if let Some(remote_id) = self.allocate_remote_id() {
            self.set_next_id(self.next_id().max(remote_id.saturating_add(1)));
            remote_id
        } else {
            let id = *self.next_id.get();
            self.set_next_id(id.saturating_add(1));
            id
        };
        self.push_task(Task {
            id,
            created_at: crate::opencode::timestamp(),
            automation_id: None,
            title,
            description: String::new(),
            project_id,
            topic_id,
            approved_plan: None,
            stage,
            labels: vec![],
            due_date: String::new(),
            parent_id,
            comments: vec![],
            activity: vec![activity_event("Task created")],
            archived: false,
            attachments: vec![],
            research: None,
        });
        id
    }
    /// A display-name edit preserves planning snapshots that are still valid.
    /// Do not refresh snapshots already invalidated by scope or destination changes.
    pub fn rename_project(&mut self, project: u64, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 160 {
            return Err("Enter a project name between 1 and 160 characters.".into());
        }
        let current = self
            .projects
            .iter()
            .find(|p| p.id == project)
            .ok_or("Project not found.")?;
        if current.name == name {
            return Ok(());
        }
        let valid: Vec<_> = self
            .runs
            .iter()
            .filter(|r| r.project_plan == Some(project))
            .filter_map(|r| {
                let request = self.request_for_run(r.id).map(|q| q.id);
                let signature = match request {
                    Some(id) => self.request_plan_signature(id),
                    None => self.project_plan_signature(project),
                };
                (signature.as_ref().ok() == Some(&r.input_signature)).then_some((r.id, request))
            })
            .collect();
        self.project_mut(project).unwrap().name = name.into();
        for (run, request) in valid {
            let signature = match request {
                Some(id) => self.request_plan_signature(id),
                None => self.project_plan_signature(project),
            }
            .expect("Renaming a project cannot invalidate its destination");
            self.run_mut(run).unwrap().input_signature = signature;
        }
        Ok(())
    }

    /// Shared preflight for the confirmation dialog and the final mutation guard.
    pub fn topic_move_blockers(
        &self,
        topic: u64,
        batch: Option<&crate::batch::TodoBatch>,
    ) -> Vec<String> {
        let ids: Vec<_> = self
            .tasks
            .iter()
            .filter(|t| self.task_topic(t.id).is_some_and(|t| t.id == topic))
            .map(|t| t.id)
            .collect();
        let id_set: std::collections::HashSet<u64> = ids.iter().copied().collect();
        let requests: Vec<_> = self
            .research_requests
            .iter()
            .filter(|r| {
                r.topic_id == Some(topic) || r.goal_ids.iter().any(|id| id_set.contains(id))
            })
            .collect();
        let requests_by_run: std::collections::HashMap<
            u64,
            &crate::request_planning::ResearchRequest,
        > = requests
            .iter()
            .filter_map(|request| request.planning_run_id.map(|run| (run, *request)))
            .collect();
        let task_name = |id| {
            self.task(id)
                .map(|t| format!("{} · {}", self.identifier(t), t.title))
                .unwrap_or_else(|| format!("Task #{id}"))
        };
        let mut blockers = vec![];
        for run in &self.runs {
            let request = requests_by_run.get(&run.id).copied();
            if !(run.project_plan.is_none() && id_set.contains(&run.task_id) || request.is_some()) {
                continue;
            }
            let action = match run.status.as_str() {
                "Queued" => {
                    "Open Progress and use Stop task to cancel this queued attempt or retry. If its goal is in the batch queue, also use Stop topic queue, or wait for the queue to finish."
                }
                "Running" => {
                    "Wait for completion, or open Progress and use Stop task. Wait until stopping finishes before moving."
                }
                "Recovering" => {
                    "Wait for recovery to finish, then finish or stop the task. To abandon recovery, archive the topic and confirm Stop and archive; wait for stopping to finish, then restore it if needed."
                }
                "Cancelling" => {
                    "A stop has already been requested. Wait until the status changes to Stopped; do not submit another stop."
                }
                "Interrupted" if self.is_recovery_candidate(run) => {
                    "Resume from the topic or goal and finish the work, or archive the topic and confirm Stop and archive to abandon it. Wait for stopping to finish, then restore the topic if needed."
                }
                _ => continue,
            };
            let name = request
                .map(|r| format!("Research request #{} · {} (planning)", r.id, r.input))
                .unwrap_or_else(|| task_name(run.task_id));
            blockers.push(format!(
                "{name} — {} (run #{})\n  {}",
                run.status, run.id, action
            ));
        }
        if let Some(batch) = batch.filter(|b| b.state != crate::batch::BatchState::Finished) {
            for id in &batch.items {
                if !id_set.contains(id) || !batch.contains_pending(*id) {
                    continue;
                }
                let state = if matches!(batch.state, crate::batch::BatchState::Paused(_)) {
                    "Paused batch queue"
                } else {
                    "Pending batch queue"
                };
                let children: Vec<_> = self
                    .tasks
                    .iter()
                    .filter(|t| {
                        t.parent_id == Some(*id)
                            && !t.stage.is_closed()
                            && self.research_result(t.id).is_none()
                    })
                    .map(|t| task_name(t.id))
                    .collect();
                let children = if children.is_empty() {
                    String::new()
                } else {
                    format!("\n  Pending child tasks: {}", children.join("; "))
                };
                blockers.push(format!("{} — {state}{children}\n  Finish the queue, or use Stop topic queue in the queue bar. Stop topic queue affects the entire batch, including other topics; pausing alone does not release it.", task_name(*id)));
            }
        }
        for request in requests {
            if request.goal_ids.iter().any(|id| !id_set.contains(id))
                || request.topic_id.is_some_and(|id| id != topic)
            {
                let goals: Vec<_> = request.goal_ids.iter().map(|id| task_name(*id)).collect();
                blockers.push(format!("Research request #{} · {} — links multiple topics\n  Linked goals: {}. Reconcile the request's topic and goal membership before moving; stopping tasks does not repair this relationship.", request.id, request.input, goals.join("; ")));
            }
        }
        for task in &self.tasks {
            let inside = id_set.contains(&task.id);
            let links = task.parent_id.into_iter().chain(
                task.research
                    .iter()
                    .flat_map(|r| std::iter::once(r.goal_id).chain(r.depends_on.iter().copied())),
            );
            let mut seen = std::collections::HashSet::new();
            for id in links.filter(|id| inside != id_set.contains(id)) {
                if seen.insert(id) {
                    blockers.push(format!("{} → {} — cross-topic relationship\n  Reconcile the parent, goal or dependency relationship so it stays inside the topic. Stopping tasks does not repair this relationship.", task_name(task.id), task_name(id)));
                }
            }
        }
        blockers
    }

    /// Move a topic atomically while preserving stable IDs and existing result provenance.
    /// Goal-plan signature after a topic move, using the destination project for
    /// moved goals. Mirrors `research::goal_plan_signature`.
    fn goal_plan_signature_after(
        &self,
        id: u64,
        moved: &std::collections::HashSet<u64>,
        new_project: u64,
    ) -> Option<String> {
        let goal = self.task(id)?;
        if goal.research.as_ref()?.kind != crate::research::ResearchKind::Goal {
            return None;
        }
        let mut tasks: Vec<_> = self
            .tasks()
            .iter()
            .filter(|task| task.id != id && self.owning_research_goal(task.id) == Some(id))
            .collect();
        tasks.sort_by_key(|task| task.id);
        let content: Vec<_> = tasks
            .iter()
            .map(|task| {
                serde_json::json!([
                    task.id,
                    task.title,
                    task.description,
                    task.comments,
                    crate::attachments::signature_payload(&task.attachments),
                    task.parent_id,
                    task.archived,
                    task.research.as_ref().map(|r| (r.kind, &r.depends_on)),
                ])
            })
            .collect();
        let project = if moved.contains(&id) {
            new_project
        } else {
            goal.project_id
        };
        serde_json::to_string(&(
            &goal.title,
            &goal.description,
            &goal.comments,
            crate::attachments::legacy_signature_payload(&goal.attachments),
            project,
            content,
        ))
        .ok()
    }

    /// Prospective research signature after the topic's tasks move to
    /// `new_project`. Used as a preflight; no store field is mutated.
    fn research_signature_after_move(
        &self,
        id: u64,
        moved: &std::collections::HashSet<u64>,
        new_project: u64,
        approved: &mut std::collections::HashMap<u64, Option<String>>,
        latest_results: &std::collections::HashMap<u64, (u64, String)>,
        memo: &mut std::collections::HashMap<u64, Option<String>>,
        visiting: &mut Vec<u64>,
    ) -> Option<String> {
        if let Some(cached) = memo.get(&id) {
            return cached.clone();
        }
        if visiting.contains(&id) {
            return None;
        }
        if let Some(goal) = self.owning_research_goal(id) {
            let signature = approved
                .entry(goal)
                .or_insert_with(|| self.goal_plan_signature_after(goal, moved, new_project));
            let approved_now = self.task(goal).is_some_and(|task| {
                let Some(research) = &task.research else {
                    return false;
                };
                if research.kind != crate::research::ResearchKind::Goal
                    || self.task_is_archived(goal)
                    || matches!(task.stage, Stage::Backlog | Stage::Cancelled)
                {
                    return false;
                }
                // The move rewrites an approved moved goal's approved_plan to
                // the prospective signature; compare that projection, not the
                // old persisted value.
                let approved_after = if moved.contains(&goal) {
                    signature.clone()
                } else {
                    task.approved_plan.clone()
                };
                !research.requires_approval || approved_after.as_ref() == signature.as_ref()
            });
            if !approved_now {
                memo.insert(id, None);
                return None;
            }
        }
        let task = self
            .task(id)
            .filter(|task| !task.archived && task.stage != Stage::Cancelled)?;
        let research = task.research.as_ref()?;
        let mut parents = vec![];
        let mut cursor = Some(id);
        let mut ancestors = vec![];
        while let Some(current) = cursor {
            if ancestors.contains(&current) {
                memo.insert(id, None);
                return None;
            }
            ancestors.push(current);
            let ancestor = self
                .task(current)
                .filter(|task| !task.archived && task.stage != Stage::Cancelled)?;
            let project = if moved.contains(&ancestor.id) {
                new_project
            } else {
                ancestor.project_id
            };
            parents.push(serde_json::json!([
                ancestor.id,
                ancestor.title,
                ancestor.description,
                ancestor.comments,
                crate::attachments::signature_payload(&ancestor.attachments),
                project,
            ]));
            cursor = ancestor.parent_id;
        }
        let mut dependencies = vec![];
        for dependency in &research.depends_on {
            let signature = {
                visiting.push(id);
                let value = self.research_signature_after_move(
                    *dependency,
                    moved,
                    new_project,
                    approved,
                    latest_results,
                    memo,
                    visiting,
                );
                visiting.pop();
                value?
            };
            let (run_id, run_signature) = latest_results.get(dependency)?;
            if !moved.contains(dependency) && run_signature != &signature {
                memo.insert(id, None);
                return None;
            }
            dependencies.push(*run_id);
        }
        let project = if moved.contains(&task.id) {
            new_project
        } else {
            task.project_id
        };
        let directory = &self
            .projects()
            .iter()
            .find(|candidate| candidate.id == project)?
            .directory;
        let signature = serde_json::to_string(&(
            parents,
            dependencies,
            directory,
            research.kind,
            research.goal_id,
        ))
        .ok();
        memo.insert(id, signature.clone());
        signature
    }

    /// Cycle check for the dependency subgraph touched by a topic move. Called
    /// before any write so a malformed graph is rejected without mutation.
    fn dependency_cycle(&self, ids: &[u64]) -> bool {
        fn visit(
            store: &Store,
            id: u64,
            ids: &[u64],
            state: &mut std::collections::HashMap<u64, u8>,
        ) -> bool {
            match state.get(&id).copied() {
                Some(1) => return true,
                Some(2) => return false,
                _ => {}
            }
            state.insert(id, 1);
            if let Some(task) = store.task(id)
                && let Some(research) = &task.research
            {
                for dependency in &research.depends_on {
                    if ids.contains(dependency) && visit(store, *dependency, ids, state) {
                        return true;
                    }
                }
            }
            state.insert(id, 2);
            false
        }
        let mut state = std::collections::HashMap::new();
        ids.iter().any(|id| visit(self, *id, ids, &mut state))
    }

    pub fn move_topic_project(&mut self, topic: u64, project: u64) -> Result<(), String> {
        let source = self
            .topics
            .iter()
            .find(|t| t.id == topic)
            .ok_or("Topic not found.")?
            .project_id;
        if !self.projects.iter().any(|p| p.id == project) {
            return Err("Project not found.".into());
        }
        if source == project {
            return Ok(());
        }
        let ids: Vec<_> = self
            .tasks
            .iter()
            .filter(|t| self.task_topic(t.id).is_some_and(|t| t.id == topic))
            .map(|t| t.id)
            .collect();
        let id_set: std::collections::HashSet<u64> = ids.iter().copied().collect();
        let requests: Vec<_> = self
            .research_requests
            .iter()
            .filter(|r| {
                r.topic_id == Some(topic) || r.goal_ids.iter().any(|id| id_set.contains(id))
            })
            .map(|r| r.id)
            .collect();
        let request_set: std::collections::HashSet<u64> = requests.iter().copied().collect();
        let blockers = self.topic_move_blockers(topic, None);
        if !blockers.is_empty() {
            return Err(blockers.join("\n\n"));
        }
        let planning_runs: std::collections::HashSet<u64> = self
            .research_requests
            .iter()
            .filter(|r| request_set.contains(&r.id))
            .filter_map(|r| r.planning_run_id)
            .collect();
        let approved: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| self.goal_execution_approved(*id))
            .collect();
        // One pass over run history builds both the id→index map used for O(1)
        // writes and the latest reusable result per task used by reusable-result
        // validation and the prospective signature walk. No per-id rescans.
        let mut run_index = std::collections::HashMap::with_capacity(self.runs.len());
        let mut latest_results: std::collections::HashMap<u64, (u64, String)> =
            std::collections::HashMap::new();
        let mut seen_tasks = std::collections::HashSet::new();
        for (index, run) in self.runs.iter().enumerate().rev() {
            run_index.insert(run.id, index);
            if run.status == "Simulated" || !seen_tasks.insert(run.task_id) {
                continue;
            }
            if run.status == "Succeeded" && !run.output.trim().is_empty() {
                latest_results.insert(run.task_id, (run.id, run.input_signature.clone()));
            }
        }
        // Reusable set from the same precomputed maps instead of one history
        // scan per task.
        let mut current_memo = std::collections::HashMap::new();
        let mut current_approved = std::collections::HashMap::new();
        let empty_moved = std::collections::HashSet::new();
        let valid: Vec<_> = ids
            .iter()
            .filter_map(|id| {
                let signature = self.research_signature_after_move(
                    *id,
                    &empty_moved,
                    0,
                    &mut current_approved,
                    &latest_results,
                    &mut current_memo,
                    &mut Vec::new(),
                )?;
                let (run, run_signature) = latest_results.get(id)?;
                (run_signature == &signature).then_some((*id, *run))
            })
            .collect();
        // Compute every refreshed signature before writing. A malformed graph
        // is rejected while the store and tracking state are still untouched.
        let moved: std::collections::HashSet<u64> = ids.iter().copied().collect();
        let mut approved_signatures: std::collections::HashMap<u64, Option<String>> =
            std::collections::HashMap::new();
        for goal in &approved {
            approved_signatures.insert(
                *goal,
                self.goal_plan_signature_after(*goal, &moved, project),
            );
        }
        let mut memo = std::collections::HashMap::new();
        let mut signatures = std::collections::HashMap::new();
        for (task, run) in &valid {
            let signature = self
                .research_signature_after_move(
                    *task,
                    &moved,
                    project,
                    &mut approved_signatures,
                    &latest_results,
                    &mut memo,
                    &mut Vec::new(),
                )
                .ok_or("Could not preserve research dependencies during migration.")?;
            let index = *run_index
                .get(run)
                .ok_or("A result run is missing from the run index.")?;
            signatures.insert(*run, (index, signature));
        }
        if self.dependency_cycle(&ids) {
            return Err("Could not preserve research dependencies during migration.".into());
        }

        self.topic_mut(topic).unwrap().project_id = project;
        for id in ids.iter().copied() {
            let task = self.task_mut(id).unwrap();
            task.project_id = project;
            task.activity
                .push(activity_event("Topic moved to another project"));
        }
        for goal in approved {
            self.task_mut(goal).unwrap().approved_plan =
                approved_signatures.get(&goal).cloned().flatten();
        }
        for id in requests.iter().copied() {
            let request = self.request_mut(id).unwrap();
            request.project_id = project;
            request.topic_id = Some(topic);
        }
        for run_id in &planning_runs {
            if let Some(index) = run_index.get(run_id)
                && let Some(run) = self.run_at_index_mut(*index)
            {
                run.project_plan = Some(project);
            }
        }
        // Refresh only results that were reusable before the move. Historical
        // directories, sessions, reports and attachment paths remain intact.
        for (_, (index, signature)) in signatures {
            if let Some(run) = self.run_at_index_mut(index) {
                run.input_signature = signature;
            }
        }
        Ok(())
    }

    /// Move the complete subtree together, detaching a cross-project parent.
    pub fn move_project(&mut self, id: u64, project: u64) -> Result<(), String> {
        if !self.projects.iter().any(|p| p.id == project) {
            return Err("Project not found.".into());
        }
        let task = self.task(id).ok_or("Task not found.")?;
        if task.project_id == project {
            return Ok(());
        }
        if task
            .research
            .as_ref()
            .is_some_and(|r| r.kind != crate::research::ResearchKind::Goal)
        {
            return Err(
                "Move the research goal to move its complete task chain between projects.".into(),
            );
        }
        if task.archived {
            return Err("Restore this task before moving it.".into());
        }
        let mut ids = vec![id];
        let mut cursor = 0;
        while cursor < ids.len() {
            let parent = ids[cursor];
            for child in self.tasks.iter().filter(|t| t.parent_id == Some(parent)) {
                if !ids.contains(&child.id) {
                    ids.push(child.id);
                }
            }
            cursor += 1;
        }
        let topic = self.create_topic(project, self.task(id).unwrap().title.clone())?;
        for task_id in ids.iter().copied() {
            let task = self.task_mut(task_id).unwrap();
            task.project_id = project;
            task.topic_id = if task.id == id { Some(topic) } else { None };
            if task.id == id {
                task.parent_id = None;
            }
            task.activity.push(activity_event("Project changed"));
        }
        Ok(())
    }
    /// Side-effect-free lifecycle validation shared by `set_stage` and scoped
    /// command preflight. It never mutates the task and never writes approval.
    pub(crate) fn validate_stage_transition(&self, id: u64, stage: Stage) -> Result<(), String> {
        let task = self.task(id).ok_or("Task not found.")?;
        if (stage == Stage::Done || stage == Stage::Review)
            && task.research.as_ref().is_some_and(|research| {
                research.kind == crate::research::ResearchKind::Goal && research.requires_approval
            })
        {
            let children = self.research_children(id);
            if children.is_empty()
                || self.validate_goal_dependencies(id).is_err()
                || (stage == Stage::Done
                    && children.iter().any(|child| {
                        self.task(*child)
                            .is_none_or(|task| task.stage != Stage::Done)
                            || self.research_result(*child).is_none()
                    }))
            {
                return Err(
                    "Complete this goal's research steps and final report before marking it Done."
                        .into(),
                );
            }
        }
        if stage == Stage::InProgress
            && task
                .research
                .as_ref()
                .is_some_and(|research| research.kind == crate::research::ResearchKind::Goal)
        {
            self.validate_goal_dependencies(id)?;
        }
        if task.archived {
            return Err("Restore the archived task before changing its stage.".into());
        }
        Ok(())
    }
    /// Approve the current plan without moving through an intermediate stage.
    pub fn approve_goal_plan(&mut self, id: u64) -> Option<String> {
        let signature = self.goal_plan_signature(id)?;
        self.validate_goal_dependencies(id).ok()?;
        let task = self.task_mut(id)?;
        task.approved_plan = Some(signature.clone());
        Some(signature)
    }
    pub fn set_stage(&mut self, id: u64, stage: Stage) -> Result<(), String> {
        self.validate_stage_transition(id, stage)?;
        let approval = if stage == Stage::InProgress
            && self.task(id).is_some_and(|t| {
                t.research
                    .as_ref()
                    .is_some_and(|r| r.kind == crate::research::ResearchKind::Goal)
            }) {
            self.goal_plan_signature(id)
        } else {
            None
        };
        let task = self.task_mut(id).ok_or("Task not found.")?;
        if approval.is_some() {
            task.approved_plan = approval;
        }
        if matches!(stage, Stage::Backlog | Stage::Cancelled) {
            task.approved_plan = None;
        }
        if task.stage != stage {
            task.activity.push(activity_event(&format!(
                "{} → {}",
                task.stage.label(),
                stage.label()
            )));
            task.stage = stage;
        }
        // Routing is configuration only: stage transitions never start a real or simulated run.
        Ok(())
    }
    pub fn set_parent(&mut self, id: u64, parent_id: Option<u64>) -> Result<(), String> {
        let task = self.task(id).ok_or("Task not found.")?;
        let project_id = task.project_id;
        if task.parent_id == parent_id {
            return Ok(());
        }
        if let Some(r) = &task.research {
            let required = if r.kind == crate::research::ResearchKind::Goal {
                None
            } else {
                Some(r.goal_id)
            };
            if parent_id != required {
                return Err("Research tasks keep their goal as parent so materials and dependencies stay together.".into());
            }
        }
        if task.archived {
            return Err("Restore the archived task first.".into());
        }
        let mut cursor = parent_id;
        let mut visited = Vec::new();
        while let Some(candidate) = cursor {
            if candidate == id || visited.contains(&candidate) {
                return Err("A task cannot be its own ancestor.".into());
            }
            visited.push(candidate);
            let parent = self.task(candidate).ok_or("Parent task not found.")?;
            if parent.archived || parent.project_id != project_id {
                return Err("Choose an active parent in the same project.".into());
            }
            cursor = parent.parent_id;
        }
        let topic = if parent_id.is_none() {
            Some(self.create_topic(project_id, self.task(id).unwrap().title.clone())?)
        } else {
            None
        };
        let task = self.task_mut(id).unwrap();
        if task.parent_id != parent_id {
            task.parent_id = parent_id;
            task.topic_id = topic;
            task.activity.push(activity_event("Parent task changed"));
        }
        Ok(())
    }
    pub fn add_comment(&mut self, id: u64, text: impl Into<String>) -> Result<(), String> {
        let body = text.into().trim().to_string();
        if body.is_empty() {
            return Err("Write a comment before posting.".into());
        }
        let task = self.task_mut(id).ok_or("Task not found.")?;
        task.comments.push(Comment {
            author: "You".into(),
            body,
            created_at: crate::opencode::timestamp(),
        });
        task.activity.push(activity_event("Comment added"));
        Ok(())
    }
    pub fn archive(&mut self, id: u64) -> Result<(), String> {
        let task = self.task_mut(id).ok_or("Task not found.")?;
        if !task.archived {
            task.archived = true;
            task.activity.push(activity_event("Task archived"));
        }
        Ok(())
    }
    pub fn restore(&mut self, id: u64) -> Result<(), String> {
        let task = self.task_mut(id).ok_or("Task not found.")?;
        if task.archived {
            task.archived = false;
            task.activity.push(activity_event("Task restored"));
        }
        Ok(())
    }
    pub fn prepare_run(&self, id: u64) -> Result<AgentRun, String> {
        if self.research_pending_approval(id) {
            return Err("Review and run the research goal from its detail page.".into());
        }
        crate::research::prepare_run(self, id)
    }
    pub fn mark_research_running(&mut self, run_id: u64) {
        let Some(run) = self.runs.iter().find(|r| r.id == run_id) else {
            return;
        };
        if run.project_plan.is_none() && run.research_kind.is_some() {
            let _ = self.set_stage(run.task_id, Stage::InProgress);
        }
    }
    pub fn restore_research_stage(&mut self, run_id: u64) {
        let Some(run) = self.runs.iter().find(|r| r.id == run_id) else {
            return;
        };
        if run.project_plan.is_none()
            && run.research_kind.is_some()
            && self
                .task(run.task_id)
                .is_some_and(|t| t.stage == Stage::InProgress)
        {
            let (task_id, stage) = (run.task_id, run.stage);
            let _ = self.set_stage(task_id, stage);
        }
    }
    pub fn recover_interrupted_runs(&mut self) {
        self.recover_interrupted_runs_filtered(false);
    }

    pub fn recover_interrupted_automation_runs(&mut self) {
        self.recover_interrupted_runs_filtered(true);
    }

    fn recover_interrupted_runs_filtered(&mut self, automation_only: bool) {
        let mut interrupted = vec![];
        let count = self.runs.len();
        for i in 0..count {
            if automation_only && !self.run_is_automation_owned(&self.runs[i]) {
                continue;
            }
            let current_id = self.runs[i].id;
            if current_id == 0 {
                let repaired = (i + 1) as u64;
                self.runs.reassign_identity(
                    i,
                    crate::persistence_journal::EntityKey::Run(repaired),
                    |run| run.id = repaired,
                );
            }
            let status = self.runs[i].status.clone();
            if matches!(
                status.as_str(),
                "Queued" | "Running" | "Cancelling" | "Recovering"
            ) {
                let run_id = self.runs[i].id;
                interrupted.push(run_id);
                let run = self.run_mut(run_id).unwrap();
                run.status = "Interrupted".into();
                run.ended_at = Some(crate::opencode::timestamp());
                run.logs.push("[interrupted] The application stopped before this run finished. Inspect the working folder before retrying.".into());
            }
        }
        for id in interrupted {
            self.restore_research_stage(id);
        }
    }
    pub fn matches_query(&self, task: &Task, query: &str) -> bool {
        query_tokens(query).iter().all(|token| {
            let negative = token.starts_with('-');
            let term = token.strip_prefix('-').unwrap_or(token);
            let found = if term.contains(':') {
                matches_term(task, term)
            } else {
                matches_term(task, term)
                    || self
                        .identifier(task)
                        .to_lowercase()
                        .contains(&term.to_lowercase())
                    || format!(
                        "{}-{}",
                        self.project_key(task),
                        self.identifier(task).rsplit('-').next().unwrap_or("")
                    )
                    .eq_ignore_ascii_case(term)
                    || format!("{}-{}", self.project_key(task), task.id).eq_ignore_ascii_case(term)
            };
            if negative { !found } else { found }
        })
    }
}

/// Owned clean-hydration capability. Only construction paths call this; it
/// cannot receive an existing live `Store`.
pub(crate) struct StoreLoader {
    pub(super) store: Store,
}

impl StoreLoader {
    pub(crate) fn set_metadata(&mut self, delta: crate::persistence_journal::MetadataDelta) {
        self.store.apply_loaded_metadata(delta);
    }

    pub(crate) fn tasks(&mut self, tasks: Vec<Task>) -> Result<(), String> {
        self.store.load_tasks(tasks)
    }

    pub(crate) fn projects(&mut self, projects: Vec<Project>) -> Result<(), String> {
        self.store.load_projects(projects)
    }

    pub(crate) fn policies(&mut self, policies: Vec<StagePolicy>) -> Result<(), String> {
        self.store.load_policies(policies)
    }

    pub(crate) fn runs(
        &mut self,
        runs: Vec<AgentRun>,
        automations: Vec<crate::automation::AutomationDefinition>,
        occurrences: Vec<crate::automation::AutomationOccurrence>,
    ) -> Result<(), String> {
        let store = std::mem::replace(&mut self.store, Store::empty());
        match store.with_loaded_tracked(runs, automations, occurrences) {
            Ok(store) => {
                self.store = store;
                Ok(())
            }
            Err((store, error)) => {
                self.store = store;
                Err(error)
            }
        }
    }

    pub(crate) fn finish(mut self) -> Store {
        self.store.clear_all_tracking();
        self.store
    }
}

impl Store {
    /// Resolve the request -> latest planning-run projection after a load.
    /// Only rows with an actual `request_plan` marker are projected: the marker
    /// is validated against the immutable run owner, and the newest matching
    /// owner supersedes an older attempt. Unmarked legacy `planning_run_id`
    /// values are preserved exactly; an invalid/orphan marker never clears an
    /// existing mapping.
    pub(crate) fn resolve_loaded_planning_links(
        &mut self,
        markers: &std::collections::BTreeMap<(u64, u32), u64>,
    ) {
        let requests: Vec<(u64, u32, Option<u64>)> = self
            .research_requests
            .iter()
            .map(|request| (request.id, request.revision, request.planning_run_id))
            .collect();
        for (id, revision, current) in requests {
            let owner_latest = self
                .runs
                .iter()
                .filter(|run| {
                    run.planning_owner
                        .as_ref()
                        .is_some_and(|owner| owner.request_id == id && owner.revision == revision)
                })
                .map(|run| run.id)
                .max();
            let marker = markers.get(&(id, revision)).copied();
            let marker_owner = marker.filter(|run_id| {
                self.runs.iter().any(|run| {
                    run.id == *run_id
                        && run.planning_owner.as_ref().is_some_and(|owner| {
                            owner.request_id == id && owner.revision == revision
                        })
                })
            });
            // Only marker-backed rows are projected. A valid owner supersedes
            // an older marker attempt; no marker means this is legacy/unmarked
            // state and is preserved exactly as loaded.
            let resolved = if marker.is_some() {
                owner_latest.or(marker_owner)
            } else {
                None
            };
            if let Some(resolved) = resolved
                && current != Some(resolved)
                && let Some(request) = self.request_mut(id)
                && request.revision == revision
            {
                request.planning_run_id = Some(resolved);
            }
        }
        self.research_requests.clear_dirty();
    }
}

/// Whitespace-delimited terms with double-quoted values; conditions are ANDed.
/// Comma-delimited values within a field are ORed. A leading minus excludes a term.
#[cfg(test)]
pub fn matches_query(task: &Task, query: &str) -> bool {
    query_tokens(query).iter().all(|token| {
        if let Some(term) = token.strip_prefix('-') {
            !matches_term(task, term)
        } else {
            matches_term(task, token)
        }
    })
}
fn query_tokens(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in query.chars() {
        if character == '"' {
            quoted = !quoted;
        } else if character.is_whitespace() && !quoted {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}
fn matches_term(task: &Task, term: &str) -> bool {
    let term = term.to_lowercase();
    if let Some((field, values)) = term.split_once(':') {
        return values.split(',').any(|value| match field {
            "status" | "stage" => task.stage.matches(value),
            "label" | "labels" => task
                .labels
                .iter()
                .any(|label| label.to_lowercase() == value),
            _ => false,
        });
    }
    task.title.to_lowercase().contains(&term)
        || task.description.to_lowercase().contains(&term)
        || task
            .labels
            .iter()
            .any(|label| label.to_lowercase().contains(&term))
}

