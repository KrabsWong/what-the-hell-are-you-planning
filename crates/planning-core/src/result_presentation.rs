//! Typed result presentation shared by Research and reader surfaces.
//!
//! This module chooses what a result surface may show. It never changes execution,
//! scheduling, navigation or stored report text. Raw output remains available only
//! through technical diagnostics.
use crate::domain::{AgentRun, Stage, Store};
use crate::research::{self, ResearchKind, Source};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultKind {
    LoadingReport,
    FinalReport,
    PartialPeriod,
    IntermediateEvidence,
    LiveProgress,
    PlanningAttempt,
    NonResearchResult,
    None,
}

impl ResultKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::LoadingReport => "Loading saved report…",
            Self::FinalReport => "Final report",
            Self::PartialPeriod => "Partial period reports",
            Self::IntermediateEvidence => "Intermediate evidence",
            Self::LiveProgress => "Live progress",
            Self::PlanningAttempt => "Planning attempt",
            Self::NonResearchResult => "Task result",
            Self::None => "No report",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttemptStatus {
    Queued,
    Running,
    Recovering,
    Stopping,
    Verifying,
    Succeeded,
    Failed,
    Blocked,
    Stale,
    Cancelled,
    Interrupted,
    Unknown,
}

impl AttemptStatus {
    pub fn from_run_status(status: &str) -> Self {
        match status {
            "Queued" => Self::Queued,
            "Running" => Self::Running,
            "Recovering" => Self::Recovering,
            "Cancelling" => Self::Stopping,
            "Verifying" => Self::Verifying,
            "Succeeded" => Self::Succeeded,
            "Failed" => Self::Failed,
            "Blocked" => Self::Blocked,
            "Stale" => Self::Stale,
            "Cancelled" => Self::Cancelled,
            "Interrupted" => Self::Interrupted,
            _ => Self::Unknown,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::Recovering | Self::Stopping | Self::Verifying
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Freshness {
    pub historical: bool,
    pub stale_input: bool,
    pub previous_version: bool,
    pub regenerating: bool,
    pub legacy_contract: bool,
}

impl Freshness {
    pub fn is_current(self) -> bool {
        !self.historical && !self.stale_input && !self.regenerating
    }

    /// Every applicable state, so one flag never hides another.
    pub fn labels(self) -> Vec<&'static str> {
        let mut labels = vec![];
        if self.stale_input {
            labels.push("Stale input");
        }
        if self.regenerating {
            labels.push("Regenerating");
        }
        if self.previous_version {
            labels.push("Original approved version");
        }
        if self.historical {
            labels.push("Historical result");
        }
        if self.legacy_contract {
            labels.push("Legacy result");
        }
        labels
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceQuality {
    Complete,
    Partial,
    Blocked,
    UnverifiedLegacy,
    Rejected,
    NotValidated,
    PlainText,
    Incomplete,
    None,
}

impl EvidenceQuality {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Complete => Some("Complete"),
            Self::Partial => Some("Evidence gaps"),
            Self::Blocked => Some("Needs input"),
            Self::UnverifiedLegacy => Some("Unverified legacy"),
            Self::Rejected => Some("Report rejected"),
            Self::NotValidated => Some("Not validated"),
            Self::PlainText => None,
            Self::Incomplete => Some("Incomplete"),
            Self::None => None,
        }
    }

    pub fn row_suffix(self) -> Option<&'static str> {
        match self {
            Self::Partial => Some("evidence gaps"),
            Self::Blocked => Some("needs input"),
            Self::UnverifiedLegacy => Some("unverified legacy"),
            Self::Rejected => Some("report rejected"),
            Self::Incomplete => Some("incomplete"),
            _ => None,
        }
    }

    pub fn is_valid_report(self) -> bool {
        matches!(self, Self::Complete | Self::Partial)
    }

    pub fn is_reader_body(self) -> bool {
        matches!(
            self,
            Self::Complete
                | Self::Partial
                | Self::Blocked
                | Self::UnverifiedLegacy
                | Self::PlainText
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProgressPresentation {
    pub run_id: u64,
    pub owner_label: String,
    pub step_label: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResultPresentation {
    pub kind: ResultKind,
    pub attempt: AttemptStatus,
    pub freshness: Freshness,
    pub quality: EvidenceQuality,
    pub run_id: Option<u64>,
    pub step_label: Option<String>,
    pub reader_markdown: String,
    pub sources: Vec<Source>,
    pub notice: Option<&'static str>,
    pub progress: Vec<ProgressPresentation>,
    pub reports: Vec<OwnedReportPresentation>,
    pub has_final_report: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OwnedReportPresentation {
    pub owner_label: String,
    pub presentation: ResultPresentation,
}

impl ResultPresentation {
    pub fn empty() -> Self {
        Self {
            kind: ResultKind::None,
            attempt: AttemptStatus::Unknown,
            freshness: Freshness::default(),
            quality: EvidenceQuality::None,
            run_id: None,
            step_label: None,
            reader_markdown: String::new(),
            sources: vec![],
            notice: None,
            progress: vec![],
            reports: vec![],
            has_final_report: false,
        }
    }

    /// Reader-facing copy and export text. Raw output is never returned here.
    pub fn reader_text(&self) -> String {
        reader_text(&self.reader_markdown, self.notice)
    }

    pub fn has_reader_body(&self) -> bool {
        !self.reader_markdown.trim().is_empty()
    }

    pub fn reader_placeholder(&self) -> &'static str {
        if self.kind == ResultKind::LoadingReport {
            "Loading saved report…"
        } else {
            "No final report yet. This attempt did not produce a validated reader report."
        }
    }

    pub fn status_suffix(&self) -> Option<&'static str> {
        self.quality.row_suffix()
    }

    /// Compact visible state used by result surfaces and focused QA.
    pub fn state_label(&self) -> String {
        let mut label = crate::i18n::tr_string(self.kind.label());
        if let Some(quality) = self.quality.label() {
            label.push_str(&format!(" · {}", crate::i18n::tr_string(quality)));
        }
        let freshness = self.freshness.labels();
        label.push_str(" · ");
        if freshness.is_empty() {
            label.push_str(&crate::i18n::tr_string(if self.attempt.is_active() {
                "In progress"
            } else {
                "Current"
            }));
        } else {
            label.push_str(
                &freshness
                    .into_iter()
                    .map(crate::i18n::tr_string)
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
        }
        label
    }

    pub fn primary_run_id(&self) -> Option<u64> {
        self.reports
            .iter()
            .find(|report| report.presentation.has_final_report)
            .or_else(|| {
                self.reports
                    .iter()
                    .find(|report| report.presentation.run_id.is_some())
            })
            .and_then(|report| report.presentation.run_id)
            .or(self.run_id)
            .or_else(|| self.progress.first().map(|progress| progress.run_id))
    }
}

/// Shared reader text, used by display, copy and export.
pub fn reader_text(markdown: &str, notice: Option<&str>) -> String {
    let markdown = markdown.trim_end();
    match notice {
        Some(notice) if !markdown.is_empty() => {
            format!("> **Evidence gaps:** {notice}\n\n{markdown}")
        }
        Some(notice) => format!("> **Evidence gaps:** {notice}"),
        None => markdown.to_string(),
    }
}

fn normalized_heading(text: &str) -> String {
    text.trim()
        .trim_matches('#')
        .trim()
        .trim_matches('*')
        .trim()
        .trim_end_matches(&[':', '：'][..])
        .trim()
        .to_lowercase()
}

fn heading_matches(text: &str, labels: &[&str]) -> bool {
    let text = normalized_heading(text);
    labels.iter().any(|label| {
        text == *label
            || text
                .strip_prefix(label)
                .is_some_and(|rest| rest.starts_with(&[' ', ':', '：', '-', '–'][..]))
    })
}

pub fn is_appendix_heading(text: &str) -> bool {
    heading_matches(
        text,
        &[
            "appendix",
            "annex",
            "annexe",
            "anhang",
            "apéndice",
            "apendice",
            "apêndice",
            "anexo",
            "appendice",
            "附录",
            "附錄",
            "付録",
            "부록",
        ],
    )
}

pub fn is_source_heading(text: &str) -> bool {
    heading_matches(
        text,
        &[
            "sources",
            "references",
            "source references",
            "来源",
            "參考來源",
            "参考来源",
            "信息来源",
            "信息來源",
            "출처",
            "참고 자료",
            "fuentes",
            "références",
            "referencias",
            "quellen",
            "fontes",
            "fonti",
            "情報源",
            "出典",
        ],
    )
}

/// Split the reader-facing answer from an optional, explicitly labeled appendix.
/// The returned appendix omits its heading because the reader supplies a disclosure label.
/// The full Markdown remains unchanged for copy and export.
pub fn split_report_appendix(markdown: &str) -> (&str, Option<&str>) {
    let mut offset = 0;
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            }
            offset += line.len();
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            offset += line.len();
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            offset += line.len();
            continue;
        }
        let hashes = trimmed
            .chars()
            .take_while(|character| *character == '#')
            .count();
        if (1..=3).contains(&hashes) && trimmed.chars().nth(hashes).is_some_and(char::is_whitespace)
        {
            let heading = trimmed[hashes..].trim();
            if is_appendix_heading(heading) && offset > 0 {
                let body = markdown[..offset].trim_end();
                let appendix = markdown[offset + line.len()..].trim();
                if !body.is_empty() && !appendix.is_empty() {
                    return (body, Some(appendix));
                }
            }
        }
        offset += line.len();
    }
    (markdown.trim_end(), None)
}

/// Historical validation for archived work. This uses the same report parsing
/// and quality rules as the reader selector, but treats a signature-matched run
/// as the current historical revision. It never admits execution.
pub fn historical_output_valid(store: &Store, run: &AgentRun) -> bool {
    let Some(kind) = run.research_kind else {
        return false;
    };
    if run.status != "Succeeded" {
        return false;
    }
    classify_research_output(store, run, kind, true)
        .quality
        .is_valid_report()
}

/// Ordinary Research, planning and non-research task presentation.

/// Positional index over runs, independent of the store borrow so a UI cache
/// can retain it across frames. Rebuilt only when the store's dirty epoch moves.
pub struct RunIndex {
    by_id: HashMap<u64, usize>,
}

impl RunIndex {
    pub fn new(store: &Store) -> Self {
        let mut by_id = HashMap::with_capacity(store.runs().len());
        for (position, run) in store.runs().iter().enumerate() {
            by_id.insert(run.id, position);
        }
        Self { by_id }
    }

    pub fn run<'a>(&self, store: &'a Store, id: u64) -> Option<&'a AgentRun> {
        self.by_id
            .get(&id)
            .and_then(|position| store.runs().get(*position))
    }
}

pub fn present_run(store: &Store, run: &AgentRun) -> ResultPresentation {
    present_run_with(store, run, None)
}

pub fn present_run_indexed(store: &Store, run: &AgentRun, index: &RunIndex) -> ResultPresentation {
    present_run_with(store, run, Some(index))
}

fn present_run_with(
    store: &Store,
    run: &AgentRun,
    _index: Option<&RunIndex>,
) -> ResultPresentation {
    let planning = run.project_plan.is_some() || run.research_kind == Some(ResearchKind::Goal);
    let attempt = AttemptStatus::from_run_status(&run.status);
    let step_label = store
        .task(run.task_id)
        .map(|task| format!("{} · {}", store.identifier(task), task.title));

    if planning {
        return ResultPresentation {
            kind: ResultKind::PlanningAttempt,
            attempt,
            freshness: Freshness::default(),
            quality: EvidenceQuality::NotValidated,
            run_id: Some(run.id),
            step_label,
            progress: active_progress(run, "Planning", store),
            ..ResultPresentation::empty()
        };
    }

    // An unloaded durable body is not an empty or rejected report. Keep it
    // separate from validated reader content until the asynchronous read ends.
    if matches!(run.status.as_str(), "Succeeded" | "Blocked")
        && run.output.trim().is_empty()
        && store.run_body_is_lazy(run.id)
    {
        return ResultPresentation {
            kind: ResultKind::LoadingReport,
            attempt,
            quality: EvidenceQuality::NotValidated,
            run_id: Some(run.id),
            step_label,
            ..ResultPresentation::empty()
        };
    }

    let Some(kind) = run.research_kind else {
        return present_non_research(run, attempt, step_label);
    };

    let archived = store.task_is_archived(run.task_id);
    let current_signature = if archived {
        store.research_signature_history_present(run.task_id)
    } else {
        store.research_signature_present(run.task_id)
    };
    let regenerating = run.status == "Succeeded"
        && store.runs().iter().any(|other| {
            other.id != run.id
                && other.id > run.id
                && other.task_id == run.task_id
                && other.research_kind == Some(ResearchKind::Advise)
                && AttemptStatus::from_run_status(&other.status).is_active()
        });
    let archived_current = archived
        && (store
            .research_history_result(run.task_id)
            .map(|result| result.id)
            == Some(run.id)
            || store
                .research_history_result_pending(run.task_id)
                .map(|result| result.id)
                == Some(run.id));
    let current = archived_current
        || store
            .research_result_present(run.task_id)
            .map(|result| result.id)
            == Some(run.id)
        // A regeneration temporarily owns the task's latest run. The previous
        // validated report remains the current reader answer while it runs.
        || (regenerating
            && !run.input_signature.is_empty()
            && current_signature.as_ref() == Some(&run.input_signature));
    let classified = classify_research_output(store, run, kind, current);
    let mut freshness = Freshness::default();
    freshness.historical = classified.quality.is_reader_body() && !current;
    freshness.stale_input = classified.quality.is_reader_body()
        && !current
        && run.status == "Succeeded"
        && match current_signature {
            Some(signature) => !run.input_signature.is_empty() && signature != run.input_signature,
            // Archived or removed context is retained as history; a live task with
            // unavailable approval/context cannot prove the old result current.
            None => store
                .task(run.task_id)
                .is_some_and(|task| !task.archived && !matches!(task.stage, Stage::Cancelled)),
        };
    freshness.legacy_contract = classified.quality == EvidenceQuality::UnverifiedLegacy;
    freshness.regenerating = regenerating;

    let report_kind = match kind {
        ResearchKind::Advise
            if matches!(
                classified.quality,
                EvidenceQuality::Complete
                    | EvidenceQuality::Partial
                    | EvidenceQuality::Blocked
                    | EvidenceQuality::UnverifiedLegacy
            ) =>
        {
            ResultKind::FinalReport
        }
        ResearchKind::Collect | ResearchKind::Analyze if classified.quality.is_reader_body() => {
            ResultKind::IntermediateEvidence
        }
        _ if attempt.is_active() && !run.output.trim().is_empty() => ResultKind::LiveProgress,
        _ => ResultKind::None,
    };
    let mut presentation = ResultPresentation {
        kind: report_kind,
        attempt,
        freshness,
        quality: classified.quality,
        run_id: Some(run.id),
        step_label,
        reader_markdown: classified.body,
        sources: classified.sources,
        notice: classified.notice,
        progress: if attempt.is_active() {
            active_progress(run, "Live progress", store)
        } else {
            vec![]
        },
        reports: vec![],
        // A stale or unverified result remains inspectable, but it is not the
        // current validated answer.
        has_final_report: report_kind == ResultKind::FinalReport
            && classified.quality.is_valid_report()
            && !freshness.stale_input,
    };
    if presentation.kind == ResultKind::LiveProgress {
        presentation.reader_markdown.clear();
        presentation.sources.clear();
        presentation.notice = None;
    }
    presentation
}

fn present_non_research(
    run: &AgentRun,
    attempt: AttemptStatus,
    step_label: Option<String>,
) -> ResultPresentation {
    if run.status == "Succeeded" && !run.output.trim().is_empty() {
        // Ordinary non-research tasks have always shown plain agent text. Keep that
        // behavior and label it distinctly; do not impose the research JSON contract.
        return ResultPresentation {
            kind: ResultKind::NonResearchResult,
            attempt,
            quality: EvidenceQuality::PlainText,
            run_id: Some(run.id),
            step_label,
            reader_markdown: run.output.clone(),
            sources: run.sources.clone(),
            has_final_report: true,
            ..ResultPresentation::empty()
        };
    }
    ResultPresentation {
        kind: if attempt.is_active() && !run.output.trim().is_empty() {
            ResultKind::LiveProgress
        } else {
            ResultKind::None
        },
        attempt,
        quality: EvidenceQuality::NotValidated,
        run_id: Some(run.id),
        step_label,
        progress: if attempt.is_active() {
            vec![ProgressPresentation {
                run_id: run.id,
                owner_label: "Task".into(),
                step_label: "Live progress".into(),
                text: run.output.clone(),
            }]
        } else {
            vec![]
        },
        ..ResultPresentation::empty()
    }
}

fn active_progress(run: &AgentRun, label: &str, store: &Store) -> Vec<ProgressPresentation> {
    if run.output.trim().is_empty() {
        return vec![];
    }
    vec![ProgressPresentation {
        run_id: run.id,
        owner_label: store
            .task(run.task_id)
            .map(|task| store.identifier(task))
            .unwrap_or_else(|| format!("Run {}", run.id)),
        step_label: label.into(),
        text: run.output.clone(),
    }]
}

struct ClassifiedOutput {
    body: String,
    quality: EvidenceQuality,
    sources: Vec<Source>,
    notice: Option<&'static str>,
}

fn classify_research_output(
    store: &Store,
    run: &AgentRun,
    kind: ResearchKind,
    current: bool,
) -> ClassifiedOutput {
    let output = run.output.as_str();
    if output.trim().is_empty() {
        return ClassifiedOutput {
            body: String::new(),
            quality: EvidenceQuality::None,
            sources: vec![],
            notice: None,
        };
    }

    // Lifecycle gates provenance before any text shape. Streaming output and a
    // finished-but-unvalidated attempt are never promoted to a final answer.
    let attempt = AttemptStatus::from_run_status(&run.status);
    if attempt.is_active() || !matches!(run.status.as_str(), "Succeeded" | "Blocked") {
        return ClassifiedOutput {
            body: String::new(),
            quality: EvidenceQuality::NotValidated,
            sources: vec![],
            notice: None,
        };
    }

    if run.status == "Blocked" && report_envelope(output, kind).is_some() {
        // A blocked run's stored contract is reader prose. A raw envelope means
        // this attempt did not finish validation and must not become a report.
        return ClassifiedOutput {
            body: String::new(),
            quality: EvidenceQuality::NotValidated,
            sources: vec![],
            notice: None,
        };
    }

    if research::has_evidence_gap_note(output) {
        return ClassifiedOutput {
            body: research::reader_markdown(output).to_string(),
            quality: EvidenceQuality::Partial,
            sources: run.sources.clone(),
            notice: Some(research::EVIDENCE_GAP_NOTICE),
        };
    }

    if let Some(envelope) = report_envelope(output, kind) {
        return match envelope {
            Ok(report) => {
                let quality = match report.status.as_str() {
                    "partial" => EvidenceQuality::Partial,
                    "blocked" => EvidenceQuality::Blocked,
                    _ => EvidenceQuality::Complete,
                };
                ClassifiedOutput {
                    body: report.report,
                    quality,
                    // Stored sources are the reviewable contract for this run.
                    sources: run.sources.clone(),
                    notice: (quality == EvidenceQuality::Partial)
                        .then_some(research::EVIDENCE_GAP_NOTICE),
                }
            }
            Err(_) => ClassifiedOutput {
                body: String::new(),
                quality: EvidenceQuality::Rejected,
                sources: vec![],
                notice: None,
            },
        };
    }

    match run.status.as_str() {
        "Succeeded" if current => ClassifiedOutput {
            body: research::reader_markdown(output).to_string(),
            quality: EvidenceQuality::Complete,
            sources: run.sources.clone(),
            notice: None,
        },
        "Succeeded" => {
            // A signature match proves this superseded run was validated for the
            // same inputs. Do not use task stage as a proxy for validation.
            let signature_matches = !run.input_signature.is_empty()
                && store
                    .research_signature_present(run.task_id)
                    .is_some_and(|signature| signature == run.input_signature);
            ClassifiedOutput {
                body: research::reader_markdown(output).to_string(),
                quality: if signature_matches {
                    EvidenceQuality::Complete
                } else {
                    EvidenceQuality::UnverifiedLegacy
                },
                sources: run.sources.clone(),
                notice: None,
            }
        }
        "Blocked" => ClassifiedOutput {
            body: research::reader_markdown(output).to_string(),
            quality: EvidenceQuality::Blocked,
            sources: run.sources.clone(),
            notice: None,
        },
        _ => ClassifiedOutput {
            body: String::new(),
            quality: EvidenceQuality::NotValidated,
            sources: vec![],
            notice: None,
        },
    }
}

/// Detect a stored research report envelope. Plain Markdown that merely starts
/// with `{` is not an envelope and remains a legitimate reader body.
fn report_envelope(text: &str, kind: ResearchKind) -> Option<Result<research::Report, String>> {
    let trimmed = text.trim_start();
    let fenced = trimmed.starts_with("```");
    if !(trimmed.starts_with('{') || fenced) {
        return None;
    }
    match research::response_json(trimmed) {
        Ok(json) => {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
                return envelope_candidate(trimmed)
                    .then(|| Err("The saved report envelope is not valid JSON.".into()));
            };
            let Some(object) = value.as_object() else {
                return None;
            };
            if !object.contains_key("status") || !object.contains_key("report") {
                return None;
            }
            Some(research::parse_report(trimmed, kind))
        }
        Err(error) => envelope_candidate(trimmed).then_some(Err(format!(
            "The saved report envelope is incomplete: {error}"
        ))),
    }
}

fn envelope_candidate(text: &str) -> bool {
    text.contains("\"status\"") && text.contains("\"report\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Stage;

    const PLAN: &str = r#"{"tasks":[{"title":"Collect evidence","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analyze findings","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Write report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#;

    fn workspace() -> (Store, u64) {
        let mut store = Store::mock();
        store.project_at_mut(0).unwrap().directory = "/tmp".into();
        store.research_config_mut().models =
            ["test/plan", "test/collect", "test/analyze", "test/advise"].map(String::from);
        let goal = store
            .create_research_goal(
                "T06 result presentation".into(),
                "Exercise typed result states without external services.".into(),
                1,
            )
            .unwrap();
        (store, goal)
    }

    fn add_run(store: &mut Store, task: u64, status: &str, output: &str) -> u64 {
        let mut run = store.prepare_run(task).unwrap();
        run.status = status.into();
        run.output = output.into();
        run.sources = vec![Source {
            title: "Fixture source".into(),
            url: "https://example.com/source".into(),
            published_at: "2026-11-08".into(),
        }];
        let id = run.id;
        store.push_run(run);
        id
    }

    #[test]
    fn running_complete_envelope_stays_progress() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let running = add_run(
            &mut store,
            steps[2],
            "Running",
            r#"{"status":"complete","report":"Premature answer","sources":[]}"#,
        );
        let presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == running).unwrap(),
        );
        assert_eq!(presentation.kind, ResultKind::LiveProgress);
        assert_eq!(presentation.quality, EvidenceQuality::NotValidated);
        assert!(presentation.reader_markdown.is_empty());
        assert!(!presentation.has_final_report);
        assert_eq!(
            presentation.progress[0].text,
            r#"{"status":"complete","report":"Premature answer","sources":[]}"#
        );
    }

    #[test]
    fn failed_and_cancelled_envelopes_are_not_answers() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let failed = add_run(
            &mut store,
            steps[2],
            "Failed",
            r#"{"status":"partial","report":"Failed partial envelope","sources":[]}"#,
        );
        let failed_presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == failed).unwrap(),
        );
        assert_eq!(failed_presentation.quality, EvidenceQuality::NotValidated);
        assert!(failed_presentation.reader_markdown.is_empty());
        assert!(!failed_presentation.has_final_report);

        let cancelled = add_run(
            &mut store,
            steps[2],
            "Cancelled",
            &format!("{}\n\nCancelled report body", research::EVIDENCE_GAP_NOTE),
        );
        let cancelled_presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == cancelled).unwrap(),
        );
        assert_eq!(
            cancelled_presentation.quality,
            EvidenceQuality::NotValidated
        );
        assert!(cancelled_presentation.notice.is_none());
        assert!(cancelled_presentation.reader_markdown.is_empty());
    }

    #[test]
    fn succeeded_invalid_envelope_is_rejected_not_historical() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let malformed = add_run(
            &mut store,
            steps[2],
            "Succeeded",
            r#"{"status":"complete","report":"truncated"#,
        );
        let presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == malformed).unwrap(),
        );
        assert_eq!(presentation.quality, EvidenceQuality::Rejected);
        assert!(presentation.reader_markdown.is_empty());
        assert_eq!(presentation.kind, ResultKind::None);
        assert!(!presentation.has_final_report);
        assert!(!presentation.freshness.historical);
    }

    #[test]
    fn plain_markdown_starting_with_brace_is_not_a_report_envelope() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let text = "{not json} is a legitimate report heading, not an envelope";
        let run_id = add_run(&mut store, steps[2], "Succeeded", text);
        let presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == run_id).unwrap(),
        );
        assert_eq!(presentation.quality, EvidenceQuality::Complete);
        assert_eq!(presentation.kind, ResultKind::FinalReport);
        assert_eq!(presentation.reader_markdown, text);
        assert!(presentation.has_final_report);
    }

    #[test]
    fn changed_signature_marks_done_result_stale() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let report = add_run(&mut store, steps[2], "Succeeded", "Original final report");
        store.set_stage(steps[2], Stage::Done).unwrap();
        assert!(store.research_result(steps[2]).is_some());

        store
            .task_mut(steps[2])
            .unwrap()
            .description
            .push_str(" changed scope");
        let presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == report).unwrap(),
        );
        assert!(presentation.freshness.stale_input);
        assert!(!presentation.has_final_report);
        // The old text remains inspectable, but it is not the current answer.
        assert!(!presentation.reader_markdown.is_empty());
        assert_eq!(presentation.quality, EvidenceQuality::UnverifiedLegacy);
    }

    #[test]
    fn legacy_plain_text_is_kept_but_not_blessed_as_final() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let report = add_run(&mut store, steps[2], "Succeeded", "Legacy markdown report");
        store.run_mut(report).unwrap().input_signature.clear();
        let presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == report).unwrap(),
        );
        assert_eq!(presentation.quality, EvidenceQuality::UnverifiedLegacy);
        assert!(!presentation.reader_markdown.is_empty());
        assert!(!presentation.has_final_report);
        assert!(presentation.freshness.legacy_contract);
    }

    #[test]
    fn blocked_envelope_is_not_accepted_as_a_validated_report() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let blocked = add_run(
            &mut store,
            steps[2],
            "Blocked",
            r#"{"status":"blocked","report":"Blocked envelope body","sources":[]}"#,
        );
        let presentation = present_run(
            &store,
            store.runs().iter().find(|run| run.id == blocked).unwrap(),
        );
        assert_eq!(presentation.quality, EvidenceQuality::NotValidated);
        assert!(presentation.reader_markdown.is_empty());
        assert!(!presentation.has_final_report);
    }

    #[test]
    fn ordinary_research_regeneration_is_preserved() {
        let (mut store, goal) = workspace();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        add_run(&mut store, steps[0], "Succeeded", "Collected evidence");
        add_run(&mut store, steps[1], "Succeeded", "Analyzed findings");
        let report = add_run(
            &mut store,
            steps[2],
            "Succeeded",
            "## Final report\n\nOrdinary research body",
        );
        let active = add_run(
            &mut store,
            steps[2],
            "Running",
            "Rewriting the ordinary research report",
        );
        assert_ne!(report, active);

        let run = store.runs().iter().find(|run| run.id == report).unwrap();
        let legacy = present_run(&store, run);
        assert!(legacy.freshness.regenerating);

        let index = RunIndex::new(&store);
        let indexed = present_run_indexed(&store, run, &index);
        assert_eq!(
            legacy.freshness.regenerating,
            indexed.freshness.regenerating
        );
        assert_eq!(legacy.state_label(), indexed.state_label());
        assert_eq!(legacy.reader_markdown, indexed.reader_markdown);
    }

    #[test]
    fn lazy_ancestor_bodies_do_not_make_current_final_report_stale() {
        let (mut store, goal) = workspace();
        let root = std::env::temp_dir().join(format!(
            "planning-r170-lazy-presentation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into_owned();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        for step in &steps {
            add_run(&mut store, *step, "Succeeded", "Synthetic evidence");
            store.set_stage(*step, Stage::Done).unwrap();
        }
        let path = root.join("workspace.sqlite3");
        let database =
            crate::sqlite_v4::SqliteV4::create_seeded(&path, &root, 0x52_31_37_30, &store).unwrap();
        let mut lazy = database.load_store_lazy().unwrap();
        let final_run_id = lazy
            .runs()
            .iter()
            .find(|run| run.task_id == steps[2] && run.status == "Succeeded")
            .map(|run| run.id)
            .unwrap();
        let pending_run = lazy
            .runs()
            .iter()
            .find(|run| run.id == final_run_id)
            .unwrap();
        let pending = present_run(&lazy, pending_run);
        assert_eq!(pending.kind, ResultKind::LoadingReport);
        assert_eq!(pending.reader_placeholder(), "Loading saved report…");
        assert_eq!(pending.quality, EvidenceQuality::NotValidated);
        assert!(!pending.has_reader_body());
        assert!(!pending.has_final_report);
        assert!(
            pending.reader_text().is_empty(),
            "loading copy is not report content"
        );
        let mut absent = lazy.clone();
        absent.clear_lazy_body(final_run_id);
        assert_eq!(present_run(&absent, pending_run).kind, ResultKind::None);
        let mut failed_run = pending_run.clone();
        failed_run.status = "Failed".into();
        assert_eq!(present_run(&lazy, &failed_run).kind, ResultKind::None);
        let indexed = present_run_indexed(&lazy, pending_run, &RunIndex::new(&lazy));
        assert_eq!(indexed, pending);
        let body = database.body(final_run_id).unwrap().unwrap();
        assert!(lazy.hydrate_run_body(final_run_id, body));
        let final_run = lazy
            .runs()
            .iter()
            .find(|run| run.id == final_run_id)
            .unwrap()
            .clone();
        let current = present_run(&lazy, &final_run);
        assert!(
            !current.freshness.stale_input,
            "lazy ancestors must not mark the report stale"
        );
        assert!(!current.freshness.historical);
        assert!(current.freshness.is_current());
        assert_eq!(current.kind, ResultKind::FinalReport);
        assert_eq!(current.quality, EvidenceQuality::Complete);
        assert!(current.has_final_report);
        assert!(lazy.goal_tasks_present(goal));
        assert!(
            !lazy.goal_tasks_complete(goal),
            "strict admission still waits for bodies"
        );

        lazy.task_mut(steps[0])
            .unwrap()
            .description
            .push_str(" changed scope");
        let changed_run = lazy
            .runs()
            .iter()
            .find(|run| run.id == final_run_id)
            .unwrap()
            .clone();
        let changed = present_run(&lazy, &changed_run);
        assert!(
            changed.freshness.stale_input,
            "changed ancestor input must invalidate"
        );
        assert!(!changed.freshness.is_current());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn archived_intermediate_result_stays_current_before_and_after_lazy_hydration() {
        let (mut store, goal) = workspace();
        let root = std::env::temp_dir().join(format!(
            "planning-r175-archive-presentation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into_owned();
        let steps = store.apply_research_plan(goal, PLAN).unwrap();
        for step in &steps {
            add_run(&mut store, *step, "Succeeded", "Synthetic evidence");
            store.set_stage(*step, Stage::Done).unwrap();
        }
        store.archive(goal).unwrap();
        let path = root.join("workspace.sqlite3");
        let database =
            crate::sqlite_v4::SqliteV4::create_seeded(&path, &root, 0x52_31_37_35, &store).unwrap();
        let mut lazy = database.load_store_lazy().unwrap();
        let run_id = lazy
            .runs()
            .iter()
            .find(|run| run.task_id == steps[0] && run.status == "Succeeded")
            .map(|run| run.id)
            .unwrap();
        let before = lazy
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .unwrap()
            .clone();
        let before = present_run(&lazy, &before);
        assert!(!before.freshness.stale_input);
        assert!(!before.freshness.historical);
        assert!(!before.freshness.legacy_contract);
        assert!(before.freshness.is_current());

        let body = database.body(run_id).unwrap().unwrap();
        assert!(lazy.hydrate_run_body(run_id, body));
        let after = lazy
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .unwrap()
            .clone();
        let after = present_run(&lazy, &after);
        assert!(!after.freshness.stale_input);
        assert!(!after.freshness.historical);
        assert!(!after.freshness.legacy_contract);
        assert!(after.freshness.is_current());
        assert_eq!(after.kind, ResultKind::IntermediateEvidence);

        lazy.task_mut(steps[0])
            .unwrap()
            .description
            .push_str(" changed scope");
        let changed = lazy
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .unwrap()
            .clone();
        let changed = present_run(&lazy, &changed);
        assert!(
            changed.freshness.stale_input,
            "real changed input must remain stale"
        );
        assert!(!changed.freshness.is_current());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn localized_appendix_is_split_without_losing_the_full_reader_text() {
        let report = "## 结论\n\n建议继续验证付费意愿。\n\n## 附录\n\n| 编号 | 证据 |\n| --- | --- |\n| 1 | 访谈记录 |";
        let (body, appendix) = split_report_appendix(report);
        assert_eq!(body, "## 结论\n\n建议继续验证付费意愿。");
        assert!(appendix.unwrap().starts_with("| 编号 | 证据 |"));
        assert!(reader_text(report, None).contains("访谈记录"));

        let fenced = "## 结论\n\n```markdown\n## 附录\n不作为章节\n```\n\n继续说明。";
        assert_eq!(split_report_appendix(fenced), (fenced, None));
        assert_eq!(
            split_report_appendix("## Appendix\n\nOnly appendix"),
            ("## Appendix\n\nOnly appendix", None)
        );
    }
}
