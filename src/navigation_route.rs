//! T12 typed navigation authority.
//!
//! S1 delivered this pure core. S2 stores `NavState` on `TaskApp` as the single
//! page-family identity and derives the legacy `Scope` projection read-only.
//! The module remains free of `TaskApp`, `Window`, `FocusHandle`, `InputState`,
//! `Storage` and runtime state. It owns route identity, the legal overlay stack,
//! bounded return frames and owner validation. The app adapter captures
//! scroll/focus, binds editor payloads and calls these mutators only from
//! explicit user commands.
//!
//! The type system removes mutually exclusive destinations. Referential
//! validity (a task/run still exists) is validated
//! atomically before any mutation, so a rejected command leaves the state
//! byte-for-byte unchanged.

// S2: `TaskApp` now stores this route as the single page-family authority;
// `Scope` is derived read-only. Selection/overlay payloads migrate later.

use std::collections::BTreeMap;

use crate::app::{AllStatus, Scope};
use crate::domain::Store;

pub(crate) type ProjectId = u64;
pub(crate) type TopicId = u64;
pub(crate) type TaskId = u64;
pub(crate) type RunId = u64;
pub(crate) type RequestId = u64;

/// Hard upper bound. The grammar below only admits shorter stacks; the bound
/// is a safety net, not the authorization rule.
pub(crate) const MAX_OVERLAY_DEPTH: usize = 6;
pub(crate) const MAX_RETURN_DEPTH: usize = 8;

/// The data scope a route projects into for sidebar/collection rendering.
/// Ordinary results are owned `ResearchResult` readers, and Market
/// research/Paused are their own routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DataScope {
    All,
    Project(ProjectId),
    Topic(TopicId),
    Archive,
    MarketResearch,
    Settings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResearchScope {
    All,
    Project(ProjectId),
    Topic(TopicId),
    Archive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsSection {
    General,
    Models,
    Publishing,
    About,
}

/// What owns a result page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResultOwner {
    /// An ordinary research task's report.
    Task(TaskId),
    /// A Goal report or one of its ordinary child-step reports. The goal is a
    /// TaskId; the selected run may belong to the goal itself or to a child.
    Goal { goal: TaskId },
    /// A pending/completed ordinary research-request plan.
    PlanningProgress { request: RequestId },
}

impl ResultOwner {
    /// Whether this owner can display the run under its ordinary/period/goal
    /// ownership rules. Used by the adapter to reject a stale selected run
    /// without making the explicit page unconstructible.
    pub(crate) fn allows_run(&self, store: &Store, run: &crate::domain::AgentRun) -> bool {
        validate_result_run(*self, run.id, store).is_ok()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResearchListPage {
    scope: ResearchScope,
    all_status: AllStatus,
    /// List-local filter text. Structural navigation clears it; Back restores
    /// the captured page value.
    query: String,
}

impl ResearchListPage {
    pub(crate) fn new(scope: ResearchScope, all_status: AllStatus) -> Self {
        Self {
            scope,
            all_status,
            query: String::new(),
        }
    }
    pub(crate) fn with_query(mut self, query: String) -> Self {
        self.query = query;
        self
    }
    pub(crate) fn scope(&self) -> &ResearchScope {
        &self.scope
    }
    pub(crate) fn all_status(&self) -> AllStatus {
        self.all_status
    }
    pub(crate) fn query(&self) -> &str {
        &self.query
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResearchTaskPage {
    task: TaskId,
    _panel: (),
    /// Page family the task was opened from. Kept private so the page remains a
    /// single identity while `scope()` still projects the structural base.
    base: Scope,
}

impl ResearchTaskPage {
    pub(crate) fn new(task: TaskId, base: Scope) -> Self {
        Self {
            task,
            _panel: (),
            base,
        }
    }
    pub(crate) fn task(&self) -> TaskId {
        self.task
    }
    pub(crate) fn base(&self) -> &Scope {
        &self.base
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResultSelection {
    run: Option<RunId>,
}

impl ResultSelection {
    pub(crate) fn empty() -> Self {
        Self { run: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResearchResultPage {
    owner: ResultOwner,
    selection: ResultSelection,
}

impl ResearchResultPage {
    pub(crate) fn new(owner: ResultOwner, selection: ResultSelection) -> Self {
        Self { owner, selection }
    }
    pub(crate) fn owner(&self) -> ResultOwner {
        self.owner
    }
    pub(crate) fn run(&self) -> Option<RunId> {
        self.selection.run
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SettingsPage {
    tab: SettingsSection,
}

impl SettingsPage {
    pub(crate) fn new(tab: SettingsSection) -> Self {
        Self { tab }
    }
    pub(crate) fn tab(&self) -> SettingsSection {
        self.tab
    }
}


/// The persistent page. Exactly one variant is the destination.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Route {
    ResearchList(ResearchListPage),
    ResearchTask(ResearchTaskPage),
    ResearchResult(ResearchResultPage),
    MarketResearch,
    Settings(SettingsPage),
}

impl Route {
    pub(crate) fn research_list(scope: ResearchScope, all_status: AllStatus) -> Self {
        Self::ResearchList(ResearchListPage::new(scope, all_status))
    }
    pub(crate) fn with_research_query(self, query: String) -> Self {
        match self {
            Self::ResearchList(page) => Self::ResearchList(page.with_query(query)),
            other => other,
        }
    }
    pub(crate) fn research_task(task: TaskId) -> Self {
        Self::ResearchTask(ResearchTaskPage::new(task, Scope::All))
    }
    pub(crate) fn research_task_from(task: TaskId, base: Scope) -> Self {
        Self::ResearchTask(ResearchTaskPage::new(task, base))
    }
    pub(crate) fn research_result(owner: ResultOwner, run: Option<RunId>) -> Self {
        Self::ResearchResult(ResearchResultPage::new(owner, ResultSelection { run }))
    }

    /// Projection used by sidebar/collection code during migration. It is
    /// derived, read-only and never stored beside the route.
    pub(crate) fn data_scope(&self, store: &Store) -> DataScope {
        match self {
            Self::ResearchList(page) => match page.scope() {
                ResearchScope::All => DataScope::All,
                ResearchScope::Project(id) => DataScope::Project(*id),
                ResearchScope::Topic(id) => DataScope::Topic(*id),
                ResearchScope::Archive => DataScope::Archive,
            },
            Self::ResearchTask(page) => match page.base() {
                Scope::All => DataScope::All,
                Scope::Project(id) => DataScope::Project(*id),
                Scope::Topic(id) => DataScope::Topic(*id),
                Scope::Archive => DataScope::Archive,
                Scope::Research => DataScope::MarketResearch,
                Scope::Settings => DataScope::Settings,
            },
            Self::ResearchResult(page) => match page.owner() {
                ResultOwner::Task(task) | ResultOwner::Goal { goal: task } => store
                    .task(task)
                    .map(|task| DataScope::Project(task.project_id))
                    .unwrap_or(DataScope::All),
                ResultOwner::PlanningProgress { request } => store
                    .research_requests()
                    .iter()
                    .find(|value| value.id == request)
                    .map(|request| DataScope::Project(request.project_id))
                    .unwrap_or(DataScope::All),
            },
            Self::MarketResearch => DataScope::MarketResearch,
            Self::Settings(_) => DataScope::Settings,
        }
    }

    pub(crate) fn task(&self) -> Option<TaskId> {
        match self {
            Self::ResearchTask(page) => Some(page.task()),
            Self::ResearchResult(page) => match page.owner() {
                ResultOwner::Task(task) | ResultOwner::Goal { goal: task } => Some(task),
                _ => None,
            },
            _ => None,
        }
    }

    /// Build the typed route for one legacy page-family `Scope`. This is the
    /// S2 migration seam: `Scope` remains the projection vocabulary for the
    /// sidebar/collection code, but it is no longer stored.
    ///
    /// The route this returns may still be rejected by `NavState::new` when an
    /// owner has disappeared (deleted project/topic); callers fall back to a
    /// valid route rather than keeping a contradictory page.
    pub(crate) fn for_scope(scope: &Scope, all_status: AllStatus) -> Route {
        use ResearchScope::*;
        match scope {
            Scope::All => Self::research_list(All, all_status),
            Scope::Project(id) => Self::research_list(Project(*id), all_status),
            Scope::Topic(id) => Self::research_list(Topic(*id), all_status),
            Scope::Archive => Self::research_list(Archive, all_status),
            Scope::Research => Self::MarketResearch,
            Scope::Settings => Self::Settings(SettingsPage::new(SettingsSection::General)),
        }
    }

    /// Read-only projection used by the still-migrating selection/overlay code.
    /// The typed route is the authority; this never gets stored beside it.
    pub(crate) fn legacy_scope(&self, store: &Store) -> Scope {
        match self {
            Self::ResearchList(page) => research_scope_legacy(page.scope()),
            Self::ResearchTask(page) => page.base().clone(),
            Self::ResearchResult(page) => match page.owner() {
                ResultOwner::Task(task) | ResultOwner::Goal { goal: task } => {
                    legacy_scope_for_task(store, task)
                }
                ResultOwner::PlanningProgress { request } => store
                    .research_requests()
                    .iter()
                    .find(|value| value.id == request)
                    .map(|request| Scope::Project(request.project_id))
                    .unwrap_or(Scope::All),
            },
            Self::MarketResearch => Scope::Research,
            Self::Settings(_) => Scope::Settings,
        }
    }
}

fn research_scope_legacy(scope: &ResearchScope) -> Scope {
    match scope {
        ResearchScope::All => Scope::All,
        ResearchScope::Project(id) => Scope::Project(*id),
        ResearchScope::Topic(id) => Scope::Topic(*id),
        ResearchScope::Archive => Scope::Archive,
    }
}

fn legacy_scope_for_task(store: &Store, task: TaskId) -> Scope {
    store
        .task(task)
        .map(|task| Scope::Project(task.project_id))
        .unwrap_or(Scope::All)
}

/// A modal/editor surface. Page identity is not stored here; the overlay stack
/// is ordered bottom -> top and only the top is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditorTarget {
    Task(TaskId),
    PlanningRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overlay {
    Search,
    PlanningComposer,
    TaskEditor {
        task: TaskId,
    },
    PlanningAttempt {
        run: RunId,
        from_settings: bool,
    },
    ResearchImpactReview {
        task: TaskId,
    },
    PreviousVersions {
        task: TaskId,
        run: Option<RunId>,
    },
    ProjectRename {
        project: ProjectId,
    },
    TopicEditor {
        project: ProjectId,
        topic: Option<TopicId>,
    },
    TopicMove {
        topic: TopicId,
    },
    FolderDialog {
        project: ProjectId,
    },
    NewProject,
    DraftDecision {
        editor: EditorTarget,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayKind {
    Search,
    PlanningComposer,
    TaskEditor,
    PlanningAttempt,
    ResearchImpactReview,
    PreviousVersions,
    ProjectRename,
    TopicEditor,
    TopicMove,
    FolderDialog,
    NewProject,
    DraftDecision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayClass {
    /// A task editor or planning composer (a dirty-capable editor).
    Editor,
    /// A view/config/small editor root. Cannot coexist with another root.
    Content,
    /// T21 save impact confirmation, a child of the task editor or decision.
    Impact,
    /// The T10 save/discard/stay decision.
    Decision,
    Search,
}

impl Overlay {
    pub(crate) fn kind(&self) -> OverlayKind {
        match self {
            Self::Search => OverlayKind::Search,
            Self::PlanningComposer => OverlayKind::PlanningComposer,
            Self::TaskEditor { .. } => OverlayKind::TaskEditor,
            Self::PlanningAttempt { .. } => OverlayKind::PlanningAttempt,
            Self::ResearchImpactReview { .. } => OverlayKind::ResearchImpactReview,
            Self::PreviousVersions { .. } => OverlayKind::PreviousVersions,
            Self::ProjectRename { .. } => OverlayKind::ProjectRename,
            Self::TopicEditor { .. } => OverlayKind::TopicEditor,
            Self::TopicMove { .. } => OverlayKind::TopicMove,
            Self::FolderDialog { .. } => OverlayKind::FolderDialog,
            Self::NewProject => OverlayKind::NewProject,
            Self::DraftDecision { .. } => OverlayKind::DraftDecision,
        }
    }

    pub(crate) fn class(&self) -> OverlayClass {
        match self {
            Self::Search => OverlayClass::Search,
            Self::TaskEditor { .. } | Self::PlanningComposer => OverlayClass::Editor,
            Self::ResearchImpactReview { .. } => OverlayClass::Impact,
            Self::DraftDecision { .. } => OverlayClass::Decision,
            _ => OverlayClass::Content,
        }
    }

    pub(crate) fn task(&self) -> Option<TaskId> {
        match self {
            Self::TaskEditor { task } | Self::ResearchImpactReview { task } => Some(*task),
            Self::PreviousVersions { task, .. } => Some(*task),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskSurface {
    Detail,
    Result { run: Option<RunId> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecentSurface {
    Task,
    Result,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnterMode {
    /// Persistent navigator entries: clear returns and all overlays.
    Structural,
    /// A user drill-down: capture the caller and close overlays it replaces.
    DrillDown,
    /// Same-section update (tab/filter/panel): no return and no close.
    Replace,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Destination {
    Route(Route),
    Overlay(Overlay),
    TaskOutcome {
        task: TaskId,
        surface: TaskSurface,
    },
    Recent {
        task: TaskId,
        surface: RecentSurface,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ScrollKey {
    TaskList,
    Topic,
    TaskDetail,
    Settings,
    Result,
    Dialog,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ScrollBookmark {
    entries: BTreeMap<ScrollKey, (f32, f32)>,
}

impl ScrollBookmark {
    pub(crate) fn set(&mut self, key: ScrollKey, x: f32, y: f32) {
        self.entries.insert(key, (x, y));
    }
    pub(crate) fn get(&self, key: ScrollKey) -> Option<(f32, f32)> {
        self.entries.get(&key).copied()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResultFallback {
    pub project: Option<ProjectId>,
    pub topic: Option<TopicId>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReturnFrame {
    pub route: Route,
    pub overlays: Vec<Overlay>,
    pub scroll: ScrollBookmark,
    /// Captured at push time for a deleted selected run. It never lives on the
    /// live result page and cannot become a second navigation authority.
    pub result_fallback: Option<ResultFallback>,
    /// Page-local filters that are not part of the route identity yet.
    pub page: PageState,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PageState {
    pub query: String,
    pub all_status: AllStatus,
    pub history_limit: usize,
    pub settings_tab: SettingsSection,
}

impl Default for PageState {
    fn default() -> Self {
        Self {
            query: String::new(),
            all_status: AllStatus::All,
            history_limit: 20,
            settings_tab: SettingsSection::General,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ReturnStack {
    frames: Vec<ReturnFrame>,
}

impl ReturnStack {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn len(&self) -> usize {
        self.frames.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
    pub(crate) fn last(&self) -> Option<&ReturnFrame> {
        self.frames.last()
    }
    pub(crate) fn clear(&mut self) {
        self.frames.clear();
    }
    pub(crate) fn record(&mut self, frame: ReturnFrame) {
        if self.frames.last() == Some(&frame) {
            return;
        }
        self.frames.push(frame);
        if self.frames.len() > MAX_RETURN_DEPTH {
            let excess = self.frames.len() - MAX_RETURN_DEPTH;
            self.frames.drain(0..excess);
        }
    }
    fn pop(&mut self) -> Option<ReturnFrame> {
        self.frames.pop()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingKind {
    /// A T21 impact review must be confirmed before the save may proceed.
    ImpactReview { task: TaskId },
    /// The write is queued/awaiting a durable acknowledgement. Not Saved.
    Durability,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Confirmation {
    Confirmed,
    Pending(PendingKind),
    Rejected(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum NavEffect {
    Entered { captured_return: bool },
    Back { restored: Restored },
    Closed { overlay: Overlay },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Restored {
    pub frame: ReturnFrame,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ConfirmationStep {
    Advanced(NavEffect),
    Pending(PendingKind),
    Rejected(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum NavCommand {
    Enter { dest: Destination, mode: EnterMode },
    Back,
    CloseTop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackAvailability {
    Enabled,
    NoDestination,
    BlockedByOverlay,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavReject {
    NoDestination,
    BlockedByOverlay,
    InvalidStack,
    DuplicateOverlay,
    MissingOwner { kind: &'static str, id: u64 },
    InvalidOwnership { reason: &'static str },
    InvalidRoute,
}

impl NavReject {
    fn missing(kind: &'static str, id: u64) -> Self {
        Self::MissingOwner { kind, id }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NavState {
    route: Route,
    overlays: Vec<Overlay>,
    returns: ReturnStack,
    recent_surfaces: BTreeMap<TaskId, RecentSurface>,
}

impl NavState {
    /// Checked construction. A route whose owner no longer exists is rejected;
    /// callers cannot create an invalid initial state through the public API.
    pub(crate) fn new(store: &Store, route: Route) -> Result<Self, NavReject> {
        validate_route(&route, store)?;
        Ok(Self {
            route,
            overlays: Vec::new(),
            returns: ReturnStack::new(),
            recent_surfaces: BTreeMap::new(),
        })
    }

    pub(crate) fn route(&self) -> &Route {
        &self.route
    }

    /// Replace the page identity without inventing a return frame. Used by S2
    /// scope transitions and same-family page updates while selection/overlay
    /// payloads are still owned by the legacy fields. Validation is atomic: a
    /// missing owner or an overlay that no longer matches the new base leaves
    /// the previous state unchanged.
    pub(crate) fn replace_route(&mut self, store: &Store, route: Route) -> Result<(), NavReject> {
        let mut candidate = self.clone();
        candidate.route = route;
        candidate.validate(store)?;
        *self = candidate;
        Ok(())
    }

    /// Install a known-safe fallback page. Return frames are kept so Back can
    /// still restore a valid prior page; only overlays that cannot belong to the
    /// fallback base are dismissed (a rejected destination reports separately).
    pub(crate) fn reset_route_for_fallback(&mut self, route: Route) {
        self.route = route;
        self.overlays.clear();
    }
    pub(crate) fn overlays(&self) -> &[Overlay] {
        &self.overlays
    }
    pub(crate) fn overlay(&self, kind: OverlayKind) -> Option<Overlay> {
        self.overlays
            .iter()
            .copied()
            .find(|overlay| overlay.kind() == kind)
    }
    pub(crate) fn clear_overlays(&mut self) {
        self.overlays.clear();
    }
    /// Remove one overlay by kind while preserving the rest of the stack.
    /// Atomic: a stack that would become invalid leaves the state unchanged.
    pub(crate) fn remove_overlay(
        &mut self,
        store: &Store,
        kind: OverlayKind,
    ) -> Result<Option<Overlay>, NavReject> {
        let Some(index) = self
            .overlays
            .iter()
            .position(|overlay| overlay.kind() == kind)
        else {
            return Ok(None);
        };
        let mut candidate = self.clone();
        let removed = candidate.overlays.remove(index);
        candidate.validate(store)?;
        *self = candidate;
        Ok(Some(removed))
    }
    pub(crate) fn top_overlay(&self) -> Option<Overlay> {
        self.overlays.last().copied()
    }
    pub(crate) fn returns(&self) -> &ReturnStack {
        &self.returns
    }
    pub(crate) fn record_return(&mut self, frame: ReturnFrame) {
        self.returns.record(frame);
    }
    pub(crate) fn clear_returns(&mut self) {
        self.returns.clear();
    }
    pub(crate) fn data_scope(&self, store: &Store) -> DataScope {
        self.route.data_scope(store)
    }
    pub(crate) fn task(&self) -> Option<TaskId> {
        self.route.task()
    }

    /// The only destination mutator. A rejected command leaves `self`
    /// unchanged; tests assert equality against the pre-command snapshot.
    pub(crate) fn enter(
        &mut self,
        store: &Store,
        dest: Destination,
        mode: EnterMode,
        scroll: ScrollBookmark,
    ) -> Result<NavEffect, NavReject> {
        let mut candidate = self.clone();
        let captured = candidate.apply_destination(store, dest, mode, scroll)?;
        candidate.validate(store)?;
        *self = candidate;
        Ok(NavEffect::Entered {
            captured_return: captured,
        })
    }

    fn apply_destination(
        &mut self,
        store: &Store,
        dest: Destination,
        mode: EnterMode,
        scroll: ScrollBookmark,
    ) -> Result<bool, NavReject> {
        match dest {
            Destination::Route(route) => {
                validate_route(&route, store)?;
                let captured = self.begin_destination(mode, scroll, None);
                self.route = route;
                Ok(captured)
            }
            Destination::TaskOutcome { task, surface } => {
                let route = route_for_task_surface(store, task, surface)?;
                let captured = self.begin_destination(mode, scroll, None);
                self.route = route;
                Ok(captured)
            }
            Destination::Recent { task, surface } => {
                let route = route_for_recent(store, task, surface)?;
                let captured = self.begin_destination(mode, scroll, None);
                self.route = route;
                Ok(captured)
            }
            Destination::Overlay(overlay) => {
                self.push_overlay_internal(store, overlay)?;
                Ok(false)
            }
        }
    }

    fn begin_destination(
        &mut self,
        mode: EnterMode,
        scroll: ScrollBookmark,
        result_fallback: Option<ResultFallback>,
    ) -> bool {
        match mode {
            EnterMode::Structural => {
                self.overlays.clear();
                self.returns.clear();
                false
            }
            EnterMode::DrillDown => {
                let frame = ReturnFrame {
                    route: self.route.clone(),
                    overlays: self.overlays.clone(),
                    scroll,
                    result_fallback,
                    page: PageState::default(),
                };
                self.returns.record(frame);
                self.overlays.clear();
                true
            }
            EnterMode::Replace => false,
        }
    }

    pub(crate) fn push_overlay(
        &mut self,
        store: &Store,
        overlay: Overlay,
    ) -> Result<(), NavReject> {
        let mut candidate = self.clone();
        candidate.push_overlay_internal(store, overlay)?;
        candidate.validate(store)?;
        *self = candidate;
        Ok(())
    }

    fn push_overlay_internal(&mut self, store: &Store, overlay: Overlay) -> Result<(), NavReject> {
        if self
            .overlays
            .iter()
            .any(|existing| existing.kind() == overlay.kind())
        {
            return Err(NavReject::DuplicateOverlay);
        }
        let mut next = self.overlays.clone();
        next.push(overlay);
        validate_overlay_stack(&self.route, &next)?;
        validate_overlay_owners(&next, store)?;
        self.overlays = next;
        Ok(())
    }

    /// Atomically close any settings/period overlay and open one planning
    /// attempt over the current route. A stale or non-planning run is rejected
    /// without changing the current route, overlays or draft.
    pub(crate) fn with_planning_attempt(
        &self,
        store: &Store,
        run: RunId,
        from_settings: bool,
    ) -> Result<Self, NavReject> {
        let value = store
            .runs()
            .iter()
            .find(|value| value.id == run)
            .ok_or_else(|| NavReject::missing("run", run))?;
        if value.planning_owner.is_none() {
            return Err(NavReject::InvalidOwnership {
                reason: "run is not a planning attempt",
            });
        }
        let mut candidate = self.clone();
        candidate.push_overlay_internal(store, Overlay::PlanningAttempt { run, from_settings })?;
        Ok(candidate)
    }

    pub(crate) fn close_top(&mut self, store: &Store) -> Result<NavEffect, NavReject> {
        let mut candidate = self.clone();
        let overlay = candidate.overlays.pop().ok_or(NavReject::NoDestination)?;
        candidate.validate(store)?;
        *self = candidate;
        Ok(NavEffect::Closed { overlay })
    }

    pub(crate) fn back_availability(&self, store: &Store) -> BackAvailability {
        if !self.overlays.is_empty() {
            return BackAvailability::BlockedByOverlay;
        }
        if !self.returns.is_empty() || structural_parent(&self.route, store).is_some() {
            BackAvailability::Enabled
        } else {
            BackAvailability::NoDestination
        }
    }

    /// Pop one return frame, or use the structural parent when no frame
    /// exists. A frame whose owner disappeared is normalized, never replayed as
    /// a blank/not-found page.
    pub(crate) fn back(&mut self, store: &Store) -> Result<NavEffect, NavReject> {
        if !self.overlays.is_empty() {
            return Err(NavReject::BlockedByOverlay);
        }
        let mut candidate = self.clone();
        if let Some(frame) = candidate.returns.pop() {
            let restored = validate_frame(frame, store);
            candidate.route = restored.frame.route.clone();
            candidate.overlays = restored.frame.overlays.clone();
            candidate.validate(store)?;
            let frame = restored.frame;
            *self = candidate;
            return Ok(NavEffect::Back {
                restored: Restored {
                    frame,
                    notice: restored.notice,
                },
            });
        }
        let Some(parent) = structural_parent(&candidate.route, store) else {
            return Err(NavReject::NoDestination);
        };
        candidate.route = parent;
        candidate.overlays.clear();
        candidate.returns.clear();
        candidate.validate(store)?;
        let frame = ReturnFrame {
            route: candidate.route.clone(),
            overlays: vec![],
            scroll: ScrollBookmark::default(),
            result_fallback: None,
            page: PageState::default(),
        };
        *self = candidate;
        Ok(NavEffect::Back {
            restored: Restored {
                frame,
                notice: None,
            },
        })
    }

    /// Apply a save/discard/impact outcome. Only `Confirmed` advances the
    /// route/overlay state. `PendingImpact` opens the T21 child above the
    /// decision/editor; `PendingDurability` is explicitly not Saved.
    pub(crate) fn apply_confirmation(
        &mut self,
        confirmation: Confirmation,
        command: NavCommand,
        store: &Store,
        scroll: ScrollBookmark,
    ) -> ConfirmationStep {
        match confirmation {
            Confirmation::Rejected(message) => ConfirmationStep::Rejected(message),
            Confirmation::Pending(PendingKind::Durability) => {
                ConfirmationStep::Pending(PendingKind::Durability)
            }
            Confirmation::Pending(PendingKind::ImpactReview { task }) => {
                let mut candidate = self.clone();
                let pushed = candidate
                    .push_overlay_internal(store, Overlay::ResearchImpactReview { task })
                    .and_then(|_| candidate.validate(store));
                match pushed {
                    Ok(()) => {
                        *self = candidate;
                        ConfirmationStep::Pending(PendingKind::ImpactReview { task })
                    }
                    Err(reject) => ConfirmationStep::Rejected(format!("{reject:?}")),
                }
            }
            Confirmation::Confirmed => {
                let mut candidate = self.clone();
                if matches!(command, NavCommand::CloseTop) {
                    // Save-and-close is a completed flow, not an empty-stack
                    // error. Remove exactly the editor/decision/impact flow;
                    // leave an unrelated Search (and any future approved
                    // sibling surface) alone.
                    if let Some(overlay) = candidate.take_completed_flow() {
                        return match candidate.validate(store) {
                            Ok(()) => {
                                *self = candidate;
                                ConfirmationStep::Advanced(NavEffect::Closed { overlay })
                            }
                            Err(reject) => ConfirmationStep::Rejected(format!("{reject:?}")),
                        };
                    }
                } else {
                    candidate.take_completed_flow();
                }
                match candidate.execute(command, store, scroll) {
                    Ok(effect) => {
                        *self = candidate;
                        ConfirmationStep::Advanced(effect)
                    }
                    Err(reject) => ConfirmationStep::Rejected(format!("{reject:?}")),
                }
            }
        }
    }

    /// Remove exactly the completed editor/decision/impact flow. Search and
    /// other unrelated overlays are preserved; no parent is popped. Returns the
    /// topmost removed overlay so a confirmed Close/Escape can report success.
    fn take_completed_flow(&mut self) -> Option<Overlay> {
        let target = self
            .overlays
            .iter()
            .rev()
            .find_map(|overlay| match overlay {
                Overlay::DraftDecision { editor } => Some(*editor),
                _ => None,
            })
            .or_else(|| {
                self.overlays.last().and_then(|overlay| match overlay {
                    Overlay::TaskEditor { task } => Some(EditorTarget::Task(*task)),
                    Overlay::PlanningComposer => Some(EditorTarget::PlanningRequest),
                    _ => None,
                })
            })?;
        let mut removed = None;
        let mut index = 0;
        while index < self.overlays.len() {
            let overlay = self.overlays[index];
            let is_flow = matches!(
                overlay.class(),
                OverlayClass::Decision | OverlayClass::Impact
            ) || match (target, overlay) {
                (EditorTarget::Task(task), Overlay::TaskEditor { task: editor }) => task == editor,
                (EditorTarget::PlanningRequest, Overlay::PlanningComposer) => true,
                _ => false,
            };
            if is_flow {
                removed = Some(self.overlays.remove(index));
            } else {
                index += 1;
            }
        }
        removed
    }

    pub(crate) fn execute(
        &mut self,
        command: NavCommand,
        store: &Store,
        scroll: ScrollBookmark,
    ) -> Result<NavEffect, NavReject> {
        match command {
            NavCommand::Enter { dest, mode } => self.enter(store, dest, mode, scroll),
            NavCommand::Back => self.back(store),
            NavCommand::CloseTop => self.close_top(store),
        }
    }

    pub(crate) fn set_research_query(&mut self, query: String) -> Result<(), NavReject> {
        match &mut self.route {
            Route::ResearchList(page) => {
                page.query = query;
                Ok(())
            }
            _ => Err(NavReject::InvalidRoute),
        }
    }

    pub(crate) fn set_settings_tab(&mut self, tab: SettingsSection) -> Result<(), NavReject> {
        match &mut self.route {
            Route::Settings(page) => {
                page.tab = tab;
                Ok(())
            }
            _ => Err(NavReject::InvalidRoute),
        }
    }

    fn validate(&self, store: &Store) -> Result<(), NavReject> {
        validate_route(&self.route, store)?;
        validate_overlay_stack(&self.route, &self.overlays)?;
        validate_overlay_owners(&self.overlays, store)
    }
}

fn route_for_task_surface(
    store: &Store,
    task: TaskId,
    surface: TaskSurface,
) -> Result<Route, NavReject> {
    let definition = store
        .task(task)
        .ok_or_else(|| NavReject::missing("task", task))?;
    match surface {
        TaskSurface::Detail => Ok(Route::research_task(task)),
        TaskSurface::Result { run } => {
            let owner = result_owner_for_task(store, task)?;
            let route = Route::research_result(owner, run);
            validate_route(&route, store)?;
            let _ = definition;
            Ok(route)
        }
    }
}

fn route_for_recent(
    store: &Store,
    task: TaskId,
    surface: RecentSurface,
) -> Result<Route, NavReject> {
    match surface {
        RecentSurface::Task => route_for_task_surface(store, task, TaskSurface::Detail),
        RecentSurface::Result => {
            let run = store.research_result(task).map(|run| run.id).or_else(|| {
                store
                    .runs()
                    .iter()
                    .rev()
                    .find(|run| run.task_id == task && run.project_plan.is_none())
                    .map(|run| run.id)
            });
            route_for_task_surface(store, task, TaskSurface::Result { run })
        }
    }
}

fn result_owner_for_task(store: &Store, task: TaskId) -> Result<ResultOwner, NavReject> {
    store
        .task(task)
        .ok_or_else(|| NavReject::missing("task", task))?;
    Ok(ResultOwner::Task(task))
}

fn validate_route(route: &Route, store: &Store) -> Result<(), NavReject> {
    match route {
        Route::ResearchList(page) => match page.scope() {
            ResearchScope::Project(id) if !store.projects().iter().any(|p| p.id == *id) => {
                Err(NavReject::missing("project", *id))
            }
            ResearchScope::Topic(id) if !store.topics().iter().any(|t| t.id == *id) => {
                Err(NavReject::missing("topic", *id))
            }
            _ => Ok(()),
        },
        Route::ResearchTask(page) => {
            match page.base() {
                Scope::Project(id) if !store.projects().iter().any(|p| p.id == *id) => {
                    return Err(NavReject::missing("project", *id));
                }
                Scope::Topic(id) if !store.topics().iter().any(|t| t.id == *id) => {
                    return Err(NavReject::missing("topic", *id));
                }
                _ => {}
            }
            if store.task(page.task()).is_none() {
                Err(NavReject::missing("task", page.task()))
            } else {
                Ok(())
            }
        }
        Route::ResearchResult(page) => validate_result_page(page, store),
        Route::MarketResearch => Ok(()),
        Route::Settings(_) => Ok(()),
    }
}

fn validate_result_page(page: &ResearchResultPage, store: &Store) -> Result<(), NavReject> {
    validate_result_owner(page.owner(), store)?;
    if let Some(run) = page.run() {
        validate_result_run(page.owner(), run, store)?;
    }
    Ok(())
}

fn validate_result_owner(owner: ResultOwner, store: &Store) -> Result<(), NavReject> {
    match owner {
        ResultOwner::Task(task) | ResultOwner::Goal { goal: task } => {
            store
                .task(task)
                .ok_or_else(|| NavReject::missing("task", task))?;
            Ok(())
        }
        ResultOwner::PlanningProgress { request } => {
            store
                .research_requests()
                .iter()
                .find(|value| value.id == request)
                .ok_or_else(|| NavReject::missing("request", request))?;
            Ok(())
        }
    }
}

fn validate_result_run(owner: ResultOwner, run: RunId, store: &Store) -> Result<(), NavReject> {
    let value = store
        .runs()
        .iter()
        .find(|value| value.id == run)
        .ok_or_else(|| NavReject::missing("run", run))?;
    match owner {
        ResultOwner::Task(task) => {
            if value.task_id != task {
                return Err(NavReject::InvalidOwnership {
                    reason: "run belongs to another task",
                });
            }
            Ok(())
        }
        ResultOwner::Goal { goal } => {
            if value.task_id != goal && store.owning_research_goal(value.task_id) != Some(goal) {
                return Err(NavReject::InvalidOwnership {
                    reason: "run does not belong to the named goal",
                });
            }
            Ok(())
        }
        ResultOwner::PlanningProgress { request } => {
            if store.request_for_run(value.id).map(|value| value.id) != Some(request) {
                return Err(NavReject::InvalidOwnership {
                    reason: "run is not the named request planning attempt",
                });
            }
            Ok(())
        }
    }
}

fn validate_overlay_stack(base: &Route, overlays: &[Overlay]) -> Result<(), NavReject> {
    if overlays.len() > MAX_OVERLAY_DEPTH {
        return Err(NavReject::InvalidStack);
    }
    let mut search = 0usize;
    let mut roots = 0usize;
    let mut decisions = 0usize;
    let mut impacts = 0usize;
    let mut decision: Option<EditorTarget> = None;
    let mut root_task: Option<TaskId> = None;
    let mut root_kind: Option<OverlayKind> = None;
    let mut first_root_index = None;

    for (index, overlay) in overlays.iter().enumerate() {
        match overlay.class() {
            OverlayClass::Search => search += 1,
            OverlayClass::Editor | OverlayClass::Content => {
                roots += 1;
                first_root_index.get_or_insert(index);
                root_kind = Some(overlay.kind());
                root_task = overlay.task();
            }
            OverlayClass::Decision => {
                decisions += 1;
                decision = match overlay {
                    Overlay::DraftDecision { editor } => Some(*editor),
                    _ => unreachable!(),
                };
            }
            OverlayClass::Impact => impacts += 1,
        }
    }
    if search > 1 || roots > 1 || decisions > 1 || impacts > 1 {
        return Err(NavReject::InvalidStack);
    }
    if let Some(index) = first_root_index {
        if index != 0 {
            // A root cannot open above Search; Search is a child of a page or
            // an existing modal, not a base for an editor.
            return Err(NavReject::InvalidStack);
        }
    }

    // Decision targets must match the underlying editor.
    if let Some(target) = decision {
        match target {
            EditorTarget::Task(task) => {
                if root_kind != Some(OverlayKind::TaskEditor) || root_task != Some(task) {
                    return Err(NavReject::InvalidStack);
                }
            }
            EditorTarget::PlanningRequest => {
                if root_kind != Some(OverlayKind::PlanningComposer) {
                    return Err(NavReject::InvalidStack);
                }
            }
        }
    }

    // T21 impact review is a save child of the task editor (optionally through
    // the decision that initiated Save), never a standalone modal.
    if impacts > 0 {
        if root_kind != Some(OverlayKind::TaskEditor) {
            return Err(NavReject::InvalidStack);
        }
        let impact_task = overlays.iter().find_map(|overlay| match overlay {
            Overlay::ResearchImpactReview { task } => Some(*task),
            _ => None,
        });
        if impact_task != root_task {
            return Err(NavReject::InvalidStack);
        }
        if let Some(target) = decision
            && !matches!(target, EditorTarget::Task(_))
        {
            return Err(NavReject::InvalidStack);
        }
        if let Some(target) = decision
            && root_task != target.task()
        {
            return Err(NavReject::InvalidStack);
        }
        if let Some(target) = decision
            && impact_task != target.task()
        {
            return Err(NavReject::InvalidStack);
        }
    }

    // Decision and impact ordering: decision, if present, is below impact.
    if decisions > 0 && impacts > 0 {
        let decision_index = overlays
            .iter()
            .position(|overlay| overlay.class() == OverlayClass::Decision)
            .unwrap();
        let impact_index = overlays
            .iter()
            .position(|overlay| overlay.class() == OverlayClass::Impact)
            .unwrap();
        if decision_index > impact_index {
            return Err(NavReject::InvalidStack);
        }
    }

    // Content roots are view/config surfaces and cannot carry a decision or
    // impact child. Previous versions is view-only and cannot coexist with an
    // editor/content root beyond Search.
    if let Some(kind) = root_kind {
        let view_only = matches!(
            kind,
            OverlayKind::PlanningAttempt
                | OverlayKind::PreviousVersions
                | OverlayKind::ProjectRename
                | OverlayKind::TopicEditor
                | OverlayKind::TopicMove
                | OverlayKind::FolderDialog
                | OverlayKind::NewProject
        );
        if view_only && (decisions > 0 || impacts > 0) {
            return Err(NavReject::InvalidStack);
        }
    }

    // Base compatibility for roots that name an owner.
    for overlay in overlays {
        validate_overlay_base(base, *overlay)?;
    }
    Ok(())
}

impl EditorTarget {
    fn task(self) -> Option<TaskId> {
        match self {
            Self::Task(task) => Some(task),
            _ => None,
        }
    }
}

fn validate_overlay_base(base: &Route, overlay: Overlay) -> Result<(), NavReject> {
    match overlay {
        Overlay::TaskEditor { .. } => Ok(()),
        Overlay::PlanningAttempt { .. } => Ok(()),
        Overlay::PreviousVersions { task, .. } => match base {
            Route::ResearchTask(page) if page.task() == task => Ok(()),
            Route::ResearchResult(page) => match page.owner() {
                ResultOwner::Task(owner) if owner == task => Ok(()),
                ResultOwner::Goal { goal: owner } if owner == task => Ok(()),
                _ => Err(NavReject::InvalidStack),
            },
            _ => Err(NavReject::InvalidStack),
        },
        Overlay::ResearchImpactReview { .. } => Ok(()),
        Overlay::DraftDecision { .. } => Ok(()),
        Overlay::Search
        | Overlay::PlanningComposer
        | Overlay::ProjectRename { .. }
        | Overlay::TopicEditor { .. }
        | Overlay::TopicMove { .. }
        | Overlay::FolderDialog { .. }
        | Overlay::NewProject => Ok(()),
    }
}

fn validate_overlay_owners(overlays: &[Overlay], store: &Store) -> Result<(), NavReject> {
    for overlay in overlays {
        match overlay {
            Overlay::TaskEditor { task } | Overlay::ResearchImpactReview { task } => {
                if store.task(*task).is_none() {
                    return Err(NavReject::missing("task", *task));
                }
            }
            Overlay::PlanningAttempt { run, .. } => {
                store
                    .runs()
                    .iter()
                    .find(|value| value.id == *run)
                    .ok_or_else(|| NavReject::missing("run", *run))?;
            }
            Overlay::PreviousVersions { task, run } => {
                if store.task(*task).is_none() {
                    return Err(NavReject::missing("task", *task));
                }
                if let Some(run) = run {
                    let value = store
                        .runs()
                        .iter()
                        .find(|value| value.id == *run)
                        .ok_or_else(|| NavReject::missing("run", *run))?;
                    if value.task_id != *task {
                        return Err(NavReject::InvalidOwnership {
                            reason: "previous version belongs to another task",
                        });
                    }
                }
            }
            Overlay::ProjectRename { project } | Overlay::FolderDialog { project } => {
                if !store.projects().iter().any(|value| value.id == *project) {
                    return Err(NavReject::missing("project", *project));
                }
            }
            Overlay::TopicEditor { project, topic } => {
                if !store.projects().iter().any(|value| value.id == *project) {
                    return Err(NavReject::missing("project", *project));
                }
                if let Some(topic) = topic
                    && !store.topics().iter().any(|value| value.id == *topic)
                {
                    return Err(NavReject::missing("topic", *topic));
                }
            }
            Overlay::TopicMove { topic } => {
                if !store.topics().iter().any(|value| value.id == *topic) {
                    return Err(NavReject::missing("topic", *topic));
                }
            }
            Overlay::DraftDecision { editor } => match editor {
                EditorTarget::Task(task) => {
                    if store.task(*task).is_none() {
                        return Err(NavReject::missing("task", *task));
                    }
                }
                EditorTarget::PlanningRequest => {}
            },
            Overlay::Search | Overlay::PlanningComposer | Overlay::NewProject => {}
        }
    }
    Ok(())
}

fn structural_parent(route: &Route, store: &Store) -> Option<Route> {
    match route {
        Route::ResearchList(page) => match page.scope() {
            ResearchScope::All => None,
            ResearchScope::Project(_) | ResearchScope::Archive => {
                Some(Route::research_list(ResearchScope::All, AllStatus::All))
            }
            ResearchScope::Topic(topic) => store
                .topics()
                .iter()
                .find(|value| value.id == *topic)
                .and_then(|value| {
                    store
                        .projects()
                        .iter()
                        .find(|project| project.id == value.project_id)
                })
                .map(|project| {
                    Route::research_list(ResearchScope::Project(project.id), AllStatus::All)
                })
                .or_else(|| Some(Route::research_list(ResearchScope::All, AllStatus::All))),
        },
        Route::ResearchTask(page) => {
            let task = store.task(page.task())?;
            if let Some(parent) = task.parent_id
                && store.task(parent).is_some()
            {
                return Some(Route::research_task(parent));
            }
            if store
                .projects()
                .iter()
                .any(|project| project.id == task.project_id)
            {
                return Some(Route::research_list(
                    ResearchScope::Project(task.project_id),
                    AllStatus::All,
                ));
            }
            Some(Route::research_list(ResearchScope::All, AllStatus::All))
        }
        Route::ResearchResult(page) => match page.owner() {
            ResultOwner::Goal { goal: task } => Some(
                store
                    .task(task)
                    .filter(|value| {
                        store
                            .projects()
                            .iter()
                            .any(|project| project.id == value.project_id)
                    })
                    .map(|value| {
                        Route::research_list(
                            ResearchScope::Project(value.project_id),
                            AllStatus::All,
                        )
                    })
                    .unwrap_or_else(|| Route::research_list(ResearchScope::All, AllStatus::All)),
            ),
            ResultOwner::Task(task) => Some(
                store
                    .task(task)
                    .and_then(|value| {
                        value
                            .parent_id
                            .filter(|parent| store.task(*parent).is_some())
                            .map(Route::research_task)
                            .or_else(|| {
                                store
                                    .projects()
                                    .iter()
                                    .any(|project| project.id == value.project_id)
                                    .then(|| {
                                        Route::research_list(
                                            ResearchScope::Project(value.project_id),
                                            AllStatus::All,
                                        )
                                    })
                            })
                    })
                    .unwrap_or_else(|| Route::research_list(ResearchScope::All, AllStatus::All)),
            ),
            ResultOwner::PlanningProgress { .. } => None,
        },
        Route::MarketResearch | Route::Settings(_) => None,
    }
}

fn validate_frame(mut frame: ReturnFrame, store: &Store) -> Restored {
    let mut notice = None;
    if validate_route(&frame.route, store).is_err() {
        let fallback = match &frame.route {
            Route::ResearchList(ResearchListPage {
                scope: ResearchScope::Project(_) | ResearchScope::Topic(_),
                ..
            }) => Route::research_list(ResearchScope::All, AllStatus::All),
            Route::ResearchTask(_) => Route::research_list(ResearchScope::All, AllStatus::All),
            Route::ResearchResult(_) => {
                Route::research_list(ResearchScope::All, AllStatus::All)
            }
            _ => Route::research_list(ResearchScope::All, AllStatus::All),
        };
        frame.route = fallback;
        frame.overlays.clear();
        notice = Some("That page is no longer available. Returned to a safe parent.".into());
        return Restored { frame, notice };
    }

    if let Route::ResearchResult(page) = &mut frame.route {
        if let Some(run) = page.run()
            && validate_result_run(page.owner(), run, store).is_err()
        {
            page.selection = ResultSelection::empty();
            notice =
                Some("That result is no longer available. Returned to All research.".into());
        }
    }

    while !frame.overlays.is_empty()
        && (validate_overlay_stack(&frame.route, &frame.overlays).is_err()
            || validate_overlay_owners(&frame.overlays, store).is_err())
    {
        frame.overlays.pop();
        notice = Some("Part of the previous page is no longer available.".into());
    }
    Restored { frame, notice }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Project, ProjectKind, Stage};

    fn base_store() -> Store {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        store.set_default_model("test/model".into());
        store.research_config_mut().models =
            ["test/plan", "test/collect", "test/analyze", "test/advise"].map(String::from);
        let policies = Store::mock().policies().to_vec();
        store.replace_policies(policies);
        store
    }

    fn task(store: &mut Store, title: &str) -> TaskId {
        store
            .create_task(title, 1, Stage::InProgress, None)
            .expect("task")
    }

    fn run(store: &mut Store, task: TaskId, status: &str, output: &str) -> RunId {
        push_run(store, task, status, output)
    }

    fn push_run(store: &mut Store, task: TaskId, status: &str, output: &str) -> RunId {
        let id = store.runs().iter().map(|value| value.id).max().unwrap_or(0) + 1;
        let task_title = store
            .task(task)
            .map(|value| value.title.clone())
            .unwrap_or_default();
        store.push_run(crate::domain::AgentRun {
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id,
            task_title,
            directory: String::new(),
            prompt: String::new(),
            started_at: String::new(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: None,
            session_id: None,
            exit_code: None,
            task_id: task,
            agent: "test".into(),
            model: "test/model".into(),
            stage: Stage::Done,
            status: status.into(),
            logs: vec![],
            output: output.into(),
            attachments: vec![],
            research_kind: None,
            sources: vec![],
            input_signature: String::new(),
        });
        id
    }

    fn planning_run(store: &mut Store) -> RunId {
        let task = task(store, "Planning task");
        let id = push_run(store, task, "Running", "");
        store.run_mut(id).unwrap().planning_owner = Some(crate::domain::PlanningOwner {
            request_id: 1,
            revision: 1,
        });
        id
    }

    fn list_route() -> Route {
        Route::research_list(ResearchScope::All, AllStatus::All)
    }

    fn result_route(owner: ResultOwner, run: Option<RunId>) -> Route {
        Route::research_result(owner, run)
    }

    fn scroll(y: f32) -> ScrollBookmark {
        let mut scroll = ScrollBookmark::default();
        scroll.set(ScrollKey::TaskList, 0.0, y);
        scroll
    }

    #[test]
    fn structural_enter_clears_returns_and_overlays() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, list_route()).unwrap();
        state
            .enter(
                &store,
                Destination::TaskOutcome {
                    task,
                    surface: TaskSurface::Detail,
                },
                EnterMode::DrillDown,
                scroll(10.0),
            )
            .unwrap();
        assert_eq!(state.returns().len(), 1);
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        assert_eq!(state.overlays().len(), 1);
        state
            .enter(
                &store,
                Destination::Route(list_route()),
                EnterMode::Structural,
                scroll(0.0),
            )
            .unwrap();
        assert!(state.returns().is_empty());
        assert!(state.overlays().is_empty());
        assert!(matches!(state.route(), Route::ResearchList(_)));
    }

    #[test]
    fn back_restores_route_and_nonzero_scroll() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, list_route()).unwrap();
        state
            .enter(
                &store,
                Destination::TaskOutcome {
                    task,
                    surface: TaskSurface::Detail,
                },
                EnterMode::DrillDown,
                scroll(120.0),
            )
            .unwrap();
        match state.back(&store).unwrap() {
            NavEffect::Back { restored } => {
                assert!(matches!(restored.frame.route, Route::ResearchList(_)));
                assert_eq!(
                    restored.frame.scroll.get(ScrollKey::TaskList),
                    Some((0.0, 120.0))
                );
            }
            other => panic!("expected Back, got {other:?}"),
        }
    }

    #[test]
    fn back_restores_explicit_zero_scroll_bookmark() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, list_route()).unwrap();
        state
            .enter(
                &store,
                Destination::TaskOutcome {
                    task,
                    surface: TaskSurface::Detail,
                },
                EnterMode::DrillDown,
                scroll(0.0),
            )
            .unwrap();
        match state.back(&store).unwrap() {
            NavEffect::Back { restored } => {
                assert_eq!(
                    restored.frame.scroll.get(ScrollKey::TaskList),
                    Some((0.0, 0.0)),
                    "zero is a real scroll position, not absence"
                );
                assert!(!restored.frame.scroll.is_empty());
            }
            other => panic!("expected Back, got {other:?}"),
        }
    }

    #[test]
    fn deleted_owner_falls_back_instead_of_restoring_a_not_found_page() {
        let mut store = base_store();
        let first = task(&mut store, "First");
        let second = task(&mut store, "Second");
        let mut state = NavState::new(&store, Route::research_task(first)).unwrap();
        state
            .enter(
                &store,
                Destination::TaskOutcome {
                    task: second,
                    surface: TaskSurface::Detail,
                },
                EnterMode::DrillDown,
                scroll(0.0),
            )
            .unwrap();
        let mut tasks = store.tasks().to_vec();
        tasks.retain(|value| value.id != first);
        store.replace_tasks(tasks);
        match state.back(&store).unwrap() {
            NavEffect::Back { restored } => {
                assert!(matches!(
                    restored.frame.route,
                    Route::ResearchList(ResearchListPage {
                        scope: ResearchScope::All,
                        ..
                    })
                ));
                assert!(restored.notice.is_some());
            }
            other => panic!("expected Back fallback, got {other:?}"),
        }
    }

    #[test]
    fn task_a_report_b_mismatch_is_rejected_atomically() {
        let mut store = base_store();
        let task_a = task(&mut store, "A");
        let task_b = task(&mut store, "B");
        let run_a = run(&mut store, task_a, "Succeeded", "A report");
        let run_b = run(&mut store, task_b, "Succeeded", "B report");
        let mut state =
            NavState::new(&store, result_route(ResultOwner::Task(task_a), Some(run_a))).unwrap();
        let before = state.clone();
        let err = state
            .enter(
                &store,
                Destination::Route(result_route(ResultOwner::Task(task_a), Some(run_b))),
                EnterMode::Replace,
                scroll(0.0),
            )
            .unwrap_err();
        assert!(matches!(err, NavReject::InvalidOwnership { .. }));
        assert_eq!(state, before, "rejected command must not mutate state");
    }

    #[test]
    fn close_top_dismisses_only_the_top_overlay() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, Route::research_task(task)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        state.push_overlay(&store, Overlay::Search).unwrap();
        match state.close_top(&store).unwrap() {
            NavEffect::Closed { overlay } => assert_eq!(overlay, Overlay::Search),
            other => panic!("expected Search close, got {other:?}"),
        }
        assert_eq!(state.overlays(), &[Overlay::TaskEditor { task }]);
        assert!(matches!(state.route(), Route::ResearchTask(_)));
        match state.close_top(&store).unwrap() {
            NavEffect::Closed { overlay } => assert_eq!(overlay, Overlay::TaskEditor { task }),
            other => panic!("expected editor close, got {other:?}"),
        }
        assert!(state.overlays().is_empty());
    }

    #[test]
    fn pending_confirmation_never_advances_until_confirmed() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let run = run(&mut store, task, "Succeeded", "report");
        let mut state = NavState::new(&store, Route::research_task(task)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        state
            .push_overlay(
                &store,
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            )
            .unwrap();
        let before = state.clone();
        let step = state.apply_confirmation(
            Confirmation::Pending(PendingKind::Durability),
            NavCommand::Enter {
                dest: Destination::Route(result_route(ResultOwner::Task(task), Some(run))),
                mode: EnterMode::Replace,
            },
            &store,
            scroll(0.0),
        );
        assert_eq!(step, ConfirmationStep::Pending(PendingKind::Durability));
        assert_eq!(
            state, before,
            "durability pending is not Saved and must not navigate"
        );

        let step = state.apply_confirmation(
            Confirmation::Pending(PendingKind::ImpactReview { task }),
            NavCommand::Enter {
                dest: Destination::Route(result_route(ResultOwner::Task(task), Some(run))),
                mode: EnterMode::Replace,
            },
            &store,
            scroll(0.0),
        );
        assert_eq!(
            step,
            ConfirmationStep::Pending(PendingKind::ImpactReview { task })
        );
        assert_eq!(state.route(), before.route());
        assert_eq!(
            state.top_overlay(),
            Some(Overlay::ResearchImpactReview { task })
        );
        assert_eq!(state.returns(), before.returns());

        let step = state.apply_confirmation(
            Confirmation::Confirmed,
            NavCommand::Enter {
                dest: Destination::Route(result_route(ResultOwner::Task(task), Some(run))),
                mode: EnterMode::Replace,
            },
            &store,
            scroll(0.0),
        );
        assert!(matches!(step, ConfirmationStep::Advanced(_)));
        assert!(matches!(state.route(), Route::ResearchResult(_)));
        assert!(
            state.overlays().is_empty(),
            "completed editor/decision/impact flow must not survive over the result"
        );
    }

    #[test]
    fn confirmed_close_completes_the_editor_flow_and_preserves_nested_search() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, Route::research_task(task)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        state.push_overlay(&store, Overlay::Search).unwrap();
        state
            .push_overlay(
                &store,
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            )
            .unwrap();
        state
            .push_overlay(&store, Overlay::ResearchImpactReview { task })
            .unwrap();
        let step = state.apply_confirmation(
            Confirmation::Confirmed,
            NavCommand::CloseTop,
            &store,
            scroll(0.0),
        );
        assert_eq!(
            step,
            ConfirmationStep::Advanced(NavEffect::Closed {
                overlay: Overlay::ResearchImpactReview { task }
            }),
            "Save/Discard-confirmed Escape must succeed instead of hitting an empty stack"
        );
        assert_eq!(state.overlays(), &[Overlay::Search]);
        assert_eq!(state.route(), &Route::research_task(task));
        match state.close_top(&store).unwrap() {
            NavEffect::Closed { overlay } => assert_eq!(overlay, Overlay::Search),
            other => panic!("expected Search close, got {other:?}"),
        }
        assert!(state.overlays().is_empty());
        assert_eq!(state.route(), &Route::research_task(task));
    }

    #[test]
    fn confirmed_close_without_unrelated_overlays_leaves_the_page() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, Route::research_task(task)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        state
            .push_overlay(
                &store,
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            )
            .unwrap();
        state
            .push_overlay(&store, Overlay::ResearchImpactReview { task })
            .unwrap();
        let step = state.apply_confirmation(
            Confirmation::Confirmed,
            NavCommand::CloseTop,
            &store,
            scroll(0.0),
        );
        assert!(matches!(
            step,
            ConfirmationStep::Advanced(NavEffect::Closed {
                overlay: Overlay::ResearchImpactReview { .. }
            })
        ));
        assert!(state.overlays().is_empty());
        assert_eq!(state.route(), &Route::research_task(task));
    }

    #[test]
    fn rejected_confirmation_keeps_the_flow_open_and_route_unchanged() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, Route::research_task(task)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        state
            .push_overlay(
                &store,
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            )
            .unwrap();
        let before = state.clone();
        let step = state.apply_confirmation(
            Confirmation::Rejected("retry".into()),
            NavCommand::CloseTop,
            &store,
            scroll(0.0),
        );
        assert_eq!(step, ConfirmationStep::Rejected("retry".into()));
        assert_eq!(state, before);
    }

    #[test]
    fn checked_construction_rejects_a_missing_owner() {
        let store = base_store();
        let err = NavState::new(&store, Route::research_task(404)).unwrap_err();
        assert!(matches!(err, NavReject::MissingOwner { kind: "task", .. }));
        assert!(NavState::new(&store, list_route()).is_ok());
    }

    #[test]
    fn impact_review_must_match_the_editor_task() {
        let mut store = base_store();
        let task_a = task(&mut store, "A");
        let task_b = task(&mut store, "B");
        let mut state = NavState::new(&store, Route::research_task(task_a)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task: task_a })
            .unwrap();
        let before = state.clone();
        let err = state
            .push_overlay(&store, Overlay::ResearchImpactReview { task: task_b })
            .unwrap_err();
        assert_eq!(err, NavReject::InvalidStack);
        assert_eq!(
            state, before,
            "mismatched impact owner must not mutate state"
        );

        // With an intervening decision, both owners must still match.
        state
            .push_overlay(
                &store,
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task_a),
                },
            )
            .unwrap();
        let before = state.clone();
        let err = state
            .push_overlay(&store, Overlay::ResearchImpactReview { task: task_b })
            .unwrap_err();
        assert_eq!(err, NavReject::InvalidStack);
        assert_eq!(state, before);
    }

    #[test]
    fn previous_versions_owner_must_match_the_base_page() {
        let mut store = base_store();
        let task_a = task(&mut store, "A");
        let task_b = task(&mut store, "B");
        let mut state = NavState::new(&store, Route::research_task(task_a)).unwrap();
        let before = state.clone();
        let err = state
            .push_overlay(
                &store,
                Overlay::PreviousVersions {
                    task: task_b,
                    run: None,
                },
            )
            .unwrap_err();
        assert_eq!(err, NavReject::InvalidStack);
        assert_eq!(state, before);

        let run_b = run(&mut store, task_b, "Succeeded", "B report");
        let before = state.clone();
        let err = state
            .push_overlay(
                &store,
                Overlay::PreviousVersions {
                    task: task_a,
                    run: Some(run_b),
                },
            )
            .unwrap_err();
        assert!(matches!(err, NavReject::InvalidOwnership { .. }));
        assert_eq!(state, before);
    }

    #[test]
    fn failed_confirmed_commit_preserves_the_completed_flow() {
        let mut store = base_store();
        let task_a = task(&mut store, "A");
        let task_b = task(&mut store, "B");
        let run_b = run(&mut store, task_b, "Succeeded", "B report");
        let mut state = NavState::new(&store, Route::research_task(task_a)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task: task_a })
            .unwrap();
        state
            .push_overlay(
                &store,
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task_a),
                },
            )
            .unwrap();
        state
            .push_overlay(&store, Overlay::ResearchImpactReview { task: task_a })
            .unwrap();
        let before = state.clone();
        let step = state.apply_confirmation(
            Confirmation::Confirmed,
            NavCommand::Enter {
                dest: Destination::Route(result_route(ResultOwner::Task(task_a), Some(run_b))),
                mode: EnterMode::Replace,
            },
            &store,
            scroll(0.0),
        );
        assert!(matches!(step, ConfirmationStep::Rejected(_)));
        assert_eq!(state, before, "failed commit must preserve the whole flow");
    }

    #[test]
    fn nested_search_and_impact_return_to_the_preceding_surface_on_close() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, Route::research_task(task)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        state.push_overlay(&store, Overlay::Search).unwrap();
        state
            .push_overlay(
                &store,
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            )
            .unwrap();
        state
            .push_overlay(&store, Overlay::ResearchImpactReview { task })
            .unwrap();

        assert_eq!(
            state.close_top(&store).unwrap(),
            NavEffect::Closed {
                overlay: Overlay::ResearchImpactReview { task }
            }
        );
        assert_eq!(
            state.top_overlay(),
            Some(Overlay::DraftDecision {
                editor: EditorTarget::Task(task)
            })
        );
        assert_eq!(
            state.close_top(&store).unwrap(),
            NavEffect::Closed {
                overlay: Overlay::DraftDecision {
                    editor: EditorTarget::Task(task)
                }
            }
        );
        assert_eq!(state.top_overlay(), Some(Overlay::Search));
        assert_eq!(
            state.close_top(&store).unwrap(),
            NavEffect::Closed {
                overlay: Overlay::Search
            }
        );
        assert_eq!(state.top_overlay(), Some(Overlay::TaskEditor { task }));
        assert_eq!(state.route(), &Route::research_task(task));
    }

    #[test]
    fn overlay_grammar_allows_the_full_editor_decision_impact_search_flow() {
        let task = 1;
        let base = Route::research_task(task);
        let legal = vec![
            vec![],
            vec![Overlay::TaskEditor { task }],
            vec![Overlay::TaskEditor { task }, Overlay::Search],
            vec![
                Overlay::TaskEditor { task },
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            ],
            vec![
                Overlay::TaskEditor { task },
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
                Overlay::ResearchImpactReview { task },
            ],
            vec![
                Overlay::TaskEditor { task },
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
                Overlay::ResearchImpactReview { task },
                Overlay::Search,
            ],
            vec![Overlay::PreviousVersions { task, run: None }],
            vec![
                Overlay::PreviousVersions { task, run: None },
                Overlay::Search,
            ],
            vec![Overlay::Search],
        ];
        for stack in &legal {
            assert!(
                validate_overlay_stack(&base, stack).is_ok(),
                "expected legal stack {stack:?}"
            );
        }
        let illegal = vec![
            vec![Overlay::ResearchImpactReview { task }],
            vec![
                Overlay::TaskEditor { task },
                Overlay::ResearchImpactReview { task: task + 1 },
            ],
            vec![Overlay::Search, Overlay::TaskEditor { task }],
            vec![Overlay::PreviousVersions {
                task: task + 1,
                run: None,
            }],
            vec![
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
                Overlay::ResearchImpactReview { task },
            ],
            vec![
                Overlay::TaskEditor { task },
                Overlay::ResearchImpactReview { task },
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            ],
            vec![
                Overlay::PreviousVersions { task, run: None },
                Overlay::TaskEditor { task },
            ],
            vec![
                Overlay::PreviousVersions { task, run: None },
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            ],
        ];
        for stack in &illegal {
            assert!(
                validate_overlay_stack(&base, stack).is_err(),
                "expected illegal stack {stack:?}"
            );
        }
        assert!(MAX_OVERLAY_DEPTH >= 4);
    }

    #[test]
    fn overlay_grammar_is_exhaustive_over_representative_layers() {
        let task = 1;
        let base = Route::research_task(task);
        let candidates = [
            ("editor", Overlay::TaskEditor { task }),
            (
                "decision",
                Overlay::DraftDecision {
                    editor: EditorTarget::Task(task),
                },
            ),
            ("impact", Overlay::ResearchImpactReview { task }),
            ("search", Overlay::Search),
            ("previous", Overlay::PreviousVersions { task, run: None }),
        ];
        fn sequences(prefix: &mut Vec<usize>, used: &mut [bool; 5], out: &mut Vec<Vec<usize>>) {
            out.push(prefix.clone());
            if prefix.len() == 4 {
                return;
            }
            for index in 0..5 {
                if used[index] {
                    continue;
                }
                used[index] = true;
                prefix.push(index);
                sequences(prefix, used, out);
                prefix.pop();
                used[index] = false;
            }
        }
        let mut all = vec![];
        sequences(&mut Vec::new(), &mut [false; 5], &mut all);
        let mut observed = std::collections::BTreeSet::new();
        for sequence in all {
            let overlays: Vec<Overlay> =
                sequence.iter().map(|index| candidates[*index].1).collect();
            if validate_overlay_stack(&base, &overlays).is_ok() {
                observed.insert(
                    sequence
                        .iter()
                        .map(|index| candidates[*index].0)
                        .collect::<Vec<_>>(),
                );
            }
        }
        let expected: std::collections::BTreeSet<Vec<&str>> = [
            vec![],
            vec!["search"],
            vec!["editor"],
            vec!["editor", "search"],
            vec!["previous"],
            vec!["previous", "search"],
            vec!["editor", "decision"],
            vec!["editor", "search", "decision"],
            vec!["editor", "decision", "search"],
            vec!["editor", "impact"],
            vec!["editor", "search", "impact"],
            vec!["editor", "impact", "search"],
            vec!["editor", "decision", "impact"],
            vec!["editor", "search", "decision", "impact"],
            vec!["editor", "decision", "search", "impact"],
            vec!["editor", "decision", "impact", "search"],
        ]
        .into_iter()
        .collect();
        assert_eq!(observed, expected);
    }

    #[test]
    fn result_page_rejects_deleted_owner_without_mutation() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let owner = ResultOwner::Task(task);
        let mut state = NavState::new(&store, result_route(owner, None)).unwrap();
        let mut tasks = store.tasks().to_vec();
        tasks.retain(|value| value.id != task);
        store.replace_tasks(tasks);
        let before = state.clone();
        let err = state
            .enter(
                &store,
                Destination::Route(result_route(owner, None)),
                EnterMode::Replace,
                scroll(0.0),
            )
            .unwrap_err();
        assert!(matches!(err, NavReject::MissingOwner { .. }));
        assert_eq!(state, before);
    }

    #[test]
    fn planning_progress_requires_the_named_request() {
        let mut store = base_store();
        let task = task(&mut store, "Planner");
        let run = run(&mut store, task, "Succeeded", "plan");
        let owner = ResultOwner::PlanningProgress { request: 404 };
        let mut state = NavState::new(&store, list_route()).unwrap();
        let before = state.clone();
        let err = state
            .enter(
                &store,
                Destination::Route(result_route(owner, Some(run))),
                EnterMode::Replace,
                scroll(0.0),
            )
            .unwrap_err();
        assert!(matches!(err, NavReject::MissingOwner { .. }));
        assert_eq!(state, before);
    }

    #[test]
    fn back_is_blocked_while_a_modal_is_active() {
        let mut store = base_store();
        let task = task(&mut store, "Task");
        let mut state = NavState::new(&store, Route::research_task(task)).unwrap();
        state
            .push_overlay(&store, Overlay::TaskEditor { task })
            .unwrap();
        assert_eq!(
            state.back_availability(&store),
            BackAvailability::BlockedByOverlay
        );
        assert_eq!(state.back(&store).unwrap_err(), NavReject::BlockedByOverlay);
    }

    #[test]
    fn return_stack_is_bounded_and_deduplicates_consecutive_frames() {
        let mut stack = ReturnStack::new();
        let frame = ReturnFrame {
            route: list_route(),
            overlays: vec![],
            scroll: ScrollBookmark::default(),
            result_fallback: None,
            page: PageState::default(),
        };
        stack.record(frame.clone());
        stack.record(frame.clone());
        stack.record(frame.clone());
        stack.record(frame.clone());
        assert_eq!(stack.len(), 1, "consecutive duplicates collapse");
        for index in 0..(MAX_RETURN_DEPTH + 3) {
            stack.record(ReturnFrame {
                route: Route::research_list(ResearchScope::Topic(index as u64 + 1), AllStatus::All),
                overlays: vec![],
                scroll: ScrollBookmark::default(),
                result_fallback: None,
                page: PageState::default(),
            });
        }
        assert_eq!(stack.len(), MAX_RETURN_DEPTH);
        assert_eq!(
            stack.last().map(|frame| frame.route.clone()),
            Some(Route::research_list(
                ResearchScope::Topic(MAX_RETURN_DEPTH as u64 + 3),
                AllStatus::All,
            )),
            "the bound retains the newest frames in order"
        );
    }

    #[test]
    fn visible_projects_are_not_required_for_navigation_validation() {
        let mut store = base_store();
        store.push_project(Project {
            id: 2,
            name: "Second".into(),
            key: "P2".into(),
            directory: std::env::temp_dir().to_string_lossy().into_owned(),
            research_brief: String::new(),
            kind: ProjectKind::User,
        });
        let mut state = NavState::new(&store, list_route()).unwrap();
        state
            .enter(
                &store,
                Destination::Route(Route::research_list(
                    ResearchScope::Project(2),
                    AllStatus::All,
                )),
                EnterMode::Structural,
                scroll(0.0),
            )
            .unwrap();
        assert_eq!(state.data_scope(&store), DataScope::Project(2));
    }

    #[test]
    fn scope_route_adapter_round_trips_the_page_family() {
        for scope in [
            Scope::All,
            Scope::Project(1),
            Scope::Archive,
            Scope::Research,
            Scope::Settings,
        ] {
            let route = Route::for_scope(&scope, AllStatus::All);
            let store = Store::mock();
            assert_eq!(
                route.legacy_scope(&store),
                scope,
                "S2 projection must preserve the page family"
            );
        }
    }

    #[test]
    fn replace_route_is_atomic_for_a_missing_owner() {
        let store = base_store();
        let mut state = NavState::new(&store, list_route()).unwrap();
        let before = state.clone();
        assert!(
            state
                .replace_route(
                    &store,
                    Route::research_list(ResearchScope::Project(999), AllStatus::All),
                )
                .is_err()
        );
        assert_eq!(
            state, before,
            "a rejected route leaves the whole state unchanged"
        );

        state
            .replace_route(
                &store,
                Route::research_list(ResearchScope::Project(1), AllStatus::All),
            )
            .unwrap();
        assert_eq!(
            state.route(),
            &Route::research_list(ResearchScope::Project(1), AllStatus::All)
        );
    }

    #[test]
    fn research_task_page_accessors_return_their_fields() {
        let page = ResearchTaskPage::new(7, Scope::Topic(2));
        assert_eq!(page.task(), 7);
        assert_eq!(page.base(), &Scope::Topic(2));
        let list =
            ResearchListPage::new(ResearchScope::All, AllStatus::Open).with_query("supply".into());
        assert_eq!(list.query(), "supply");
        assert_eq!(list.all_status(), AllStatus::Open);
    }

    #[test]
    fn planning_attempt_transition_is_atomic_and_owner_checked() {
        let mut store = base_store();
        let own_run = planning_run(&mut store);
        let ordinary_task = task(&mut store, "Ordinary");
        let ordinary_run = run(&mut store, ordinary_task, "Succeeded", "report");

        let mut state = NavState::new(&store, list_route()).unwrap();
        let before = state.clone();

        for rejected in [999_999, ordinary_run] {
            assert!(
                state
                    .with_planning_attempt(&store, rejected, false)
                    .is_err()
            );
            assert_eq!(
                state, before,
                "a stale or ordinary run leaves route, overlay and draft context unchanged"
            );
        }

        let next = state
            .with_planning_attempt(&store, own_run, true)
            .expect("planning attempt");
        assert_eq!(
            next.overlays(),
            &[Overlay::PlanningAttempt {
                run: own_run,
                from_settings: true
            }]
        );
    }

    #[test]
    fn goal_back_skips_deprecated_topic_and_goal_detail_pages() {
        let mut store = base_store();
        let topic = store.create_topic(1, "Market thesis").expect("topic");
        let goal = store.create_task("Goal G1", 1, Stage::Done, None).expect("goal");
        {
            let task = store.task_mut(goal).expect("goal mut");
            task.topic_id = Some(topic);
            task.research = Some(crate::research::ResearchTask {
                requires_approval: false,
                kind: crate::research::ResearchKind::Goal,
                goal_id: goal,
                goal_execution: crate::research::GoalExecutionState::Idle,
                depends_on: vec![],
                space_name: String::new(),
            });
        }
        let advise = store
            .create_task("Final report", 1, Stage::Done, Some(goal))
            .expect("advise step");
        let report = run(&mut store, advise, "Succeeded", "Final report body");

        let mut goal_task_nav = NavState::new(&store, Route::research_task(goal)).unwrap();
        assert!(goal_task_nav.back(&store).is_ok());
        assert_eq!(
            goal_task_nav.route(),
            &Route::research_list(ResearchScope::Project(1), AllStatus::All),
            "Goal detail Back must go straight to its Project, not the deprecated Topic page"
        );

        let mut goal_result_nav = NavState::new(
            &store,
            Route::research_result(ResultOwner::Goal { goal }, Some(report)),
        )
        .unwrap();
        assert!(goal_result_nav.back(&store).is_ok());
        assert_eq!(
            goal_result_nav.route(),
            &Route::research_list(ResearchScope::Project(1), AllStatus::All),
            "Goal result Back must go straight to its Project, skipping standalone Goal/Topic pages"
        );
    }
}
