use crate::{
    app::{PlanningAttachmentImport, PlanningAttachmentTarget, TaskApp},
    domain::Stage,
    navigation_context::{CreationIntent, CreationMode},
};
use gpui_kit::*;
use std::sync::mpsc;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RequestCaptureOutcome {
    Saved,
    Pending {
        id: u64,
        input: String,
        epoch: u64,
        destination: Option<crate::navigation_context::CreationMode>,
        start: bool,
        replan_source: Option<u64>,
    },
    Rejected(String),
}

impl TaskApp {
    pub fn open_project_plan(&mut self, project: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.store.projects().iter().any(|p| p.id == project) {
            self.error = "That project is no longer available. Choose another destination.".into();
            cx.notify();
            return;
        }
        self.begin_planning(CreationMode::NewTopic { project }, w, cx);
    }

    /// Open the request form in place. The caller's route, filters and scroll
    /// are untouched, so Cancel is an exact-origin operation.
    fn begin_planning(&mut self, mode: CreationMode, w: &mut Window, cx: &mut Context<Self>) {
        self.bump_planning_form_epoch();
        self.planning_attachments.clear();
        self.planning_attachment_import = None;
        self.planning_attachment_started = None;
        self.planning_attachment_status.clear();
        self.planning_destination = Some(mode);
        self.planning_destination_error = None;
        self.navigation.planning_baseline.clear();
        self.apply_planning_destination(mode);
        self.planning_opener_focus = w.focused(cx);
        self.project_brief.update(cx, |s, cx| {
            s.set_value("", w, cx);
            s.focus(w, cx);
        });
        cx.notify();
    }

    pub(crate) fn planning_attachment_counts(
        &self,
        target: PlanningAttachmentTarget,
    ) -> Vec<crate::attachments::Attachment> {
        match target {
            PlanningAttachmentTarget::Draft => self.planning_attachments.clone(),
            PlanningAttachmentTarget::Request(id) => self
                .store
                .research_requests()
                .iter()
                .find(|request| request.id == id)
                .map(|request| request.attachments.clone())
                .unwrap_or_default(),
        }
    }

    pub(crate) fn choose_planning_attachments(
        &mut self,
        target: PlanningAttachmentTarget,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add PDF or images".into()),
        });
        cx.spawn(async move |this, cx| match paths.await {
            Ok(Ok(Some(paths))) => {
                let _ = this.update(cx, |this, cx| {
                    this.import_planning_attachments(target, paths, cx)
                });
            }
            Ok(Ok(None)) => {}
            other => {
                let _ = this.update(cx, |this, cx| {
                    this.error = format!("Could not select files: {other:?}");
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn paste_planning_attachments(
        &mut self,
        target: PlanningAttachmentTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let images: Vec<_> = item
            .entries
            .into_iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(image),
                _ => None,
            })
            .collect();
        if images.is_empty() {
            return false;
        }
        self.start_planning_attachment_import(target, vec![], images, cx);
        true
    }

    pub(crate) fn import_planning_attachments(
        &mut self,
        target: PlanningAttachmentTarget,
        paths: Vec<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.start_planning_attachment_import(target, paths, vec![], cx);
    }

    fn start_planning_attachment_import(
        &mut self,
        target: PlanningAttachmentTarget,
        paths: Vec<std::path::PathBuf>,
        images: Vec<Image>,
        cx: &mut Context<Self>,
    ) {
        if self.planning_attachment_import.is_some() {
            self.error = "Wait for the current files to finish importing.".into();
            cx.notify();
            return;
        }
        let existing = self.planning_attachment_counts(target);
        let remaining = 12usize.saturating_sub(existing.len());
        if paths.len() + images.len() > remaining {
            self.error = format!(
                "A research request can hold up to 12 attachments ({remaining} slots remain)."
            );
            cx.notify();
            return;
        }
        if let PlanningAttachmentTarget::Request(id) = target {
            let editable = self
                .store
                .research_requests()
                .iter()
                .find(|request| request.id == id)
                .is_some_and(|request| {
                    !self.store.request_is_archived(request) && request.goal_ids.is_empty()
                });
            if !editable {
                self.error =
                    "Materials can only be changed before this request's goals are generated."
                        .into();
                cx.notify();
                return;
            }
        }
        let root = match self.data_dir() {
            Ok(root) => root,
            Err(error) => {
                self.error = error;
                cx.notify();
                return;
            }
        };
        if !self.storage_error.is_empty() {
            self.error = "Fix local storage before adding files.".into();
            cx.notify();
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.planning_attachment_import = Some(rx);
        self.planning_attachment_started = Some(std::time::Instant::now());
        self.planning_attachment_status = "Copying materials locally…".into();
        let import_root = root.clone();
        std::thread::spawn(move || {
            let root = import_root.clone();
            let total = paths.len() + images.len();
            let mut results = Vec::new();
            for (index, source) in paths
                .into_iter()
                .map(Ok)
                .chain(images.into_iter().map(Err))
                .enumerate()
            {
                let name = match &source {
                    Ok(path) => path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    Err(image) => {
                        format!("Pasted image {}.{}", index + 1, image.format().extension())
                    }
                };
                let _ = tx.send(PlanningAttachmentImport::Progress(format!(
                    "{}/{} · {name} · Copying locally",
                    index + 1,
                    total
                )));
                let result = match source {
                    Ok(path) => crate::attachments::import_file(&root, &path),
                    Err(image) => crate::attachments::import_bytes(&root, &name, image.bytes()),
                };
                results.push(result);
            }
            let _ = tx.send(PlanningAttachmentImport::Complete(
                target,
                import_root,
                results,
            ));
        });
        self.toast = "Adding plan materials locally…".into();
        self.start_pump(cx);
        cx.notify();
    }

    pub(crate) fn remove_planning_attachment(
        &mut self,
        target: PlanningAttachmentTarget,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        match target {
            PlanningAttachmentTarget::Draft => {
                if index >= self.planning_attachments.len() {
                    return;
                }
                self.planning_attachments.remove(index);
            }
            PlanningAttachmentTarget::Request(id) => {
                let mut staged = self.store.clone();
                if let Err(error) = staged.remove_request_attachment(id, index) {
                    self.error = error;
                    cx.notify();
                    return;
                }
                match self.save_staged_store(
                    &staged,
                    crate::live_save_app::LiveCompletion::None,
                    cx,
                ) {
                    Ok(acceptance) if acceptance.is_durable() => {
                        self.adopt_saved_store(staged);
                    }
                    Ok(_) => {
                        self.toast = "Saving research materials…".into();
                    }
                    Err(error) => {
                        self.error = error;
                        cx.notify();
                        return;
                    }
                }
            }
        }
        self.error.clear();
        cx.notify();
    }

    pub(crate) fn poll_planning_attachments(&mut self, cx: &mut Context<Self>) {
        loop {
            let event = match self
                .planning_attachment_import
                .as_ref()
                .map(mpsc::Receiver::try_recv)
            {
                Some(Ok(event)) => event,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.planning_attachment_import = None;
                    self.planning_attachment_started = None;
                    self.planning_attachment_status.clear();
                    self.error =
                        "File import stopped unexpectedly. Please try adding the files again."
                            .into();
                    cx.notify();
                    return;
                }
                _ => return,
            };
            let (target, bound_root, results) = match event {
                PlanningAttachmentImport::Progress(status) => {
                    self.planning_attachment_status = status;
                    cx.notify();
                    continue;
                }
                PlanningAttachmentImport::Complete(target, root, results) => {
                    (target, root, results)
                }
            };
            self.planning_attachment_import = None;
            self.planning_attachment_started = None;
            self.planning_attachment_status.clear();
            let same_root = self.data_dir().ok().as_ref() == Some(&bound_root);
            let mut imported = Vec::new();
            let mut errors = Vec::new();
            for result in results {
                match result {
                    Ok(attachment) => {
                        if same_root {
                            imported.push(attachment);
                        } else {
                            let _ =
                                crate::attachments::remove_managed_copy(&bound_root, &attachment);
                            errors.push(
                                "The workspace changed before the material import finished; the material was not attached."
                                    .into(),
                            );
                        }
                    }
                    Err(error) => errors.push(error),
                }
            }
            if !imported.is_empty() {
                match target {
                    PlanningAttachmentTarget::Draft => {
                        let remaining = 12usize.saturating_sub(self.planning_attachments.len());
                        if imported.len() > remaining {
                            errors.push(format!(
                                "A research request can hold up to 12 attachments ({remaining} slots remain)."
                            ));
                            for attachment in imported.drain(..) {
                                let _ = crate::attachments::remove_managed_copy(
                                    &bound_root,
                                    &attachment,
                                );
                            }
                        } else {
                            self.planning_attachments.extend(imported);
                        }
                    }
                    PlanningAttachmentTarget::Request(id) => {
                        let mut staged = self.store.clone();
                        if let Err(error) = staged.add_request_attachments(id, imported.clone()) {
                            for attachment in &imported {
                                let _ = crate::attachments::remove_managed_copy(
                                    &bound_root,
                                    attachment,
                                );
                            }
                            errors.push(error);
                        } else {
                            match self.save_staged_store(
                                &staged,
                                crate::live_save_app::LiveCompletion::None,
                                cx,
                            ) {
                                Ok(acceptance) if acceptance.is_durable() => {
                                    self.adopt_saved_store(staged);
                                }
                                Ok(_) => {
                                    self.toast = "Saving research materials…".into();
                                }
                                Err(error) => errors.push(error),
                            }
                        }
                    }
                }
            }
            self.error = errors.join("\n");
            if self.error.is_empty() {
                self.toast = "Research materials added".into();
            }
            cx.notify();
            return;
        }
    }

    fn apply_planning_destination(&mut self, mode: CreationMode) {
        self.planning_project = Some(mode.project());
        match mode {
            CreationMode::NewTopic { .. } => {
                self.planning_topic = None;
                self.planning_replan_source = None;
            }
            CreationMode::ExistingTopic { topic, .. } => {
                self.planning_topic = Some(topic);
                self.planning_replan_source = None;
            }
            CreationMode::Replan { source_topic, .. } => {
                self.planning_topic = None;
                self.planning_replan_source = Some(source_topic);
            }
        }
    }

    fn clear_planning_destination(&mut self) {
        if self.planning_destination.is_some() {
            self.bump_planning_form_epoch();
        }
        self.planning_destination = None;
        self.planning_destination_error = None;
        self.planning_project = None;
        self.planning_topic = None;
        self.planning_replan_source = None;
        self.navigation.planning_baseline.clear();
    }

    /// Close the request form without changing the page. Clean forms close
    /// immediately; dirty planning content is intercepted by the T10 decision.
    pub(crate) fn cancel_planning(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let opener = self.planning_opener_focus.take();
        self.clear_planning_destination();
        self.error.clear();
        if let Some(opener) = opener {
            w.focus(&opener, cx);
        } else {
            w.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// Change the visible destination before saving or generating. A replan is
    /// fixed to its original project; an existing-topic choice becomes a new
    /// topic in the chosen project.
    pub fn retarget_planning_destination(
        &mut self,
        project: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mode) = self.planning_destination else {
            return false;
        };
        match crate::navigation_context::retarget_creation(&self.store, mode, project) {
            Ok(next) => {
                self.bump_planning_form_epoch();
                self.planning_destination = Some(next);
                self.planning_destination_error = None;
                self.apply_planning_destination(next);
                self.planning_project = Some(project);
                self.error.clear();
                w.focus(&self.modal_focus, cx);
                cx.notify();
                true
            }
            Err(error) => {
                self.planning_destination_error = Some(error.message());
                w.focus(&self.modal_focus, cx);
                cx.notify();
                false
            }
        }
    }

    pub(crate) fn open_topic_replan(&mut self, topic: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.store.can_replan_topic(topic) {
            self.error = "Complete all goals in this topic before replanning.".into();
            cx.notify();
            return;
        }
        let Some(source) = self.store.topics().iter().find(|t| t.id == topic) else {
            return;
        };
        let _ = source;
        let input = self.store.topic_replan_input(topic);
        match crate::navigation_context::resolve_creation_destination(
            &self.store,
            CreationIntent::TopicReplan { topic },
            &self.scope(),
            self.selected(),
        ) {
            Ok(mode) => {
                self.task_detail_modal = None;
                self.begin_planning(mode, w, cx);
                self.project_brief
                    .update(cx, |s, cx| s.set_value(input.clone(), w, cx));
                self.navigation.planning_baseline = input;
                cx.notify();
            }
            Err(error) => {
                self.error = error.message();
                cx.notify();
            }
        }
    }

    pub(crate) fn capture_research_request(
        &mut self,
        project: u64,
        topic: Option<u64>,
        input: String,
        start: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        !matches!(
            self.capture_research_request_outcome(project, topic, input, start, cx),
            RequestCaptureOutcome::Rejected(_)
        )
    }

    pub(crate) fn capture_research_request_outcome(
        &mut self,
        project: u64,
        topic: Option<u64>,
        input: String,
        start: bool,
        cx: &mut Context<Self>,
    ) -> RequestCaptureOutcome {
        let project_is_automation = self
            .store
            .project(project)
            .is_some_and(|project| project.kind == crate::domain::ProjectKind::Automation);
        if self.server_research_mode() && !project_is_automation {
            if input.trim().is_empty() {
                let error = "Describe the research you need before generating a plan.".to_string();
                self.error = error.clone();
                cx.notify();
                return RequestCaptureOutcome::Rejected(error);
            }
            let (project, topic) = if let Some(source) = self.planning_replan_source {
                let project = self
                    .store
                    .topic(source)
                    .map(|topic| topic.project_id)
                    .unwrap_or(project);
                // An archived source topic cannot be mutated on the server. Replan
                // into a fresh topic instead of overwriting the archived one.
                let source_archived = self.store.topic(source).is_some_and(|topic| topic.archived);
                (Some(project), (!source_archived).then_some(source))
            } else {
                (Some(project), topic)
            };
            match self.submit_server_command(
                "Research request started on the central server",
                crate::server_client::ServerCommand::StartResearch {
                    project,
                    topic,
                    input: input.clone(),
                },
                cx,
            ) {
                Ok(()) => {
                    self.planning_project = None;
                    self.planning_topic = None;
                    self.planning_replan_source = None;
                    self.planning_destination = None;
                    self.planning_destination_error = None;
                    self.planning_opener_focus = None;
                    self.planning_attachments.clear();
                    self.navigation.planning_baseline.clear();
                    self.error.clear();
                    self.toast = "Research request started on the central server".into();
                    cx.notify();
                    RequestCaptureOutcome::Saved
                }
                Err(error) => {
                    self.error = error.clone();
                    cx.notify();
                    RequestCaptureOutcome::Rejected(error)
                }
            }
        } else {
            self.capture_research_request_locally(project, topic, input, start, cx)
        }
    }

    fn capture_research_request_locally(
        &mut self,
        project: u64,
        topic: Option<u64>,
        input: String,
        start: bool,
        cx: &mut Context<Self>,
    ) -> RequestCaptureOutcome {
        let destination = self.planning_destination;
        let replan_source = self.planning_replan_source;
        let form_epoch = self.planning_form_epoch;
        let mut staged = self.store.clone();
        let attachments = self.planning_attachments.clone();
        let request = if let Some(source) = self.planning_replan_source {
            staged.create_topic_replan_request_with_attachments(source, input.clone(), attachments)
        } else {
            staged.create_research_request_with_attachments(
                project,
                topic,
                input.clone(),
                attachments,
            )
        };
        let id = match request {
            Ok(id) => id,
            Err(e) => {
                self.error = e.clone();
                cx.notify();
                return RequestCaptureOutcome::Rejected(e);
            }
        };
        // Commit the request in one confirmed write. A failure leaves the live
        // store and the composer untouched, so Retry saves one request, not two.
        if let Err(error) = self.live_can_accept_primary() {
            self.storage_error = error.clone();
            self.error = error;
            cx.notify();
            return RequestCaptureOutcome::Rejected(self.error.clone());
        }
        let completion = crate::live_save_app::LiveCompletion::Request {
            id,
            start,
            destination,
            input: input.clone(),
            replan_source,
            form_epoch,
            exit_token: self.navigation.pending_exit_token.take(),
        };
        let acceptance = match self.save_staged_store(&staged, completion, cx) {
            Ok(acceptance) => acceptance,
            Err(error) => {
                self.storage_error = error.clone();
                self.error = error;
                cx.notify();
                return RequestCaptureOutcome::Rejected(self.error.clone());
            }
        };
        if !self.expanded_sidebar_projects.contains(&project) {
            self.expanded_sidebar_projects.push(project);
        }
        if acceptance.is_durable() {
            self.adopt_saved_store(staged);
            self.planning_project = None;
            self.planning_topic = None;
            self.planning_replan_source = None;
            self.planning_destination = None;
            self.planning_destination_error = None;
            self.planning_opener_focus = None;
            self.navigation.planning_baseline.clear();
            self.planning_attachments.clear();
            self.error.clear();
            self.toast = "Request saved · review the research understanding when ready".into();
            if start {
                self.retry_research_request(id, cx);
            }
        } else {
            self.toast = "Saving request…".into();
        }
        cx.notify();
        if acceptance.is_durable() {
            RequestCaptureOutcome::Saved
        } else {
            RequestCaptureOutcome::Pending {
                id,
                input,
                epoch: form_epoch,
                destination,
                start,
                replan_source,
            }
        }
    }

    pub(crate) fn submit_research_request(
        &mut self,
        project: u64,
        topic: Option<u64>,
        input: String,
        cx: &mut Context<Self>,
    ) -> bool {
        self.capture_research_request(project, topic, input, true, cx)
    }

    pub fn start_project_plan(&mut self, cx: &mut Context<Self>) {
        let Some(mode) = self.planning_destination else {
            self.error = "Choose a project before generating a plan.".into();
            cx.notify();
            return;
        };
        let input = self.project_brief.read(cx).value().to_string();
        let topic = match mode {
            CreationMode::ExistingTopic { topic, .. } => Some(topic),
            _ => None,
        };
        self.record_origin();
        self.submit_research_request(mode.project(), topic, input, cx);
    }

    pub(crate) fn retry_research_request(&mut self, id: u64, cx: &mut Context<Self>) {
        self.dispatch_research_request(id, true, cx);
    }

    pub(crate) fn save_research_understanding(
        &mut self,
        id: u64,
        feedback: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.server_research_mode()
            && self
                .store
                .research_requests()
                .iter()
                .any(|request| request.id == id && !self.store.request_is_automation_owned(request))
        {
            let Some(topic) = self
                .store
                .research_requests()
                .iter()
                .find(|request| request.id == id)
                .and_then(|request| request.topic_id)
            else {
                self.error = "This research request has no topic on the central server.".into();
                cx.notify();
                return;
            };
            let command = match feedback {
                Some(feedback) => crate::server_client::ServerCommand::Refine { topic, feedback },
                None => crate::server_client::ServerCommand::ConfirmPlan { topic },
            };
            if let Err(error) = self.submit_server_command(
                "Research understanding submitted to the central server",
                command,
                cx,
            ) {
                self.error = error;
                cx.notify();
            } else {
                self.understanding_editor = None;
                self.understanding_editor_subscription = None;
                cx.notify();
            }
            return;
        }
        let mut staged = self.store.clone();
        let result = match feedback {
            Some(feedback) => staged.revise_request_understanding(id, feedback),
            None => staged.confirm_request_understanding(id),
        };
        let result = result.and_then(|_| staged.request_plan_signature(id));
        let signature = match result {
            Ok(signature) => signature,
            Err(error) => {
                self.error = error;
                cx.notify();
                return;
            }
        };
        let live = self.live_persistence_active();
        let completion = if live {
            crate::live_save_app::LiveCompletion::ResearchUnderstanding {
                request: id,
                signature: signature.clone(),
            }
        } else {
            crate::live_save_app::LiveCompletion::None
        };
        match self.save_staged_store(&staged, completion, cx) {
            Ok(acceptance) if acceptance.is_durable() => {
                if !live {
                    self.adopt_saved_store(staged);
                    self.continue_confirmed_understanding(id, &signature, cx);
                }
            }
            Ok(_) => {
                self.toast = "Saving research understanding…".into();
            }
            Err(error) => {
                self.error = error;
            }
        }
        cx.notify();
    }

    pub(crate) fn continue_confirmed_understanding(
        &mut self,
        id: u64,
        signature: &str,
        cx: &mut Context<Self>,
    ) {
        if self.store.request_plan_signature(id).ok().as_deref() != Some(signature) {
            return;
        }
        self.understanding_editor = None;
        self.understanding_editor_subscription = None;
        self.dispatch_research_request(id, false, cx);
    }

    /// Start a request whose save was just acknowledged without moving the
    /// user's route. Background/ack-driven work never changes navigation.
    pub(crate) fn retry_research_request_without_navigation(
        &mut self,
        id: u64,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_research_request(id, false, cx);
    }

    /// Automatic plan repair continues in the background without taking over the
    /// current page or selection.
    pub(crate) fn retry_research_request_background(&mut self, id: u64, cx: &mut Context<Self>) {
        self.dispatch_research_request(id, false, cx);
    }

    fn dispatch_research_request(&mut self, id: u64, navigate: bool, cx: &mut Context<Self>) {
        if let Some(request) = self
            .store
            .research_requests()
            .iter()
            .find(|request| request.id == id)
            .cloned()
            && self.server_research_mode()
            && !self.store.request_is_automation_owned(&request)
        {
            let Some(topic) = request.topic_id else {
                self.error = "This research request has no topic on the central server.".into();
                cx.notify();
                return;
            };
            if let Err(error) = self.submit_server_command(
                "Understanding research on the central server",
                crate::server_client::ServerCommand::Understand { topic, input: None },
                cx,
            ) {
                self.error = error;
                cx.notify();
            }
            return;
        }
        if !self.ready_to_run(cx) {
            return;
        }
        let Some(project_id) = self
            .store
            .research_requests()
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.project_id)
        else {
            return;
        };
        if self
            .store
            .projects()
            .iter()
            .find(|p| p.id == project_id)
            .is_some_and(|p| p.directory.is_empty())
        {
            match self.managed_project_directory(project_id) {
                Ok(path) => {
                    if let Some(p) = self.store.project_mut(project_id) {
                        p.directory = path;
                    }
                }
                Err(e) => {
                    self.error = e;
                    cx.notify();
                    return;
                }
            }
        }
        match self.store.prepare_request_plan(id) {
            Ok(mut run) => {
                let run_id = run.id;
                let attachments = self
                    .store
                    .research_requests()
                    .iter()
                    .find(|r| r.id == id)
                    .map(|r| r.attachments.clone())
                    .unwrap_or_default();
                let files = if attachments.is_empty() {
                    Vec::new()
                } else {
                    match self.data_dir().and_then(|dir| {
                        attachments
                            .iter()
                            .map(|attachment| crate::attachments::resolve(&dir, attachment))
                            .collect::<Result<Vec<_>, _>>()
                    }) {
                        Ok(paths) => paths,
                        Err(error) => {
                            self.error = error;
                            cx.notify();
                            return;
                        }
                    }
                };
                if !files.is_empty() {
                    let list = files
                        .iter()
                        .map(|path| format!("- {}", path.display()))
                        .collect::<Vec<_>>()
                        .join("\n");
                    run.prompt.push_str(&format!(
                        "\nSupplied attachment files (inspect their contents read-only to ground the plan; do not invent web URLs for them):\n{list}"
                    ));
                }
                // The typed request-plan dispatch commits the request mapping and
                // queued run in one staged store.
                let dispatch = self.launch_run_with_intent(
                    run,
                    files,
                    crate::app::LaunchIntent::RequestPlan { request_id: id },
                    cx,
                );
                if (self.store.runs().iter().any(|r| r.id == run_id)
                    || self.has_inflight_admission(run_id))
                    && let Some(automation) = self
                        .store
                        .research_requests()
                        .iter()
                        .find(|r| r.id == id)
                        .and_then(|r| r.automation_id)
                {
                    self.automation_ui.planning_automation = Some(automation);
                    self.automation_ui.planning_run = Some(run_id);
                }
                if navigate && let Some(dispatch) = dispatch {
                    if dispatch.automation_owned {
                        self.open_run_progress(dispatch);
                    } else {
                        self.show_task_result(dispatch.run_id, cx);
                    }
                }
                if !self.store.runs().iter().any(|r| r.id == run_id) {
                    self.store.request_mut(id).unwrap().planning_run_id = None;
                    self.persist_if_changed(true);
                }
            }
            Err(e) => {
                self.error = e;
                cx.notify();
            }
        }
    }

    pub fn finalize_project_plan(&mut self, index: usize, cx: Option<&mut Context<Self>>) {
        let run = self.store.runs()[index].clone();
        let project = run.project_plan.unwrap();
        if run.status != "Succeeded" {
            if let Some(automation) = self
                .store
                .request_for_run(run.id)
                .and_then(|request| request.automation_id)
                && self.automation_ui.planning_automation == Some(automation)
            {
                self.automation_ui.planning_automation = None;
                self.automation_ui.planning_run = None;
                self.automation_ui.feedback = Some(Err(
                    "Planning failed. The draft is unchanged; retry planning against the same request."
                        .into(),
                ));
            }
            return;
        }
        let mut understood_request = None;
        let mut planned_automation = None;
        let plan_automation = self
            .store
            .request_for_run(run.id)
            .and_then(|request| request.automation_id);
        let result = if let Some(request) = self.store.request_for_run(run.id) {
            let request_id = request.id;
            let automation = request.automation_id;
            let request_revision = request.revision;
            if self.store.request_plan_signature(request_id).ok().as_ref()
                != Some(&run.input_signature)
            {
                self.store
                    .run_mut(self.store.runs()[index].id)
                    .unwrap()
                    .status = "Stale".into();
                Err("Research destination changed during planning. Review the saved request and generate again.".into())
            } else if (automation.is_some() || request.understanding_required)
                && !self.store.planning_attempt_is_current(run.id)
            {
                self.store
                    .run_mut(self.store.runs()[index].id)
                    .unwrap()
                    .status = "Stale".into();
                Err("A newer planning attempt or revision is current. This saved plan was kept as history and was not applied.".into())
            } else if crate::request_planning::is_understanding_run(&run) {
                self.store
                    .apply_request_understanding(request_id, &run.output)
                    .map(|_| {
                        understood_request = Some((request_id, automation));
                        vec![]
                    })
            } else if let Some(automation) = automation {
                // The reviewed plan becomes the frozen template for this automation.
                // No topic or goal is created here; each period instantiates them.
                let applied = self.store.apply_automation_template(
                    automation,
                    request_id,
                    request_revision,
                    &run.input_signature,
                    &run.output,
                    chrono::Utc::now().timestamp(),
                );
                if applied.is_ok() {
                    planned_automation = Some(automation);
                }
                applied.map(|_| vec![])
            } else if !request.goal_ids.is_empty() {
                self.store.regenerate_request_plan(request_id, &run.output)
            } else {
                self.store.apply_request_plan(request_id, &run.output)
            }
        } else if run.planning_owner.is_some() {
            self.store
                .run_mut(self.store.runs()[index].id)
                .unwrap()
                .status = "Stale".into();
            Err("The planning request for this response no longer exists. The output was kept as history and was not applied.".into())
        } else if self.store.project_plan_signature(project).as_ref().ok()
            != Some(&run.input_signature)
        {
            self.store
                .run_mut(self.store.runs()[index].id)
                .unwrap()
                .status = "Stale".into();
            Err(
                "Project context changed during planning. Review the output and generate again."
                    .into(),
            )
        } else {
            self.store.apply_project_plan(project, &run.output)
        };
        match result {
            Ok(ids) => {
                if let Some((_, automation)) = understood_request {
                    self.toast =
                        "Research understanding ready · confirm it before generating goals".into();
                    self.error.clear();
                    if let (Some(automation), Some(cx)) = (automation, cx) {
                        self.automation_understanding_ready(automation, run.id, cx);
                    }
                    return;
                }
                // A plan is a durable external result, not part of a UI undo entry.
                if let Some(automation) = planned_automation {
                    if let Some(cx) = cx {
                        self.automation_plan_ready(automation, run.id, cx);
                    }
                    self.error.clear();
                    return;
                }
                self.toast = format!(
                    "{} research goals in Backlog · open the project to review and run",
                    ids.len()
                );
                self.error.clear();
            }
            Err(e) => {
                let stored = &mut self.store.run_mut(self.store.runs()[index].id).unwrap();
                if stored.status != "Stale" {
                    stored.status = "Failed".into();
                }
                stored.logs.push(format!("[project planning] {e}"));
                self.error = e;
                self.toast = "Project plan rejected · review output and retry".into();
                // Do not leave a saved draft stuck on "Planning…" after the
                // planner fails.
                if let Some(automation) = plan_automation
                    && self.automation_ui.planning_automation == Some(automation)
                {
                    self.automation_ui.planning_automation = None;
                    self.automation_ui.planning_run = None;
                    self.automation_ui.feedback = Some(Err(
                        "Planning failed. Open the draft and retry planning.".into(),
                    ));
                }
            }
        }
    }

    pub fn approve_and_run_research_topic(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(goal) = self
            .store
            .task(id)
            .and_then(|task| task.research.as_ref())
            .map(|research| research.goal_id)
        else {
            return;
        };
        if self.server_research_mode()
            && self
                .store
                .task(goal)
                .is_some_and(|task| !self.store.task_is_automation_owned(task))
        {
            let topic = self
                .store
                .task(goal)
                .and_then(|task| task.topic_id)
                .or_else(|| self.store.task(id).and_then(|task| task.topic_id));
            if let Some(topic) = topic
                && self.store.tasks().iter().any(|task| {
                    task.topic_id == Some(topic)
                        && task.stage == Stage::Backlog
                        && task.automation_id.is_none()
                        && task.research.as_ref().is_some_and(|research| {
                            research.kind == crate::research::ResearchKind::Goal
                        })
                        && !self.store.goal_execution_approved(task.id)
                })
                && let Err(error) = self.submit_server_command(
                    "Approving research goals on the central server",
                    crate::server_client::ServerCommand::ApproveGoals { topic },
                    cx,
                )
            {
                self.error = error;
                cx.notify();
                return;
            }
            if let Err(error) = self.submit_server_command(
                "Starting the research goal on the central server",
                crate::server_client::ServerCommand::GoalStart { goal },
                cx,
            ) {
                self.error = error;
                self.task_start_feedback = Some((goal, self.error.clone()));
                cx.notify();
            }
            return;
        }
        self.error.clear();
        self.task_start_feedback = None;
        let approved = self.store.approve_goal_plan(goal).is_some();
        if approved
            && self
                .store
                .task(goal)
                .is_some_and(|task| task.stage == Stage::Backlog)
            && let Err(error) = self.store.set_stage(goal, Stage::InProgress)
        {
            self.error = error;
            self.task_start_feedback = Some((goal, self.error.clone()));
            cx.notify();
            return;
        }
        if !approved {
            self.error = "Review and run the research goal from its detail page.".into();
            self.task_start_feedback = Some((goal, self.error.clone()));
            cx.notify();
            return;
        }
        self.run_research_next(goal, true, cx);
    }
}
