//! Pure dirty-draft and exit-decision policy for T10.
//!
//! One computation decides whether a form holds unsaved user input, and one
//! small state machine decides what happens when the user tries to leave. The
//! application, the global-search overlay and the decision dialog all consume
//! these functions so no second guard can drift.
//!
//! Nothing here touches the window, the store or persistence. `SaveOutcome`
//! must come from a real save entry point: a decision proceeds only after a
//! confirmed save, never on "no error observed".

use crate::navigation_context::{DismissibleSurface, NavigationTarget};

/// A surface that can hold user input the user did not commit yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DraftSurface {
    TaskEdit {
        task: u64,
    },
    /// The project research request composer and topic replan request composer.
    PlanningRequest,
    /// The inline composer on the Market research page. Preserved as a page
    /// draft (destination + text).
    ResearchComposer,
}

/// How an exit attempt must treat a surface.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DraftClass {
    /// Leaving offers Save / Discard / Stay.
    Decision,
    /// Leaving preserves the text; the surface offers a visible discard later.
    Preserved,
}

/// Surfaces that may raise the decision dialog. Kept separate from
/// `DraftSurface` so a preserved surface cannot accidentally prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecisionSurface {
    TaskEdit { task: u64 },
    PlanningRequest,
}

#[cfg(test)]
pub(crate) fn draft_class(surface: DraftSurface) -> DraftClass {
    match surface {
        DraftSurface::TaskEdit { .. } | DraftSurface::PlanningRequest => DraftClass::Decision,
        DraftSurface::ResearchComposer => DraftClass::Preserved,
    }
}

pub(crate) fn decision_surface(surface: DraftSurface) -> Option<DecisionSurface> {
    match surface {
        DraftSurface::TaskEdit { task } => Some(DecisionSurface::TaskEdit { task }),
        DraftSurface::PlanningRequest => Some(DecisionSurface::PlanningRequest),
        DraftSurface::ResearchComposer => None,
    }
}

/// Values of the task detail editor, in the form the form holds them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskEditValues {
    pub title: String,
    pub description: String,
    pub due_date: String,
    pub project: u64,
    pub stage: crate::domain::Stage,
}

/// Any difference in a task-editor field is unsaved user input.
pub(crate) fn task_edit_dirty(stored: &TaskEditValues, current: &TaskEditValues) -> bool {
    stored != current
}

/// Text draft comparison used by the planning composer and the Market research
/// composer. Whitespace-only differences are not content; deleting prefilled
/// replan text is a change.
pub(crate) fn text_draft_dirty(baseline: &str, current: &str) -> bool {
    baseline.trim() != current.trim()
}

/// A preserved page draft for the Market research composer. Destination and
/// text travel together so a restored draft never lands in a different project
/// without saying so.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComposerDraft {
    pub project: u64,
    pub topic: Option<u64>,
    pub title: String,
    pub brief: String,
}

/// Where a resolved exit goes after Save/Discard.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ExitTarget {
    Back,
    /// Record the caller and go to the target (user drill-down / search).
    Navigate(NavigationTarget),
    /// Clear return history and go to the structural target.
    Structural(NavigationTarget),
    Dismiss(DismissibleSurface),
    SidebarTask {
        project: u64,
        task: u64,
    },
    Recent {
        task: u64,
        surface: crate::navigation_context::RecentSurface,
    },
    CancelPlanning,
}

/// One pending exit decision. `error` is shown inside the dialog and never
/// silently dismisses it. `from_search` closes the search overlay only after the
/// user proceeds.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingExit {
    pub surface: DecisionSurface,
    pub target: ExitTarget,
    pub error: Option<String>,
    /// Neutral progress text while a save receipt is genuinely pending.
    pub notice: Option<String>,
    pub from_search: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitDecision {
    Save,
    Discard,
    Stay,
}

/// The confirmed result of the surface's own save entry point. `Rejected` is a
/// validation/business failure; `Unavailable` means storage/persistence could
/// not confirm the save. Neither may proceed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SaveOutcome {
    Saved,
    /// A real durable write is in flight. Not Saved, but not a failure either:
    /// keep the decision and complete the original exit after acknowledgement.
    Pending(String),
    Rejected(String),
    #[cfg(test)]
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DecisionOutcome {
    Proceed(ExitTarget),
    Pending { message: String },
    Stay { error: Option<String> },
}

/// The one decision state machine. Save proceeds only on a confirmed save.
pub(crate) fn resolve_decision(
    pending: &PendingExit,
    decision: ExitDecision,
    save: SaveOutcome,
) -> DecisionOutcome {
    match decision {
        ExitDecision::Stay => DecisionOutcome::Stay { error: None },
        ExitDecision::Discard => DecisionOutcome::Proceed(pending.target.clone()),
        ExitDecision::Save => match save {
            SaveOutcome::Saved => DecisionOutcome::Proceed(pending.target.clone()),
            SaveOutcome::Pending(message) => DecisionOutcome::Pending { message },
            SaveOutcome::Rejected(error) => DecisionOutcome::Stay { error: Some(error) },
            #[cfg(test)]
            SaveOutcome::Unavailable(error) => DecisionOutcome::Stay { error: Some(error) },
        },
    }
}

pub(crate) fn decision_title(surface: DecisionSurface) -> &'static str {
    match surface {
        DecisionSurface::TaskEdit { .. } => "Save this task edit?",
        DecisionSurface::PlanningRequest => "Save this research request?",
    }
}

/// The primary label states exactly what Save does.
pub(crate) fn save_action_label(surface: DecisionSurface) -> &'static str {
    match surface {
        DecisionSurface::TaskEdit { .. } => "Save changes and continue",
        DecisionSurface::PlanningRequest => "Save request and continue",
    }
}

pub(crate) fn discard_action_label() -> &'static str {
    "Discard and continue"
}

pub(crate) fn stay_action_label() -> &'static str {
    "Stay"
}

/// The single message used when a decision surface blocks a navigation the
/// caller cannot present a dialog for (for example the global-search overlay).
#[cfg(test)]
pub(crate) fn blocking_message(surface: DecisionSurface) -> &'static str {
    match surface {
        DecisionSurface::TaskEdit { .. } => {
            "Finish, save or discard the open task edit before opening a search result."
        }
        DecisionSurface::PlanningRequest => {
            "Finish, save or discard the research request before opening a search result."
        }
    }
}

/// Neutral explanation shown under the title. It names the loss and confirms
/// that saving a draft does not start work.
pub(crate) fn decision_explanation(surface: DecisionSurface) -> &'static str {
    match surface {
        DecisionSurface::TaskEdit { .. } => {
            "These edits exist only in this form. Save them, discard them, or stay here."
        }
        DecisionSurface::PlanningRequest => {
            "This request exists only in this form. Save it for later, discard it, or stay here. Generating a plan is a separate action."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task_values() -> TaskEditValues {
        TaskEditValues {
            title: "Title".into(),
            description: "Description".into(),
            due_date: "2026-11-08".into(),
            project: 1,
            stage: crate::domain::Stage::InProgress,
        }
    }

    #[test]
    fn task_edit_dirty_detects_every_field() {
        let stored = task_values();
        assert!(!task_edit_dirty(&stored, &stored.clone()));
        let mut cases = vec![];
        let mut value = stored.clone();
        value.title = "Other".into();
        cases.push(value);
        let mut value = stored.clone();
        value.description = "Other".into();
        cases.push(value);
        let mut value = stored.clone();
        value.due_date = "2026-12-01".into();
        cases.push(value);
        let mut value = stored.clone();
        value.project = 2;
        cases.push(value);
        let mut value = stored.clone();
        value.stage = crate::domain::Stage::Done;
        cases.push(value);
        for value in cases {
            assert!(task_edit_dirty(&stored, &value));
        }
    }

    #[test]
    fn text_drafts_ignore_whitespace_but_detect_real_edits() {
        assert!(!text_draft_dirty("", "  \n"));
        assert!(!text_draft_dirty("Prefilled", "Prefilled  "));
        assert!(text_draft_dirty("", "Request"));
        assert!(text_draft_dirty("Prefilled", ""));
    }

    #[test]
    fn decision_classes_match_the_approved_policy() {
        assert_eq!(
            draft_class(DraftSurface::TaskEdit { task: 1 }),
            DraftClass::Decision
        );
        assert_eq!(
            draft_class(DraftSurface::PlanningRequest),
            DraftClass::Decision
        );
        assert_eq!(
            draft_class(DraftSurface::ResearchComposer),
            DraftClass::Preserved
        );
        assert_eq!(decision_surface(DraftSurface::ResearchComposer), None);
    }

    #[test]
    fn save_never_proceeds_without_a_confirmed_result() {
        let pending = PendingExit {
            surface: DecisionSurface::TaskEdit { task: 1 },
            target: ExitTarget::Navigate(NavigationTarget::SettingsPage),
            error: None,
            notice: None,
            from_search: false,
        };
        assert_eq!(
            resolve_decision(&pending, ExitDecision::Save, SaveOutcome::Saved),
            DecisionOutcome::Proceed(ExitTarget::Navigate(NavigationTarget::SettingsPage))
        );
        assert_eq!(
            resolve_decision(
                &pending,
                ExitDecision::Save,
                SaveOutcome::Pending("Saving…".into())
            ),
            DecisionOutcome::Pending {
                message: "Saving…".into()
            },
            "a genuine in-flight save is neither rejected nor advanced"
        );
        for save in [
            SaveOutcome::Rejected("Add an instruction first.".into()),
            SaveOutcome::Unavailable("Workspace storage is unavailable.".into()),
        ] {
            match resolve_decision(&pending, ExitDecision::Save, save) {
                DecisionOutcome::Stay { error: Some(_) } => {}
                other => panic!("save without confirmation must stay, got {other:?}"),
            }
        }
        assert_eq!(
            resolve_decision(&pending, ExitDecision::Discard, SaveOutcome::Saved),
            DecisionOutcome::Proceed(ExitTarget::Navigate(NavigationTarget::SettingsPage))
        );
        assert_eq!(
            resolve_decision(&pending, ExitDecision::Stay, SaveOutcome::Saved),
            DecisionOutcome::Stay { error: None }
        );
    }

    #[test]
    fn action_labels_are_explicit_and_english() {
        assert_eq!(
            save_action_label(DecisionSurface::TaskEdit { task: 1 }),
            "Save changes and continue"
        );
        assert_eq!(
            save_action_label(DecisionSurface::PlanningRequest),
            "Save request and continue"
        );
        assert_eq!(discard_action_label(), "Discard and continue");
        assert_eq!(stay_action_label(), "Stay");
        for surface in [
            DecisionSurface::TaskEdit { task: 1 },
            DecisionSurface::PlanningRequest,
        ] {
            assert!(!decision_title(surface).is_empty());
            assert!(!decision_explanation(surface).is_empty());
            assert!(!blocking_message(surface).is_empty());
        }
        assert!(blocking_message(DecisionSurface::TaskEdit { task: 1 }).contains("task edit"));
    }
}
