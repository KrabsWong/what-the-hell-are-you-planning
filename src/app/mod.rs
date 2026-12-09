use crate::domain::Task;
use crate::domain::*;
use crate::{opencode, persistence::Storage};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

pub use agent_runtime::research_runtime::ActiveRun;
pub enum AttachmentImport {
    Progress(String),
    /// Completion carries the workspace root captured when the import started.
    /// Later events must clean up or attach against that original root, never a
    /// root derived after the user switched workspaces.
    Complete(
        u64,
        PathBuf,
        Vec<Result<crate::attachments::Attachment, String>>,
    ),
}

/// Where a plan-stage material belongs. The composer draft has no persisted
/// request yet; the understanding view edits an existing request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanningAttachmentTarget {
    Draft,
    Request(u64),
}

pub(crate) enum PlanningAttachmentImport {
    Progress(String),
    Complete(
        PlanningAttachmentTarget,
        PathBuf,
        Vec<Result<crate::attachments::Attachment, String>>,
    ),
}
type Discovery = Result<(String, Vec<String>), String>;

#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    All,
    Project(u64),
    Topic(u64),
    Archive,
    Research,
    Automations,
    AutomationRuns,
    Settings,
}
/// Result of admitting one run to the execution queue. Navigation is separate:
/// background dispatch returns this value to its caller, while an explicit user
/// command decides whether to open a progress surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunDispatch {
    pub run_id: u64,
    pub automation_owned: bool,
}

/// Result of a background run submission. `PendingAdmission` means the run is
/// accepted but its run record is not durable yet; it must not be treated as a
/// queue failure or a launched attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunSubmission {
    Dispatched(RunDispatch),
    PendingAdmission { run_id: u64, automation_owned: bool },
    Rejected,
}

/// A batch step whose run was accepted by durable admission but whose run
/// record is not durable yet. The batch generation pins it to the batch that
/// requested it so a receipt can never bind into a later, unrelated batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingBatchRun {
    pub run_id: u64,
    pub goal: u64,
    pub step: u64,
    pub batch_generation: u64,
}

/// One in-flight durable dispatch tracked by its unique `operation_key`.
/// Multiple concurrent dispatches (parallel goal steps and automations) can
/// progress independently through Durable -> LaunchClaim -> Queue -> Ack.
#[derive(Clone, Debug)]
pub(crate) struct InflightAdmission {
    pub id: crate::dispatch_admission::AdmissionId,
    pub task_id: u64,
    pub project_plan: Option<u64>,
    pub request_id: Option<u64>,
    pub files: Vec<std::path::PathBuf>,
    pub claim_pending: Option<std::sync::Arc<crate::dispatch_intent::AdmissionParts>>,
    pub ack_pending: bool,
}

/// Ordered retirement phase for a cancelled pre-launch dispatch. The durable
/// dispatch intent is removed first; only its acknowledgement allows the
/// cancellation marker to be removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CancelRetirePhase {
    Intent,
    Marker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingCancelRetire {
    pub operation_key: String,
    pub run_id: u64,
    pub phase: CancelRetirePhase,
    /// The current phase request was enqueued; do not enqueue it again.
    pub requested: bool,
}

pub(crate) struct PreparedRunDispatch {
    pub run: AgentRun,
    pub files: Vec<PathBuf>,
}

/// A failed dispatch commit retains only the intent, never the old run id or
/// full staged store. Retry rebuilds the run from the current store.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LaunchIntent {
    Occurrence(u64),
    Task(u64),
    RequestPlan {
        request_id: u64,
    },
    ProjectPlan {
        project_id: u64,
    },
    ReportRegeneration {
        source_id: u64,
        style: String,
        occurrence: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingDispatch {
    pub intent: LaunchIntent,
    pub files: Vec<PathBuf>,
}

/// One chronological Undo entry. Every entry is a typed scoped inverse; there
/// is no whole-Store snapshot path and no parallel legacy mirror.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UndoRecord {
    TaskEdit(crate::scoped_edit::TaskEditUndo),
    Comment(crate::scoped_edit::CommentEditUndo),
    Material(crate::scoped_material::MaterialUndo),
    Settings(crate::scoped_settings::SettingsUndo),
    Domain(crate::scoped_domain::DomainUndo),
}

fn undo_entry_references_reserved(entry: &UndoRecord, reserved: &[String]) -> bool {
    if reserved.is_empty() {
        return false;
    }
    let references = match entry {
        UndoRecord::Material(undo) => undo.reference_paths(),
        UndoRecord::TaskEdit(_)
        | UndoRecord::Comment(_)
        | UndoRecord::Settings(_)
        | UndoRecord::Domain(_) => Vec::new(),
    };
    references.iter().any(|path| reserved.contains(path))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UndoStack {
    entries: Vec<UndoRecord>,
}

impl UndoStack {
    fn push(&mut self, entry: UndoRecord) {
        self.entries.push(entry);
        if self.entries.len() > 30 {
            self.entries.remove(0);
        }
    }

    pub(crate) fn push_domain(&mut self, undo: crate::scoped_domain::DomainUndo) {
        self.push(UndoRecord::Domain(undo));
    }

    pub(crate) fn push_task_edit(&mut self, undo: crate::scoped_edit::TaskEditUndo) {
        self.push(UndoRecord::TaskEdit(undo));
    }

    pub(crate) fn push_comment(&mut self, undo: crate::scoped_edit::CommentEditUndo) {
        self.push(UndoRecord::Comment(undo));
    }

    pub(crate) fn push_material(&mut self, undo: crate::scoped_material::MaterialUndo) {
        self.push(UndoRecord::Material(undo));
    }

    pub(crate) fn push_settings(&mut self, undo: crate::scoped_settings::SettingsUndo) {
        self.push(UndoRecord::Settings(undo));
    }

    pub(crate) fn pop(&mut self) -> Option<UndoRecord> {
        self.entries.pop()
    }

    pub(crate) fn peek(&self) -> Option<&UndoRecord> {
        self.entries.last()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn material_reference_paths(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                UndoRecord::Material(undo) => Some(undo.reference_paths()),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

pub use planning_core::workflow::AllStatus;
pub struct Draft {
    pub id: u64,
    pub project: u64,
    pub stage: Stage,
    pub title: Entity<InputState>,
    pub description: Entity<TextareaState>,
    pub due: Entity<InputState>,
}
#[derive(Clone, Debug)]
pub(crate) struct DispatchStatusRetirement {
    pub key: String,
    pub run_id: u64,
    pub rerun: bool,
    pub replacement: Option<u64>,
    /// No claim remains (never existed or its removal was acknowledged).
    pub claim_done: bool,
    pub claim_enqueued: bool,
    pub decision_enqueued: bool,
    pub decision_started: bool,
}

pub struct TaskApp {
    pub store: Store,
    /// T12 S2: typed route identity. `scope()` is a read-only projection; no
    /// writable `scope` field exists on the app.
    pub(crate) nav: crate::navigation_route::NavState,
    pub all_status: AllStatus,
    pub sidebar_scroll: ScrollHandle,
    pub sidebar_reveal: Option<u64>,
    pub sidebar_selected_row: ScrollHandle,
    pub detail_scroll: ScrollHandle,
    pub result_scroll: ScrollHandle,
    pub tabs: Vec<u64>,
    pub expanded_sidebar_projects: Vec<u64>,
    pub collapsed_sidebar_goals: Vec<u64>,
    pub sidebar_split: Entity<gpui_kit::base::ResizableState>,
    pub(crate) workspace_menu_open: bool,
    #[cfg(target_os = "macos")]
    pub(crate) native_glass: Option<std::rc::Rc<crate::native_glass::NativeGlass>>,
    pub results_split: Entity<gpui_kit::base::ResizableState>,
    pub search: Entity<InputState>,
    /// Global search overlay (footer Search / ⌘K), separate from the list-local
    /// `search` filter above.
    pub global_search: Entity<InputState>,
    pub global_search_ui: crate::global_search::GlobalSearchUi,
    pub global_search_focus: FocusHandle,
    pub draft: Option<Draft>,
    /// T21 Phase 2a: a Save that opened the blocking impact review. This is
    /// pending user input, never a save or durability claim.
    pub(crate) research_save_impact: Option<crate::research_input_app::PendingResearchSave>,
    /// T21 Phase 2c: task whose retained result versions are open, and the
    /// selected run.
    pub(crate) previous_versions_task: Option<u64>,
    pub(crate) previous_versions_run: Option<u64>,
    pub(crate) previous_versions_scroll: ScrollHandle,
    pub(crate) previous_version_text: Option<Entity<gpui_kit::base::text::TextViewState>>,
    /// Concrete first control focused when a T21 modal opens, so native focus
    /// lands on an actionable control rather than only the trap container.
    pub(crate) dialog_first_focus: FocusHandle,
    /// T19 opener for ordinary application dialogs. Restored on close/cancel.
    pub(crate) dialog_opener_focus: Option<gpui_kit::WeakFocusHandle>,
    pub(crate) research_save_opener: Option<FocusHandle>,
    pub(crate) previous_versions_opener: Option<FocusHandle>,
    pub report_regeneration: Option<(u64, Entity<TextareaState>)>,
    pub toast: String,
    /// Version offered by Sparkle, if an update is available.
    pub update_available: Option<String>,
    pub error: String,
    /// A retained launch that is waiting for the previous durable receipt.
    /// This is normal in-flight state, not a failure.
    pub(crate) dispatch_waiting: Option<String>,
    pub task_start_feedback: Option<(u64, String)>,
    pub save_feedback: Option<Result<String, String>>,
    pub show_display: bool,
    pub show_done: bool,
    pub compact: bool,
    pub collapsed: Vec<u64>,
    pub undo: UndoStack,
    /// A task-editor save whose durable write failed. The editor draft and T21
    /// review remain; retry re-prepares against the current store.
    pub(crate) pending_task_edit: Option<crate::task_edit_app::PendingTaskEdit>,
    pub(crate) pending_comment_edit: Option<crate::task_edit_app::PendingCommentEdit>,
    pub(crate) pending_material_edit: Option<crate::material_app::PendingMaterialEdit>,
    pub(crate) material_verifier: crate::material_verify::MaterialVerifier,
    pub(crate) pending_material_job: Option<crate::material_app::PendingMaterialJob>,
    pub(crate) material_cleanup_reserved: Vec<String>,
    pub(crate) pending_cleanup_retry: Vec<crate::scoped_material::CleanupObligation>,
    /// Set when a durable automation mutation discarded undo entries that could
    /// otherwise restore stale definitions, occurrences, cursors or approvals.
    /// The footer shows this instead of "Nothing to undo".
    pub undo_invalidation: Option<String>,
    /// Failed fail-closed command retained for reprepare against the current store.
    pub(crate) pending_commit: Option<crate::domain_command::PreparedCommand>,
    /// Failed emergency stop retained for retry; external work is already stopped.
    pub(crate) pending_stop: Option<crate::domain_command::PreparedCommand>,
    /// Failed dispatch retained as intent; retry rebuilds run/ids from current state.
    pub(crate) pending_dispatch: Option<PendingDispatch>,
    /// Retry intents held behind an older pending save. They are replayed after
    /// that save resolves and always rebuild from the current store.
    pub(crate) deferred_dispatches: Vec<PendingDispatch>,
    /// Exact reserved dispatch (run id included) retained across busy/backpressure
    /// retries; generic reprepare must never allocate a new identity.
    pub(crate) pending_dispatch_reserved: Option<(LaunchIntent, AgentRun, Vec<std::path::PathBuf>)>,
    /// L1b durable dispatch admission. None keeps the accepted synchronous path.
    pub(crate) dispatch_admission: Option<crate::dispatch_admission::DispatchAdmissionAdapter>,
    /// Multi-entry in-flight admissions keyed by `operation_key`.
    pub(crate) dispatch_inflight: std::collections::BTreeMap<String, InflightAdmission>,
    /// Legacy single-slot projection of the head in-flight admission (kept in
    /// sync by `sync_dispatch_compat_slots` for existing QA/UI readers).
    pub(crate) dispatch_awaiting: Option<crate::dispatch_admission::AdmissionId>,
    /// Batch run bindings accepted but not yet present in the durable store.
    pub(crate) batch_pending_runs: Vec<PendingBatchRun>,
    /// Monotonic batch identity source. Every new/replaced batch gets a fresh
    /// generation so a late admission receipt cannot join a later batch.
    pub(crate) batch_generation_seq: u64,
    /// Runs cancelled while their dispatch was still pre-ACK. The durable
    /// receipt must retire them without claiming or spawning.
    pub(crate) dispatch_cancelled: std::collections::BTreeMap<u64, String>,
    /// Receipt-ordered retirement of a cancelled dispatch intent and marker.
    pub(crate) dispatch_cancel_retire: Vec<PendingCancelRetire>,
    /// The persistence worker cannot progress dispatch work until an explicit
    /// retry. The bounded pump must stop instead of polling a parked group.
    pub(crate) dispatch_parked: bool,
    /// QA-only one-shot hold after a durable receipt but before its launch claim.
    #[cfg(feature = "qa")]
    pub(crate) qa_hold_claim: bool,
    /// Files recomputed for the dispatch, kept until its durable receipt.
    pub(crate) dispatch_awaiting_files: Option<Vec<std::path::PathBuf>>,
    pub(crate) dispatch_admission_error: Option<String>,
    /// Operation keys whose durable payload was already merged in this session.
    pub(crate) dispatch_applied: std::collections::BTreeSet<String>,
    /// Operation keys already handed to the scheduler in this session.
    pub(crate) dispatch_launched: std::collections::BTreeSet<String>,
    /// Set while the worker owns an acknowledgement that has not been confirmed.
    pub(crate) dispatch_ack_pending: Option<crate::dispatch_admission::AdmissionId>,
    pub(crate) dispatch_resolution_pending: Option<(String, u64, bool, Option<u64>)>,
    pub(crate) dispatch_resolution_new: Option<(String, u64)>,
    /// Status receipt is durable; claim/marker retirement is retried until the
    /// matching `LaunchClaimReleased`/`ResolutionReleased` event, never merely
    /// on enqueue success.
    pub(crate) dispatch_status_durable: Option<DispatchStatusRetirement>,
    pub(crate) dispatch_resolution_launch_pending: Option<String>,
    pub(crate) dispatch_claim_pending: Option<(
        crate::dispatch_admission::AdmissionId,
        std::sync::Arc<crate::dispatch_intent::AdmissionParts>,
    )>,
    /// Active batch runs whose Stop request is still waiting for a terminal event.
    pub(crate) batch_stop_waiting: Vec<u64>,
    pub(crate) dispatch_recovery_done: bool,
    #[cfg(feature = "qa")]
    pub(crate) qa_dispatch_fake: Option<crate::dispatch_admission::FakeDispatchRunner>,
    #[cfg(feature = "qa")]
    pub(crate) qa_storage_writes: std::cell::Cell<usize>,
    /// Occurrences with a stop intent that must not be auto-restarted.
    pub(crate) stop_intents: Vec<crate::domain_command::StopIntent>,
    /// Malformed/unreadable/newer stop journal. Automation recovery and
    /// admission stay paused until the user resolves it.
    pub(crate) stop_journal_error: Option<String>,
    pub focus: FocusHandle,
    pub modal_focus: FocusHandle,
    pub new_project: Option<Entity<InputState>>,
    pub(crate) topic_move: Option<crate::topic_views::TopicMoveDialog>,
    pub(crate) project_rename: Option<(u64, Entity<InputState>)>,
    pub topic_editor: Option<(u64, Option<u64>, Entity<InputState>)>,
    pub collapsed_sidebar_topics: Vec<u64>,
    pub research_topic: Option<u64>,
    pub planning_project: Option<u64>,
    pub planning_topic: Option<u64>,
    pub planning_replan_source: Option<u64>,
    /// Visible, validated destination of the open research-request form.
    pub planning_destination: Option<crate::navigation_context::CreationMode>,
    /// Instance generation of the open planning composer. Reopening the same
    /// destination/text creates a new generation so a late save receipt cannot
    /// close or reset the new form.
    pub(crate) planning_form_epoch: u64,
    /// Why the current destination is invalid or was replaced; shown in the form.
    pub planning_destination_error: Option<String>,
    /// Control that opened the research-request form, restored when it closes.
    pub(crate) planning_opener_focus: Option<gpui_kit::FocusHandle>,
    pub(crate) task_detail_modal: Option<u64>,
    pub(crate) task_detail_modal_opener: Option<gpui_kit::FocusHandle>,
    pub project_brief: Entity<TextareaState>,
    pub(crate) understanding_editor: Option<(u64, Entity<TextareaState>)>,
    pub(crate) understanding_editor_subscription: Option<Subscription>,
    pub(crate) understanding_history_expanded: Option<u64>,
    pub storage: Option<Storage>,
    /// Ordinary and command writes are submitted as typed groups to the existing
    /// bounded persistence worker; the legacy writer is never used in this mode.
    pub(crate) live_save_enabled: bool,
    /// A v4 workspace was selected. Legacy writes must never be used, even if
    /// the worker failed to attach; the backend stays unavailable until retry.
    pub(crate) live_required: bool,
    pub(crate) live_attach: Option<(PathBuf, PathBuf, u64)>,
    /// Cloud-primary session for this window. `None` means the local SQLite
    /// backend is active.
    pub(crate) remote_attach: Option<crate::remote_storage::RemoteRuntime>,
    /// Central `planning-server` Research session. `None` for local and
    /// Cloudflare D1 modes.
    pub(crate) server_attach: Option<crate::server_client::ServerSession>,
    pub(crate) server_stream: Option<crate::server_client::ServerEventStream>,
    pub(crate) server_status: crate::server_client::ServerConnectionStatus,
    pub(crate) server_status_reason: Option<String>,
    pub(crate) server_applied_rev: u64,
    /// A `SnapshotRequired` refresh has not completed yet.
    pub(crate) server_snapshot_pending: bool,
    /// True while a snapshot fetch is running; prevents duplicate refreshes.
    pub(crate) server_snapshot_inflight: bool,
    /// Exponential retry delay after a failed snapshot refresh, in seconds.
    pub(crate) server_snapshot_backoff_secs: u64,
    /// Earliest time to retry a failed snapshot refresh.
    pub(crate) server_snapshot_retry_at: Option<std::time::Instant>,
    pub(crate) server_run_text: std::collections::BTreeMap<u64, String>,
    /// Transient diagnostics streamed for a live server attempt. They stay out
    /// of the workspace so a store patch remains the authoritative log source.
    pub(crate) server_run_logs: std::collections::BTreeMap<u64, Vec<String>>,
    /// True while the app is configured for `storage_mode: "server"`, even
    /// before the first bootstrap finishes.
    pub(crate) server_mode: bool,
    pub(crate) remote_attachment_fetches:
        std::cell::RefCell<std::collections::BTreeMap<String, Option<std::time::Instant>>>,
    pub(crate) live_save_inflight_epoch: Option<u64>,
    pub(crate) live_command_generation: Option<u64>,
    pub(crate) live_command_applying: bool,
    /// Exact ordered continuation for a form/command/runtime write. At most one
    /// primary continuation exists; a second form save is rejected instead of
    /// overwriting it.
    pub(crate) live_primary: Option<crate::live_save_app::LivePending>,
    /// Ordinary coalesced writes and runtime post-commit effects in submission
    /// order. Bounded; compatible effects are merged instead of dropped.
    pub(crate) live_followups: std::collections::VecDeque<crate::live_save_app::LiveGroup>,
    pub(crate) live_workspace: Option<u64>,
    /// Submission/worker failure kept distinct from the pending state. The dirty
    /// edits remain in memory and retry; no effects run.
    pub(crate) live_failure: Option<String>,
    /// Transient startup reason (worker not ready). Never a workspace failure.
    pub(crate) live_pending_reason: Option<String>,
    pub(crate) live_retry_at: Option<Instant>,
    /// One-shot runtime callbacks rejected by continuation backpressure. They
    /// retain only stable identities and are replayed from the bounded pump
    /// after acknowledgements free capacity; no user input or restart is needed.
    pub(crate) live_deferred_runs: std::collections::VecDeque<u64>,
    pub(crate) floating_toasts: Vec<crate::views::FloatingToast>,
    pub(crate) next_floating_toast_id: u64,
    pub(crate) last_floating_toast_text: String,
    pub(crate) last_floating_automation_feedback: Option<Result<String, String>>,
    pub(crate) live_deferred_after_run: std::collections::VecDeque<(u64, u64)>,
    pub(crate) live_deferred_recovery: bool,
    /// Graceful quit/close: the worker and lock stay alive until every accepted
    /// mutation is durable. The window is not closed on failure.
    pub(crate) quit_requested: bool,
    pub(crate) quit_sender: Option<std::sync::mpsc::Sender<bool>>,
    pub(crate) quit_stopping:
        Option<std::sync::mpsc::Receiver<Vec<crate::live_save_app::StoppedRun>>>,
    pub(crate) window_close_requested: bool,
    pub(crate) window_close_ready: bool,
    pub(crate) window_close_registered: bool,
    pub(crate) pending_workspace_switch: Option<Storage>,
    /// Sidecar that must be removed after its recovered delta is durable.
    pub(crate) live_recovery_path: Option<PathBuf>,
    /// T15 off-thread indexed history and on-demand report bodies.
    pub(crate) history_reader: Option<crate::history_reader::HistoryReader>,
    pub(crate) history_cache: std::collections::BTreeMap<u64, crate::history_reader::HistoryCache>,
    pub(crate) run_body_state: std::collections::BTreeMap<u64, crate::history_reader::BodyLoad>,
    pub(crate) history_request_seq: u64,
    pub(crate) pending_result_navigation: Option<crate::navigation::PendingResultNavigation>,
    /// Window-dependent acknowledgements (focus/navigation/draft cleanup).
    pub(crate) deferred_ui: Vec<crate::live_save_app::DeferredUiAction>,
    pub startup: crate::startup::Startup,
    pub workspace_required: bool,
    pub workspace_choice: Option<PathBuf>,
    pub workspace_root: Option<PathBuf>,
    pub workspace_setup: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    pub storage_error: String,
    pub(crate) last_saved: Store,
    pub(crate) last_save: Instant,
    pub(crate) _storage_lock: Option<std::fs::File>,
    pub executable_input: Entity<InputState>,
    pub codex_executable_input: Entity<InputState>,
    pub directory_input: Entity<InputState>,
    pub directory_project: Option<u64>,
    pub connection_project: u64,
    pub connection_status: String,
    pub opencode_version: Option<(String, String)>,
    pub available_models: Vec<String>,
    pub codex_models: Vec<String>,
    pub codex_status: String,
    pub codex_version: Option<String>,
    pub codex_discovery: Option<mpsc::Receiver<Result<crate::codex::Discovery, String>>>,
    pub settings_scroll: ScrollHandle,
    pub global_model: Entity<InputState>,
    pub fallback_model: Entity<InputState>,
    pub model_profile_name: Entity<InputState>,
    pub creating_model_profile: bool,
    pub publishing_inputs: [Entity<InputState>; 3],
    pub notification_destination_input: Entity<InputState>,
    pub publishing_scan_requested: bool,
    pub publishing_job: Option<(String, mpsc::Receiver<crate::report_publish::PublishEvent>)>,
    pub notification_job: Option<(
        String,
        mpsc::Receiver<crate::notification::NotificationEvent>,
    )>,
    discovery: Option<mpsc::Receiver<(PathBuf, Discovery)>>,
    pub active_runs: Vec<ActiveRun>,
    pub queued_runs: Vec<(u64, Vec<PathBuf>)>,
    pub expanded_run_sources: Option<u64>,
    pub expanded_run_appendix: Option<u64>,
    pumping: bool,
    pub research_title: Entity<InputState>,
    pub research_brief: Entity<TextareaState>,
    pub research_project: u64,
    pub research_models: [Entity<InputState>; 4],
    pub ego_input: Entity<InputState>,
    pub gateway_url_input: Entity<InputState>,
    pub gateway_token_input: Entity<InputState>,
    pub ego_status: String,
    pub ego_probe: Option<mpsc::Receiver<Result<String, String>>>,
    pub research_model_picker: Option<EntityId>,
    pub research_model_initial: SharedString,
    pub research_sequences: std::collections::BTreeSet<u64>,
    pub todo_batch: Option<crate::batch::TodoBatch>,
    pub(crate) recovery: crate::recovery::Recovery,
    pub launch_logo: Entity<crate::brand::LaunchLogo>,
    pub(crate) sidebar_surface: Option<Entity<crate::shell_surfaces::SidebarSurface>>,
    pub(crate) brand_overlay: Option<Entity<crate::shell_surfaces::BrandOverlay>>,
    pub(crate) content_surface: Option<Entity<crate::shell_surfaces::ContentSurface>>,
    pub(crate) automation_result_surface:
        Option<Entity<crate::shell_surfaces::AutomationResultSurface>>,
    pub(crate) footer_bar: Option<Entity<crate::shell_surfaces::FooterBar>>,
    pub materials_focus: FocusHandle,
    pub attachment_status: String,
    pub attachment_started: Option<Instant>,
    pub attachment_import: Option<mpsc::Receiver<AttachmentImport>>,
    /// Materials staged in the open research-request composer before the
    /// request is saved.
    pub(crate) planning_attachments: Vec<crate::attachments::Attachment>,
    pub(crate) planning_attachment_import: Option<mpsc::Receiver<PlanningAttachmentImport>>,
    pub(crate) planning_attachment_started: Option<Instant>,
    pub(crate) planning_attachment_status: String,
    pub show_run_result: bool,
    pub expanded_request_brief: Option<u64>,
    pub render_statuses:
        std::cell::RefCell<std::collections::HashMap<u64, crate::workflow::TaskStatus>>,
    pub render_executions: std::cell::RefCell<
        std::collections::HashMap<u64, crate::execution_status::ExecutionStatus>,
    >,
    pub render_status_epoch: std::cell::Cell<u64>,
    pub collection_cache: std::cell::RefCell<Option<crate::views::CollectionRowsCache>>,
    pub automation_ui: crate::automation_views::AutomationUi,
    /// T10 return context and recent-surface memory.
    pub(crate) navigation: crate::navigation_context_app::NavigationState,
    pub automation_generation: u64,
    pub automation_timer_armed: bool,
    pub automation_fake_mode: bool,
    pub automation_fake_hold: bool,
    pub automation_backoff_until: Option<Instant>,
    pub automation_started: std::collections::HashMap<u64, Instant>,
    pub automation_fake: Option<crate::automation_runtime::FakeAutomationRunner>,
    pub _subscriptions: Vec<Subscription>,
}
impl TaskApp {
    pub fn discovering_models(&self) -> bool {
        self.discovery.is_some()
    }
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut app = Self::with_store(Store::empty(), window, cx);
        app.workspace_required = true;
        match crate::remote_config::RemoteConfig::load() {
            Ok(Some(config)) => {
                app.server_mode = true;
                app.workspace_root =
                    Some(std::path::PathBuf::from(config.local_workspace_dir.trim()));
                app.begin_server_workspace_open(config, cx);
            }
            Ok(None) => {
                app.storage_error =
                    "Central server configuration (remote-config.json) is missing.".into();
            }
            Err(e) => app.storage_error = e,
        }
        for input in [
            &app.executable_input,
            &app.codex_executable_input,
            &app.ego_input,
        ] {
            app._subscriptions
                .push(cx.subscribe(input, |_, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
        }
        app.startup.required = true;
        app.startup.silent = !app.workspace_required;
        // Dependency probes begin only after the workspace has been upgraded and loaded.
        app
    }
    pub fn choose_workspace(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose workspace".into()),
        });
        cx.spawn(async move |this, cx| match paths.await {
            Ok(Ok(Some(paths))) => {
                let _ = this.update(cx, |this, cx| {
                    this.workspace_choice = paths.into_iter().next();
                    cx.notify();
                });
            }
            Ok(Ok(None)) => {}
            other => {
                let _ = this.update(cx, |this, cx| {
                    this.storage_error = format!("Cannot select workspace: {other:?}");
                    cx.notify();
                });
            }
        })
        .detach();
    }
    pub fn setup_workspace(&mut self, cx: &mut Context<Self>) {
        if self.workspace_setup.is_some() {
            return;
        }
        let root = PathBuf::from(self.directory_input.read(cx).value().trim());
        self.storage_error.clear();
        let (tx, rx) = mpsc::channel();
        self.workspace_setup = Some(rx);
        std::thread::spawn(move || {
            let result = (|| {
                let legacy = crate::workspace::legacy_directory()?;
                crate::workspace::initialize(&root, legacy.as_deref())?;
                let root = root.canonicalize().map_err(|e| e.to_string())?;
                crate::workspace::save_location(&root)?;
                Ok(root)
            })();
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let pending = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.workspace_setup.is_some()
                    })
                    .unwrap_or(false);
                if !pending {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
    pub fn managed_project_directory(&self, id: u64) -> Result<String, String> {
        match &self.workspace_root {
            Some(root) => crate::workspace::project_directory(&root.join("workspace"), id),
            None if self.workspace_required => {
                Err("Set up a workspace before creating projects.".into())
            }
            None => Ok(String::new()), // Isolated QA stores configure their own directories.
        }
    }
    /// The generated automation project keeps every automation result out of the
    /// user's projects. It is created on demand and never shown in navigation.
    pub fn ensure_automation_project(&mut self) -> Result<u64, String> {
        let directory = match &self.workspace_root {
            Some(root) => crate::workspace::automation_directory(&root.join("workspace"))?,
            None if self.workspace_required => {
                return Err("Set up a workspace before creating automations.".into());
            }
            // Isolated QA stores have no workspace root; they still need a real,
            // writable folder because every run validates its working directory.
            None => {
                let fallback =
                    std::env::temp_dir().join("what-the-hell-are-you-planning-automations");
                std::fs::create_dir_all(&fallback).map_err(|e| e.to_string())?;
                fallback.to_string_lossy().into_owned()
            }
        };
        self.store.ensure_automation_project(directory)
    }
    fn check_workspace_directory(&self, path: &std::path::Path) -> Result<(), String> {
        if self.workspace_required {
            return Err("Set up your workspace before running tasks.".into());
        }
        if let Some(root) = &self.workspace_root {
            crate::workspace::check_project_roots(&root.join("workspace"), path)?;
        }
        Ok(())
    }
    #[cfg(any(test, feature = "qa"))]
    pub fn new_mock(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_store(Store::mock(), window, cx)
    }
    pub(crate) fn with_store(store: Store, window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(feature = "qa")]
        crate::brand::start_render_probe_logging();
        let nav = Self::initial_nav(&store);
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::i18n::tr("Filter this list…"))
        });
        let sub = cx.subscribe(&search, |this, state, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.set_query(state.read(cx).value().to_string());
                cx.notify();
            }
        });
        let global_search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::i18n::tr("Search research and automations…"))
        });
        let global_search_sub = cx.subscribe_in(
            &global_search,
            window,
            |this, state, event, window, cx| match event {
                InputEvent::Change if this.global_search_ui.open => {
                    this.global_search_ui.message = None;
                    let query = state.read(cx).value().to_string();
                    this.global_search_ui.refresh(&this.store, &query);
                    cx.notify();
                }
                // Enter belongs to the search field's own submit event, so the
                // selected result opens whether the key arrives through the
                // overlay's key handler or the focused input action.
                InputEvent::PressEnter { .. } => {
                    if this.global_search_ui.open {
                        this.activate_selected_global_search(window, cx);
                    }
                }
                _ => {}
            },
        );
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let autosave = cx.observe_self(|this, cx| {
            // Wheel events redraw ancestor views without changing task state.
            // Invalidate status validation only for semantic app updates.
            this.render_statuses.borrow_mut().clear();
            this.render_executions.borrow_mut().clear();
            if this.persist_if_changed(false) {
                cx.notify();
            }
        });
        let quit = cx.on_app_quit(|this, _| {
            this.emergency_shutdown();
            async {}
        });
        let release = cx.on_release(|this, _| this.emergency_shutdown());
        let global_model = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(store.default_model().clone())
                .placeholder(crate::i18n::tr("provider/model"))
        });
        let fallback_model = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(store.fallback_model().to_owned())
                .placeholder(crate::i18n::tr("Choose a fallback model"))
        });
        let research_models: [_; 4] = std::array::from_fn(|_| {
            cx.new(|cx| InputState::new(window, cx).placeholder(crate::i18n::tr("Global default")))
        });
        let automation_ui = crate::automation_views::AutomationUi::new(window, cx);
        let system_appearance = cx.observe_window_appearance(window, |this, w, cx| {
            if this.store.appearance() == crate::appearance::Appearance::System {
                crate::appearance::apply(this.store.appearance(), Some(w), cx);
                cx.notify();
            }
        });
        let mut subscriptions = vec![
            sub,
            global_search_sub,
            autosave,
            quit,
            release,
            system_appearance,
        ];
        for input in [
            &automation_ui.name,
            &automation_ui.interval,
            &automation_ui.hour,
            &automation_ui.minute,
            &automation_ui.timezone,
            &automation_ui.delay,
            &automation_ui.timeout,
            &automation_ui.failures,
            &automation_ui.retention,
        ] {
            subscriptions.push(cx.subscribe(input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        for input in [&automation_ui.objective, &automation_ui.expected] {
            subscriptions.push(cx.subscribe(input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        for input in research_models
            .iter()
            .chain([&global_model, &fallback_model])
        {
            subscriptions.push(
                cx.subscribe_in(input, window, move |this, input, event, w, cx| {
                    match event {
                        InputEvent::Focus
                            if this.scope() == Scope::Settings
                                && this.settings_tab()
                                    == crate::settings_views::SettingsTab::Models =>
                        {
                            this.open_research_model_picker(&input, cx)
                        }
                        InputEvent::PressEnter { .. } => this.finish_model_edit(input, true, w, cx),
                        InputEvent::Blur => this.finish_model_search(input, w, cx),
                        _ => {}
                    }
                    cx.notify();
                }),
            );
        }
        let ego_input = cx.new(|cx| {
            InputState::new(window, cx).default_value(crate::research::default_ego_path())
        });
        subscriptions.push(cx.subscribe(&ego_input, |this, input, event, cx| {
            if matches!(event, InputEvent::Change)
                && this.scope() == Scope::Settings
                && this.settings_tab() == crate::settings_views::SettingsTab::Models
                && !this.startup.required
            {
                let value = input.read(cx).value();
                if value.trim() != this.store.research_config().ego_path {
                    this.store.research_config_mut().ego_path = value.trim().to_owned();
                    this.ego_status = "Runtime not checked".into();
                    cx.notify();
                }
            }
        }));
        let (gateway_url, gateway_token) = crate::search::gateway_credentials().unwrap_or_default();
        let gateway_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(gateway_url)
                .placeholder(crate::i18n::tr("https://search-gateway.example.com"))
        });
        let gateway_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(gateway_token)
                .placeholder(crate::i18n::tr("Gateway token"))
        });
        subscriptions.push(cx.subscribe(&gateway_url_input, |this, _input, event, cx| {
            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                let url = this.gateway_url_input.read(cx).value();
                let token = this.gateway_token_input.read(cx).value();
                match crate::search::save_gateway_credentials(&url, &token) {
                    Ok(()) => this.error.clear(),
                    Err(error) => this.error = error,
                }
                cx.notify();
            }
        }));
        subscriptions.push(
            cx.subscribe(&gateway_token_input, |this, _input, event, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    let url = this.gateway_url_input.read(cx).value();
                    let token = this.gateway_token_input.read(cx).value();
                    match crate::search::save_gateway_credentials(&url, &token) {
                        Ok(()) => this.error.clear(),
                        Err(error) => this.error = error,
                    }
                    cx.notify();
                }
            }),
        );
        Self {
            last_saved: store.clone(),
            storage: None,
            live_save_enabled: false,
            live_required: false,
            live_attach: None,
            remote_attach: None,
            server_attach: None,
            server_stream: None,
            server_status: crate::server_client::ServerConnectionStatus::Offline,
            server_status_reason: None,
            server_applied_rev: 0,
            server_snapshot_pending: false,
            server_snapshot_inflight: false,
            server_snapshot_backoff_secs: 0,
            server_snapshot_retry_at: None,
            server_run_text: std::collections::BTreeMap::new(),
            server_run_logs: std::collections::BTreeMap::new(),
            server_mode: false,
            remote_attachment_fetches: Default::default(),
            live_save_inflight_epoch: None,
            live_command_generation: None,
            live_command_applying: false,
            live_primary: None,
            live_followups: std::collections::VecDeque::new(),
            live_workspace: None,
            live_failure: None,
            live_pending_reason: None,
            live_retry_at: None,
            live_deferred_runs: std::collections::VecDeque::new(),
            floating_toasts: Vec::new(),
            next_floating_toast_id: 1,
            last_floating_toast_text: String::new(),
            last_floating_automation_feedback: None,
            live_deferred_after_run: std::collections::VecDeque::new(),
            live_deferred_recovery: false,
            quit_requested: false,
            quit_sender: None,
            quit_stopping: None,
            window_close_requested: false,
            window_close_ready: false,
            window_close_registered: false,
            pending_workspace_switch: None,
            live_recovery_path: None,
            history_reader: None,
            history_cache: std::collections::BTreeMap::new(),
            run_body_state: std::collections::BTreeMap::new(),
            history_request_seq: 0,
            pending_result_navigation: None,
            deferred_ui: Vec::new(),
            startup: Default::default(),
            workspace_required: false,
            workspace_choice: None,
            workspace_root: None,
            workspace_setup: None,
            storage_error: String::new(),
            last_save: Instant::now(),
            _storage_lock: None,
            executable_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(opencode::detect_executable())
                    .placeholder(crate::i18n::tr("Path to opencode"))
            }),
            codex_executable_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(crate::codex::detect_executable())
                    .placeholder(crate::i18n::tr("Path to codex"))
            }),
            directory_input: cx
                .new(|cx| InputState::new(window, cx).placeholder(crate::i18n::tr("/absolute/path/to/project"))),
            directory_project: None,
            connection_project: 1,
            connection_status: "Model catalog has not been loaded.".into(),
            opencode_version: None,
            codex_models: vec![],
            codex_status: "Not checked".into(),
            codex_version: None,
            codex_discovery: None,
            available_models: vec![],
            settings_scroll: ScrollHandle::new(),
            publishing_inputs: std::array::from_fn(|_| cx.new(|cx| InputState::new(window, cx))),
            notification_destination_input: cx.new(|cx| InputState::new(window, cx)),
            publishing_job: None,
            notification_job: None,
            publishing_scan_requested: true,
            global_model,
            fallback_model,
            creating_model_profile: false,
            model_profile_name: cx
                .new(|cx| InputState::new(window, cx).placeholder(crate::i18n::tr("Profile name"))),
            discovery: None,
            active_runs: vec![],
            queued_runs: vec![],
            expanded_run_sources: None,
            expanded_run_appendix: None,
            pumping: false,
            store,
            nav,
            all_status: AllStatus::All,
            sidebar_scroll: ScrollHandle::new(),
            sidebar_reveal: None,
            sidebar_selected_row: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            result_scroll: ScrollHandle::new(),
            tabs: vec![],
            expanded_sidebar_projects: vec![],
            collapsed_sidebar_goals: vec![],
            sidebar_split: cx.new(|_| gpui_kit::base::ResizableState::default()),
            workspace_menu_open: false,
            #[cfg(target_os = "macos")]
            native_glass: None,
            results_split: cx.new(|_| gpui_kit::base::ResizableState::default()),
            search,
            global_search,
            global_search_ui: Default::default(),
            global_search_focus: cx.focus_handle(),
            draft: None,
            research_save_impact: None,
            previous_versions_task: None,
            previous_versions_run: None,
            previous_versions_scroll: ScrollHandle::new(),
            previous_version_text: None,
            dialog_first_focus: cx.focus_handle(),
            dialog_opener_focus: None,
            research_save_opener: None,
            previous_versions_opener: None,
            report_regeneration: None,
            toast: "All changes saved".into(),
            update_available: None,
            error: String::new(),
            dispatch_waiting: None,
            task_start_feedback: None,
            save_feedback: None,
            show_display: false,
            show_done: true,
            compact: false,
            collapsed: vec![],
            undo: UndoStack::default(),
            pending_task_edit: None,
            pending_comment_edit: None,
            pending_material_edit: None,
            material_verifier: crate::material_verify::MaterialVerifier::new(),
            pending_material_job: None,
            material_cleanup_reserved: Vec::new(),
            pending_cleanup_retry: Vec::new(),
            undo_invalidation: None,
            pending_commit: None,
            pending_stop: None,
            pending_dispatch: None,
            deferred_dispatches: Vec::new(),
            pending_dispatch_reserved: None,
            dispatch_admission: None,
            dispatch_inflight: std::collections::BTreeMap::new(),
            dispatch_awaiting: None,
            batch_pending_runs: Vec::new(),
            batch_generation_seq: 0,
            dispatch_cancelled: std::collections::BTreeMap::new(),
            dispatch_cancel_retire: Vec::new(),
            dispatch_parked: false,
            #[cfg(feature = "qa")]
            qa_hold_claim: false,
            dispatch_awaiting_files: None,
            dispatch_admission_error: None,
            dispatch_applied: std::collections::BTreeSet::new(),
            dispatch_launched: std::collections::BTreeSet::new(),
            dispatch_ack_pending: None,
            dispatch_resolution_pending: None,
            dispatch_resolution_new: None,
            dispatch_status_durable: None,
            dispatch_resolution_launch_pending: None,
            dispatch_claim_pending: None,
            batch_stop_waiting: Vec::new(),
            dispatch_recovery_done: false,
            #[cfg(feature = "qa")]
            qa_dispatch_fake: None,
            #[cfg(feature = "qa")]
            qa_storage_writes: std::cell::Cell::new(0),
            stop_intents: vec![],
            stop_journal_error: None,
            focus,
            modal_focus: cx.focus_handle(),
            new_project: None,
            topic_editor: None,
            project_rename: None,
            topic_move: None,
            collapsed_sidebar_topics: vec![],
            research_topic: None,
            planning_project: None,
            planning_topic: None,
            planning_replan_source: None,
            planning_destination: None,
            planning_form_epoch: 0,
            planning_destination_error: None,
            planning_opener_focus: None,
            task_detail_modal: None,
            task_detail_modal_opener: None,
            understanding_editor: None,
            understanding_editor_subscription: None,
            understanding_history_expanded: None,
            project_brief: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(5)
                    .placeholder(crate::i18n::tr("e.g. Analyze Intel’s latest earnings and market reaction, with links to sources."))
            }),
            research_title: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(crate::i18n::tr("e.g. What changed in US technology stocks this week?"))
            }),
            research_brief: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(crate::i18n::tr("Market or ticker, time range, and research question…"))
                    .rows(6)
            }),
            research_project: 1,
            research_models,
            ego_input,
            gateway_url_input,
            gateway_token_input,
            ego_status: "Runtime not checked".into(),
            ego_probe: None,
            research_model_picker: None,
            research_model_initial: SharedString::default(),
            research_sequences: Default::default(),
            todo_batch: None,
            recovery: Default::default(),
            launch_logo: cx.new(|_| crate::brand::LaunchLogo { size: 64. }),
            sidebar_surface: None,
            brand_overlay: None,
            content_surface: None,
            automation_result_surface: None,
            footer_bar: None,
            materials_focus: cx.focus_handle(),
            attachment_status: String::new(),
            attachment_started: None,
            attachment_import: None,
            planning_attachments: Vec::new(),
            planning_attachment_import: None,
            planning_attachment_started: None,
            planning_attachment_status: String::new(),
            show_run_result: true,
            expanded_request_brief: None,
            render_statuses: Default::default(),
            render_executions: Default::default(),
            render_status_epoch: Default::default(),
            collection_cache: Default::default(),
            automation_ui,
            navigation: crate::navigation_context_app::NavigationState::new(),
            automation_generation: 0,
            automation_timer_armed: false,
            automation_fake_mode: false,
            automation_fake_hold: false,
            automation_backoff_until: None,
            automation_started: Default::default(),
            automation_fake: None,
            _subscriptions: subscriptions,
        }
    }
    pub(crate) fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if !crate::updater::available() {
            self.toast = "Updates are unavailable in this build.".into();
        } else {
            crate::updater::check();
            self.toast = "Checking for updates…".into();
        }
        cx.notify();
    }

    pub(crate) fn set_automatic_updates(&mut self, enabled: bool, cx: &mut Context<Self>) {
        crate::updater::set_automatic(enabled);
        self.toast = if enabled {
            "Automatic update checks enabled".into()
        } else {
            "Automatic update checks disabled".into()
        };
        cx.notify();
    }

    pub(crate) fn apply_scoped_settings(
        &mut self,
        change: crate::scoped_settings::SettingsChange,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.server_research_mode() {
            let update = match change {
                crate::scoped_settings::SettingsChange::ExecutionConcurrency(limit) => {
                    let limit = limit.clamp(1, planning_core::scheduler::MAX_CONCURRENT_RUNS);
                    if self.store.max_concurrent_runs() == limit {
                        return true;
                    }
                    Some(planning_core::server_protocol::SettingsUpdate {
                        max_concurrent_runs: Some(limit),
                        ..Default::default()
                    })
                }
                crate::scoped_settings::SettingsChange::OutputLanguage(language) => {
                    if self.store.output_language() == language {
                        return true;
                    }
                    let mut research_config = self.store.research_config().clone();
                    research_config.output_language = language;
                    Some(planning_core::server_protocol::SettingsUpdate {
                        research_config: Some(research_config),
                        ..Default::default()
                    })
                }
                _ => None,
            };
            if let Some(update) = update {
                return match self.submit_server_settings(update, cx) {
                    Ok(()) => true,
                    Err(error) => {
                        self.show_save_error(error, cx);
                        false
                    }
                };
            }
        }
        let mut staged = self.store.clone();
        let undo = match crate::scoped_settings::apply_settings_change(&mut staged, change) {
            Ok(undo) => undo,
            Err(crate::scoped_settings::SettingsError::NoChange) => return true,
        };
        let acceptance = match self.save_staged_store(
            &staged,
            crate::live_save_app::LiveCompletion::Settings {
                undo: undo.clone(),
                message: "Settings saved · active work continues normally".into(),
            },
            cx,
        ) {
            Ok(acceptance) => acceptance,
            Err(error) => {
                self.storage_error = error.clone();
                self.show_save_error(error, cx);
                return false;
            }
        };
        // In live mode the staged value is already merged and queued; adopting
        // the clone again would overwrite the live store outside the journal.
        if !self.live_persistence_active() {
            self.adopt_saved_store(staged);
        }
        self.undo_invalidation = None;
        if acceptance.is_durable() && !self.live_persistence_active() {
            // The synchronous path already completed the continuation.
        }
        self.toast = if acceptance.is_durable() {
            "Settings saved · active work continues normally".into()
        } else {
            "Saving settings…".into()
        };
        self.error.clear();
        cx.notify();
        true
    }

    /// Execute a bounded domain command against the live store. The command
    /// records only its own write set; there is no whole-Store staging clone.
    /// A failed durable save rolls the command back through that same write set.
    /// In central server mode ordinary Research edits are server commands; the
    /// local Store is never mutated optimistically. Local Automation rows keep
    /// the existing local command path.
    fn intercept_server_domain_command(
        &mut self,
        command: &crate::scoped_domain::DomainCommand,
        cx: &mut Context<Self>,
    ) -> Option<Option<crate::scoped_domain::DomainOutcome>> {
        use crate::scoped_domain::DomainCommand;
        if !self.server_research_mode() {
            return None;
        }
        let goal_automation = |store: &Store, goal: u64| {
            store
                .task(goal)
                .is_some_and(|task| store.task_is_automation_owned(task))
        };
        let task_automation = |store: &Store, task: u64| {
            store
                .task(task)
                .is_some_and(|task| store.task_is_automation_owned(task))
        };
        let topic_automation = |store: &Store, topic: u64| {
            store
                .topic(topic)
                .is_some_and(|topic| store.topic_is_automation_owned(topic))
        };
        let project_automation = |store: &Store, project: u64| {
            store
                .project(project)
                .is_some_and(|project| project.kind == ProjectKind::Automation)
        };
        match command {
            DomainCommand::ModelAgent { .. }
            | DomainCommand::FallbackModelAgent { .. }
            | DomainCommand::UseGlobalForStage { .. }
            | DomainCommand::ModelValue { .. }
            | DomainCommand::FallbackModelValue { .. }
            | DomainCommand::ModelsToGlobal
            | DomainCommand::ApplyModelProfile { .. }
            | DomainCommand::CreateModelProfile { .. }
            | DomainCommand::UpdateModelProfile { .. }
            | DomainCommand::DeleteModelProfile { .. }
            | DomainCommand::Publishing { .. }
            | DomainCommand::PublishingAutomatic { .. }
            | DomainCommand::Notification { .. } => {
                let mut staged = self.store.clone();
                if let Err(error) = command.clone().execute(&mut staged) {
                    self.show_save_error(error, cx);
                    return Some(None);
                }
                let update = planning_core::server_protocol::SettingsUpdate {
                    research_config: Some(staged.research_config().clone()),
                    model_profiles: Some(staged.model_profiles().to_vec()),
                    active_model_profile: Some(staged.active_model_profile().clone()),
                    report_publishing: Some(staged.report_publishing().clone()),
                    notification_config: Some(staged.notification_config().clone()),
                    max_concurrent_runs: Some(staged.max_concurrent_runs()),
                };
                return match self.submit_server_command(
                    "Research settings saved on the central server",
                    crate::server_client::ServerCommand::PutSettings { update },
                    cx,
                ) {
                    Ok(()) => Some(Some(crate::scoped_domain::DomainOutcome {
                        undo: Default::default(),
                        created_topic: None,
                        created_project: None,
                    })),
                    Err(error) => {
                        self.show_save_error(error, cx);
                        Some(None)
                    }
                };
            }
            _ => {}
        }
        let command = match command {
            DomainCommand::ProjectCreate { name, .. } => {
                crate::server_client::ServerCommand::CreateProject { name: name.clone() }
            }
            DomainCommand::ProjectRename { project, name } => {
                if project_automation(&self.store, *project) {
                    return None;
                }
                crate::server_client::ServerCommand::PatchProject {
                    id: *project,
                    body: serde_json::json!({ "name": name }),
                }
            }
            DomainCommand::ProjectDirectory { project, .. } => {
                if project_automation(&self.store, *project) {
                    return None;
                }
                self.show_save_error(
                    "Working folders are managed on the central server and cannot be changed from this Mac.",
                    cx,
                );
                return Some(None);
            }
            DomainCommand::TopicCreate { project, name } => {
                if project_automation(&self.store, *project) {
                    return None;
                }
                crate::server_client::ServerCommand::CreateTopic {
                    project: *project,
                    name: name.clone(),
                }
            }
            DomainCommand::TopicRename { topic, name } => {
                if topic_automation(&self.store, *topic) {
                    return None;
                }
                crate::server_client::ServerCommand::PatchTopic {
                    id: *topic,
                    body: serde_json::json!({ "name": name }),
                }
            }
            DomainCommand::TopicArchive { topic, archived } => {
                if topic_automation(&self.store, *topic) {
                    return None;
                }
                crate::server_client::ServerCommand::PatchTopic {
                    id: *topic,
                    body: serde_json::json!({ "archived": archived }),
                }
            }
            DomainCommand::TopicMove { topic, .. } => {
                if topic_automation(&self.store, *topic) {
                    return None;
                }
                self.show_save_error(
                    "Moving topics between projects is not available in central server mode.",
                    cx,
                );
                return Some(None);
            }
            DomainCommand::GoalTopic { goal, .. } if !goal_automation(&self.store, *goal) => {
                self.show_save_error(
                    "Goal and topic links are managed by the central server.",
                    cx,
                );
                return Some(None);
            }
            DomainCommand::TaskParent { task, .. } if !task_automation(&self.store, *task) => {
                self.show_save_error("Task parents are managed by the central server.", cx);
                return Some(None);
            }
            DomainCommand::TaskTitle { task, .. } if !task_automation(&self.store, *task) => {
                self.show_save_error("Task titles are managed by the central server.", cx);
                return Some(None);
            }
            DomainCommand::TaskLabels { task, .. } if !task_automation(&self.store, *task) => {
                self.show_save_error("Task labels are managed by the central server.", cx);
                return Some(None);
            }
            DomainCommand::TaskArchive { task, .. } if !task_automation(&self.store, *task) => {
                self.show_save_error("Task archiving is managed by the central server.", cx);
                return Some(None);
            }
            DomainCommand::RestoreArchived { task } if !task_automation(&self.store, *task) => {
                self.show_save_error("Task restore is managed by the central server.", cx);
                return Some(None);
            }
            _ => return None,
        };
        match self.submit_server_command("Research change sent to the central server", command, cx)
        {
            Ok(()) => Some(Some(crate::scoped_domain::DomainOutcome {
                undo: Default::default(),
                created_topic: None,
                created_project: None,
            })),
            Err(error) => {
                self.show_save_error(error, cx);
                Some(None)
            }
        }
    }

    pub(crate) fn apply_domain_command(
        &mut self,
        command: crate::scoped_domain::DomainCommand,
        message: &str,
        undoable: bool,
        cx: &mut Context<Self>,
    ) -> Option<crate::scoped_domain::DomainOutcome> {
        if self.server_research_mode()
            && let Some(result) = self.intercept_server_domain_command(&command, cx)
        {
            return result;
        }
        if let Err(error) = self.live_can_accept_auxiliary() {
            self.storage_error = error.clone();
            self.show_save_error(error, cx);
            return None;
        }
        let outcome = match command.execute(&mut self.store) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.show_save_error(error, cx);
                return None;
            }
        };
        // The continuation owns the inverse and the durable toast. A pending
        // receipt must not push Undo or claim saved state yet.
        let completion = crate::live_save_app::LiveCompletion::Domain {
            undo: (undoable && outcome.undo.changed_entities() > 0).then(|| outcome.undo.clone()),
            message: message.into(),
        };
        let acceptance = match self.save_current_store_durably(completion, cx) {
            Ok(acceptance) => acceptance,
            Err(error) => {
                let _ = crate::scoped_domain::apply_undo(&mut self.store, &outcome.undo);
                self.storage_error = error.clone();
                self.show_save_error(error, cx);
                return None;
            }
        };
        self.undo_invalidation = None;
        if !acceptance.is_durable() {
            self.toast = "Saving…".into();
        }
        self.error.clear();
        cx.notify();
        Some(outcome)
    }

    pub(crate) fn apply_domain_command_undoable(
        &mut self,
        command: crate::scoped_domain::DomainCommand,
        message: &str,
        cx: &mut Context<Self>,
    ) -> Option<crate::scoped_domain::DomainOutcome> {
        self.apply_domain_command(command, message, true, cx)
    }

    /// Persist a domain mutation that is explicitly non-undoable, such as
    /// archiving a target whose related work had to be stopped.
    pub(crate) fn apply_domain_command_non_undoable(
        &mut self,
        command: crate::scoped_domain::DomainCommand,
        message: &str,
        cx: &mut Context<Self>,
    ) -> Option<crate::scoped_domain::DomainOutcome> {
        self.apply_domain_command(command, message, false, cx)
    }

    /// Automation definitions, occurrences, approvals and cursors are never
    /// recorded as Undo entries, so there is no whole-store snapshot to
    /// invalidate. The guard remains as the single lifecycle call point.
    pub(crate) fn invalidate_undo_for_automation(&mut self) {
        self.undo_invalidation = None;
    }

    pub fn show_save_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.error = message.into();
        self.save_feedback = Some(Err(self.error.clone()));
        cx.notify();
    }
    pub fn show_action_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.error = message.into();
        self.save_feedback = None;
        cx.notify();
    }
    /// Read-only page-family projection. The typed `nav` route is the single
    /// stored authority; sidebar/collection code keeps consuming `Scope` until
    /// the remaining page-state families move in S5.
    pub fn scope(&self) -> Scope {
        self.nav.route().legacy_scope(&self.store)
    }

    /// List-local filter text owned by the typed ResearchList page.
    pub(crate) fn query(&self) -> String {
        match self.nav.route() {
            crate::navigation_route::Route::ResearchList(page) => page.query().to_owned(),
            _ => String::new(),
        }
    }

    pub(crate) fn set_query(&mut self, query: String) {
        let _ = self.nav.set_research_query(query);
    }

    pub(crate) fn clear_query(&mut self) {
        self.set_query(String::new());
    }

    pub(crate) fn settings_page(&self) -> bool {
        matches!(
            self.nav.route(),
            crate::navigation_route::Route::Settings(_)
        )
    }

    /// Active Settings section, or the last preference when another page is
    /// visible. The active Settings page owns its tab in the typed route.
    pub(crate) fn settings_section(&self) -> crate::navigation_route::SettingsSection {
        match self.nav.route() {
            crate::navigation_route::Route::Settings(page) => page.tab(),
            _ => self.navigation.settings_section,
        }
    }

    pub(crate) fn settings_tab(&self) -> crate::settings_views::SettingsTab {
        match self.settings_section() {
            crate::navigation_route::SettingsSection::General => {
                crate::settings_views::SettingsTab::General
            }
            crate::navigation_route::SettingsSection::Models => {
                crate::settings_views::SettingsTab::Models
            }
            crate::navigation_route::SettingsSection::Publishing => {
                crate::settings_views::SettingsTab::Publishing
            }
            crate::navigation_route::SettingsSection::About => {
                crate::settings_views::SettingsTab::About
            }
        }
    }

    pub(crate) fn set_settings_tab(&mut self, tab: crate::settings_views::SettingsTab) {
        use crate::navigation_route::SettingsSection;
        let section = match tab {
            crate::settings_views::SettingsTab::General => SettingsSection::General,
            crate::settings_views::SettingsTab::Models => SettingsSection::Models,
            crate::settings_views::SettingsTab::Publishing => SettingsSection::Publishing,
            crate::settings_views::SettingsTab::About => SettingsSection::About,
        };
        self.navigation.settings_section = section;
        let _ = self.nav.set_settings_tab(section);
    }

    /// Task detail identity is the typed `ResearchTask` route; there is no
    /// separate writable `selected` field.
    pub(crate) fn selected(&self) -> Option<u64> {
        match self.nav.route() {
            crate::navigation_route::Route::ResearchTask(page) => Some(page.task()),
            _ => None,
        }
    }

    /// Task or Goal context of the displayed result page.
    pub(crate) fn task_result_context(&self) -> Option<u64> {
        let crate::navigation_route::Route::ResearchResult(page) = self.nav.route() else {
            return None;
        };
        match page.owner() {
            crate::navigation_route::ResultOwner::Task(task)
            | crate::navigation_route::ResultOwner::Goal { goal: task }
            | crate::navigation_route::ResultOwner::AutomationTask { task, .. } => Some(task),
            _ => None,
        }
    }

    pub(crate) fn selected_run(&self) -> Option<u64> {
        match self.nav.route() {
            crate::navigation_route::Route::ResearchResult(page) => page.run(),
            _ => self.navigation.selected_attempt,
        }
    }

    /// Capture the complete live page for a typed Back frame: route, typed
    /// overlays, scroll bookmarks and the page-local filters that are not
    /// yet part of route identity.
    pub(crate) fn capture_return_frame(&self) -> crate::navigation_route::ReturnFrame {
        use crate::navigation_route::{PageState, ReturnFrame, ScrollBookmark, ScrollKey};
        let mut scroll = ScrollBookmark::default();
        scroll.set(
            ScrollKey::TaskList,
            0.0,
            self.navigation
                .task_list_scroll
                .0
                .borrow()
                .base_handle
                .offset()
                .y
                .as_f32(),
        );
        scroll.set(
            ScrollKey::Topic,
            self.navigation.topic_scroll.offset().x.as_f32(),
            self.navigation.topic_scroll.offset().y.as_f32(),
        );
        scroll.set(
            ScrollKey::TaskDetail,
            self.detail_scroll.offset().x.as_f32(),
            self.detail_scroll.offset().y.as_f32(),
        );
        scroll.set(
            ScrollKey::Result,
            self.result_scroll.offset().x.as_f32(),
            self.result_scroll.offset().y.as_f32(),
        );
        scroll.set(
            ScrollKey::Settings,
            self.settings_scroll.offset().x.as_f32(),
            self.settings_scroll.offset().y.as_f32(),
        );
        scroll.set(
            ScrollKey::Dialog,
            self.automation_ui.dialog_scroll.offset().x.as_f32(),
            self.automation_ui.dialog_scroll.offset().y.as_f32(),
        );
        scroll.set(
            ScrollKey::PeriodBody,
            self.automation_ui.scroll.offset().x.as_f32(),
            self.automation_ui.scroll.offset().y.as_f32(),
        );
        ReturnFrame {
            route: self.nav.route().clone(),
            overlays: self.nav.overlays().to_vec(),
            scroll,
            result_fallback: None,
            page: PageState {
                query: self.query(),
                all_status: self.all_status,
                results_filter: self.automation_ui.result_filter,
                history_limit: self.automation_ui.history_limit,
                settings_tab: self.settings_section(),
            },
        }
    }

    pub(crate) fn record_return_frame(&mut self, frame: crate::navigation_route::ReturnFrame) {
        self.nav.record_return(frame);
    }

    pub(crate) fn clear_return_frames(&mut self) {
        self.nav.clear_returns();
    }

    pub(crate) fn has_return_frames(&self) -> bool {
        !self.nav.returns().is_empty()
    }

    pub(crate) fn return_frames(&self) -> &crate::navigation_route::ReturnStack {
        self.nav.returns()
    }

    pub(crate) fn back_frame(
        &mut self,
    ) -> Result<crate::navigation_route::NavEffect, crate::navigation_route::NavReject> {
        self.pending_result_navigation = None;
        self.automation_ui.pending_period = None;
        self.nav.back(&self.store)
    }

    /// Apply one typed return frame after `NavState::back` restored its route.
    pub(crate) fn apply_return_frame(
        &mut self,
        frame: crate::navigation_route::ReturnFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::navigation_route::ScrollKey;
        self.all_status = frame.page.all_status;
        self.navigation.settings_section = frame.page.settings_tab;
        self.automation_ui.result_filter = frame.page.results_filter;
        self.automation_ui.history_limit = frame.page.history_limit;
        match &frame.route {
            crate::navigation_route::Route::AutomationList => {
                self.automation_ui.selected = None;
                self.automation_ui.creating = false;
                self.automation_ui.editing = None;
            }
            crate::navigation_route::Route::AutomationDetail(page) => {
                self.automation_ui.selected = Some(page.automation());
                self.automation_ui.creating = false;
                self.automation_ui.editing = None;
            }
            crate::navigation_route::Route::AutomationEditor(page) => {
                self.automation_ui.creating = true;
                self.automation_ui.editing = page.editing();
                if let Some(id) = page.editing() {
                    self.automation_ui.selected = Some(id);
                }
            }
            _ => {}
        }
        let query = frame.page.query.clone();
        let _ = self.nav.set_research_query(query.clone());
        self.search
            .update(cx, |state, cx| state.set_value(query, window, cx));
        if let Some((x, y)) = frame.scroll.get(ScrollKey::TaskList) {
            self.navigation
                .task_list_scroll
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(0.), px(y)));
            let _ = x;
        }
        if let Some((x, y)) = frame.scroll.get(ScrollKey::Topic) {
            self.navigation.topic_scroll.set_offset(point(px(x), px(y)));
        }
        if let Some((x, y)) = frame.scroll.get(ScrollKey::TaskDetail) {
            self.detail_scroll.set_offset(point(px(x), px(y)));
        }
        if let Some((x, y)) = frame.scroll.get(ScrollKey::Result) {
            self.result_scroll.set_offset(point(px(x), px(y)));
        }
        if let Some((x, y)) = frame.scroll.get(ScrollKey::Settings) {
            self.settings_scroll.set_offset(point(px(x), px(y)));
        }
        if let Some((x, y)) = frame.scroll.get(ScrollKey::Dialog) {
            self.automation_ui
                .dialog_scroll
                .set_offset(point(px(x), px(y)));
        }
        if let Some((x, y)) = frame.scroll.get(ScrollKey::PeriodBody) {
            self.automation_ui.scroll.set_offset(point(px(x), px(y)));
        }
    }

    /// Record a run selection that is not a result page (planning/report
    /// payload pending the S4 overlay migration). A result page still owns its
    /// selection in the typed route.
    pub(crate) fn note_selected_run(&mut self, run: Option<u64>) {
        match self.nav.route() {
            crate::navigation_route::Route::ResearchResult(_) => self.set_selected_run(run),
            _ => self.navigation.selected_attempt = run,
        }
    }

    /// Open one task detail over the current page family. Selection is the
    /// typed route identity, so no writable `selected` field survives.
    pub(crate) fn set_task_identity(&mut self, task: u64) -> bool {
        let base = self.scope();
        let route = crate::navigation_route::Route::research_task_from(task, base);
        self.install_route(route)
    }

    /// Select a task/goal result page. `context` is the explicit task or Goal
    /// identity; an ownerless result is never admitted.
    pub(crate) fn set_result_selection(&mut self, context: Option<u64>, run: Option<u64>) {
        use crate::navigation_route::{ResultOwner, Route};
        let selected_run = run.and_then(|id| self.store.runs().iter().find(|run| run.id == id));
        let Some(context) = context else {
            let mut planning_owner = None;
            let mut planning_run = None;
            if let Some(run) = selected_run
                && let Some(owner) = run.planning_owner.as_ref()
                && owner.automation_id.is_none()
                && self
                    .store
                    .research_requests()
                    .iter()
                    .any(|request| request.id == owner.request_id)
            {
                planning_owner = Some(owner.request_id);
                planning_run = Some(run.id);
            }
            if let Some(request) = planning_owner {
                self.install_route(Route::research_result(
                    ResultOwner::PlanningProgress { request },
                    planning_run,
                ));
                self.navigation.selected_attempt = planning_run;
            }
            return;
        };
        let owner = match self.store.task(context) {
            None => return,
            Some(task) if task.automation_id.is_some() => {
                match self.store.automation_period_for_task(context) {
                    Some((automation, occurrence)) => ResultOwner::AutomationTask {
                        automation,
                        occurrence,
                        task: context,
                    },
                    None => return,
                }
            }
            Some(_) => match selected_run {
                Some(run) if run.task_id == context && !self.store.run_is_automation_owned(run) => {
                    ResultOwner::Task(context)
                }
                Some(run)
                    if !self.store.run_is_automation_owned(run)
                        && self.store.owning_research_goal(run.task_id) == Some(context) =>
                {
                    ResultOwner::Goal { goal: context }
                }
                // A stale/unrelated run must not make the explicit context
                // page unconstructible; keep the context and let its own
                // resolver choose a valid result.
                _ => ResultOwner::Task(context),
            },
        };
        let run = selected_run
            .filter(|run| owner.allows_run(&self.store, run))
            .map(|run| run.id);
        self.install_route(Route::research_result(owner, run));
        self.navigation.selected_attempt = run;
    }

    /// Update only the selected run while keeping the current result owner.
    pub(crate) fn set_selected_run(&mut self, run: Option<u64>) {
        use crate::navigation_route::Route;
        let Route::ResearchResult(page) = self.nav.route() else {
            self.navigation.selected_attempt = run;
            return;
        };
        let owner = page.owner();
        self.install_route(Route::research_result(owner, run));
        self.navigation.selected_attempt = run;
    }

    /// Automation detail identity carried by the typed route.
    pub(crate) fn automation_detail_id(&self) -> Option<u64> {
        match self.nav.route() {
            crate::navigation_route::Route::AutomationDetail(page) => Some(page.automation()),
            _ => None,
        }
    }
    /// Occurrence currently open in the period overlay, if any.
    pub(crate) fn period_overlay(&self) -> Option<u64> {
        match self
            .nav
            .overlay(crate::navigation_route::OverlayKind::AutomationPeriod)
        {
            Some(crate::navigation_route::Overlay::AutomationPeriod { occurrence, .. }) => {
                Some(occurrence)
            }
            _ => None,
        }
    }

    /// Push the period overlay over its explicit detail/results base. A period
    /// opened from anywhere else installs the owning detail page first.
    pub(crate) fn push_period_overlay(&mut self, occurrence: u64) -> bool {
        self.pending_result_navigation = None;
        self.automation_ui.pending_period = None;
        use crate::navigation_route::{Overlay, Route};
        let Some(value) = self.store.occurrence(occurrence) else {
            return false;
        };
        let automation = value.automation_id;
        let base_ok = match self.nav.route() {
            Route::AutomationDetail(page) => page.automation() == automation,
            Route::AutomationResults(_) => true,
            _ => false,
        };
        if !base_ok {
            let route = Route::automation_detail(automation);
            if !self.install_route(route) {
                return false;
            }
            self.automation_ui.selected = Some(automation);
        }
        self.nav
            .push_overlay(
                &self.store,
                Overlay::AutomationPeriod {
                    automation,
                    occurrence,
                },
            )
            .is_ok()
    }

    pub(crate) fn close_period_overlay(&mut self) -> bool {
        self.automation_ui.pending_period = None;
        self.nav
            .remove_overlay(
                &self.store,
                crate::navigation_route::OverlayKind::AutomationPeriod,
            )
            .is_ok()
    }

    pub(crate) fn clear_typed_overlays(&mut self) {
        self.automation_ui.pending_period = None;
        self.nav.clear_overlays();
    }

    pub(crate) fn task_editor_overlay(&self) -> Option<u64> {
        match self
            .nav
            .overlay(crate::navigation_route::OverlayKind::TaskEditor)
        {
            Some(crate::navigation_route::Overlay::TaskEditor { task }) => Some(task),
            _ => None,
        }
    }

    pub(crate) fn editing(&self) -> bool {
        self.task_editor_overlay().is_some()
    }

    pub(crate) fn push_task_editor_overlay(&mut self, task: u64) -> bool {
        self.pending_result_navigation = None;
        self.automation_ui.pending_period = None;
        self.nav
            .push_overlay(
                &self.store,
                crate::navigation_route::Overlay::TaskEditor { task },
            )
            .is_ok()
    }

    pub(crate) fn close_task_editor_overlay(&mut self) -> bool {
        self.nav
            .remove_overlay(
                &self.store,
                crate::navigation_route::OverlayKind::TaskEditor,
            )
            .is_ok()
    }

    /// Settings over the currently selected automation detail.
    pub(crate) fn settings_overlay(&self) -> bool {
        matches!(
            self.nav
                .overlay(crate::navigation_route::OverlayKind::AutomationSettings),
            Some(crate::navigation_route::Overlay::AutomationSettings { .. })
        )
    }

    pub(crate) fn open_settings_overlay(&mut self) -> bool {
        self.pending_result_navigation = None;
        self.automation_ui.pending_period = None;
        use crate::navigation_route::{Overlay, Route};
        let Some(automation) = self.automation_ui.selected else {
            return false;
        };
        if !matches!(self.nav.route(), Route::AutomationDetail(page) if page.automation() == automation)
        {
            if !self.install_route(Route::automation_detail(automation)) {
                return false;
            }
        }
        let _ = self.close_period_overlay();
        self.nav
            .push_overlay(&self.store, Overlay::AutomationSettings { automation })
            .is_ok()
    }

    pub(crate) fn close_settings_overlay(&mut self) -> bool {
        self.nav
            .remove_overlay(
                &self.store,
                crate::navigation_route::OverlayKind::AutomationSettings,
            )
            .is_ok()
    }

    pub(crate) fn planning_attempt_overlay(&self) -> Option<u64> {
        match self
            .nav
            .overlay(crate::navigation_route::OverlayKind::PlanningAttempt)
        {
            Some(crate::navigation_route::Overlay::PlanningAttempt { run, .. }) => Some(run),
            _ => None,
        }
    }

    pub(crate) fn push_planning_attempt_overlay(&mut self, run: u64) -> bool {
        self.pending_result_navigation = None;
        self.automation_ui.pending_period = None;
        let from_settings = self.settings_overlay();
        match self
            .nav
            .with_planning_attempt(&self.store, run, from_settings)
        {
            Ok(nav) => {
                self.nav = nav;
                self.automation_ui.planning_attempt_origin_settings = from_settings;
                true
            }
            Err(_) => false,
        }
    }

    pub(crate) fn close_planning_attempt_overlay(&mut self) -> bool {
        self.nav
            .remove_overlay(
                &self.store,
                crate::navigation_route::OverlayKind::PlanningAttempt,
            )
            .is_ok()
    }
    /// Production code uses `open_task`; tests that used to assign `selected`
    /// directly now open or close the typed task page through the same mutator.
    pub(crate) fn fixture_select_task(&mut self, task: Option<u64>) {
        match task {
            Some(task) => {
                self.set_task_identity(task);
            }
            None => {
                if let crate::navigation_route::Route::ResearchTask(page) = self.nav.route() {
                    let base = page.base().clone();
                    self.set_scope_identity(base);
                }
            }
        }
    }

    fn initial_nav(store: &Store) -> crate::navigation_route::NavState {
        use crate::navigation_route::{NavState, Route};
        let preferred = Route::for_scope(&Scope::Project(1), AllStatus::All, None, 20);
        NavState::new(store, preferred).unwrap_or_else(|_| {
            let fallback = Route::for_scope(&Scope::All, AllStatus::All, None, 20);
            NavState::new(store, fallback).expect("All research is always a valid route")
        })
    }

    fn route_for_scope(&self, scope: &Scope) -> crate::navigation_route::Route {
        if matches!(scope, Scope::Settings) {
            return crate::navigation_route::Route::Settings(
                crate::navigation_route::SettingsPage::new(self.settings_section()),
            );
        }
        crate::navigation_route::Route::for_scope(
            scope,
            self.all_status,
            self.automation_ui.result_filter,
            self.automation_ui.history_limit,
        )
        .with_research_query(self.query())
    }

    /// Apply a route derived from the current page preferences. A rejected
    /// destination falls back predictably inside the same family and keeps the
    /// return history; the caller may surface the returned `false` as a notice.
    pub(crate) fn install_route(&mut self, route: crate::navigation_route::Route) -> bool {
        self.pending_result_navigation = None;
        self.automation_ui.pending_period = None;
        if self.nav.replace_route(&self.store, route.clone()).is_ok() {
            return true;
        }
        let fallback = self.fallback_route(&route);
        self.nav.reset_route_for_fallback(fallback);
        false
    }

    fn fallback_route(
        &self,
        route: &crate::navigation_route::Route,
    ) -> crate::navigation_route::Route {
        use crate::navigation_route::{ResearchScope, ResultOwner, Route};
        match route {
            Route::ResearchList(_) | Route::ResearchTask(_) => {
                Route::research_list(ResearchScope::All, self.all_status)
            }
            Route::ResearchResult(page) => Route::research_list(
                match page.owner() {
                    ResultOwner::Task(task)
                    | ResultOwner::Goal { goal: task }
                    | ResultOwner::AutomationTask { task, .. } => self
                        .store
                        .task(task)
                        .map(|task| {
                            crate::navigation_route::ResearchScope::Project(task.project_id)
                        })
                        .unwrap_or(crate::navigation_route::ResearchScope::All),
                    ResultOwner::PlanningProgress { request } => self
                        .store
                        .research_requests()
                        .iter()
                        .find(|value| value.id == request)
                        .map(|request| {
                            crate::navigation_route::ResearchScope::Project(request.project_id)
                        })
                        .unwrap_or(crate::navigation_route::ResearchScope::All),
                },
                self.all_status,
            ),
            Route::AutomationDetail(_) | Route::AutomationEditor(_) => Route::AutomationList,
            Route::AutomationResults(_) => {
                Route::automation_results(None, self.automation_ui.history_limit.max(1))
            }
            Route::MarketResearch | Route::Settings(_) | Route::AutomationList => {
                Route::research_list(ResearchScope::All, self.all_status)
            }
        }
    }

    /// Set only the page-family identity. Production transitions that also
    /// change selection/overlays continue to use `navigate`; this helper exists
    /// for the remaining narrow writers and QA fixture entry points.
    pub(crate) fn set_scope_identity(&mut self, scope: Scope) {
        let route = self.route_for_scope(&scope);
        self.install_route(route);
    }

    /// Repair the typed route after Undo or a reload replaced the Store.
    /// A disappeared owner falls back inside the same family; return frames are
    /// retained and validated again when Back is used.
    pub(crate) fn reconcile_nav_after_store_change(&mut self) {
        let route = self.nav.route().clone();
        if self.nav.replace_route(&self.store, route.clone()).is_ok() {
            return;
        }
        let fallback = self.fallback_route(&route);
        self.nav.reset_route_for_fallback(fallback);
    }

    pub fn navigate(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.park_research_composer(cx);
        let removed_modal_focus = self.period_overlay().is_some()
            || self.settings_overlay()
            || self.task_editor_overlay().is_some()
            || self.previous_versions_task.is_some()
            || self.research_save_impact.is_some()
            || self.task_detail_modal.is_some();
        self.clear_navigation_overlays();
        if removed_modal_focus {
            window.focus(&self.focus, cx);
        }
        self.save_feedback = None;
        self.show_run_result = true;
        self.research_model_picker = None;
        let project = match &scope {
            Scope::Project(id) => Some(*id),
            Scope::Topic(id) => self
                .store
                .topics()
                .iter()
                .find(|t| t.id == *id)
                .map(|t| t.project_id),
            _ => None,
        };
        if let Some(project) = project {
            self.remember_active_project(project);
        }
        if scope == Scope::Automations {
            self.automation_ui.selected = None;
            self.automation_ui.creating = false;
            self.automation_ui.feedback = None;
        }
        let route = self.route_for_scope(&scope);
        if !self.install_route(route) {
            self.toast = "That page is no longer available. Returned to a safe parent.".into();
        }
        let _ = self.close_task_editor_overlay();
        self.draft = None;
        self.error.clear();
        self.clear_query();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        if matches!(scope, Scope::Topic(_)) {
            window.focus(&self.focus, cx);
        }
        if self.scope() == Scope::Research {
            self.restore_research_composer(window, cx);
        }
        cx.notify();
    }
    pub fn open_collection_project(
        &mut self,
        project: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_scope(Scope::Project(project), w, cx);
    }
    pub(crate) fn sidebar_scope(&self) -> Scope {
        self.nav
            .task()
            .or(self.selected().or(self.task_result_context()))
            .and_then(|id| self.store.task(id))
            .map(|task| Scope::Project(task.project_id))
            .unwrap_or_else(|| self.scope())
    }
    pub(crate) fn remember_active_project(&mut self, project: u64) {
        if self.store.projects().iter().any(|p| p.id == project) {
            self.store.set_last_active_project(Some(project));
        }
    }
    pub(crate) fn remember_dialog_opener(&mut self, window: &Window, cx: &App) {
        self.dialog_opener_focus = window.focused(cx).map(|opener| opener.downgrade());
    }

    pub(crate) fn restore_dialog_opener(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opener = self
            .dialog_opener_focus
            .take()
            .and_then(|opener| opener.upgrade());
        let target = opener.unwrap_or_else(|| self.focus.clone());
        window.defer(cx, move |window, cx| {
            window.focus(&target, cx);
        });
    }

    pub(crate) fn restore_sidebar(&mut self) {
        self.expanded_sidebar_projects = self
            .store
            .last_active_project()
            .filter(|id| self.store.projects().iter().any(|p| p.id == *id))
            .into_iter()
            .collect();
        self.collapsed_sidebar_topics = self.store.topics().iter().map(|t| t.id).collect();
        self.collapsed_sidebar_goals = self.store.tasks().iter().map(|t| t.id).collect();
    }
    pub(crate) fn reveal_task_project(&mut self, id: u64) {
        if let Some(task) = self.store.task(id) {
            self.remember_active_project(task.project_id);
        }
        if let Some(topic) = self.store.task_topic(id) {
            self.collapsed_sidebar_topics.retain(|t| *t != topic.id);
        }
        if let Some(research) = self.store.task(id).and_then(|t| t.research.as_ref()) {
            self.collapsed_sidebar_goals
                .retain(|goal| *goal != research.goal_id);
        }
        let mut ancestor = self.store.task(id).and_then(|task| task.parent_id);
        let mut visited = std::collections::BTreeSet::new();
        while let Some(parent) = ancestor {
            if !visited.insert(parent) {
                break;
            }
            self.collapsed_sidebar_goals.retain(|goal| *goal != parent);
            ancestor = self.store.task(parent).and_then(|task| task.parent_id);
        }
        if let Some(task) = self.store.task(id)
            && !self.expanded_sidebar_projects.contains(&task.project_id)
        {
            self.expanded_sidebar_projects.push(task.project_id);
        }
    }
    pub(crate) fn open_task_detail_modal(
        &mut self,
        task: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.store.task(task).is_none() || self.selected() == Some(task) {
            return;
        }
        self.task_detail_modal_opener = window.focused(cx);
        self.task_detail_modal = Some(task);
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub(crate) fn close_task_detail_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task_detail_modal = None;
        if let Some(opener) = self.task_detail_modal_opener.take() {
            window.focus(&opener, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    pub fn open_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.task(id).is_none() {
            return;
        }
        let removed_modal_focus = self.period_overlay().is_some()
            || self.settings_overlay()
            || self.task_editor_overlay().is_some()
            || self.previous_versions_task.is_some()
            || self.research_save_impact.is_some()
            || self.task_detail_modal.is_some();
        if self.selected() != Some(id) && self.task_result_context() != Some(id) {
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.clear_navigation_overlays();
        if removed_modal_focus {
            // The focused handle belonged to the removed overlay subtree; an
            // orphan FocusId would make app shortcuts fall back to the window
            // root and miss TaskApp's key handlers.
            window.focus(&self.focus, cx);
        }
        self.tabs.retain(|task| *task != id);
        self.tabs.push(id);
        self.expanded_request_brief = None;
        self.set_task_identity(id);
        if self.selected() != Some(id) {
            self.toast = "That task is no longer available. Returned to a safe parent.".into();
        }
        self.navigation
            .recent_surfaces
            .insert(id, crate::navigation_context::RecentSurface::Task);
        self.reveal_task_project(id);
        self.sidebar_reveal = (!self.store.task_is_archived(id)).then_some(id);
        let _ = self.close_task_editor_overlay();
        self.draft = None;
        self.error.clear();
        // A research step may need lazy prerequisite bodies before its retry can
        // be admitted, so opening it must wake the bounded runtime pump.
        self.start_pump(cx);
        cx.notify();
    }
    pub fn title(&self) -> String {
        self.scope_title(&self.scope())
    }
    pub(crate) fn scope_title(&self, scope: &Scope) -> String {
        match scope {
            Scope::All => crate::i18n::tr_string("All research"),
            Scope::Project(id) => self
                .store
                .projects()
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.name.clone())
                .unwrap_or_default(),
            Scope::Topic(id) => self
                .store
                .topics()
                .iter()
                .find(|t| t.id == *id)
                .map(|t| t.display_name())
                .unwrap_or_default(),
            Scope::Archive => crate::i18n::tr_string("Archive"),
            Scope::Research => crate::i18n::tr_string("Market research"),
            Scope::Automations => crate::i18n::tr_string("Automations"),
            Scope::AutomationRuns => crate::i18n::tr_string("Automation results"),
            Scope::Settings => crate::i18n::tr_string("Settings"),
        }
    }
    pub fn matches_scope(&self, t: &Task) -> bool {
        // Automation research is reached from its own history, never the ordinary research list.
        if t.automation_id.is_some() {
            return false;
        }
        if self.store.task_is_archived(t.id) != (self.scope() == Scope::Archive) {
            return false;
        }
        match self.scope() {
            Scope::All => {
                self.all_status == AllStatus::All
                    || self
                        .all_status
                        .matches(&self.store.task_status(t.id, self.todo_batch.as_ref()))
            }
            Scope::Project(id) => t.project_id == id,
            Scope::Topic(id) => self
                .store
                .task_topic(t.id)
                .is_some_and(|topic| topic.id == id),
            _ => true,
        }
    }
    pub fn visible_tasks(&self) -> Vec<Task> {
        let mut list: Vec<_> = self
            .store
            .tasks()
            .iter()
            .filter(|t| {
                t.parent_id.is_none()
                    && self.matches_scope(t)
                    && self.store.matches_query(t, &self.query())
                    && (matches!(self.scope(), Scope::All | Scope::Archive)
                        || self.show_done
                        || !self
                            .store
                            .task_status(t.id, self.todo_batch.as_ref())
                            .phase
                            .is_closed())
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| self.store.compare_display_tasks(a, b));
        list
    }
    pub fn change_stage(&mut self, id: u64, stage: Stage, cx: &mut Context<Self>) {
        if let Err(error) =
            self.store
                .validate_manual_transition(id, stage, self.todo_batch.as_ref())
        {
            self.error = error;
            cx.notify();
            return;
        }
        if stage == Stage::InProgress {
            // Submit through the existing scheduler; never manufacture Running.
            let route = self.nav.route().clone();
            self.start_goal_batch(id, cx);
            self.install_route(route);
            if self.error.is_empty()
                && self.store.task_status(id, self.todo_batch.as_ref()).phase == Stage::InProgress
            {
                self.toast = format!(
                    "Submitted · {}",
                    self.store.task_status(id, self.todo_batch.as_ref()).label()
                );
            }
            cx.notify();
            return;
        }
        if self.store.task(id).is_some_and(|t| t.stage == stage) {
            return;
        }
        self.apply_task_stage(id, stage, crate::scoped_edit::StageIntent::Manual, cx);
    }
    pub fn begin_draft(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.store.task(id) else {
            return;
        };
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::i18n::tr("What needs to be done?"))
                .default_value(task.title.clone())
        });
        self.draft = Some(Draft {
            id,
            project: task.project_id,
            stage: task.stage,
            title: title.clone(),
            description: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(crate::i18n::tr(
                        "Describe the outcome, context, and acceptance criteria…",
                    ))
                    .default_value(task.description.clone())
                    .rows(6)
            }),
            due: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(crate::i18n::tr("YYYY-MM-DD"))
                    .default_value(task.due_date.clone())
            }),
        });
        if !self.push_task_editor_overlay(id) {
            self.draft = None;
            self.error = "Open the task before editing it.".into();
            cx.notify();
            return;
        }
        self.error.clear();
        self.begin_task_edit_baseline(cx);
        title.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }
    /// Scoped undo only needs the edited goal to be idle. Unrelated active or
    /// queued runs must not block a safe task-edit inverse.
    fn scoped_undo_busy_reason_for_task(&self, task: u64) -> Option<String> {
        let goal = self.store.owning_research_goal(task).unwrap_or(task);
        let pending = self.todo_batch.as_ref().is_some_and(|batch| {
            batch.items.iter().any(|id| {
                batch.contains_pending(*id)
                    && (*id == task
                        || *id == goal
                        || self.store.owning_research_goal(*id) == Some(goal))
            })
        });
        let run_is_relevant = |run_id: u64| {
            self.store
                .runs()
                .iter()
                .find(|run| run.id == run_id)
                .is_some_and(|run| {
                    run.task_id == task
                        || run.task_id == goal
                        || self.store.owning_research_goal(run.task_id) == Some(goal)
                })
        };
        let active = self.active_runs.iter().any(|run| run_is_relevant(run.id))
            || self
                .queued_runs
                .iter()
                .any(|(run_id, _)| run_is_relevant(*run_id));
        if pending || active {
            return Some("Stop or finish work for this task before undoing this edit.".into());
        }
        None
    }

    /// Reason the next Undo entry cannot run now. Legacy snapshots keep the
    /// global submitted-work protection; scoped task edits only wait for work
    /// that belongs to the same goal.
    fn undo_references_reserved_material(&self, entry: &UndoRecord) -> bool {
        if self.material_cleanup_reserved.is_empty() {
            return false;
        }
        let references = match entry {
            UndoRecord::Material(undo) => undo.reference_paths(),
            UndoRecord::Settings(_)
            | UndoRecord::TaskEdit(_)
            | UndoRecord::Comment(_)
            | UndoRecord::Domain(_) => Vec::new(),
        };
        references
            .iter()
            .any(|path| self.material_cleanup_reserved.contains(path))
    }

    pub fn undo_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let global_blocked = !self.active_runs.is_empty()
            || !self.queued_runs.is_empty()
            || self
                .todo_batch
                .as_ref()
                .is_some_and(|b| b.items.iter().any(|id| b.contains_pending(*id)));
        if self.pending_material_job.is_some() {
            self.error = "Material verification is still in progress. Try again shortly.".into();
            cx.notify();
            return;
        }
        if self
            .undo
            .peek()
            .is_some_and(|entry| self.undo_references_reserved_material(entry))
        {
            self.error = "Material cleanup is still in progress. Try again shortly.".into();
            cx.notify();
            return;
        }
        match self.undo.peek() {
            None => return,
            Some(UndoRecord::Domain(_)) if global_blocked => {
                self.error = "Stop or finish submitted work before undoing changes.".into();
                cx.notify();
                return;
            }
            Some(UndoRecord::TaskEdit(undo)) => {
                if let Some(reason) = self.scoped_undo_busy_reason_for_task(undo.id()) {
                    self.error = reason;
                    cx.notify();
                    return;
                }
            }
            Some(UndoRecord::Comment(undo)) => {
                if let Some(reason) = self.scoped_undo_busy_reason_for_task(undo.id()) {
                    self.error = reason;
                    cx.notify();
                    return;
                }
            }
            Some(UndoRecord::Material(undo)) => {
                if let Some(reason) = self.scoped_undo_busy_reason_for_task(undo.id()) {
                    self.error = reason;
                    cx.notify();
                    return;
                }
            }
            Some(UndoRecord::Settings(_)) | Some(UndoRecord::Domain(_)) => {}
        }
        let Some(entry) = self.undo.pop() else {
            return;
        };
        match entry {
            UndoRecord::TaskEdit(undo) => {
                let mut staged = self.store.clone();
                if let Err(error) = crate::scoped_edit::undo_task_edit(&mut staged, &undo) {
                    self.undo.push_task_edit(undo);
                    self.error = match error {
                        crate::scoped_edit::ScopedEditError::Rejected(message)
                        | crate::scoped_edit::ScopedEditError::Conflict(message) => message,
                    };
                    cx.notify();
                    return;
                }
                if let Err(error) =
                    self.save_staged_store(&staged, crate::live_save_app::LiveCompletion::None, cx)
                {
                    self.undo.push_task_edit(undo);
                    self.storage_error = error.clone();
                    self.show_save_error(error, cx);
                    return;
                }
                if !self.live_persistence_active() {
                    self.adopt_saved_store(staged);
                }
                self.pending_task_edit = None;
                self.pending_comment_edit = None;
                self.research_save_impact = None;
                self.undo_invalidation = None;
                crate::appearance::apply(self.store.appearance(), Some(window), cx);
                self.tabs.retain(|id| self.store.task(*id).is_some());
                self.reconcile_nav_after_store_change();
                self.draft = None;
                let _ = self.close_task_editor_overlay();
                self.refresh_research_inputs(window, cx);
                self.refresh_global_model_input(window, cx);
                self.toast = "Last change undone".into();
                self.error.clear();
                cx.notify();
            }
            UndoRecord::Comment(undo) => {
                let mut staged = self.store.clone();
                if let Err(error) = crate::scoped_edit::undo_comment_edit(&mut staged, &undo) {
                    self.undo.push_comment(undo);
                    self.error = match error {
                        crate::scoped_edit::ScopedEditError::Rejected(message)
                        | crate::scoped_edit::ScopedEditError::Conflict(message) => message,
                    };
                    cx.notify();
                    return;
                }
                if let Err(error) =
                    self.save_staged_store(&staged, crate::live_save_app::LiveCompletion::None, cx)
                {
                    self.undo.push_comment(undo);
                    self.storage_error = error.clone();
                    self.show_save_error(error, cx);
                    return;
                }
                if !self.live_persistence_active() {
                    self.adopt_saved_store(staged);
                }
                self.pending_task_edit = None;
                self.pending_comment_edit = None;
                self.research_save_impact = None;
                self.undo_invalidation = None;
                crate::appearance::apply(self.store.appearance(), Some(window), cx);
                self.refresh_research_inputs(window, cx);
                self.refresh_global_model_input(window, cx);
                self.toast = "Last change undone".into();
                self.error.clear();
                cx.notify();
            }
            UndoRecord::Settings(undo) => {
                let mut staged = self.store.clone();
                if let Err(error) = crate::scoped_settings::undo_settings_change(&mut staged, &undo)
                {
                    self.undo.push_settings(undo);
                    self.error = match error {
                        crate::scoped_settings::SettingsError::NoChange => "Nothing to undo".into(),
                    };
                    cx.notify();
                    return;
                }
                if let Err(error) =
                    self.save_staged_store(&staged, crate::live_save_app::LiveCompletion::None, cx)
                {
                    self.undo.push_settings(undo);
                    self.storage_error = error.clone();
                    self.show_save_error(error, cx);
                    return;
                }
                if !self.live_persistence_active() {
                    self.adopt_saved_store(staged);
                }
                self.undo_invalidation = None;
                crate::appearance::apply(self.store.appearance(), None, cx);
                let appearance = self.store.appearance();
                let _ = crate::workspace::save_appearance_hint(appearance);
                crate::i18n::set_active(self.store.interface_language());
                self.refresh_localized_placeholders(window, cx);
                self.refresh_liquid_glass(window, cx);
                self.toast = "Last change undone".into();
                self.error.clear();
                cx.notify();
            }
            UndoRecord::Material(undo) => {
                let remove = matches!(undo, crate::scoped_material::MaterialUndo::Remove(_));
                if remove {
                    if !self.submit_material_undo_verify(undo, cx) {
                        // The pending operation keeps ownership; a submit failure
                        // did not consume the inverse.
                    }
                } else if !self.apply_material_undo(undo.clone(), cx) {
                    self.undo.push_material(undo);
                    self.error = if self.error.is_empty() {
                        "Material undo did not run.".into()
                    } else {
                        self.error.clone()
                    };
                }
            }
            UndoRecord::Domain(undo) => {
                if let Err(error) = crate::scoped_domain::apply_undo(&mut self.store, &undo) {
                    self.undo.push_domain(undo);
                    self.error = match error {
                        crate::scoped_edit::ScopedEditError::Rejected(message)
                        | crate::scoped_edit::ScopedEditError::Conflict(message) => message,
                    };
                    cx.notify();
                    return;
                }
                let acceptance = match self
                    .save_current_store_durably(crate::live_save_app::LiveCompletion::None, cx)
                {
                    Ok(acceptance) => acceptance,
                    Err(error) => {
                        // Restore the state the inverse just replaced; the entry
                        // is kept so the user can retry once storage recovers.
                        let redo = undo.invert();
                        let _ = crate::scoped_domain::apply_undo(&mut self.store, &redo);
                        self.undo.push_domain(undo);
                        self.storage_error = error.clone();
                        self.show_save_error(error, cx);
                        return;
                    }
                };
                self.undo_invalidation = None;
                self.tabs.retain(|id| self.store.task(*id).is_some());
                self.reconcile_nav_after_store_change();
                if let Scope::Project(id) = self.scope()
                    && !self.store.projects().iter().any(|p| p.id == id)
                {
                    self.set_scope_identity(Scope::All);
                }
                if let Scope::Topic(id) = self.scope()
                    && !self.store.topics().iter().any(|t| t.id == id)
                {
                    self.set_scope_identity(Scope::All);
                }
                self.draft = None;
                let _ = self.close_task_editor_overlay();
                self.refresh_research_inputs(window, cx);
                self.refresh_global_model_input(window, cx);
                self.toast = if acceptance.is_durable() {
                    "Last change undone".into()
                } else {
                    "Undoing…".into()
                };
                self.error.clear();
                cx.notify();
            }
        }
    }
    pub fn archive_task(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        self.request_archive(crate::archive_app::ArchiveTarget::Task(id), w, cx);
    }
    #[cfg(feature = "qa")]
    pub fn attach_storage(
        &mut self,
        storage: Storage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loaded = storage.acquire_lock().and_then(|lock| {
            storage.upgrade_paths(|_| {})?;
            storage.load().map(|store| (lock, store))
        });
        self.attach_loaded_storage(storage, loaded, window, cx);
        if self.storage_error.is_empty() {
            self.check_interrupted_sessions(cx);
        }
    }
    pub(crate) fn attach_loaded_storage(
        &mut self,
        storage: Storage,
        loaded: Result<(std::fs::File, Option<Store>), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attach_loaded_storage_live(storage, loaded, None, window, cx);
    }

    /// Attach a workspace using the incremental v4 backend when `live` is
    /// present. Migration/load already happened on the background thread; this
    /// path attaches the single ordered worker and never performs a legacy
    /// synchronous save before the first edit.
    pub(crate) fn attach_loaded_storage_live(
        &mut self,
        storage: Storage,
        loaded: Result<(std::fs::File, Option<Store>), String>,
        live: Option<crate::persistence_live::LiveStartup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match loaded {
            Ok((lock, store)) => {
                if let Some(live) = live {
                    self.reset_live_state();
                    self._storage_lock = Some(lock);
                    self.hydrate_loaded_store(store, false, window, cx);
                    self.live_required = true;
                    self.live_attach =
                        Some((live.path.clone(), live.root.clone(), live.incarnation));
                    self.live_recovery_path = Some(live.path.clone());
                    // Durability in live mode is proven by the ordered receipt.
                    // Do not clone the whole history into a second UI copy; an
                    // empty baseline can only understate durability, never claim
                    // a write that did not happen.
                    self.last_saved = Store::empty();
                    let intent_path = live.path.with_extension("dispatch-intents.json");
                    match self.attach_dispatch_admission(
                        &live.path,
                        &live.root,
                        live.incarnation,
                        intent_path,
                    ) {
                        Ok(()) => {
                            self.live_save_enabled = true;
                            self.live_workspace = Some(live.incarnation);
                            self.start_history_reader(&live.path, &live.root, live.incarnation);
                            self.storage_error.clear();
                            self.start_pump(cx);
                        }
                        Err(error) => {
                            self.live_save_enabled = false;
                            self.storage_error = format!(
                                "Incremental persistence could not start. The workspace is read-only until the worker reattaches; legacy writes are disabled: {error}"
                            );
                            self.toast =
                                "Persistence unavailable · changes are not being saved".into();
                        }
                    }
                    self.storage = Some(storage);
                    if let Some(warning) = live.recovery_warning.clone() {
                        self.storage_error = warning.clone();
                        self.toast = warning;
                    }
                } else {
                    self.live_required = false;
                    self.live_attach = None;
                    self._storage_lock = Some(lock);
                    self.hydrate_loaded_store(store, false, window, cx);
                    match storage.save(&self.store) {
                        Ok(()) => {
                            self.store = std::mem::replace(&mut self.store, Store::empty())
                                .into_durably_saved();
                            self.last_saved = self.store.clone();
                            self.toast = "All changes saved".into();
                        }
                        Err(e) => {
                            self.storage_error = e;
                            self.storage = None;
                            self._storage_lock = None;
                            return;
                        }
                    }
                    self.storage = Some(storage);
                }
                // Stop intents are loaded and reconciled before recovery can
                // enqueue or start anything. A malformed journal blocks recovery.
                let stop_ready = self.prepare_stop_recovery(cx);
                if stop_ready {
                    self.recover_automations(cx);
                } else {
                    self.cancel_automation_timer();
                }
            }
            Err(e) => {
                self.storage_error = e;
                self.toast = "Storage unavailable · changes are not saved".into();
            }
        }
    }

    pub(crate) fn attach_loaded_remote(
        &mut self,
        storage: Storage,
        lock: std::fs::File,
        store: Option<Store>,
        runtime: crate::remote_storage::RemoteRuntime,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_live_state();
        self._storage_lock = Some(lock);
        self.hydrate_loaded_store(store, true, window, cx);
        self.live_required = true;
        self.live_attach = None;
        self.live_recovery_path = None;
        self.remote_attach = Some(runtime.clone());
        self.last_saved = Store::empty();
        let intent_path = runtime.data_dir.join("dispatch-intents.json");
        match self.attach_dispatch_admission_remote(&runtime, intent_path) {
            Ok(()) => {
                self.live_save_enabled = true;
                self.live_workspace = Some(runtime.workspace);
                self.start_history_reader_remote(&runtime);
                self.storage_error.clear();
                self.start_pump(cx);
            }
            Err(error) => {
                self.live_save_enabled = false;
                self.storage_error = format!(
                    "Cloud persistence could not start. This window is read-only until the worker reattaches: {error}"
                );
                self.toast = "Persistence unavailable · changes are not being saved".into();
            }
        }
        self.storage = Some(storage);
        let stop_ready = self.prepare_stop_recovery(cx);
        if stop_ready {
            // Automations are device-local in hybrid mode; recover interrupted
            // local occurrences on startup and arm the schedule timer.
            self.recover_automations(cx);
        } else {
            self.cancel_automation_timer();
        }
    }

    pub(crate) fn hydrate_loaded_store(
        &mut self,
        store: Option<Store>,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.store = store.unwrap_or_else(Store::empty);
        crate::i18n::set_active(self.store.interface_language());
        window.set_window_title(&crate::i18n::tr_string("What the hell are you planning?"));
        self.refresh_localized_placeholders(window, cx);
        self.automation_ui.clear_store_caches();
        self.render_statuses.borrow_mut().clear();
        self.render_executions.borrow_mut().clear();
        self.restore_sidebar();
        if remote {
            // Remote workspaces share D1 with other online devices, so local
            // startup must never mark peer in-flight research runs/jobs as
            // interrupted; automations are strictly local to this device.
            self.store.recover_interrupted_automation_runs();
            self.recover_automation_publications();
            self.recover_automation_notifications();
        } else {
            self.store.recover_interrupted_runs();
            self.recover_publications();
            self.recover_notifications();
            self.store.reconcile_goal_approvals();
        }
        let project = self
            .store
            .visible_projects()
            .map(|p| p.id)
            .next()
            .unwrap_or(0);
        self.connection_project = project;
        self.research_project = project;
        self.set_scope_identity(Scope::All);
        crate::appearance::apply(self.store.appearance(), Some(window), cx);
        let appearance = self.store.appearance();
        let _ = crate::workspace::save_appearance_hint(appearance);
        if self.store.opencode_path().is_empty() {
            self.store.set_opencode_path(opencode::detect_executable());
        }
        let path = self.store.opencode_path().clone();
        self.executable_input
            .update(cx, |s, cx| s.set_value(path, window, cx));
        let codex_path = self.store.research_config().codex_path.clone();
        self.codex_executable_input
            .update(cx, |s, cx| s.set_value(codex_path, window, cx));
        self.refresh_research_inputs(window, cx);
        self.refresh_global_model_input(window, cx);
    }

    // Every notified domain mutation is saved. Streaming runs are coalesced to two writes/second.
    /// Persist a staged store without mutating the live one. Used by creation
    /// forms so a rejected write cannot leave a half-created request behind.
    ///
    /// In live mode the validated typed delta is merged into the live store and
    /// submitted to the ordered worker. `Pending` means the data is in memory
    /// and queued but not yet durable: the caller keeps its form open and defers
    /// saved status, effects and acknowledgement-only UI work.
    pub(crate) fn save_staged_store(
        &mut self,
        staged: &Store,
        completion: crate::live_save_app::LiveCompletion,
        cx: &mut Context<Self>,
    ) -> Result<crate::live_save_app::SaveAcceptance, String> {
        #[cfg(feature = "qa")]
        self.qa_storage_writes.set(self.qa_storage_writes.get() + 1);
        if self.live_persistence_active() {
            self.live_can_accept_primary()?;
            self.merge_staged_store(staged)?;
            let acceptance = self.submit_live_snapshot(completion, cx)?;
            return Ok(acceptance);
        }
        if self.live_required {
            return Err(
                "Incremental persistence is unavailable. Nothing was written to a legacy file; retry the save when the worker is attached."
                    .into(),
            );
        }
        let storage = self.storage.as_ref().ok_or_else(|| {
            "Workspace storage is unavailable. Nothing was saved; the request stays editable."
                .to_string()
        })?;
        storage.save(staged).map_err(|error| error.to_string())?;
        self.complete_live_now(completion, cx);
        Ok(crate::live_save_app::SaveAcceptance::Durable)
    }

    /// Adopt a store that was just confirmed durable. Runtime state that lives
    /// outside `Store` (active runs, queues) is untouched.
    pub(crate) fn adopt_saved_store(&mut self, staged: Store) {
        self.store = staged.into_durably_saved();
        self.last_saved = self.store.clone();
        self.storage_error.clear();
    }

    pub(crate) fn persist_if_changed(&mut self, force: bool) -> bool {
        let _total = crate::persistence_metrics::Span::start("persist.total");
        crate::persistence_metrics::bump("persist.calls", 1);
        // Clean idle polls and throttled streaming updates cannot change plan
        // approval. Avoid walking and serializing every goal before deciding
        // that this call has nothing to save. Forced command boundaries still
        // reconcile immediately.
        if !force && !self.store.has_tracked_changes() {
            crate::persistence_metrics::bump("persist.skip.unchanged", 1);
            return false;
        }
        if !force
            && !self.active_runs.is_empty()
            && self.last_save.elapsed() < Duration::from_millis(500)
        {
            crate::persistence_metrics::bump("persist.skip.throttle", 1);
            return false;
        }
        // A pending command never owns the live store. Background completions
        // may still be saved while it waits; its base becomes stale and retry
        // reprepares from the current store instead of replaying staged data.
        {
            let _span = crate::persistence_metrics::Span::start("persist.reconcile");
            self.store.reconcile_goal_approvals();
        }
        let unchanged = !self.store.has_tracked_changes();
        if unchanged {
            crate::persistence_metrics::bump("persist.skip.unchanged", 1);
            return false;
        }
        if self.live_persistence_active() {
            self.persist_live_followup();
            return false;
        }
        if self.live_required {
            self.storage_error =
                "Incremental persistence is unavailable; changes are kept in memory and retry after the worker reattaches."
                    .into();
            return false;
        }
        let Some(storage) = &self.storage else {
            return false;
        };
        let receipt = match self.store.drain_store_delta() {
            Ok(receipt) => receipt,
            Err(error) => {
                self.storage_error = error;
                return false;
            }
        };
        self.last_save = Instant::now();
        let result = {
            let _span = crate::persistence_metrics::Span::start("persist.storage_save");
            storage.save(&self.store)
        };
        match result {
            Ok(()) => {
                crate::persistence_metrics::bump("persist.commit.ok", 1);
                self.store.retire_store_delta(&receipt);
                {
                    let _span = crate::persistence_metrics::Span::start("persist.clone_last_saved");
                    self.last_saved = self.store.clone();
                }
                let had_error = !self.storage_error.is_empty();
                self.storage_error.clear();
                if had_error {
                    self.toast = "Saved · local storage recovered".into();
                }
                had_error
            }
            Err(e) => {
                crate::persistence_metrics::bump("persist.commit.failed", 1);
                let changed = self.storage_error != e;
                self.storage_error = e;
                changed
            }
        }
    }
    /// True while the in-memory workspace differs from the last confirmed write.
    pub fn has_unsaved_changes(&self) -> bool {
        self.store.has_tracked_changes()
    }

    /// Explicit retry for the footer's "Not saved" state. A plain save is not
    /// enough because the in-memory store already equals the last confirmed
    /// snapshot, so `persist_if_changed` would skip the write.
    pub fn retry_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_task_edit.is_some() {
            self.retry_task_editor_save(window, cx);
            cx.notify();
            return;
        }
        if self.pending_comment_edit.is_some() {
            self.retry_comment_save(window, cx);
            cx.notify();
            return;
        }
        if self.pending_material_edit.is_some() {
            self.retry_material_save(window, cx);
            cx.notify();
            return;
        }
        if self.pending_commit.is_some()
            || self.pending_stop.is_some()
            || self.pending_dispatch.is_some()
        {
            self.retry_pending_saves(cx);
            cx.notify();
            return;
        }
        if !self.stop_intents.is_empty() || self.stop_journal_error.is_some() {
            let ready = self.prepare_stop_recovery(cx);
            if ready {
                self.recover_automations(cx);
            }
            cx.notify();
            return;
        }
        if self.live_persistence_active() {
            self.storage_error.clear();
            self.error.clear();
            self.retry_live_persistence(cx);
            cx.notify();
            return;
        }
        if self.live_required && !self.live_persistence_active() {
            match self.retry_live_attachment(cx) {
                Ok(()) => {
                    self.toast = "Persistence reattached".into();
                }
                Err(error) => {
                    self.storage_error = error;
                    self.show_save_error(self.storage_error.clone(), cx);
                }
            }
            cx.notify();
            return;
        }
        let receipt = match self.store.drain_store_delta() {
            Ok(receipt) => receipt,
            Err(error) => {
                self.storage_error = error;
                cx.notify();
                return;
            }
        };
        let result = self
            .storage
            .as_ref()
            .map(|storage| storage.save(&self.store));
        match result {
            Some(Ok(())) => {
                self.store.retire_store_delta(&receipt);
                self.last_saved = self.store.clone();
                self.storage_error.clear();
                self.error.clear();
                self.toast = "Saved to local workspace".into();
            }
            Some(Err(error)) => {
                self.storage_error = error;
            }
            None => {
                self.storage_error =
                    "Workspace storage is unavailable. Reopen the workspace to reconnect.".into();
            }
        }
        cx.notify();
    }
    pub fn task_running(&self, id: u64) -> bool {
        self.store.runs().iter().any(|r| {
            r.project_plan.is_none()
                && r.task_id == id
                && matches!(
                    r.status.as_str(),
                    "Queued" | "Running" | "Cancelling" | "Recovering"
                )
        })
    }
    pub fn goal_busy(&self, goal: u64) -> bool {
        self.store.tasks().iter().any(|t| {
            t.research.as_ref().is_some_and(|r| r.goal_id == goal) && self.task_running(t.id)
        })
    }
    pub fn run_goal(&self, run_id: u64) -> Option<u64> {
        self.store
            .runs()
            .iter()
            .find(|r| r.id == run_id)
            .and_then(|r| self.store.task(r.task_id))
            .and_then(|t| t.research.as_ref())
            .map(|r| r.goal_id)
    }
    pub fn open_directory(&mut self, project: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_dialog_opener(window, cx);
        self.directory_project = Some(project);
        self.error.clear();
        let path = self
            .store
            .projects()
            .iter()
            .find(|p| p.id == project)
            .map(|p| p.directory.clone())
            .unwrap_or_default();
        self.directory_input.update(cx, |s, cx| {
            s.set_value(path, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }
    pub fn save_directory(&mut self, cx: &mut Context<Self>) {
        let path = PathBuf::from(self.directory_input.read(cx).value().trim());
        if !path.is_absolute() || !path.is_dir() {
            self.show_save_error("Enter an existing absolute folder path.", cx);
            return;
        }
        let path = match path.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                self.show_save_error(&format!("Cannot access this folder: {error}"), cx);
                return;
            }
        };
        if let Err(error) = self.check_workspace_directory(&path) {
            self.show_save_error(&error, cx);
            return;
        }
        let Some(target) = self.directory_project else {
            self.show_save_error("Choose a project first.", cx);
            return;
        };
        let directory = path.to_string_lossy().into_owned();
        if self
            .apply_domain_command_undoable(
                crate::scoped_domain::DomainCommand::ProjectDirectory {
                    project: target,
                    directory,
                },
                "Project folder saved to local workspace",
                cx,
            )
            .is_some()
        {
            self.directory_project = None;
            self.error.clear();
            self.save_feedback = None;
        }
    }
}

#[allow(unused_imports)]
pub(crate) use agent_runtime::research_runtime::{MAX_RUN_LOGS, push_slim_run_log, record_events};

pub fn valid_date(s: &str) -> bool {
    let p: Vec<_> = s.split('-').collect();
    if p.len() != 3 || p[0].len() != 4 || p[1].len() != 2 || p[2].len() != 2 {
        return false;
    }
    let (Ok(y), Ok(m), Ok(d)) = (
        p[0].parse::<u32>(),
        p[1].parse::<u32>(),
        p[2].parse::<u32>(),
    ) else {
        return false;
    };
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    };
    y > 0 && d > 0 && d <= days
}

mod runtime;
#[cfg(test)]
mod tests;
