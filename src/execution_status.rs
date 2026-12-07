//! Live execution status shared by the sidebar and list.
use crate::{
    batch::{BatchState, TodoBatch},
    domain::{Stage, Store},
    goal_steps::StepState,
    research::ResearchKind,
};

pub use planning_core::execution_status::ExecutionStatus;

/// GPUI presentation for the shared, process-free execution status.
pub trait ExecutionStatusUi {
    fn icon(self) -> gpui_kit::assets::IconName;
    fn status_dot(
        self,
        id: impl Into<gpui_kit::ElementId>,
        frame: f32,
        dot: f32,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement;
    fn compact_icon_view(
        self,
        id: impl Into<gpui_kit::ElementId>,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement;
    fn icon_view(
        self,
        id: impl Into<gpui_kit::ElementId>,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement;
    fn color(self, cx: &gpui_kit::App) -> u32;
}

impl ExecutionStatusUi for ExecutionStatus {
    fn icon(self) -> gpui_kit::assets::IconName {
        use gpui_kit::assets::IconName;
        match self {
            Self::Running | Self::Stage(Stage::InProgress) => IconName::CircleDot,
            Self::Stopping => IconName::Loader,
            Self::Queued => IconName::ListOrdered,
            Self::Retrying => IconName::RotateCw,
            Self::Waiting => IconName::Clock,
            Self::Paused => IconName::CirclePause,
            Self::Blocked => IconName::CircleAlert,
            Self::Done | Self::Stage(Stage::Done) => IconName::Check,
            Self::Approval | Self::Stage(Stage::Review) => IconName::ClipboardCheck,
            Self::Stage(Stage::Cancelled) => IconName::CircleX,
            _ => IconName::Circle,
        }
    }
    /// Shared colored dot indicator with ripple animation for active states.
    ///
    /// Used everywhere execution status is displayed (sidebar tree, task detail
    /// headers, step lists, recovery, automation runs, and attempt history) so
    /// status semantics stay visually uniform across the entire application.
    fn status_dot(
        self,
        id: impl Into<gpui_kit::ElementId>,
        frame_size: f32,
        dot_size: f32,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement {
        use gpui_kit::*;
        if !self.shows_dot() {
            return div().into_any_element();
        }
        let color = self.color(cx);
        let ripple_ms: Option<u64> = match self {
            Self::Running => Some(1500),
            Self::Retrying => Some(1100),
            Self::Stopping => Some(1800),
            _ => None,
        };
        let core = div().size(px(dot_size)).rounded_full().bg(rgb(color));
        let frame = div()
            .w(px(frame_size))
            .h(px(frame_size))
            .flex_shrink_0()
            .relative()
            .flex()
            .items_center()
            .justify_center();
        if let Some(duration_ms) = ripple_ms {
            let max_ring = (frame_size - 2.0).max(dot_size + 4.0);
            frame
                .with_animation(
                    id,
                    Animation::new(std::time::Duration::from_millis(duration_ms)).repeat_synced(),
                    move |element, phase| {
                        let ring_size = dot_size + (max_ring - dot_size) * phase;
                        let inset = (frame_size - ring_size) / 2.;
                        let fade = (1.0 - phase).powf(1.2);
                        let line = ((fade * 0.78) * 255.) as u32;
                        let wash = ((fade * 0.20) * 255.) as u32;
                        element
                            .child(
                                div()
                                    .absolute()
                                    .left(px(inset))
                                    .top(px(inset))
                                    .size(px(ring_size))
                                    .rounded_full()
                                    .bg(rgba((color << 8) | wash))
                                    .border_1()
                                    .border_color(rgba((color << 8) | line)),
                            )
                            .child(div().size(px(dot_size)).rounded_full().bg(rgb(color)))
                    },
                )
                .into_any_element()
        } else {
            frame.child(core).into_any_element()
        }
    }

    /// Compact dot variant for dense sidebar tree rows (16 px frame, 7 px dot).
    fn compact_icon_view(
        self,
        id: impl Into<gpui_kit::ElementId>,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement {
        self.status_dot(id, 16., 7., cx)
    }

    /// Standard dot indicator shared by headers, step lists, and run rows (20 px frame, 8 px dot).
    fn icon_view(
        self,
        id: impl Into<gpui_kit::ElementId>,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement {
        self.status_dot(id, 20., 8., cx)
    }
    fn color(self, cx: &gpui_kit::App) -> u32 {
        let p = crate::appearance::palette(cx);
        match self {
            Self::Running | Self::Retrying => p.warning,
            Self::Stopping => p.muted,
            Self::Blocked => p.danger,
            Self::Done => p.success,
            Self::Queued => p.accent,
            Self::Paused | Self::Approval => p.review,
            Self::Waiting | Self::Ready => p.muted,
            Self::Stage(stage) => crate::views::stage_color(stage, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Store, u64, Vec<u64>, TodoBatch) {
        let mut s = Store::empty();
        s.set_default_model("fixture/model".into());
        s.project_at_mut(0).unwrap().directory = std::env::temp_dir().to_string_lossy().into();
        let topic = s.create_topic(1, "Topic").unwrap();
        let goal = s
            .create_research_goal_in_topic("Goal".into(), "Scope".into(), 1, Some(topic))
            .unwrap();
        let ids = s.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#).unwrap();
        let batch = TodoBatch {
            project_id: 1,
            items: vec![goal],
            completed: 0,
            runs_completed: 0,
            state: BatchState::Running,
            run_ids: Default::default(),
            done_items: vec![],
            failed_items: vec![],
            failed_tasks: vec![],
        };
        (s, goal, ids, batch)
    }
    #[test]
    fn distinguishes_admission_dependencies_runs_retries_and_pause() {
        use ExecutionStatus::*;
        let (mut s, goal, ids, mut batch) = fixture();
        s.set_stage(goal, crate::domain::Stage::InProgress).unwrap();
        assert_eq!(s.execution_status(ids[0], None), Ready);
        assert_eq!(s.execution_status(ids[1], None), Waiting);
        assert_eq!(s.execution_status(goal, Some(&batch)), Queued);
        assert_eq!(s.execution_status(ids[0], Some(&batch)), Queued);
        assert_eq!(s.execution_status(ids[1], Some(&batch)), Waiting);
        let mut run = s.prepare_run(ids[0]).unwrap();
        run.status = "Queued".into();
        s.push_run(run);
        assert_eq!(s.execution_status(ids[0], None), Queued);
        s.run_at_mut(0).unwrap().status = "Running".into();
        assert_eq!(s.execution_status(goal, Some(&batch)), Running);
        batch.state = BatchState::Paused("Paused".into());
        assert_eq!(s.execution_status(ids[0], Some(&batch)), Running);
        assert_eq!(s.execution_status(ids[1], Some(&batch)), Paused);
        batch.state = BatchState::Running;
        s.run_at_mut(0).unwrap().status = "Queued".into();
        s.run_at_mut(0).unwrap().auto_retry_attempt = 1;
        assert_eq!(s.execution_status(goal, Some(&batch)), Retrying);
        s.run_at_mut(0).unwrap().status = "Failed".into();
        assert_eq!(s.execution_status(goal, Some(&batch)), Blocked);
        assert_eq!(
            s.execution_status(ids[1], Some(&batch)),
            Waiting,
            "a dependent step that never ran stays Waiting, not a second failure"
        );
        s.run_at_mut(0).unwrap().status = "Succeeded".into();
        s.run_at_mut(0).unwrap().output = "Verified result".into();
        s.task_mut(ids[0]).unwrap().stage = crate::domain::Stage::Done;
        assert_eq!(s.execution_status(ids[0], Some(&batch)), Done);
        assert_eq!(s.execution_status(ids[1], Some(&batch)), Queued);
    }
    #[test]
    fn future_topic_is_queued_without_any_run_records() {
        let (mut s, goal, ids, mut batch) = fixture();
        let first_topic = s.create_topic(1, "First").unwrap();
        let first = s
            .create_research_goal_in_topic(
                "First goal".into(),
                "Scope".into(),
                1,
                Some(first_topic),
            )
            .unwrap();
        batch.items.insert(0, first);
        assert_eq!(
            s.execution_status(goal, Some(&batch)),
            ExecutionStatus::Queued
        );
        assert_eq!(
            s.execution_status(ids[1], Some(&batch)),
            ExecutionStatus::Waiting
        );
        batch.failed_items.push(first);
        assert_eq!(
            s.execution_status(ids[1], Some(&batch)),
            ExecutionStatus::Waiting
        );
    }
}
