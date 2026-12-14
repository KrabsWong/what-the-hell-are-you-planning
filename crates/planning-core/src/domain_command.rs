//! T13 S0: domain-only prepared commands and scoped undo.
//!
//! This module deliberately contains no GPUI and no persistence I/O. It prepares
//! one command on a cloned `Store`, validates before publishing the clone, and
//! records only the inverse of the named edit. S1 adds the app executor; S2 adds
//! the single-commit dispatch boundary and lifecycle effects.
//!
//! S0 is a working subset, not the whole T13 surface: task-detail and task-stage
//! edits, their inverses, and dispatch staging that writes a run in one staged
//! store. The remaining commands are listed in the audit.

use crate::domain::{AgentRun, Stage, Store, Task, activity_event};
use crate::execution_eligibility::{
    ActiveAttempt, EligibilityDecision, EligibilityOwner, StepOutcome,
};
use crate::research::ResearchKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandId {
    pub kind: &'static str,
    pub target: u64,
    pub operation_key: String,
}

impl CommandId {
    pub fn new(kind: &'static str, target: u64, operation_key: impl Into<String>) -> Self {
        Self {
            kind,
            target,
            operation_key: operation_key.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandClass {
    /// Enabling, resuming, retrying, dispatching, or another future-extending
    /// action. A storage failure must not run its effects.
    StartOrExtend,
    /// Ordinary user edit. A failure leaves the live store untouched and records
    /// no undo entry.
    OrdinaryEdit,
    /// Stop/cancel existing external work. This is the explicit safety exception:
    /// stopping may proceed without a durable cancellation, but it never claims
    /// durability. See the audit §5.5.
    StopExternalWork,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskBase {
    pub fields: TaskFields,
    pub stage: Stage,
    pub approved_plan: Option<String>,
}

/// The state a command was prepared from. The revision is the store's
/// monotonic tracked-mutation stamp: every tracked entity/scalar write advances
/// it, so a stale base never replays pipelined state. It deliberately does not
/// clone or hash the whole store on the UI thread; only the command's target
/// entity is snapshotted for its reprepare conflict check.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandBase {
    pub revision: u64,
    pub next_id: u64,
    pub run_id_floor: u64,
    pub tasks: std::collections::BTreeMap<u64, TaskBase>,
}

impl CommandBase {
    pub fn capture(store: &Store, command: &Command) -> Self {
        let mut base = Self {
            revision: store.dirty_epoch(),
            next_id: store.next_id(),
            run_id_floor: store.run_id_floor(),
            tasks: Default::default(),
        };
        match command {
            Command::Edit(EditCommand::TaskDetails { id, .. })
            | Command::Edit(EditCommand::TaskStage { id, .. }) => {
                if let Some(task) = store.task(*id) {
                    base.tasks.insert(
                        *id,
                        TaskBase {
                            fields: TaskFields::from_task(task),
                            stage: task.stage,
                            approved_plan: task.approved_plan.clone(),
                        },
                    );
                }
            }
            _ => {}
        }
        base
    }

    pub fn matches(&self, store: &Store) -> bool {
        self.revision == store.dirty_epoch()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskFields {
    pub title: String,
    pub description: String,
    pub labels: Vec<String>,
    pub due_date: String,
}

impl TaskFields {
    pub fn from_task(task: &Task) -> Self {
        Self {
            title: task.title.clone(),
            description: task.description.clone(),
            labels: task.labels.clone(),
            due_date: task.due_date.clone(),
        }
    }

    fn apply_to(&self, task: &mut Task) {
        task.title = self.title.clone();
        task.description = self.description.clone();
        task.labels = self.labels.clone();
        task.due_date = self.due_date.clone();
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UndoEntry {
    TaskFields {
        id: u64,
        before: TaskFields,
        after: TaskFields,
    },
    TaskStage {
        id: u64,
        before: Stage,
        before_approved: Option<String>,
        after: Stage,
        after_approved: Option<String>,
    },
}

impl UndoEntry {
    pub fn target(&self) -> u64 {
        match self {
            Self::TaskFields { id, .. } | Self::TaskStage { id, .. } => *id,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::TaskFields { .. } => "task_fields",
            Self::TaskStage { .. } => "task_stage",
        }
    }

    fn matches_after(&self, store: &Store) -> bool {
        let Some(task) = store.task(self.target()) else {
            return false;
        };
        match self {
            Self::TaskFields { after, .. } => TaskFields::from_task(task) == *after,
            Self::TaskStage {
                after,
                after_approved,
                ..
            } => task.stage == *after && task.approved_plan == *after_approved,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditCommand {
    TaskDetails {
        id: u64,
        title: String,
        description: String,
        labels: Vec<String>,
        due_date: String,
    },
    TaskStage {
        id: u64,
        stage: Stage,
    },
}

impl EditCommand {
    fn id(&self) -> CommandId {
        match self {
            Self::TaskDetails { id, .. } => {
                CommandId::new("task_details", *id, format!("task:{id}:details"))
            }
            Self::TaskStage { id, stage } => CommandId::new(
                "task_stage",
                *id,
                format!("task:{id}:stage:{}", stage.key()),
            ),
        }
    }

    fn guard_reprepare(&self, base: &CommandBase, live: &Store) -> Result<(), CommandError> {
        match self {
            Self::TaskDetails { id, .. } => {
                let before = base
                    .tasks
                    .get(id)
                    .ok_or_else(|| CommandError::Conflict("The task was removed.".into()))?;
                let now = live
                    .task(*id)
                    .ok_or_else(|| CommandError::Conflict("The task was removed.".into()))?;
                if before.fields != TaskFields::from_task(now) {
                    return Err(CommandError::Conflict(
                        "The task changed after this edit was prepared.".into(),
                    ));
                }
            }
            Self::TaskStage { id, .. } => {
                let before = base
                    .tasks
                    .get(id)
                    .ok_or_else(|| CommandError::Conflict("The task was removed.".into()))?;
                let now = live
                    .task(*id)
                    .ok_or_else(|| CommandError::Conflict("The task was removed.".into()))?;
                if before.stage != now.stage || before.approved_plan != now.approved_plan {
                    return Err(CommandError::Conflict(
                        "The task stage changed after this command was prepared.".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Edit(EditCommand),
    /// Stage one run in the cloned store.
    DispatchRun {
        run: AgentRun,
    },
    /// Commit a planning run and the request's planning-run mapping atomically.
    DispatchRequestPlan {
        request_id: u64,
        run: AgentRun,
    },
    /// Commit a report-regeneration attempt for an ordinary source.
    DispatchRegeneration {
        source_id: u64,
        style: String,
        run: AgentRun,
    },
    Undo(UndoEntry),
}

impl Command {
    pub fn class(&self) -> CommandClass {
        match self {
            Self::Edit(_) | Self::Undo(_) => CommandClass::OrdinaryEdit,
            Self::DispatchRun { .. }
            | Self::DispatchRequestPlan { .. }
            | Self::DispatchRegeneration { .. } => CommandClass::StartOrExtend,
        }
    }

    pub fn id(&self) -> CommandId {
        match self {
            Self::Edit(edit) => edit.id(),
            Self::DispatchRun { run } => CommandId::new(
                "dispatch_run",
                run.task_id,
                format!("dispatch:run:{}", run.id),
            ),
            Self::DispatchRequestPlan { request_id, run } => CommandId::new(
                "dispatch_request_plan",
                *request_id,
                format!("request:{request_id}:plan-run:{}", run.id),
            ),
            Self::DispatchRegeneration { run, .. } => CommandId::new(
                "dispatch_regeneration",
                run.task_id,
                format!("regeneration:run:{}", run.id),
            ),
            Self::Undo(entry) => CommandId::new(
                "undo",
                entry.target(),
                format!("undo:{}:{}", entry.kind(), entry.target()),
            ),
        }
    }

    fn guard_reprepare(&self, base: &CommandBase, live: &Store) -> Result<(), CommandError> {
        match self {
            Self::Edit(edit) => edit.guard_reprepare(base, live),
            Self::DispatchRun { .. }
            | Self::DispatchRequestPlan { .. }
            | Self::DispatchRegeneration { .. } => Err(CommandError::Conflict(
                "The dispatch source changed while waiting to save; rebuild it from the current source."
                    .into(),
            )),
            Self::Undo(entry) => {
                if !entry.matches_after(live) {
                    return Err(CommandError::Conflict(
                        "The target changed after this undo was prepared.".into(),
                    ));
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandFeedback {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommandEffect {
    QueueRun { run_id: u64 },
    StopRuns(Vec<u64>),
    Notice(CommandFeedback),
}

#[derive(Clone, Debug, PartialEq)]
pub enum UndoDecision {
    Record(UndoEntry),
    NoOp,
    NotUndoable(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommandOutcome {
    /// Run or request id produced/updated by this command.
    pub subject: Option<u64>,
    pub effects: Vec<CommandEffect>,
    pub undo: UndoDecision,
    pub feedback: Option<CommandFeedback>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedCommand {
    pub id: CommandId,
    pub class: CommandClass,
    pub command: Command,
    pub base: CommandBase,
    pub staged: Store,
    pub outcome: CommandOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    Rejected(String),
    Conflict(String),
}

impl Store {
    /// Prepare exactly one command against a clone. The original store is never
    /// mutated. Validation, existing `Store` methods, and scoped inverse
    /// construction happen here; no I/O or execution is performed.
    pub fn prepare_command(
        &self,
        id: CommandId,
        class: CommandClass,
        command: Command,
    ) -> Result<PreparedCommand, CommandError> {
        if id != command.id() {
            return Err(CommandError::Rejected(
                "The command identity does not match its target.".into(),
            ));
        }
        if class != command.class() {
            return Err(CommandError::Rejected(
                "The command safety class does not match its operation.".into(),
            ));
        }
        let base = CommandBase::capture(self, &command);
        let mut staged = self.clone();
        let outcome = match &command {
            Command::Edit(edit) => apply_edit(&mut staged, edit)?,
            Command::DispatchRun { run } => apply_dispatch_run(&mut staged, run.clone())?,
            Command::DispatchRequestPlan { request_id, run } => {
                apply_dispatch_request_plan(&mut staged, *request_id, run.clone())?
            }
            Command::DispatchRegeneration {
                source_id,
                style,
                run,
            } => apply_dispatch_regeneration(&mut staged, *source_id, style, run.clone())?,
            Command::Undo(entry) => apply_inverse(&mut staged, entry)?,
        };

        // This mirrors the current persist-time reconciliation so an inverse
        // cannot bypass the research approval rule.
        staged.reconcile_goal_approvals();

        if class == CommandClass::OrdinaryEdit {
            assert_ordinary_edit_preserved(self, &staged)?;
        }

        Ok(PreparedCommand {
            id,
            class,
            command,
            base,
            staged,
            outcome,
        })
    }

    /// Prepare the scoped inverse through the same validation path.
    pub fn prepare_undo(&self, entry: UndoEntry) -> Result<PreparedCommand, CommandError> {
        let command = Command::Undo(entry);
        let id = command.id();
        self.prepare_command(id, CommandClass::OrdinaryEdit, command)
    }
}

/// Revalidate a failed prepared command against the current store.
///
/// If the base still matches, the command may be retried as-is. Otherwise the
/// original typed command and idempotency key are reused for a fresh preparation;
/// a conflict returns without a write, effect, or stale assignment. The old
/// `PreparedCommand.staged` is never replayed.
pub fn reprepare(pending: PreparedCommand, live: &Store) -> Result<PreparedCommand, CommandError> {
    if pending.base.matches(live) {
        return Ok(pending);
    }
    pending.command.guard_reprepare(&pending.base, live)?;
    live.prepare_command(pending.id.clone(), pending.class, pending.command.clone())
}

fn apply_edit(staged: &mut Store, edit: &EditCommand) -> Result<CommandOutcome, CommandError> {
    match edit {
        EditCommand::TaskDetails {
            id,
            title,
            description,
            labels,
            due_date,
        } => {
            let task = staged
                .task(*id)
                .ok_or_else(|| CommandError::Rejected("Task not found.".into()))?;
            if task.archived {
                return Err(CommandError::Rejected(
                    "Restore the archived task before editing it.".into(),
                ));
            }
            if title.trim().is_empty() {
                return Err(CommandError::Rejected(
                    "Add a task title before saving.".into(),
                ));
            }
            let before = TaskFields::from_task(task);
            let after = TaskFields {
                title: title.trim().to_string(),
                description: description.clone(),
                labels: labels.clone(),
                due_date: due_date.trim().to_string(),
            };
            if before == after {
                return Ok(CommandOutcome {
                    subject: None,
                    effects: Vec::new(),
                    undo: UndoDecision::NoOp,
                    feedback: Some(CommandFeedback {
                        title: "No changes".into(),
                        detail: "The task details already match this edit.".into(),
                    }),
                });
            }
            after.apply_to(staged.task_mut(*id).expect("validated task"));
            staged
                .task_mut(*id)
                .expect("validated task")
                .activity
                .push(activity_event("Task details updated"));
            Ok(CommandOutcome {
                subject: None,
                effects: Vec::new(),
                undo: UndoDecision::Record(UndoEntry::TaskFields {
                    id: *id,
                    before,
                    after,
                }),
                feedback: None,
            })
        }
        EditCommand::TaskStage { id, stage } => {
            let task = staged
                .task(*id)
                .ok_or_else(|| CommandError::Rejected("Task not found.".into()))?;
            let before = task.stage;
            let before_approved = task.approved_plan.clone();
            staged
                .set_stage(*id, *stage)
                .map_err(CommandError::Rejected)?;
            let task = staged.task(*id).expect("validated task");
            let after = task.stage;
            let after_approved = task.approved_plan.clone();
            if before == after && before_approved == after_approved {
                return Ok(CommandOutcome {
                    subject: None,
                    effects: Vec::new(),
                    undo: UndoDecision::NoOp,
                    feedback: None,
                });
            }
            Ok(CommandOutcome {
                subject: None,
                effects: Vec::new(),
                undo: UndoDecision::Record(UndoEntry::TaskStage {
                    id: *id,
                    before,
                    before_approved,
                    after,
                    after_approved,
                }),
                feedback: None,
            })
        }
    }
}

fn apply_inverse(staged: &mut Store, entry: &UndoEntry) -> Result<CommandOutcome, CommandError> {
    if !entry.matches_after(staged) {
        return Err(CommandError::Conflict(
            "The target changed after this undo was prepared.".into(),
        ));
    }
    match entry {
        UndoEntry::TaskFields { id, before, .. } => {
            let task = staged
                .task_mut(*id)
                .ok_or_else(|| CommandError::Rejected("Task not found.".into()))?;
            before.apply_to(task);
            task.activity
                .push(activity_event("Undo: task details restored"));
        }
        UndoEntry::TaskStage {
            id,
            before,
            before_approved,
            ..
        } => {
            staged
                .set_stage(*id, *before)
                .map_err(CommandError::Rejected)?;
            let task = staged
                .task_mut(*id)
                .ok_or_else(|| CommandError::Rejected("Task not found.".into()))?;
            task.approved_plan = before_approved.clone();
            task.activity
                .push(activity_event("Undo: task stage restored"));
        }
    }
    Ok(CommandOutcome {
        subject: None,
        effects: Vec::new(),
        undo: UndoDecision::NoOp,
        feedback: Some(CommandFeedback {
            title: "Undone".into(),
            detail: "The named edit was reversed; runtime history was not changed.".into(),
        }),
    })
}

fn apply_dispatch_run(staged: &mut Store, run: AgentRun) -> Result<CommandOutcome, CommandError> {
    validate_dispatch_lifecycle(&run)?;
    if staged.runs().iter().any(|existing| existing.id == run.id) {
        return Err(CommandError::Rejected(
            "This run identifier is already in use.".into(),
        ));
    }
    if run.project_plan.is_some() || run.planning_owner.is_some() {
        let run_id = run.id;
        staged.push_run(run);
        return Ok(CommandOutcome {
            subject: Some(run_id),
            effects: vec![CommandEffect::QueueRun { run_id }],
            undo: UndoDecision::NotUndoable("Submitting a run is not an ordinary edit."),
            feedback: None,
        });
    }
    let task = staged
        .task(run.task_id)
        .ok_or_else(|| CommandError::Rejected("The run's task is not available.".into()))?;
    let research = task.research.as_ref().ok_or_else(|| {
        CommandError::Rejected("A dispatch run must target a research step.".into())
    })?;
    let research_kind = research.kind;
    if research_kind == ResearchKind::Goal {
        return Err(CommandError::Rejected(
            "A research goal is not an executable step.".into(),
        ));
    }
    if run.research_kind != Some(research_kind) {
        return Err(CommandError::Rejected(
            "The run's research kind does not match its task.".into(),
        ));
    }
    // The shared eligibility result is the dispatch contract. Do not recreate a
    // second status/approval/dependency gate here.
    let eligibility = staged.execution_eligibility(run.task_id);
    if !matches!(eligibility.owner, EligibilityOwner::OrdinaryResearch { .. }) {
        return Err(CommandError::Rejected(
            "The ordinary dispatch target has ambiguous ownership.".into(),
        ));
    }
    if eligibility.active_attempt != ActiveAttempt::None
        || eligibility.approval_pending
        || !eligibility.unmet_dependencies.is_empty()
    {
        return Err(CommandError::Rejected(
            "The shared execution eligibility does not allow preparing this step.".into(),
        ));
    }
    match eligibility.outcome {
        StepOutcome::Open => {}
        // An explicit ordinary rerun of a failed step remains valid.
        StepOutcome::Failed => {}
        _ => {
            return Err(CommandError::Rejected(
                "This ordinary research step is not open for another attempt.".into(),
            ));
        }
    }
    if eligibility.decision() != EligibilityDecision::Ready
        && eligibility.outcome != StepOutcome::Failed
    {
        return Err(CommandError::Rejected(
            "The ordinary research step is waiting or blocked.".into(),
        ));
    }

    let run_id = run.id;
    staged.push_run(run);
    Ok(CommandOutcome {
        subject: None,
        effects: vec![CommandEffect::QueueRun { run_id }],
        undo: UndoDecision::NotUndoable("Submitting a run is not an ordinary edit."),
        feedback: None,
    })
}

fn apply_dispatch_request_plan(
    staged: &mut Store,
    request_id: u64,
    run: AgentRun,
) -> Result<CommandOutcome, CommandError> {
    validate_dispatch_lifecycle(&run)?;
    let request = staged
        .research_requests()
        .iter()
        .find(|request| request.id == request_id)
        .ok_or_else(|| {
            CommandError::Rejected("The planning request is no longer available.".into())
        })?;
    let owner = run.planning_owner.as_ref().ok_or_else(|| {
        CommandError::Rejected("The planning run has no immutable request owner.".into())
    })?;
    if owner.request_id != request_id || owner.revision != request.revision {
        return Err(CommandError::Rejected(
            "The planning run belongs to an older request revision.".into(),
        ));
    }
    if staged.request_is_archived(request) {
        return Err(CommandError::Rejected(
            "Restore the archived topic before planning.".into(),
        ));
    }
    if !staged
        .projects()
        .iter()
        .any(|project| project.id == request.project_id && !project.directory.is_empty())
    {
        return Err(CommandError::Rejected(
            "The planning project is no longer available.".into(),
        ));
    }
    if staged
        .request_attempts(request_id)
        .iter()
        .any(|attempt| matches!(attempt.status.as_str(), "Queued" | "Running" | "Cancelling"))
    {
        return Err(CommandError::Rejected(
            "This request already has an active planning attempt.".into(),
        ));
    }
    let signature = staged
        .request_plan_signature(request_id)
        .map_err(CommandError::Rejected)?;
    if run.input_signature != signature {
        return Err(CommandError::Rejected(
            "The planning request inputs changed before dispatch; generate the plan again.".into(),
        ));
    }
    if staged.runs().iter().any(|existing| existing.id == run.id) {
        return Err(CommandError::Rejected(
            "This run identifier is already in use.".into(),
        ));
    }
    let run_id = run.id;
    staged.push_run(run);
    if let Some(request) = staged.request_mut(request_id) {
        request.planning_run_id = Some(run_id);
    }
    Ok(CommandOutcome {
        subject: Some(run_id),
        effects: vec![CommandEffect::QueueRun { run_id }],
        undo: UndoDecision::NotUndoable("Submitting a run is not an ordinary edit."),
        feedback: None,
    })
}

fn apply_dispatch_regeneration(
    staged: &mut Store,
    source_id: u64,
    _style: &str,
    run: AgentRun,
) -> Result<CommandOutcome, CommandError> {
    validate_dispatch_lifecycle(&run)?;
    if staged.runs().iter().any(|existing| existing.id == run.id) {
        return Err(CommandError::Rejected(
            "This run identifier is already in use.".into(),
        ));
    }
    let source = staged
        .runs()
        .iter()
        .find(|source| source.id == source_id)
        .ok_or_else(|| {
            CommandError::Rejected("The report source is no longer available.".into())
        })?;
    if source.status != "Succeeded"
        || source.research_kind != Some(ResearchKind::Advise)
        || source.output.trim().is_empty()
    {
        return Err(CommandError::Rejected(
            "Choose a completed final report to regenerate.".into(),
        ));
    }
    if source.task_id != run.task_id {
        return Err(CommandError::Rejected(
            "The regeneration run does not match its report source.".into(),
        ));
    }
    if staged.research_signature(source.task_id).as_ref() != Some(&source.input_signature)
        && !crate::research::is_historical_report_regeneration(&run)
    {
        return Err(CommandError::Rejected(
            "The report inputs changed; complete the updated research before regenerating.".into(),
        ));
    }
    if staged.research_pending_approval(source.task_id) {
        return Err(CommandError::Rejected(
            "Approve the current research plan before regenerating its report.".into(),
        ));
    }
    let task = staged
        .task(run.task_id)
        .ok_or_else(|| CommandError::Rejected("The regeneration task is unavailable.".into()))?;
    if staged.task_is_archived(run.task_id) || task.archived {
        return Err(CommandError::Rejected(
            "Restore the archived task or topic before regenerating its report.".into(),
        ));
    }
    if staged.runs().iter().any(|existing| {
        existing.task_id == run.task_id
            && existing.project_plan == run.project_plan
            && matches!(
                existing.status.as_str(),
                "Queued" | "Running" | "Cancelling" | "Recovering"
            )
    }) {
        return Err(CommandError::Rejected(
            "This task already has an active run.".into(),
        ));
    }
    let run_id = run.id;
    staged.push_run(run);
    Ok(CommandOutcome {
        subject: Some(run_id),
        effects: vec![CommandEffect::QueueRun { run_id }],
        undo: UndoDecision::NotUndoable("Submitting a run is not an ordinary edit."),
        feedback: None,
    })
}

fn validate_dispatch_lifecycle(run: &AgentRun) -> Result<(), CommandError> {
    if run.id == 0 {
        return Err(CommandError::Rejected(
            "A dispatch run must already have an identifier.".into(),
        ));
    }
    if run.status != "Queued" {
        return Err(CommandError::Rejected(
            "A dispatch run must be prepared into the queued lifecycle state.".into(),
        ));
    }
    if run.queued_at.trim().is_empty()
        || !run.started_at.is_empty()
        || run.ended_at.is_some()
        || run.exit_code.is_some()
    {
        return Err(CommandError::Rejected(
            "The dispatch run has an inconsistent queued lifecycle.".into(),
        ));
    }
    Ok(())
}

/// An ordinary edit or its inverse may change only the named task fields. Runs,
/// planning requests and publications are protected.
pub fn assert_ordinary_edit_preserved(before: &Store, after: &Store) -> Result<(), CommandError> {
    if before.runs() != after.runs()
        || before.research_requests() != after.research_requests()
        || before.publications() != after.publications()
        || before.report_publishing() != after.report_publishing()
    {
        return Err(CommandError::Conflict(
            "This edit would change protected run, approval or history state.".into(),
        ));
    }
    if after.next_id() < before.next_id() {
        return Err(CommandError::Conflict(
            "An ordinary edit may not decrease the workspace identifier sequence.".into(),
        ));
    }
    Ok(())
}

pub trait CommitSink {
    fn save(&self, store: &Store) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommandReceipt {
    pub subject: Option<u64>,
    pub effects: Vec<CommandEffect>,
    pub undo: UndoDecision,
    pub feedback: Option<CommandFeedback>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommitError {
    Stale {
        message: String,
        pending: PreparedCommand,
    },
    NotDurable {
        message: String,
        pending: PreparedCommand,
    },
}

impl CommitError {
    pub fn pending(&self) -> &PreparedCommand {
        match self {
            Self::Stale { pending, .. } | Self::NotDurable { pending, .. } => pending,
        }
    }
}

/// Pure commit guard. It never assigns a stale staged store and never returns a
/// receipt before the sink reports success. The caller executes effects only from
/// a successful receipt.
///
/// S0 is synchronous: the caller holds `&mut live` for the whole prepare/save/
/// assign sequence, and `CommitSink::save` cannot mutate `live`. That exclusive
/// borrow is the actual race protection here. A second check after the write is
/// only defense against a reentrant or buggy sink; it is **not** a guarantee for
/// a pipelined/background writer, because a stale disk write cannot be undone
/// after the fact. T14 must validate the generation and reject a stale commit
/// **before** writing to disk, then order acknowledgements.
pub fn commit_prepared(
    sink: &dyn CommitSink,
    live: &mut Store,
    last_saved: &mut Store,
    prepared: PreparedCommand,
) -> Result<CommandReceipt, CommitError> {
    if !prepared.base.matches(live) {
        return Err(CommitError::Stale {
            message: "The workspace changed after this command was prepared.".into(),
            pending: prepared,
        });
    }
    if let Err(message) = sink.save(&prepared.staged) {
        return Err(CommitError::NotDurable {
            message,
            pending: prepared,
        });
    }
    // S0 only: the exclusive `&mut` borrow means no background mutation can
    // interleave with the synchronous save. This re-check guards reentrancy, not
    // a concurrent writer. T14 must reject stale generations before disk commit;
    // post-write rejection cannot repair a durable lost update.
    if !prepared.base.matches(live) {
        return Err(CommitError::Stale {
            message: "The workspace changed while this command was being saved.".into(),
            pending: prepared,
        });
    }
    let PreparedCommand {
        staged, outcome, ..
    } = prepared;
    *live = staged;
    *last_saved = live.clone();
    Ok(CommandReceipt {
        subject: outcome.subject,
        effects: outcome.effects,
        undo: outcome.undo,
        feedback: outcome.feedback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct MemorySink {
        writes: RefCell<Vec<Store>>,
        fail: bool,
    }

    impl CommitSink for MemorySink {
        fn save(&self, store: &Store) -> Result<(), String> {
            if self.fail {
                return Err("injected write failure".into());
            }
            self.writes.borrow_mut().push(store.clone());
            Ok(())
        }
    }

    fn task_details_command(id: u64, title: &str) -> Command {
        Command::Edit(EditCommand::TaskDetails {
            id,
            title: title.into(),
            description: "updated description".into(),
            labels: vec!["Updated".into()],
            due_date: "2026-11-09".into(),
        })
    }

    fn stage_command(id: u64, stage: Stage) -> Command {
        Command::Edit(EditCommand::TaskStage { id, stage })
    }

    const PLAN: &str = r#"{"tasks":[
        {"title":"Collect one","instructions":"Collect one.","kind":"collect","depends_on":[]},
        {"title":"Analyze","instructions":"Analyze.","kind":"analyze","depends_on":[0]},
        {"title":"Report","instructions":"Report.","kind":"advise","depends_on":[1]}
    ]}"#;

    fn fixture_store() -> Store {
        let mut store = Store::empty();
        store.set_default_model("test/model".into());
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        store.research_config_mut().models = [
            "test/model".into(),
            "test/model".into(),
            "test/model".into(),
            "test/model".into(),
        ];
        store
    }

    fn mark_queued(run: &mut AgentRun) {
        run.status = "Queued".into();
        run.queued_at = "2026-11-08T00:00:00Z".into();
        run.started_at.clear();
        run.ended_at = None;
        run.exit_code = None;
    }

    fn ordinary_fixture() -> (Store, AgentRun) {
        let mut store = fixture_store();
        let topic = store.create_topic(1, "Ordinary topic").unwrap();
        let goal = store
            .create_research_goal_in_topic(
                "Ordinary goal".into(),
                "Check the ordinary fixture.".into(),
                1,
                Some(topic),
            )
            .unwrap();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        let mut run = store.prepare_run(steps[0]).unwrap();
        mark_queued(&mut run);
        (store, run)
    }

    fn prepare_dispatch(store: &Store, run: AgentRun) -> Result<PreparedCommand, CommandError> {
        let command = Command::DispatchRun { run };
        store.prepare_command(command.id(), CommandClass::StartOrExtend, command)
    }

    #[test]
    fn dispatch_stages_an_ordinary_run_and_queues_it_once() {
        let (store, run) = ordinary_fixture();
        let run_id = run.id;
        let prepared = prepare_dispatch(&store, run).unwrap();
        assert!(
            prepared
                .staged
                .runs()
                .iter()
                .any(|value| value.id == run_id)
        );
        assert_eq!(
            prepared.outcome.effects,
            vec![CommandEffect::QueueRun { run_id }]
        );
    }

    #[test]
    fn prepared_edit_leaves_the_original_store_untouched() {
        let store = Store::mock();
        let before = store.clone();
        let prepared = store
            .prepare_command(
                task_details_command(1, "Edited title").id(),
                CommandClass::OrdinaryEdit,
                task_details_command(1, "Edited title"),
            )
            .unwrap();

        assert_eq!(store, before, "prepare must not mutate the original");
        assert_eq!(prepared.staged.task(1).unwrap().title, "Edited title");
        match prepared.outcome.undo {
            UndoDecision::Record(UndoEntry::TaskFields { before, after, .. }) => {
                assert_ne!(before.title, after.title);
            }
            other => panic!("expected a task-fields inverse, got {other:?}"),
        }
    }

    #[test]
    fn task_details_undo_round_trips_and_preserves_history() {
        let mut live = Store::mock();
        live.simulate_run(1).unwrap();
        let history = live.runs().to_vec();
        let sink = MemorySink::default();
        let mut last_saved = live.clone();

        let prepared = live
            .prepare_command(
                task_details_command(1, "Edited title").id(),
                CommandClass::OrdinaryEdit,
                task_details_command(1, "Edited title"),
            )
            .unwrap();
        let receipt = commit_prepared(&sink, &mut live, &mut last_saved, prepared).unwrap();
        let UndoDecision::Record(entry) = receipt.undo else {
            panic!("expected a recorded inverse");
        };
        assert_eq!(live.runs(), history, "ordinary edit must not change runs");
        assert_eq!(live.task(1).unwrap().title, "Edited title");

        let prepared_undo = live.prepare_undo(entry).unwrap();
        let receipt = commit_prepared(&sink, &mut live, &mut last_saved, prepared_undo).unwrap();
        assert_eq!(receipt.undo, UndoDecision::NoOp);
        assert_eq!(
            live.task(1).unwrap().title,
            "Polish task details and navigation"
        );
        assert_eq!(live.runs(), history, "undo must not change run history");
        assert!(
            live.task(1)
                .unwrap()
                .activity
                .last()
                .is_some_and(|event| event.contains("Undo: task details restored")),
            "undo appends an event rather than truncating history"
        );
        assert_eq!(sink.writes.borrow().len(), 2);
    }

    #[test]
    fn task_stage_inverse_restores_approval_without_touching_runs() {
        let mut live = Store::mock();
        let goal = live
            .create_research_goal("Goal".into(), "Brief".into(), 1)
            .unwrap();
        live.set_stage(goal, Stage::InProgress).unwrap();
        live.simulate_run(1).unwrap();
        let history = live.runs().to_vec();
        let before_stage = live.task(goal).unwrap().stage;
        let before_approved = live.task(goal).unwrap().approved_plan.clone();
        assert!(before_approved.is_some(), "planned research is approved");

        let sink = MemorySink::default();
        let mut last_saved = live.clone();
        let prepared = live
            .prepare_command(
                stage_command(goal, Stage::Backlog).id(),
                CommandClass::OrdinaryEdit,
                stage_command(goal, Stage::Backlog),
            )
            .unwrap();
        let receipt = commit_prepared(&sink, &mut live, &mut last_saved, prepared).unwrap();
        let UndoDecision::Record(entry) = receipt.undo else {
            panic!("expected a recorded inverse");
        };
        assert_eq!(live.task(goal).unwrap().approved_plan, None);

        let prepared_undo = live.prepare_undo(entry).unwrap();
        commit_prepared(&sink, &mut live, &mut last_saved, prepared_undo).unwrap();
        assert_eq!(live.task(goal).unwrap().stage, before_stage);
        assert_eq!(live.task(goal).unwrap().approved_plan, before_approved);
        assert_eq!(live.runs(), history, "stage undo must not change runs");
    }

    #[test]
    fn noop_stage_returns_noop_and_does_not_rewrite_fields() {
        let store = Store::mock();
        let stage = store.task(1).unwrap().stage;
        let prepared = store
            .prepare_command(
                stage_command(1, stage).id(),
                CommandClass::OrdinaryEdit,
                stage_command(1, stage),
            )
            .unwrap();
        assert_eq!(prepared.outcome.undo, UndoDecision::NoOp);
        assert_eq!(
            TaskFields::from_task(prepared.staged.task(1).unwrap()),
            TaskFields::from_task(store.task(1).unwrap())
        );
    }

    #[test]
    fn undo_conflicts_when_the_target_changed_after_preparation() {
        let mut live = Store::mock();
        let sink = MemorySink::default();
        let mut last_saved = live.clone();
        let prepared = live
            .prepare_command(
                task_details_command(1, "First edit").id(),
                CommandClass::OrdinaryEdit,
                task_details_command(1, "First edit"),
            )
            .unwrap();
        let receipt = commit_prepared(&sink, &mut live, &mut last_saved, prepared).unwrap();
        let UndoDecision::Record(entry) = receipt.undo else {
            panic!("expected a recorded inverse");
        };
        let pending = live.prepare_undo(entry).unwrap();

        live.task_mut(1).unwrap().title = "A newer edit".into();
        let before = live.clone();
        let error = reprepare(pending, &live).unwrap_err();
        assert!(matches!(error, CommandError::Conflict(_)));
        assert_eq!(live, before, "conflict must not assign or mutate");
        assert_eq!(live.task(1).unwrap().title, "A newer edit");
    }

    #[test]
    fn stale_prepared_store_is_rejected_after_a_background_completion() {
        let mut live = Store::mock();
        let mut last_saved = live.clone();
        let sink = MemorySink::default();
        let prepared = live
            .prepare_command(
                task_details_command(1, "Queued edit").id(),
                CommandClass::OrdinaryEdit,
                task_details_command(1, "Queued edit"),
            )
            .unwrap();
        // Simulate a completion/history change between prepare and commit.
        live.simulate_run(1).unwrap();
        let after_completion = live.clone();

        let error = commit_prepared(&sink, &mut live, &mut last_saved, prepared).unwrap_err();
        assert!(matches!(error, CommitError::Stale { .. }));
        assert_eq!(
            live, after_completion,
            "stale commit must not overwrite newer state"
        );
        assert_eq!(
            live.task(1).unwrap().title,
            "Polish task details and navigation",
            "the stale edit was not applied"
        );
        assert!(
            sink.writes.borrow().is_empty(),
            "no write may happen on stale base"
        );
        assert_eq!(live.runs().len(), 1, "the new completion survives");
    }

    #[test]
    fn reprepare_keeps_newer_history_and_applies_the_same_typed_edit() {
        let mut live = Store::mock();
        let mut last_saved = live.clone();
        let sink = MemorySink::default();
        let pending = live
            .prepare_command(
                task_details_command(1, "Queued edit").id(),
                CommandClass::OrdinaryEdit,
                task_details_command(1, "Queued edit"),
            )
            .unwrap();
        live.simulate_run(1).unwrap();
        let history = live.runs().to_vec();

        let fresh = reprepare(pending, &live).unwrap();
        commit_prepared(&sink, &mut live, &mut last_saved, fresh).unwrap();
        assert_eq!(live.task(1).unwrap().title, "Queued edit");
        assert_eq!(
            live.runs(),
            history,
            "reprepare must not drop the newer run"
        );
    }

    #[test]
    fn failing_sink_returns_pending_without_changing_live_state() {
        let mut live = Store::mock();
        let mut last_saved = live.clone();
        let sink = MemorySink {
            fail: true,
            ..MemorySink::default()
        };
        let prepared = live
            .prepare_command(
                task_details_command(1, "Must not apply").id(),
                CommandClass::OrdinaryEdit,
                task_details_command(1, "Must not apply"),
            )
            .unwrap();
        let before = live.clone();
        let error = commit_prepared(&sink, &mut live, &mut last_saved, prepared).unwrap_err();
        assert!(matches!(error, CommitError::NotDurable { .. }));
        assert_eq!(live, before);
        assert_eq!(last_saved, before);
        assert_eq!(error.pending().id.kind, "task_details");
    }

    #[test]
    fn protected_history_guard_rejects_a_changed_run() {
        let mut store = Store::mock();
        store.simulate_run(1).unwrap();
        let before = store.clone();
        store.run_at_mut(0).unwrap().status = "Succeeded".into();
        assert!(matches!(
            assert_ordinary_edit_preserved(&before, &store),
            Err(CommandError::Conflict(_))
        ));
    }

    #[test]
    fn command_identity_must_match_its_target() {
        let store = Store::mock();
        let wrong = CommandId::new("wrong", 99, "wrong");
        let err = store
            .prepare_command(
                wrong,
                CommandClass::OrdinaryEdit,
                task_details_command(1, "Edit"),
            )
            .unwrap_err();
        assert!(matches!(err, CommandError::Rejected(_)));
    }
}
