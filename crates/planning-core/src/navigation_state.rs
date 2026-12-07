//! Pure task-navigation predicates and ordering.

/// Which ordered collection owns the task currently being viewed.
///
/// Ordinary research keeps the documented project-tree traversal. Automation
/// steps are ordered by their frozen occurrence, so Previous/Next must not use
/// the shared automation project as a navigation pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskNavigationContext {
    ResearchTree,
    AutomationPeriod {
        automation: u64,
        occurrence: u64,
        /// Position in the period's ordered steps. `None` means the task is the
        /// period/goal overview rather than one of the executable steps.
        step_index: Option<usize>,
        step_count: usize,
    },
    /// The task still belongs to an automation, but its period is no longer
    /// available. Navigation stays disabled instead of falling back to another
    /// automation or generic run.
    AutomationUnavailable {
        automation: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NeighborTarget {
    Task(u64),
    AutomationOverview { automation: u64, occurrence: u64 },
}

/// One explicit Previous/Next destination, including how it should be named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNeighbor {
    pub target: Option<NeighborTarget>,
    /// Used only when an intended task has disappeared or moved between
    /// rendering and activation. It always stays inside the same automation
    /// period.
    pub fallback: Option<NeighborTarget>,
    /// The automation period this destination was rendered for. A stale task
    /// that now belongs to another period is treated as missing.
    owner: Option<(u64, u64)>,
    pub tooltip: String,
}

impl TaskNeighbor {
    fn disabled(tooltip: impl Into<String>) -> Self {
        Self {
            target: None,
            fallback: None,
            owner: None,
            tooltip: tooltip.into(),
        }
    }
    fn task(
        target: u64,
        fallback: Option<NeighborTarget>,
        owner: Option<(u64, u64)>,
        tooltip: impl Into<String>,
    ) -> Self {
        Self {
            target: Some(NeighborTarget::Task(target)),
            fallback,
            owner,
            tooltip: tooltip.into(),
        }
    }
    /// Resolve the click destination now, so a deleted or moved target cannot
    /// open an unrelated task or a generic result page.
    pub fn resolved(&self, store: &crate::domain::Store) -> Option<NeighborTarget> {
        match self.target.as_ref() {
            Some(NeighborTarget::Task(id))
                if store.task(*id).is_some()
                    && self.owner.is_none_or(|(automation, occurrence)| {
                        store.automation_period_for_task(*id) == Some((automation, occurrence))
                    }) =>
            {
                self.target.clone()
            }
            Some(NeighborTarget::AutomationOverview {
                automation,
                occurrence,
            }) if store
                .occurrence(*occurrence)
                .is_some_and(|value| value.automation_id == *automation) =>
            {
                self.target.clone()
            }
            _ => self.fallback.clone().filter(|fallback| match fallback {
                NeighborTarget::Task(id) => store.task(*id).is_some(),
                NeighborTarget::AutomationOverview {
                    automation,
                    occurrence,
                } => store
                    .occurrence(*occurrence)
                    .is_some_and(|value| value.automation_id == *automation),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNavigation {
    pub context: TaskNavigationContext,
    pub previous: TaskNeighbor,
    pub next: TaskNeighbor,
    /// A separate action when the current task is an automation step. It opens
    /// the owning period overview rather than joining the step sequence.
    pub overview: Option<TaskNeighbor>,
}

impl crate::domain::Store {
    /// Sidebar defaults only to a current completed result, never a historical attempt.
    pub fn completed_sidebar_result(&self, id: u64) -> Option<u64> {
        use crate::{domain::Stage, research::ResearchKind};
        let task = self.task(id)?;
        if task.stage != Stage::Done || self.task_status(id, None).phase != Stage::Done {
            return None;
        }
        match task.research.as_ref().map(|r| r.kind) {
            Some(ResearchKind::Goal) => {
                if !self.goal_tasks_present(id) {
                    return None;
                }
                let children = self.research_children(id);
                children
                    .iter()
                    .rev()
                    .filter(|child| {
                        self.task(**child)
                            .and_then(|t| t.research.as_ref())
                            .is_some_and(|r| r.kind == ResearchKind::Advise)
                    })
                    .chain(children.iter().rev())
                    .find_map(|child| self.research_result_present(*child).map(|r| r.id))
            }
            Some(_) => self.research_result_present(id).map(|r| r.id),
            None => self
                .runs()
                .iter()
                .rev()
                .find(|r| r.task_id == id && r.project_plan.is_none())
                .filter(|r| {
                    r.status == "Succeeded"
                        && (!r.output.trim().is_empty() || self.run_body_is_lazy(r.id))
                })
                .map(|r| r.id),
        }
    }

    /// Detail navigation follows the project tree, independently of list filters,
    /// task stages and collapsed rows. Wrap at the ends to keep both actions available.
    pub fn detail_task_neighbors(&self, id: u64) -> (u64, u64) {
        let Some(current) = self.task(id) else {
            return (id, id);
        };
        let archived = self.task_is_archived(id);
        let mut tasks: Vec<_> = self
            .tasks()
            .iter()
            .filter(|task| {
                task.project_id == current.project_id && self.task_is_archived(task.id) == archived
            })
            .collect();
        tasks.sort_by(|a, b| crate::display_order::tree_siblings_in_display_order(a, b));
        let mut roots: Vec<_> = tasks
            .iter()
            .copied()
            .filter(|task| {
                task.parent_id
                    .is_none_or(|parent| !tasks.iter().any(|t| t.id == parent))
            })
            .collect();
        roots.sort_by(|a, b| self.compare_display_tasks(a, b));
        fn append(tasks: &[&crate::domain::Task], id: u64, ordered: &mut Vec<u64>) {
            if ordered.contains(&id) {
                return;
            }
            ordered.push(id);
            for child in tasks.iter().filter(|t| t.parent_id == Some(id)) {
                append(tasks, child.id, ordered);
            }
        }
        let mut ordered = vec![];
        for root in roots {
            append(&tasks, root.id, &mut ordered);
        }
        let Some(index) = ordered.iter().position(|task| *task == id) else {
            return (id, id);
        };
        (
            ordered[(index + ordered.len() - 1) % ordered.len()],
            ordered[(index + 1) % ordered.len()],
        )
    }

    /// The automation occurrence that owns this task, derived from the
    /// occurrence's immutable goal IDs rather than from the shared project.
    pub fn automation_period_for_task(&self, id: u64) -> Option<(u64, u64)> {
        let task = self.task(id)?;
        let automation = task.automation_id?;
        let goal = task.research.as_ref()?.goal_id;
        self.all_occurrences()
            .iter()
            .rev()
            .find(|occurrence| {
                occurrence.automation_id == automation
                    && (occurrence.research_goal_id == Some(goal)
                        || occurrence.research_goal_ids.contains(&goal))
            })
            .map(|occurrence| (automation, occurrence.id))
    }

    /// Steps of one period in the order the period presents and executes them:
    /// approved goals in order, then the workflow order inside each goal. Goals
    /// themselves are overviews and deliberately do not appear here.
    pub fn automation_period_steps(&self, occurrence_id: u64) -> Vec<u64> {
        let Some(occurrence) = self.occurrence(occurrence_id) else {
            return vec![];
        };
        let goals: Vec<u64> = if occurrence.research_goal_ids.is_empty() {
            occurrence.research_goal_id.into_iter().collect()
        } else {
            occurrence.research_goal_ids.clone()
        };
        let mut ordered = vec![];
        for goal in goals {
            let mut steps: Vec<_> = self
                .research_children(goal)
                .into_iter()
                .filter(|id| self.task(*id).is_some())
                .collect();
            steps.sort_by(|a, b| match (self.task(*a), self.task(*b)) {
                (Some(a), Some(b)) => crate::display_order::siblings_in_display_order(a, b),
                _ => a.cmp(b),
            });
            ordered.extend(steps);
        }
        ordered
    }

    /// Explicit navigation context for Previous/Next and the separate overview
    /// action. Ordinary research still wraps through its project tree.
    pub fn task_navigation(&self, id: u64) -> TaskNavigation {
        let Some(task) = self.task(id) else {
            return TaskNavigation {
                context: TaskNavigationContext::ResearchTree,
                previous: TaskNeighbor::disabled("Previous task unavailable"),
                next: TaskNeighbor::disabled("Next task unavailable"),
                overview: None,
            };
        };
        if let Some(automation) = task.automation_id {
            let Some((_, occurrence_id)) = self.automation_period_for_task(id) else {
                return TaskNavigation {
                    context: TaskNavigationContext::AutomationUnavailable { automation },
                    previous: TaskNeighbor::disabled(
                        "Automation step · its period is no longer available",
                    ),
                    next: TaskNeighbor::disabled(
                        "Automation step · its period is no longer available",
                    ),
                    overview: None,
                };
            };
            let steps = self.automation_period_steps(occurrence_id);
            let position = steps.iter().position(|step| *step == id);
            let overview = NeighborTarget::AutomationOverview {
                automation,
                occurrence: occurrence_id,
            };
            let automation_name = self
                .automation(automation)
                .map(|definition| definition.name.clone())
                .unwrap_or_else(|| format!("Automation {automation}"));
            let previous = match position {
                Some(0) => TaskNeighbor::disabled(format!(
                    "Start of Period {occurrence_id} · no previous step"
                )),
                Some(index) => TaskNeighbor::task(
                    steps[index - 1],
                    Some(overview.clone()),
                    Some((automation, occurrence_id)),
                    self.automation_step_tooltip("Previous step", steps[index - 1], occurrence_id),
                ),
                None => TaskNeighbor::disabled(format!(
                    "Period {occurrence_id} overview · step navigation starts in the step list"
                )),
            };
            let next = match position {
                Some(index) if index + 1 == steps.len() => {
                    TaskNeighbor::disabled(format!("End of Period {occurrence_id} · no next step"))
                }
                Some(index) => TaskNeighbor::task(
                    steps[index + 1],
                    Some(overview.clone()),
                    Some((automation, occurrence_id)),
                    self.automation_step_tooltip("Next step", steps[index + 1], occurrence_id),
                ),
                None => TaskNeighbor::disabled(format!(
                    "Period {occurrence_id} overview · step navigation starts in the step list"
                )),
            };
            return TaskNavigation {
                context: TaskNavigationContext::AutomationPeriod {
                    automation,
                    occurrence: occurrence_id,
                    step_index: position,
                    step_count: steps.len(),
                },
                previous,
                next,
                overview: Some(TaskNeighbor {
                    target: Some(overview),
                    fallback: None,
                    owner: None,
                    tooltip: format!("Open Period {occurrence_id} overview · {automation_name}"),
                }),
            };
        }
        let (previous, next) = self.detail_task_neighbors(id);
        TaskNavigation {
            context: TaskNavigationContext::ResearchTree,
            previous: TaskNeighbor::task(
                previous,
                None,
                None,
                self.ordinary_task_tooltip("Previous task", previous),
            ),
            next: TaskNeighbor::task(
                next,
                None,
                None,
                self.ordinary_task_tooltip("Next task", next),
            ),
            overview: None,
        }
    }

    fn ordinary_task_tooltip(&self, action: &str, id: u64) -> String {
        self.task(id)
            .map(|task| format!("{action} · {}", task.title))
            .unwrap_or_else(|| action.into())
    }

    fn automation_step_tooltip(&self, action: &str, id: u64, occurrence: u64) -> String {
        let Some(task) = self.task(id) else {
            return format!("{action} · Period {occurrence}");
        };
        let kind = match task.research.as_ref().map(|research| research.kind) {
            Some(crate::research::ResearchKind::Collect) => "Evidence",
            Some(crate::research::ResearchKind::Analyze) => "Analysis",
            Some(crate::research::ResearchKind::Advise) => "Final report",
            _ => "Step",
        };
        format!("{action} · {kind} · {} · Period {occurrence}", task.title)
    }

    /// Labels used by the recently opened menu so automation steps carry their
    /// definition and period identity instead of looking like generic tasks.
    pub fn task_navigation_label(&self, id: u64) -> String {
        let Some(task) = self.task(id) else {
            return id.to_string();
        };
        let base = format!("{} · {}", self.identifier(task), task.title);
        let Some(automation) = task.automation_id else {
            return base;
        };
        if let Some((_, occurrence)) = self.automation_period_for_task(id) {
            let name = self
                .automation(automation)
                .map(|definition| definition.name.as_str())
                .unwrap_or("Automation");
            format!("{name} · Period {occurrence} · {base}")
        } else {
            format!("Automation {automation} · Period unavailable · {base}")
        }
    }
}
