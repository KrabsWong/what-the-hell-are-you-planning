#![recursion_limit = "256"]
#[cfg(feature = "qa")]
mod affordance_qa;
mod app;
mod appearance;
mod archive_app;
mod archive_delete { pub use planning_core::archive_delete::*; }
#[cfg(test)]
mod archive_delete_tests;
mod archive_presentation { pub use planning_core::archive_presentation::*; }
#[cfg(feature = "qa")]
mod archive_qa;
mod attachments { pub use planning_core::attachments::*; }
mod automation { pub use planning_core::automation::*; }
mod automation_activity { pub use planning_core::automation_activity::*; }
mod automation_execution { pub use planning_core::automation_execution::*; }
mod automation_planning_state;
mod automation_policy { pub use planning_core::automation_policy::*; }
#[cfg(feature = "qa")]
mod automation_qa;
mod automation_runtime;
mod automation_schedule { pub use planning_core::automation_schedule::*; }
mod automation_views;
mod batch { pub use planning_core::batch::*; }
mod batch_app;
#[cfg(feature = "qa")]
mod batch_qa;
mod brand;
mod codex { pub use agent_runtime::codex::*; }
mod command_app;
#[cfg(feature = "qa")]
mod command_qa;
#[cfg(feature = "qa")]
mod concurrency_qa;
mod controls;
mod diagram_renderer { pub use agent_runtime::diagram_renderer::*; }
mod diagram_viewer;
mod dispatch_admission { pub use agent_runtime::dispatch_admission::*; }
#[cfg(feature = "qa")]
mod dispatch_admission_qa;
mod dispatch_intent { pub use planning_core::dispatch_intent::*; }
mod display_order { pub use planning_core::display_order::*; }
mod domain { pub use planning_core::domain::*; }
mod domain_command { pub use planning_core::domain_command::*; }
mod draft_exit;
mod ego { pub use agent_runtime::ego::*; }
mod ego_mcp;
mod execution_eligibility { pub use planning_core::execution_eligibility::*; }
#[cfg(feature = "qa")]
mod execution_eligibility_qa;
mod execution_status;
mod global_search;
#[cfg(feature = "qa")]
mod global_search_qa;
mod goal_steps;
mod history_reader { pub use planning_core::history_reader::*; }
mod i18n;
#[cfg(feature = "qa")]
mod intake_qa;
mod intake_views;
#[cfg(feature = "qa")]
mod live_performance_qa;
#[cfg(feature = "qa")]
mod live_persistence_qa;
mod live_save_app;
mod material_app;
#[cfg(feature = "qa")]
mod material_qa;
mod material_verify { pub use planning_core::material_verify::*; }
mod model_profiles { pub use planning_core::model_profiles::*; }
#[cfg(target_os = "macos")]
mod native_glass;
mod navigation;
mod navigation_context;
mod navigation_context_app;
#[cfg(feature = "qa")]
mod navigation_context_qa;
#[cfg(feature = "qa")]
mod navigation_qa;
mod navigation_route;
mod notification;
mod opencode { pub use agent_runtime::opencode::*; }
mod persistence { pub use planning_core::persistence::*; }
mod persistence_journal { pub use planning_core::persistence_journal::*; }
mod persistence_live { pub use planning_core::persistence_live::*; }
mod persistence_metrics { pub use planning_core::persistence_metrics::*; }
#[cfg(feature = "qa")]
mod persistence_qa;
mod persistence_worker { pub use planning_core::persistence_worker::*; }
mod project_app;
mod project_planning { pub use planning_core::project_planning::*; }
#[cfg(feature = "qa")]
mod project_qa;
mod project_views;
#[cfg(feature = "qa")]
mod publishing_qa;
#[cfg(feature = "qa")]
mod qa;
mod recovery;
mod remote_api { pub use planning_core::remote_api::*; }
mod remote_config { pub use planning_core::remote_config::*; }
mod remote_storage { pub use planning_core::remote_storage::*; }
mod server_client;
#[cfg(feature = "qa")]
mod render_qa;
mod report_git { pub use agent_runtime::report_git::*; }
mod report_html { pub use agent_runtime::report_html::*; }
mod report_publish;
mod request_planning { pub use planning_core::request_planning::*; }
mod research { pub use planning_core::research::*; }
mod research_app;
mod research_input { pub use planning_core::research_input::*; }
mod research_input_app;
#[cfg(feature = "qa")]
mod research_input_qa;
mod research_input_views;
#[cfg(feature = "qa")]
mod research_qa;
mod research_views;
mod result_presentation { pub use planning_core::result_presentation::*; }
#[cfg(feature = "qa")]
mod result_presentation_qa;
mod retries { pub use planning_core::retries::*; }
#[cfg(feature = "qa")]
mod retry_qa;
mod rich_markdown;
mod run_errors { pub use planning_core::run_errors::*; }
mod run_views;
mod scheduler { pub use planning_core::scheduler::*; }
mod scoped_domain { pub use planning_core::scoped_domain::*; }
mod scoped_edit { pub use planning_core::scoped_edit::*; }
mod scoped_material { pub use planning_core::scoped_material::*; }
mod scoped_settings { pub use planning_core::scoped_settings::*; }
mod search { pub use agent_runtime::search::*; }
#[cfg(feature = "qa")]
mod set_read_qa;
#[cfg(feature = "qa")]
mod settings_qa;
mod settings_views;
mod shell_surfaces;
#[cfg(feature = "qa")]
mod simplify_qa;
mod sqlite_storage { pub use planning_core::sqlite_storage::*; }
mod sqlite_v4 { pub use planning_core::sqlite_v4::*; }
mod startup;
mod stop_intent;
#[cfg(feature = "qa")]
mod t11_qa;
#[cfg(feature = "qa")]
mod t19_qa;
mod task_edit_app;
#[cfg(feature = "qa")]
mod task_edit_qa;
mod time_display { pub use planning_core::time_display::*; }
#[cfg(feature = "qa")]
mod topic_qa;
#[cfg(feature = "qa")]
mod topic_queue_qa;
mod topic_views;
mod ui_assets;
mod updater;
mod views;
mod workflow { pub use planning_core::workflow::*; }
#[cfg(feature = "qa")]
mod workflow_qa;
mod workflow_views;
mod workspace { pub use planning_core::workspace::*; }
#[cfg(feature = "qa")]
mod workspace_qa;

use gpui_kit::*;

actions!(task_manager, [Quit]);

/// Return the first argument that is not a supported macOS launch argument.
///
/// Every supported QA command returns before the guard that calls this, so the
/// only inputs that reach it are macOS/Finder/Xcode launch arguments and
/// genuine mistakes. Only two documented forms are preserved:
///
/// - Finder's process serial number, `-psn_<digits>_<digits>`.
/// - Xcode's `-NSDocumentRevisionsDebugMode YES` (or `NO`).
///
/// Everything else, including unknown single-dash switches, a bare `-`, `--`
/// and positional tokens, fails closed instead of bootstrapping a workspace.
fn unsupported_argument(args: &[String]) -> Option<String> {
    let mut index = 0;
    while index < args.len() {
        if supported_macos_launch_argument(args, &mut index) {
            continue;
        }
        return Some(args[index].clone());
    }
    None
}

fn supported_macos_launch_argument(args: &[String], index: &mut usize) -> bool {
    let argument = args[*index].as_str();
    if let Some(serial) = argument.strip_prefix("-psn_") {
        let mut parts = serial.split('_');
        let high = parts.next().unwrap_or_default();
        let low = parts.next().unwrap_or_default();
        let well_formed = !high.is_empty()
            && !low.is_empty()
            && parts.next().is_none()
            && high.bytes().all(|byte| byte.is_ascii_digit())
            && low.bytes().all(|byte| byte.is_ascii_digit());
        if well_formed {
            *index += 1;
            return true;
        }
        return false;
    }
    if argument == "-NSDocumentRevisionsDebugMode"
        && let Some(value) = args.get(*index + 1)
        && (value == "YES" || value == "NO")
    {
        *index += 2;
        return true;
    }
    false
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--ego-browser-mcp") {
        let result = std::env::args()
            .nth(2)
            .ok_or_else(|| "Missing ego-browser path".to_string())
            .and_then(|path| ego_mcp::serve(std::path::Path::new(&path)));
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-display-order") {
        workflow_qa::display_order();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-list-scroll") {
        workflow_qa::list_scroll();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-workflow") {
        workflow_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-diagram-viewer") {
        diagram_viewer::verify();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-rich-markdown") {
        rich_markdown::verify_frames();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-brand") {
        brand::verify_frames();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-attachments") {
        research_qa::attachments_only();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-topic-queue") {
        topic_queue_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-retries") {
        retry_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-automation-dialog-first-scroll") {
        t19_qa::automation_dialog_first_scroll();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-automation-dialog-native") {
        t19_qa::automation_dialog_native();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-automation-dialog-scroll") {
        t19_qa::automation_dialog_scroll();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-scroll-native") {
        render_qa::scroll_native();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-render-perf") {
        render_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-perf-baseline") {
        render_qa::perf_baseline();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-result-layout") {
        simplify_qa::result_layout();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-result-presentation") {
        result_presentation_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-research-inputs") {
        research_input_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-keyboard-visual") {
        t19_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-workspace-menu") {
        t19_qa::workspace_menu();
        return;
    }
    #[cfg(all(feature = "qa", target_os = "macos"))]
    if std::env::args().any(|arg| arg == "--qa-native-glass") {
        native_glass::preview();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-intake") {
        intake_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-navigation-context") {
        navigation_context_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-sidebar") {
        topic_qa::sidebar();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-topic-migration") {
        topic_qa::run_migration();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-topic-actions") {
        topic_qa::goal_actions();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-topics") {
        topic_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-calendar") {
        workspace_qa::calendar();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-onboarding") {
        workspace_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-archived-research") {
        archive_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-dispatch-admission") {
        dispatch_admission_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-dispatch-crash") {
        dispatch_admission_qa::crash_child();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-concurrency") {
        concurrency_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-execution-eligibility") {
        execution_eligibility_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-simplify") {
        simplify_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-header-layout") {
        simplify_qa::header_layout();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-automation") {
        automation_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-command") {
        command_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-task-edit") {
        task_edit_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-planning") {
        automation_qa::run_planning();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-automation-perf") {
        automation_qa::performance_fixture();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-v4-crash") {
        sqlite_v4::crash_child();
        return;
    }
    #[cfg(feature = "qa")]
    if let Some(mode) = persistence_qa::requested_mode() {
        persistence_qa::run(&mode);
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-batch") {
        batch_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-publishing") {
        publishing_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-settings") {
        settings_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-global-search") {
        global_search_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-affordance") {
        affordance_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-t11") {
        t11_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-projects" || arg == "--projects-live") {
        project_qa::run(std::env::args().any(|arg| arg == "--projects-live"));
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-workspace") {
        material_qa::workspace();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--materials-live") {
        material_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--research-live") {
        qa::run_research_live();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-handoff-progress") {
        research_qa::handoff_progress();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-research") {
        research_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-live-persistence") {
        live_persistence_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-live-performance") {
        live_performance_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa-set-read") {
        set_read_qa::run();
        return;
    }
    #[cfg(feature = "qa")]
    if std::env::args().any(|arg| arg == "--qa") {
        qa::run();
        return;
    }
    // A missing QA feature or misspelled flag must never open a real workspace.
    // Every supported route returns above, so only genuine mistakes and macOS
    // launch arguments reach this guard.
    if let Some(argument) = unsupported_argument(&std::env::args().skip(1).collect::<Vec<_>>()) {
        eprintln!(
            "Unsupported argument {argument}. Build with --features qa and use a supported QA command. No workspace was opened."
        );
        std::process::exit(2);
    }
    if focus_existing_instance_if_running() {
        return;
    }
    let application = application().with_assets(ui_assets::AppAssets);
    let retained_app = std::rc::Rc::new(std::cell::RefCell::new(None::<Entity<app::TaskApp>>));
    let reopen_entity = retained_app.clone();
    application.on_reopen(move |cx| {
        if let Some(app) = reopen_entity.borrow().as_ref() {
            app.update(cx, |app, cx| {
                if !app.window_close_requested && !app.quit_requested {
                    app.arm_automation_timer(cx);
                }
            });
        }
        reopen_application(cx);
    });
    application.run(move |cx| {
        init(cx);
        updater::start();
        // Check once on every launch. The background check is silent and keeps
        // Sparkle's standard window for the user's manual Check for updates.
        if updater::available() {
            updater::check_in_background();
        }
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        appearance::apply(
            crate::workspace::load_appearance_hint().unwrap_or_default(),
            None,
            cx,
        );
        let bounds = Bounds::centered(None, size(px(1440.), px(920.)), cx);
        let mut app_entity = None;
        let handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(1000.), px(680.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some(
                            crate::i18n::tr_string("What the hell are you planning?").into(),
                        ),
                        appears_transparent: cfg!(target_os = "macos"),
                        traffic_light_position: cfg!(target_os = "macos")
                            .then(|| point(px(20.), px(16.))),
                        ..Default::default()
                    }),
                    app_owns_titlebar_drag: cfg!(target_os = "macos"),
                    ..Default::default()
                },
                |window, cx| {
                    let view = cx.new(|cx| {
                        let mut app = app::TaskApp::new(window, cx);
                        #[cfg(target_os = "macos")]
                        {
                            app.native_glass = native_glass::NativeGlass::install(window);
                            if let Some(glass) = &app.native_glass {
                                glass.refresh(app.store.liquid_glass(), window, cx);
                            }
                        }
                        app
                    });
                    app_entity = Some(view.clone());
                    cx.new(|cx| {
                        let root = base::Root::new(view, window, cx);
                        #[cfg(target_os = "macos")]
                        let root = root.bg(transparent_black());
                        root
                    })
                },
            )
            .expect("Could not open the application window");
        let (quit_tx, quit_rx) = std::sync::mpsc::channel::<bool>();
        let app_entity = app_entity.expect("application view initialized");
        *retained_app.borrow_mut() = Some(app_entity.clone());
        #[cfg(target_os = "macos")]
        {
            let app = app_entity.clone();
            let window: AnyWindowHandle = handle.into();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(500))
                        .await;
                    if cx
                        .update_window(window, |_, w, cx| {
                            app.update(cx, |app, cx| {
                                if let Some(version) = crate::updater::try_recv() {
                                    app.update_available = version;
                                    cx.notify();
                                }
                                if app.native_glass.as_ref().is_some_and(|glass| {
                                    glass.refresh(app.store.liquid_glass(), w, cx)
                                }) {
                                    cx.notify();
                                }
                            });
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.on_action(move |_: &Quit, cx| {
            let _ = app_entity.update(cx, |app, cx| app.begin_graceful_quit(quit_tx.clone(), cx));
        });
        // Poll the completion channel on the foreground executor so the quit
        // request never blocks the UI thread. The app quits only after the
        // persistence owner reports success.
        let quit_task = cx.spawn(async move |cx| {
            let receiver = quit_rx;
            loop {
                match receiver.try_recv() {
                    Ok(true) => {
                        cx.update(|cx| cx.quit());
                        return;
                    }
                    Ok(false) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
            }
        });
        quit_task.detach();
        cx.activate(true);
    });
}

/// Restore the retained workspace when macOS reopens the running application.
fn reopen_application(cx: &mut App) {
    cx.activate(true);
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
    }
}

fn focus_existing_instance_if_running() -> bool {
    let Ok(Some(root)) = workspace::configured() else {
        return false;
    };
    let storage = persistence::Storage::new(root.join("workspace/workspace.sqlite3"));
    let Some(pid) = storage.active_lock_holder_pid() else {
        return false;
    };
    #[cfg(target_os = "macos")]
    unsafe {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        if let Some(cls) = AnyClass::get(c"NSRunningApplication") {
            let app: *mut AnyObject =
                msg_send![cls, runningApplicationWithProcessIdentifier: pid as i32];
            if !app.is_null() {
                // NSApplicationActivateAllWindows (1 << 0) | NSApplicationActivateIgnoringOtherApps (1 << 1)
                let _: bool = msg_send![app, activateWithOptions: 3usize];
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = pid;
    true
}

/// Keep the macOS workspace and its window-bound inputs available for Dock reopen.
/// Other platforms retain their existing window-close behavior.
fn close_workspace_window(window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        cx.hide();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = cx;
        window.remove_window();
    }
}

#[cfg(test)]
mod argument_guard_tests {
    use super::unsupported_argument;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn rejects_unknown_application_flags() {
        for case in [
            "--live-persistence-qa",
            "--qa-typo",
            "-live-persistence-qa",
            "-bogus",
            "-bogus path",
            "-",
            "--",
        ] {
            assert!(unsupported_argument(&args(&[case])).is_some(), "{case}");
        }
        assert_eq!(
            unsupported_argument(&args(&["--live-persistence-qa", "--qa-live-persistence"])),
            Some("--live-persistence-qa".into())
        );
    }

    #[test]
    fn rejects_malformed_process_serial_numbers() {
        for case in [
            "-psn_",
            "-psn_abc",
            "-psn_0",
            "-psn_0_",
            "-psn__1",
            "-psn_0_1_2",
            "-psn_0_x",
        ] {
            assert_eq!(
                unsupported_argument(&args(&[case])),
                Some(case.to_string()),
                "{case}"
            );
        }
        assert_eq!(
            unsupported_argument(&args(&["-bogus", "path"])),
            Some("-bogus".into())
        );
    }

    #[test]
    fn rejects_incomplete_document_revision_switches() {
        assert_eq!(
            unsupported_argument(&args(&["-NSDocumentRevisionsDebugMode"])),
            Some("-NSDocumentRevisionsDebugMode".into())
        );
        assert_eq!(
            unsupported_argument(&args(&["-NSDocumentRevisionsDebugMode", "MAYBE"])),
            Some("-NSDocumentRevisionsDebugMode".into())
        );
        assert_eq!(
            unsupported_argument(&args(&[
                "-NSDocumentRevisionsDebugMode",
                "--qa-live-persistence"
            ])),
            Some("-NSDocumentRevisionsDebugMode".into())
        );
    }

    #[test]
    fn preserves_documented_macos_launch_arguments() {
        assert_eq!(unsupported_argument(&args(&[])), None);
        assert_eq!(unsupported_argument(&args(&["-psn_0_12345"])), None);
        assert_eq!(
            unsupported_argument(&args(&["-NSDocumentRevisionsDebugMode", "YES"])),
            None
        );
        assert_eq!(
            unsupported_argument(&args(&["-NSDocumentRevisionsDebugMode", "NO"])),
            None
        );
        assert_eq!(
            unsupported_argument(&args(&["-psn_0_1", "-NSDocumentRevisionsDebugMode", "YES"])),
            None
        );
    }

    #[test]
    fn rejects_positional_arguments() {
        assert_eq!(
            unsupported_argument(&args(&["workspace.sqlite3"])),
            Some("workspace.sqlite3".into())
        );
    }
}
