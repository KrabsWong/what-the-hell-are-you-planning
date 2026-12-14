//! Pure task-navigation predicates and ordering.

/// Which ordered collection owns the task currently being viewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskNavigationContext {
    ResearchTree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NeighborTarget {
    Task(u64),
}

/// One explicit Previous/Next destination, including how it should be named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNeighbor {
    pub target: Option<NeighborTarget>,
    /// Used only when an intended task has disappeared or moved between
    /// rendering and activation.
    pub fallback: Option<NeighborTarget>,
    pub tooltip: String,
}

impl TaskNeighbor {
    fn disabled(tooltip: impl Into<String>) -> Self {
        Self {
            target: None,
            fallback: None,
            tooltip: tooltip.into(),
        }
    }
    fn task(target: u64, fallback: Option<NeighborTarget>, tooltip: impl Into<String>) -> Self {
        Self {
            target: Some(NeighborTarget::Task(target)),
            fallback,
            tooltip: tooltip.into(),
        }
    }
    /// Resolve the click destination now, so a deleted target cannot open an
    /// unrelated task.
    pub fn resolved(&self, store: &crate::domain::Store) -> Option<NeighborTarget> {
        match self.target.as_ref() {
            Some(NeighborTarget::Task(id)) if store.task(*id).is_some() => self.target.clone(),
            _ => self.fallback.clone().filter(|fallback| match fallback {
                NeighborTarget::Task(id) => store.task(*id).is_some(),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNavigation {
    pub context: TaskNavigationContext,
    pub previous: TaskNeighbor,
    pub next: TaskNeighbor,
    /// A separate action that opens a related overview rather than joining the
    /// step sequence.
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

    /// Explicit navigation context for Previous/Next. Research wraps through
    /// its project tree.
    pub fn task_navigation(&self, id: u64) -> TaskNavigation {
        if self.task(id).is_none() {
            return TaskNavigation {
                context: TaskNavigationContext::ResearchTree,
                previous: TaskNeighbor::disabled("Previous task unavailable"),
                next: TaskNeighbor::disabled("Next task unavailable"),
                overview: None,
            };
        }
        let (previous, next) = self.detail_task_neighbors(id);
        TaskNavigation {
            context: TaskNavigationContext::ResearchTree,
            previous: TaskNeighbor::task(
                previous,
                None,
                self.ordinary_task_tooltip("Previous task", previous),
            ),
            next: TaskNeighbor::task(next, None, self.ordinary_task_tooltip("Next task", next)),
            overview: None,
        }
    }

    fn ordinary_task_tooltip(&self, action: &str, id: u64) -> String {
        self.task(id)
            .map(|task| format!("{action} · {}", task.title))
            .unwrap_or_else(|| action.into())
    }

    /// Labels used by the recently opened menu.
    pub fn task_navigation_label(&self, id: u64) -> String {
        let Some(task) = self.task(id) else {
            return id.to_string();
        };
        format!("{} · {}", self.identifier(task), task.title)
    }
}
