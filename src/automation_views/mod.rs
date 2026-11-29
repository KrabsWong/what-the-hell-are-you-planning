//! Automation management surface: list, three-step creation, settings, history and results.
use crate::appearance::palette;
use crate::views::{
    chip, col, label, metadata_tag, muted, observed, row, selectable, wrapped_tooltip,
};
use crate::{
    app::{Scope, TaskApp},
    automation::{
        AutomationDefinition, AutomationOccurrence, AutomationPolicy, AutomationShape,
        AutomationTemplate, DefinitionStatus, OccurrenceStatus,
    },
    automation_activity::{compare_newest_first, occurrence_activity},
    automation_execution::build_quick_template,
    automation_schedule::{CatchUp, Schedule, ScheduleSpec, ScheduledTime, parse_timezone},
    controls::*,
    domain::Store,
};
use gpui_kit::{
    InteractiveElement,
    base::FocusTrapElement,
    component::Disableable,
    component::input::{Input, InputState, Textarea, TextareaState},
    component::menu::{DropdownMenu, PopupMenuItem},
    component::switch::Switch,
    prelude::*,
    *,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io::Read,
};

/// The detail page is a dashboard, not the full history. The Automation results
/// page owns the complete timeline with its per-automation filter.
const DETAIL_HISTORY_LIMIT: usize = 5;

const AUTOMATION_RUN_CONDITIONS: &str = "All automations run only while the app is open and the computer is awake — nothing runs in the background, and the app never wakes the computer. When the app is open again, catch-up follows the automation's setting: “Only the latest missed period” can run the newest missed period if it is within the allowed delay, while “Skip all missed periods” skips them; time spent paused is never made up.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutomationKind {
    Interval,
    Daily,
    Weekly,
}
impl AutomationKind {
    pub const ALL: [Self; 3] = [Self::Interval, Self::Daily, Self::Weekly];
    pub fn label(self) -> &'static str {
        match self {
            Self::Interval => "Fixed interval",
            Self::Daily => "Every day",
            Self::Weekly => "Selected weekdays",
        }
    }
}

/// Weekdays selected by a fresh automation: Monday through Friday.
pub const DEFAULT_WEEKDAYS: [bool; 7] = [true, true, true, true, true, false, false];

fn default_automation_result_doc(
    presentation: &crate::result_presentation::ResultPresentation,
) -> Option<AutomationResultDoc> {
    if let Some(index) = presentation.reports.iter().position(|report| {
        report.presentation.has_final_report
            || report.presentation.kind == crate::result_presentation::ResultKind::FinalReport
    }) {
        return Some(AutomationResultDoc::Report(index));
    }
    if let Some(index) = presentation.reports.iter().position(|report| {
        report.presentation.run_id.is_some()
            || report.presentation.kind != crate::result_presentation::ResultKind::None
    }) {
        return Some(AutomationResultDoc::Report(index));
    }
    if !presentation.progress.is_empty() {
        return Some(AutomationResultDoc::Progress(0));
    }
    (presentation.reports.is_empty() && presentation.has_reader_body())
        .then_some(AutomationResultDoc::Fallback)
}

/// One readable document in an automation period result. Only the selected
/// document is rendered in the full-width reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutomationResultDoc {
    Report(usize),
    Progress(usize),
    Fallback,
    Step(u64),
}

/// Explicit defaults for a new automation form. Only values that legitimately
/// depend on the machine are passed in; every other field is fixed here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationDraftDefaults {
    pub timezone: String,
}
impl AutomationDraftDefaults {
    pub fn system() -> Self {
        Self {
            timezone: system_timezone(),
        }
    }
}

/// Everything the three-step creation/edit wizard owns. Building one value for
/// a fresh form or an existing definition keeps policy fields from leaking
/// between sessions and lets tests assert the whole form at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationDraft {
    pub shape: AutomationShape,
    pub kind: AutomationKind,
    /// Interval input unit: `false` is minutes, `true` is hours.
    pub interval_in_hours: bool,
    pub catch_up: CatchUp,
    pub weekdays: [bool; 7],
    pub name: String,
    pub objective: String,
    pub expected: String,
    pub interval: String,
    pub hour: String,
    pub minute: String,
    pub timezone: String,
    pub delay: String,
    pub timeout: String,
    pub failures: String,
    pub retention: String,
    pub notify_on_completion: bool,
    pub sync_final_report: bool,
    pub plan: Option<AutomationTemplate>,
}

impl AutomationDraft {
    /// A fresh creation session: Quick shape, Daily 10:00 in the system time
    /// zone, LatestOnly, Monday–Friday, minute interval unit and default limits.
    pub fn new(defaults: &AutomationDraftDefaults) -> Self {
        Self {
            shape: AutomationShape::Quick,
            kind: AutomationKind::Daily,
            interval_in_hours: false,
            catch_up: CatchUp::LatestOnly,
            weekdays: DEFAULT_WEEKDAYS,
            name: String::new(),
            objective: String::new(),
            expected: String::new(),
            interval: "10".into(),
            hour: "10".into(),
            minute: "00".into(),
            timezone: defaults.timezone.clone(),
            delay: String::new(),
            timeout: "60".into(),
            failures: "3".into(),
            retention: "30".into(),
            notify_on_completion: false,
            sync_final_report: false,
            plan: None,
        }
    }

    /// Load an existing definition without inheriting values from whatever form
    /// happened to be open before it.
    pub fn from_definition(
        definition: &AutomationDefinition,
        defaults: &AutomationDraftDefaults,
    ) -> Self {
        let mut draft = Self::new(defaults);
        draft.shape = definition.shape;
        draft.catch_up = definition.policy.catch_up;
        draft.name = definition.name.clone();
        draft.objective = definition.objective.clone();
        draft.expected = definition.expected_result.clone();
        draft.timezone = definition.schedule.timezone.clone();
        draft.delay = (definition.policy.allowed_delay_seconds / 60).to_string();
        draft.timeout = (definition.policy.timeout_seconds / 60).to_string();
        draft.failures = definition.policy.max_consecutive_failures.to_string();
        draft.retention = definition.policy.log_retention_days.to_string();
        draft.notify_on_completion = definition.policy.notify_on_completion;
        draft.sync_final_report = definition.policy.sync_final_report;
        draft.plan = definition.template.clone();
        match &definition.schedule.spec {
            ScheduleSpec::Interval { minutes } => {
                draft.kind = AutomationKind::Interval;
                draft.interval_in_hours = *minutes >= 60 && minutes % 60 == 0;
                let value = if draft.interval_in_hours {
                    minutes / 60
                } else {
                    *minutes
                };
                draft.interval = value.to_string();
            }
            ScheduleSpec::Daily { hour, minute } => {
                draft.kind = AutomationKind::Daily;
                draft.hour = format!("{hour:02}");
                draft.minute = format!("{minute:02}");
            }
            ScheduleSpec::Weekly { days, hour, minute } => {
                draft.kind = AutomationKind::Weekly;
                draft.hour = format!("{hour:02}");
                draft.minute = format!("{minute:02}");
                draft.weekdays = std::array::from_fn(|index| days.contains(&(index as u8)));
            }
        }
        draft
    }
}

/// Session-only name colours for automation results. Hues follow the golden
/// angle so consecutive automations land far apart on the colour wheel, and the
/// walk is never persisted: colours change on the next start while every period
/// of one automation stays consistent this session. Rows share one neutral
/// surface; only the automation name carries its colour.
const GOLDEN_ANGLE: f32 = 137.50776;

fn session_seed() -> u64 {
    let mut bytes = [0u8; 8];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok()
    {
        return u64::from_ne_bytes(bytes);
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> (u32, u32, u32) {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue / 60.0;
    let second = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (red, green, blue) = match sector as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let offset = lightness - chroma / 2.0;
    let channel = |value: f32| ((value + offset) * 255.0).round() as u32;
    (channel(red), channel(green), channel(blue))
}

/// Supported result-row surfaces used by the session name tints.
/// Stored as 24-bit RGB; `contrast_against` converts them to opaque RGBA.
pub(crate) const LIGHT_RESULT_PANEL_RGB: u32 = 0xffffff;
pub(crate) const DARK_RESULT_PANEL_RGB: u32 = 0x202124;
/// WCAG AA contrast for ordinary text.
const RESULT_NAME_MIN_CONTRAST: f32 = 4.5;

fn srgb_channel_luminance(channel: u32) -> f32 {
    let value = channel as f32 / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Relative luminance of an **opaque RGBA** color (`0xRRGGBBAA`).
pub(crate) fn relative_luminance(rgba: u32) -> f32 {
    0.2126 * srgb_channel_luminance((rgba >> 24) & 0xff)
        + 0.7152 * srgb_channel_luminance((rgba >> 16) & 0xff)
        + 0.0722 * srgb_channel_luminance((rgba >> 8) & 0xff)
}

/// Contrast between an opaque **RGBA** text color and a 24-bit **RGB**
/// background. The background is widened to opaque RGBA internally.
pub(crate) fn contrast_against(text_rgba: u32, background_rgb: u32) -> f32 {
    let text = relative_luminance(text_rgba);
    let background = relative_luminance((background_rgb << 8) | 0xff);
    let (lighter, darker) = if text >= background {
        (text, background)
    } else {
        (background, text)
    };
    (lighter + 0.05) / (darker + 0.05)
}

/// Build one session name colour. Hue and saturation are preserved; when the
/// preferred lightness cannot reach AA contrast against the supported row
/// surface, lightness moves only as far as needed (darker on light panels,
/// lighter on dark panels).
fn result_tint_color(
    hue: f32,
    saturation: f32,
    preferred_lightness: f32,
    dark: bool,
) -> ResultTint {
    let background = if dark {
        DARK_RESULT_PANEL_RGB
    } else {
        LIGHT_RESULT_PANEL_RGB
    };
    let mut lightness = preferred_lightness.clamp(0.08, 0.94);
    let mut color = {
        let (red, green, blue) = hsl_to_rgb(hue, saturation, lightness);
        (red << 24) | (green << 16) | (blue << 8) | 0xff
    };
    if dark {
        while contrast_against(color, background) < RESULT_NAME_MIN_CONTRAST && lightness < 0.94 {
            lightness = (lightness + 0.01).min(0.94);
            let (red, green, blue) = hsl_to_rgb(hue, saturation, lightness);
            color = (red << 24) | (green << 16) | (blue << 8) | 0xff;
        }
    } else {
        while contrast_against(color, background) < RESULT_NAME_MIN_CONTRAST && lightness > 0.08 {
            lightness = (lightness - 0.01).max(0.08);
            let (red, green, blue) = hsl_to_rgb(hue, saturation, lightness);
            color = (red << 24) | (green << 16) | (blue << 8) | 0xff;
        }
    }
    ResultTint { text: color }
}

#[derive(Clone, Copy)]
pub(crate) struct ResultTint {
    /// Solid text colour for the automation name.
    pub text: u32,
}

pub(crate) struct ResultTints {
    base_hue: f32,
    next: RefCell<usize>,
    /// The golden-angle walk position assigned to each automation. Colours are
    /// computed per call so a theme switch adjusts lightness.
    assigned: RefCell<HashMap<u64, usize>>,
}

impl ResultTints {
    fn new() -> Self {
        Self::seeded(session_seed())
    }

    fn seeded(seed: u64) -> Self {
        Self {
            base_hue: (seed % 36_000) as f32 / 100.0,
            next: RefCell::new(0),
            assigned: RefCell::new(HashMap::new()),
        }
    }

    /// The golden-angle walk maximises separation between the first few
    /// automations; rotating saturation and lightness keeps later picks
    /// distinguishable when hues eventually come close again. Light themes use
    /// darker text and dark themes use lighter text so names stay readable.
    fn tint(&self, automation: u64, dark: bool) -> ResultTint {
        let mut assigned = self.assigned.borrow_mut();
        let index = match assigned.get(&automation) {
            Some(index) => *index,
            None => {
                let mut next = self.next.borrow_mut();
                let index = *next;
                *next += 1;
                assigned.insert(automation, index);
                index
            }
        };
        let hue = (self.base_hue + index as f32 * GOLDEN_ANGLE) % 360.0;
        let saturation = [0.62, 0.74, 0.86][index % 3];
        let lightness = if dark {
            [0.72, 0.64, 0.78][(index / 3) % 3]
        } else {
            [0.38, 0.30, 0.44][(index / 3) % 3]
        };
        result_tint_color(hue, saturation, lightness, dark)
    }
}

pub(crate) enum AutomationSaveOutcome {
    Saved,
    Saving {
        input: crate::domain_command::AutomationDraftInput,
        subject: Option<u64>,
        form_epoch: u64,
    },
    Rejected(String),
}

/// A reviewed SaveDraft that must finish before exactly one planner request is
/// created. It is consumed only by the matching durable receipt.
#[derive(Clone, Debug, PartialEq)]
struct PendingAutomationPlanning {
    input: crate::domain_command::AutomationDraftInput,
    form_epoch: u64,
    automation: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlanningSaveIdentity {
    pub(crate) input: crate::domain_command::AutomationDraftInput,
    pub(crate) form_epoch: u64,
}

/// Exact Enable command waiting for its durable receipt. The completion closes
/// this wizard only if the same form/form epoch is still open.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AutomationEnableReceipt {
    /// The editor id before submission; None for a new unsaved creation.
    pub(crate) id: Option<u64>,
    pub(crate) form_epoch: u64,
    /// Exact form input persisted by this Enable. Same-form edits after the
    /// click must keep the wizard open.
    pub(crate) input: crate::domain_command::AutomationDraftInput,
}

/// Generic automation lifecycle receipt. Enable owns the wizard; pause/resume
/// only settle the matching detail/form and never overwrite a newer surface.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AutomationCommandReceipt {
    Enable(AutomationEnableReceipt),
    Pause {
        id: u64,
        form_epoch: u64,
        creating: bool,
    },
    Resume {
        id: u64,
        form_epoch: u64,
        creating: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutomationPlanningStart {
    Started(u64),
    WaitingForDraft,
}

pub struct AutomationUi {
    pub selected: Option<u64>,
    pub creating: bool,
    /// Generation of the currently open wizard form. Reopening the same values
    /// creates a distinct identity for late-ACK safety.
    pub form_epoch: u64,
    pub editing: Option<u64>,
    pub step: u8,
    /// Generated automation project; never shown as a project choice.
    pub project: u64,
    pub shape: AutomationShape,
    /// Automation whose research plan is being generated right now.
    pub planning_automation: Option<u64>,
    /// Run id of the planning attempt allowed to update this wizard. A shape or
    /// identity change clears it so a stale completion cannot repopulate a
    /// discarded plan or move the wizard forward.
    pub planning_run: Option<u64>,
    /// SaveDraft receipt that must become durable before the planner starts.
    pending_planning: Option<PendingAutomationPlanning>,
    /// Planning-owned SaveDraft still in flight. Survives Back so its late
    /// receipt cannot be mistaken for an ordinary draft completion.
    pub(crate) planning_save_inflight: Option<PlanningSaveIdentity>,
    /// Enable/pause/resume command whose durable receipt must settle the UI.
    pub(crate) pending_command: Option<AutomationCommandReceipt>,
    /// The same obligation while its receipt is still in flight. Kept after the
    /// completion handoff so a repeated activation cannot be submitted.
    pub(crate) automation_command_inflight: Option<AutomationCommandReceipt>,
    pub show_advanced: bool,
    /// Task-level completion-notification opt-in shown in setup and Settings.
    pub notify_on_completion: bool,
    /// Research-only opt-in for syncing the final report to GitHub.
    pub sync_final_report: bool,
    pub kind: AutomationKind,
    pub interval_in_hours: bool,
    pub catch_up: CatchUp,
    pub weekdays: [bool; 7],
    pub plan: Option<AutomationTemplate>,
    pub preview: Vec<i64>,
    pub preview_error: String,
    /// Whether closing that attempt should restore the Settings dialog that
    /// opened it. The automation list is the other valid origin.
    pub planning_attempt_origin_settings: bool,
    /// Scroll and focus restored when a planning attempt dialog closes.
    pub settings_scroll: ScrollHandle,
    /// Stable opener focus per planning-run Review control.
    pub planning_opener_focus: std::cell::RefCell<std::collections::HashMap<u64, FocusHandle>>,
    /// Attempt whose Review control must regain focus when its dialog closes.
    pub planning_attempt_return_run: Option<u64>,
    /// Set when Settings was opened from a list row whose automation has never
    /// run, so closing it returns to the list instead of an empty detail page.
    pub settings_return_to_list: bool,
    /// Automation whose periods the all-results list is limited to. `None`
    /// keeps every automation.
    pub result_filter: Option<u64>,
    pub history_limit: usize,
    pub(crate) result_order: std::cell::RefCell<ResultOrderCache>,
    pub(crate) run_index: std::cell::RefCell<RunIndexCache>,
    pub(crate) result_list: ListState,
    pub(crate) result_list_key: std::cell::RefCell<ResultListKey>,
    pub(crate) result_scroll_synced: std::cell::Cell<f32>,
    pub(crate) result_scroll_target: std::cell::Cell<Option<f32>>,
    pub(crate) result_scroll_attempts: std::cell::Cell<u8>,
    pub(crate) result_list_width: std::rc::Rc<std::cell::Cell<Option<f32>>>,
    pub pending_period: Option<u64>,
    pub show_technical: bool,
    pub show_completed_steps: bool,
    /// Key of the single document currently shown in a period result dialog.
    /// `None` resolves to the final report when one exists.
    pub selected_result_doc: Option<String>,
    /// The Evidence outline group stays closed until the user asks for a step.
    pub show_result_evidence: bool,
    pub expanded_sources: HashSet<String>,
    pub expanded_appendices: HashSet<String>,
    pub technical_run: Option<u64>,
    pub technical_scroll: ScrollHandle,
    pub cleanup_reviewed: bool,
    pub cleanup_occurrences: usize,
    pub cleanup_preview: String,
    pub feedback: Option<Result<String, String>>,
    pub scroll: ScrollHandle,
    /// Scroll offset of the open period dialog body, restored by Back.
    pub dialog_scroll: ScrollHandle,
    /// Session-only background tint per automation in the all-results list.
    pub result_tints: ResultTints,
    pub name: Entity<InputState>,
    pub objective: Entity<TextareaState>,
    pub expected: Entity<TextareaState>,
    pub interval: Entity<InputState>,
    pub hour: Entity<InputState>,
    pub minute: Entity<InputState>,
    pub timezone: Entity<InputState>,
    pub delay: Entity<InputState>,
    pub timeout: Entity<InputState>,
    pub failures: Entity<InputState>,
    pub retention: Entity<InputState>,
}

/// Bounded view cache for the global results order. `dirty_epoch` covers every
/// collection the order or the queued/waiting counts depend on.
#[derive(Default)]
pub(crate) struct ResultOrderCache {
    epoch: Option<u64>,
    filter: Option<u64>,
    pub(crate) indices: Vec<usize>,
    all_total: usize,
    filtered_total: usize,
    queued: usize,
    waiting: usize,
}

impl ResultOrderCache {
    pub(crate) fn clear(&mut self) {
        self.epoch = None;
        self.filter = None;
        self.indices.clear();
        self.all_total = 0;
        self.filtered_total = 0;
        self.queued = 0;
        self.waiting = 0;
    }

    pub(crate) fn refresh(
        &mut self,
        epoch: u64,
        filter: Option<u64>,
        store: &crate::domain::Store,
    ) {
        if self.epoch == Some(epoch) && self.filter == filter {
            return;
        }
        let occurrences = store.all_occurrences();
        self.all_total = occurrences.len();
        self.indices.clear();
        self.queued = 0;
        self.waiting = 0;
        for (index, occurrence) in occurrences.iter().enumerate() {
            if filter.is_some_and(|id| occurrence.automation_id != id) {
                continue;
            }
            self.queued += usize::from(occurrence.status == OccurrenceStatus::Queued);
            self.waiting += usize::from(occurrence.status == OccurrenceStatus::WaitingRetry);
            self.indices.push(index);
        }
        self.filtered_total = self.indices.len();
        self.indices
            .sort_by(|a, b| compare_newest_first(&occurrences[*a], &occurrences[*b]));
        self.epoch = Some(epoch);
        self.filter = filter;
    }
}

/// Epoch-keyed positional run index. Hydration updates a run in place and does
/// not move positions, so the index stays correct without an epoch bump; any
/// real mutation that changes the run set moves the epoch and rebuilds it.
#[derive(Default)]
pub(crate) struct RunIndexCache {
    epoch: Option<u64>,
    index: Option<crate::result_presentation::RunIndex>,
}

impl RunIndexCache {
    pub(crate) fn clear(&mut self) {
        self.epoch = None;
        self.index = None;
    }

    pub(crate) fn ensure(&mut self, epoch: u64, store: &crate::domain::Store) {
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.index = Some(crate::result_presentation::RunIndex::new(store));
        }
    }

    pub(crate) fn index(&self) -> &crate::result_presentation::RunIndex {
        self.index.as_ref().expect("run index is built before use")
    }
}

#[derive(Debug, PartialEq)]
enum ResultScrollStep {
    Apply(f32),
    Settle { handle: f32, synced: f32 },
    WriteBack { handle: f32, synced: f32 },
    Idle,
}

/// Keep the list authoritative during an external restore. The handle value is
/// only written back after the list has caught up, so a stale ScrollHandle can
/// never overwrite the newest list offset. Restore is a relative pixel
/// `scroll_by`; `scroll_to(item_ix: 0, large offset_in_item)` is clamped by
/// ListState to the first item height and cannot express an arbitrary offset.
fn result_scroll_step(
    reset: bool,
    handle: f32,
    synced: f32,
    current: f32,
    target: Option<f32>,
    attempts: u8,
) -> ResultScrollStep {
    if reset {
        // A fresh list at the top needs no restore target. Keeping a pending
        // zero target would cancel the first wheel gestures on a newly mounted
        // route.
        if handle.abs() <= 0.5 {
            return ResultScrollStep::Settle {
                handle: 0.0,
                synced: 0.0,
            };
        }
        return ResultScrollStep::Apply(handle);
    }
    if let Some(target) = target {
        if target.abs() <= 0.5 {
            return ResultScrollStep::Settle {
                handle: current,
                synced: current,
            };
        }
        if (current - target).abs() <= 1.0 || attempts >= 6 {
            return ResultScrollStep::Settle {
                handle: current,
                synced: current,
            };
        }
        return ResultScrollStep::Apply(target);
    }
    if (handle - synced).abs() > 0.5 {
        return ResultScrollStep::Apply(handle);
    }
    if (current - synced).abs() > 0.5 {
        return ResultScrollStep::WriteBack {
            handle: current,
            synced: current,
        };
    }
    ResultScrollStep::Idle
}

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(crate) struct ResultListKey {
    filter: Option<u64>,
    limit: usize,
    ids: Vec<u64>,
    items: usize,
    structure: u8,
}

impl ResultListKey {
    fn structure_of(items: &[AutomationResultsItem]) -> u8 {
        match items.last() {
            Some(AutomationResultsItem::EmptyAll) => 1,
            Some(AutomationResultsItem::EmptyFiltered) => 2,
            Some(AutomationResultsItem::LoadMore) => 4,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy)]
enum AutomationResultsItem {
    Header,
    Row(usize),
    EmptyAll,
    EmptyFiltered,
    LoadMore,
}

/// Initial height hint for unmeasured rows so ListState knows the scrollable
/// extent before offscreen items are rendered. Real heights replace it.
const RESULT_ROW_HEIGHT_HINT: f32 = 56.;

struct AutomationResultsPlan {
    items: Vec<AutomationResultsItem>,
    rows: Vec<(u64, usize)>,
    total: usize,
    all_total: usize,
    queued: usize,
    waiting: usize,
    filter: Option<u64>,
    limit: usize,
}

impl AutomationResultsPlan {
    fn new(
        rows: Vec<(u64, usize)>,
        total: usize,
        all_total: usize,
        queued: usize,
        waiting: usize,
        filter: Option<u64>,
        limit: usize,
    ) -> Self {
        let mut items = vec![AutomationResultsItem::Header];
        if total == 0 {
            items.push(if all_total == 0 {
                AutomationResultsItem::EmptyAll
            } else {
                AutomationResultsItem::EmptyFiltered
            });
        } else {
            items.extend((0..rows.len()).map(AutomationResultsItem::Row));
            if total > limit {
                items.push(AutomationResultsItem::LoadMore);
            }
        }
        Self {
            items,
            rows,
            total,
            all_total,
            queued,
            waiting,
            filter,
            limit,
        }
    }
}

impl AutomationUi {
    pub fn new(window: &mut Window, cx: &mut Context<TaskApp>) -> Self {
        let input =
            |window: &mut Window, cx: &mut Context<TaskApp>, placeholder: &str, value: &str| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(crate::i18n::tr(placeholder.to_string()))
                        .default_value(value.to_string())
                })
            };
        Self {
            selected: None,
            creating: false,
            form_epoch: 1,
            editing: None,
            step: 1,
            project: 1,
            shape: AutomationShape::Quick,
            planning_automation: None,
            planning_run: None,
            pending_planning: None,
            planning_save_inflight: None,
            pending_command: None,
            automation_command_inflight: None,
            show_advanced: false,
            notify_on_completion: false,
            sync_final_report: false,
            kind: AutomationKind::Daily,
            interval_in_hours: false,
            catch_up: CatchUp::LatestOnly,
            weekdays: DEFAULT_WEEKDAYS,
            plan: None,
            preview: vec![],
            preview_error: String::new(),
            planning_attempt_origin_settings: false,
            settings_return_to_list: false,
            settings_scroll: ScrollHandle::new(),
            planning_opener_focus: std::cell::RefCell::new(std::collections::HashMap::new()),
            planning_attempt_return_run: None,
            result_filter: None,
            history_limit: 20,
            result_order: std::cell::RefCell::new(ResultOrderCache::default()),
            run_index: std::cell::RefCell::new(RunIndexCache::default()),
            result_list: ListState::new(0, ListAlignment::Top, px(64.)),
            result_list_key: std::cell::RefCell::new(ResultListKey::default()),
            result_scroll_synced: std::cell::Cell::new(0.0),
            result_scroll_target: std::cell::Cell::new(None),
            result_scroll_attempts: std::cell::Cell::new(0),
            result_list_width: std::rc::Rc::new(std::cell::Cell::new(None)),
            pending_period: None,
            show_technical: false,
            show_completed_steps: false,
            selected_result_doc: None,
            show_result_evidence: false,
            expanded_sources: HashSet::new(),
            expanded_appendices: HashSet::new(),
            technical_run: None,
            technical_scroll: ScrollHandle::new(),
            cleanup_reviewed: false,
            cleanup_occurrences: 0,
            cleanup_preview: String::new(),
            feedback: None,
            scroll: ScrollHandle::new(),
            dialog_scroll: ScrollHandle::new(),
            result_tints: ResultTints::new(),
            name: input(window, cx, "e.g. Shenzhen fuel price", ""),
            objective: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(crate::i18n::tr("Describe the recurring check: the question and its scope."))
                    .rows(5)
            }),
            expected: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(crate::i18n::tr("Optional: what the answer should contain and how you will judge it useful."))
                    .rows(3)
            }),
            interval: input(window, cx, "10", "10"),
            hour: input(window, cx, "10", "10"),
            minute: input(window, cx, "00", "00"),
            timezone: input(window, cx, "Asia/Shanghai", &system_timezone()),
            delay: input(window, cx, "Default: one period (max 24 h)", ""),
            timeout: input(window, cx, "minutes", "60"),
            failures: input(window, cx, "3", "3"),
            retention: input(window, cx, "30", "30"),
        }
    }

    pub(crate) fn refresh_localized_placeholders(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TaskApp>,
    ) {
        self.name.update(cx, |state, cx| {
            state.set_placeholder(crate::i18n::tr("e.g. Shenzhen fuel price"), window, cx)
        });
        self.objective.update(cx, |state, cx| {
            state.set_placeholder(
                crate::i18n::tr("Describe the recurring check: the question and its scope."),
                window,
                cx,
            )
        });
        self.expected.update(cx, |state, cx| {
            state.set_placeholder(
                crate::i18n::tr(
                    "Optional: what the answer should contain and how you will judge it useful.",
                ),
                window,
                cx,
            )
        });
        self.delay.update(cx, |state, cx| {
            state.set_placeholder(
                crate::i18n::tr("Default: one period (max 24 h)"),
                window,
                cx,
            )
        });
        self.timeout.update(cx, |state, cx| {
            state.set_placeholder(crate::i18n::tr("minutes"), window, cx)
        });
    }

    /// A workspace attach replaces the whole Store. Per-store epoch sums are not
    /// a workspace generation, so derived caches must not survive the swap.
    pub(crate) fn clear_store_caches(&mut self) {
        self.result_order.borrow_mut().clear();
        self.run_index.borrow_mut().clear();
    }

    /// Stable focus handle for one attempt's Review control. Creating it lazily
    /// here keeps the same handle across renders and close/reopen cycles.
    fn planning_opener_focus(&self, run_id: u64, cx: &mut Context<TaskApp>) -> FocusHandle {
        self.planning_opener_focus
            .borrow_mut()
            .entry(run_id)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn planning_opener_focus_for(&self, run_id: u64) -> Option<FocusHandle> {
        self.planning_opener_focus.borrow().get(&run_id).cloned()
    }

    /// Current wizard contents as the same value used to compare against a
    /// session baseline. Excludes the step number; content alone is dirt.
    pub(crate) fn form_draft(&self, cx: &App) -> AutomationDraft {
        AutomationDraft {
            shape: self.shape,
            kind: self.kind,
            interval_in_hours: self.interval_in_hours,
            catch_up: self.catch_up,
            weekdays: self.weekdays,
            name: self.name.read(cx).value().to_string(),
            objective: self.objective.read(cx).value().to_string(),
            expected: self.expected.read(cx).value().to_string(),
            interval: self.interval.read(cx).value().to_string(),
            hour: self.hour.read(cx).value().to_string(),
            minute: self.minute.read(cx).value().to_string(),
            timezone: self.timezone.read(cx).value().to_string(),
            delay: self.delay.read(cx).value().to_string(),
            timeout: self.timeout.read(cx).value().to_string(),
            failures: self.failures.read(cx).value().to_string(),
            retention: self.retention.read(cx).value().to_string(),
            notify_on_completion: self.notify_on_completion,
            sync_final_report: self.sync_final_report,
            plan: self.plan.clone(),
        }
    }

    /// Replace the whole form in one step. Callers construct either a fresh
    /// default draft or one loaded from a definition; nothing is left over from
    /// the previous session.
    pub fn apply_draft(
        &mut self,
        draft: &AutomationDraft,
        cx: &mut Context<TaskApp>,
        window: &mut Window,
    ) {
        self.shape = draft.shape;
        self.kind = draft.kind;
        self.interval_in_hours = draft.interval_in_hours;
        self.catch_up = draft.catch_up;
        self.weekdays = draft.weekdays;
        self.notify_on_completion = draft.notify_on_completion;
        self.sync_final_report = draft.sync_final_report;
        self.plan = draft.plan.clone();
        set_input(cx, &self.name, &draft.name, window);
        set_textarea(cx, &self.objective, &draft.objective, window);
        set_textarea(cx, &self.expected, &draft.expected, window);
        set_input(cx, &self.interval, &draft.interval, window);
        set_input(cx, &self.hour, &draft.hour, window);
        set_input(cx, &self.minute, &draft.minute, window);
        set_input(cx, &self.timezone, &draft.timezone, window);
        set_input(cx, &self.delay, &draft.delay, window);
        set_input(cx, &self.timeout, &draft.timeout, window);
        set_input(cx, &self.failures, &draft.failures, window);
        set_input(cx, &self.retention, &draft.retention, window);
    }

    pub fn schedule(&self, cx: &App) -> Result<Schedule, String> {
        let timezone = self.timezone.read(cx).value().trim().to_string();
        parse_timezone(&timezone)?;
        let hour = |value: &str| -> Result<u8, String> {
            value
                .trim()
                .parse::<u8>()
                .map_err(|_| "Enter a whole hour from 00 to 23.".to_string())
        };
        let minute = |value: &str| -> Result<u8, String> {
            value
                .trim()
                .parse::<u8>()
                .map_err(|_| "Enter a whole minute from 00 to 59.".to_string())
        };
        let spec = match self.kind {
            AutomationKind::Interval => {
                let value = self
                    .interval
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| "Enter a whole number for the interval.".to_string())?;
                let minutes = if self.interval_in_hours {
                    value
                        .checked_mul(60)
                        .ok_or("The interval is too large to schedule.")?
                } else {
                    value
                };
                ScheduleSpec::Interval { minutes }
            }
            AutomationKind::Daily => ScheduleSpec::Daily {
                hour: hour(&self.hour.read(cx).value())?,
                minute: minute(&self.minute.read(cx).value())?,
            },
            AutomationKind::Weekly => {
                let days: Vec<u8> = self
                    .weekdays
                    .iter()
                    .enumerate()
                    .filter_map(|(index, on)| on.then_some(index as u8))
                    .collect();
                ScheduleSpec::Weekly {
                    days,
                    hour: hour(&self.hour.read(cx).value())?,
                    minute: minute(&self.minute.read(cx).value())?,
                }
            }
        };
        let schedule = Schedule { spec, timezone };
        schedule.validate()?;
        Ok(schedule)
    }

    pub fn policy(&self, cx: &App) -> Result<AutomationPolicy, String> {
        let delay_text = self.delay.read(cx).value().trim().to_string();
        let delay = if delay_text.is_empty() {
            crate::automation_schedule::default_allowed_delay(&self.schedule(cx)?)? / 60
        } else {
            delay_text
                .parse::<i64>()
                .map_err(|_| "Allowed delay must be a whole number of minutes.".to_string())?
        };
        let timeout = self
            .timeout
            .read(cx)
            .value()
            .trim()
            .parse::<i64>()
            .map_err(|_| "Time limit must be a whole number of minutes.".to_string())?;
        let failures = self
            .failures
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .map_err(|_| "Failure threshold must be a whole number.".to_string())?;
        let retention = self
            .retention
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .map_err(|_| "Log retention must be a whole number of days.".to_string())?;
        let policy = AutomationPolicy {
            allowed_delay_seconds: delay.saturating_mul(60),
            timeout_seconds: timeout.saturating_mul(60),
            max_consecutive_failures: failures,
            catch_up: self.catch_up,
            log_retention_days: retention,
            notify_on_completion: self.notify_on_completion,
            sync_final_report: if self.shape.is_quick() {
                false
            } else {
                self.sync_final_report
            },
        };
        policy.validate()?;
        Ok(policy)
    }
}

pub fn system_timezone() -> String {
    if let Ok(value) = std::env::var("TZ")
        && parse_timezone(value.trim_start_matches(':')).is_ok()
    {
        return value.trim().trim_start_matches(':').to_string();
    }
    if let Ok(path) = std::fs::read_link("/etc/localtime")
        && let Some(zone) = path
            .to_string_lossy()
            .split("zoneinfo/")
            .nth(1)
            .map(str::to_string)
        && parse_timezone(&zone).is_ok()
    {
        return zone;
    }
    String::new()
}

pub fn schedule_summary(schedule: &Schedule) -> String {
    match &schedule.spec {
        ScheduleSpec::Interval { minutes } => {
            if minutes % 60 == 0 {
                format!("Every {} hours · {}", minutes / 60, schedule.timezone)
            } else {
                format!("Every {minutes} minutes · {}", schedule.timezone)
            }
        }
        ScheduleSpec::Daily { hour, minute } => {
            format!("Daily at {hour:02}:{minute:02} · {}", schedule.timezone)
        }
        ScheduleSpec::Weekly { days, hour, minute } => {
            let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
            let days = days
                .iter()
                .filter_map(|day| names.get(*day as usize))
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            format!("{days} at {hour:02}:{minute:02} · {}", schedule.timezone)
        }
    }
}

/// Next trigger labels shared by the detail page and the settings dialog.
pub fn next_trigger_labels(definition: &AutomationDefinition, now: i64) -> Vec<String> {
    let mut values = vec![];
    if let Some(cursor) = definition.cursor {
        values.push(cursor);
        values.extend(
            definition
                .schedule
                .preview(definition.anchor.unwrap_or(now), cursor, 2)
                .unwrap_or_default(),
        );
    } else {
        values.extend(
            definition
                .schedule
                .preview(definition.anchor.unwrap_or(now), now, 3)
                .unwrap_or_default(),
        );
    }
    values
        .into_iter()
        .map(|value| format_in_zone(value, &definition.schedule.timezone))
        .collect()
}

pub fn format_in_zone(utc: i64, timezone: &str) -> String {
    ScheduledTime::new(utc, timezone)
        .map(|value| value.local)
        .unwrap_or_else(|_| utc.to_string())
}

/// Occurrence timestamps carry seconds because several periods can start inside
/// the same minute; minute precision would make the rows indistinguishable.
pub fn format_in_zone_precise(utc: i64, timezone: &str) -> String {
    use chrono::TimeZone;
    parse_timezone(timezone)
        .ok()
        .and_then(|zone| {
            chrono::Utc
                .timestamp_opt(utc, 0)
                .single()
                .map(|value| value.with_timezone(&zone))
        })
        .map(|value| value.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| format_in_zone(utc, timezone))
}

/// Reading text for the automation overview. What the user came for keeps full
/// contrast at body size, so supporting notes cannot be mistaken for content.
pub fn overview_body(text: impl Into<SharedString>, cx: &App) -> Div {
    let colors = palette(cx);
    div()
        .text_sm()
        .text_color(rgb(colors.text))
        .line_height(relative(1.55))
        .child(selectable(text))
}

/// Secondary explanation inside the overview: how the shape works, how runs are
/// governed. Small and muted so it supports the overview without competing.
pub fn overview_note(text: impl Into<SharedString>, cx: &App) -> Div {
    let colors = palette(cx);
    div()
        .text_xs()
        .text_color(rgb(colors.muted))
        .line_height(relative(1.6))
        .child(selectable(text))
}

pub fn overview_heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(selectable(text))
}

/// Schedule and secondary facts stay below the title and lifecycle status.
pub fn overview_meta_line(definition: &AutomationDefinition, cx: &App) -> Div {
    row()
        .flex_wrap()
        .gap_x_3()
        .gap_y_1()
        .child(muted(schedule_summary(&definition.schedule), cx).text_sm())
        .child(muted(format!("Version {}", definition.version), cx).text_xs())
}

/// Plain-language run limits, one sentence per line.

pub fn run_policy_summary(policy: &AutomationPolicy) -> String {
    let delay = human_duration(policy.allowed_delay_seconds);
    let limit = human_duration(policy.timeout_seconds);
    let failures = policy.max_consecutive_failures;
    let missed = match policy.catch_up {
        CatchUp::LatestOnly => format!(
            "Missed periods: catch up on the newest one only, and skip it if it is more than {delay} late."
        ),
        CatchUp::SkipAll => "Missed periods: skip all of them.".to_string(),
    };
    format!(
        "{missed}\nEach run stops after {limit}, and {failures} failures in a row pause the automation."
    )
}

fn human_duration(seconds: i64) -> String {
    let minutes = seconds.max(0) / 60;
    if minutes >= 60 {
        match (minutes / 60, minutes % 60) {
            (hours, 0) => format!("{hours} h"),
            (hours, minutes) => format!("{hours} h {minutes} min"),
        }
    } else if minutes > 0 {
        format!("{minutes} min")
    } else {
        format!("{} s", seconds.max(0))
    }
}

fn stop_outcome_feedback(outcome: &crate::domain_command::StopOutcome) -> Result<String, String> {
    use crate::domain_command::{StopDurability, StopOutcome};
    match outcome {
        StopOutcome::Stopped {
            durability: StopDurability::Saved,
        } => Ok("Stopped. The cancellation is saved and this period will not restart.".into()),
        StopOutcome::Stopped {
            durability: StopDurability::NotSaved { message },
        } => Err(format!(
            "Stopped externally · cancellation not saved · Retry save: {message}"
        )),
        StopOutcome::Stopped {
            durability: StopDurability::NotRecorded { message },
        } => Err(format!(
            "Stopped externally · stop intent not recorded · Retry save: {message}"
        )),
        StopOutcome::StopRequestedNotDurable { durability, .. } => Err(match durability {
            StopDurability::Saved => {
                "Stop requested · cancellation is not confirmed durable.".into()
            }
            StopDurability::NotSaved { message } => {
                format!("Stop requested · cancellation not saved · Retry save: {message}")
            }
            StopDurability::NotRecorded { message } => {
                format!("Stop requested · stop intent not recorded · Retry save: {message}")
            }
        }),
        StopOutcome::StopRequestFailed { error, .. } => Err(format!("Stop requested · {error}")),
        StopOutcome::AlreadyEnded { durable: true } => {
            Ok("This period already ended; no restart will be attempted.".into())
        }
        StopOutcome::AlreadyEnded { durable: false } => {
            Err("Stop requested · period ended, cancellation not saved.".into())
        }
    }
}


mod actions;
mod render;
#[cfg(test)]
mod tests;

pub use actions::{latest_occurrence, occurrence_status_color};
#[cfg(feature = "qa")]
pub use actions::occurrence_report;
use actions::{set_input, set_textarea};
