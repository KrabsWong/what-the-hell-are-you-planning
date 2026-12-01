use super::valid_date;
#[test]
fn scoped_undo_preserves_task_comment_material_and_domain_entries_in_order() {
    let directory = std::env::temp_dir().join(format!(
        "t13-undo-mixed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let mut store = crate::domain::Store::empty();
    store.project_at_mut(0).unwrap().directory = directory.to_string_lossy().into_owned();
    let task = store
        .create_task("Mixed task", 1, crate::domain::Stage::InProgress, None)
        .unwrap();
    let input = crate::scoped_edit::TaskEditInput {
        id: task,
        title: "Edited task".into(),
        description: String::new(),
        labels: vec![],
        due_date: String::new(),
        project: Some(1),
        stage: Some(crate::domain::Stage::InProgress),
        stage_intent: crate::scoped_edit::StageIntent::Editor,
    };
    let plan = crate::scoped_edit::prepare_task_edit(&store, &input).unwrap();
    let task_edit = crate::scoped_edit::apply_task_edit(&mut store, &plan).unwrap();
    let comment_plan =
        crate::scoped_edit::prepare_comment_edit(&store, task, "Comment").unwrap();
    let comment = crate::scoped_edit::apply_comment_edit(&mut store, &comment_plan).unwrap();
    let attachment = crate::attachments::import_bytes(
        &directory,
        "material.pdf",
        b"%PDF-1.4\nmixed undo fixture\n",
    )
    .unwrap();
    let imported =
        crate::scoped_material::imported_copy(&directory, task, &attachment).unwrap();
    let material_plan = crate::scoped_material::prepare_material_add(
        &store,
        &directory,
        task,
        vec![attachment.clone()],
        vec![imported],
    )
    .unwrap();
    let material =
        crate::scoped_material::apply_material_add(&mut store, &directory, &material_plan)
            .unwrap();

    let domain = crate::scoped_domain::DomainCommand::TopicCreate {
        project: 1,
        name: "Scoped context".into(),
    }
    .execute(&mut store)
    .expect("topic fixture")
    .undo;
    let topic = store
        .topics()
        .iter()
        .find(|candidate| candidate.name == "Scoped context")
        .expect("topic fixture")
        .id;

    let mut stack = super::UndoStack::default();
    stack.push_task_edit(task_edit.undo);
    stack.push_comment(comment.undo);
    stack.push_material(crate::scoped_material::MaterialUndo::Add(material.undo));
    stack.push_domain(domain.clone());
    assert!(super::undo_entry_references_reserved(
        stack
            .entries
            .iter()
            .find(|entry| matches!(entry, super::UndoRecord::Material(_)))
            .unwrap(),
        &[attachment.relative_path.clone()],
    ));
    assert_eq!(stack.len(), 4);
    assert!(matches!(stack.peek(), Some(super::UndoRecord::Domain(_))));
    assert!(matches!(stack.pop(), Some(super::UndoRecord::Domain(_))));
    assert!(matches!(stack.peek(), Some(super::UndoRecord::Material(_))));
    assert!(
        stack
            .material_reference_paths()
            .iter()
            .any(|path| path == &attachment.relative_path)
    );
    assert!(matches!(stack.pop(), Some(super::UndoRecord::Material(_))));
    assert!(matches!(stack.pop(), Some(super::UndoRecord::Comment(_))));
    assert!(matches!(stack.pop(), Some(super::UndoRecord::TaskEdit(_))));
    assert!(stack.pop().is_none());
    assert!(stack.is_empty());
    // The captured domain change removes only the topic the fixture created.
    let mut restored = store;
    crate::scoped_domain::apply_undo(&mut restored, &domain).unwrap();
    assert!(
        !restored
            .topics()
            .iter()
            .any(|candidate| candidate.id == topic)
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn requested_cancellation_is_not_a_retryable_failure() {
    let mut store = crate::domain::Store::mock();
    store.simulate_run(1).unwrap();
    let run = store.run_at_mut(0).unwrap();
    run.status = "Cancelling".into();
    super::record_events(
        &mut *run,
        &mut false,
        vec![crate::opencode::Event::Finished {
            code: Some(1),
            cancelled: false,
            error: None,
        }],
    );
    assert_eq!(run.status, "Cancelled");
}
#[test]
fn browser_handoff_stays_blocked_after_process_cleanup() {
    let mut store = crate::domain::Store::mock();
    store.simulate_run(1).unwrap();
    let run = store.run_at_mut(0).unwrap();
    assert!(super::record_events(
        &mut *run,
        &mut false,
        vec![
            crate::opencode::Event::BrowserBlocked("User confirmation required".into()),
            crate::opencode::Event::Finished {
                code: None,
                cancelled: true,
                error: None
            },
        ]
    ));
    assert_eq!(run.status, "Blocked");
    assert!(
        run.logs
            .iter()
            .any(|l| l.contains("User confirmation required"))
    );
}
#[test]
fn shutdown_tail_events_preserve_session_output_and_final_status() {
    let mut store = crate::domain::Store::mock();
    store.simulate_run(1).unwrap();
    let run = store.run_at_mut(0).unwrap();
    run.status = "Running".into();
    assert!(super::record_events(
        &mut *run,
        &mut false,
        vec![
            crate::opencode::Event::Session("session".into()),
            crate::opencode::Event::Log("[run] last diagnostic".into()),
            crate::opencode::Event::Text("last output".into()),
            crate::opencode::Event::Finished {
                code: Some(0),
                cancelled: false,
                error: None
            }
        ]
    ));
    assert_eq!(run.status, "Succeeded");
    assert_eq!(run.session_id.as_deref(), Some("session"));
    assert_eq!(run.output, "last output");
    assert!(run.logs.iter().any(|s| s == "[run] last diagnostic"));
    assert!(
        run.logs
            .iter()
            .any(|s| s == "[process] Exited normally (process only) · exit 0")
    );
    assert!(!run.logs.iter().any(|s| s.starts_with("[run] Succeeded")));
}

#[test]
fn slim_run_logs_filter_noise_clip_length_and_preserve_domain_signals() {
    let mut store = crate::domain::Store::mock();
    store.simulate_run(1).unwrap();
    let run = store.run_at_mut(0).unwrap();
    let mut events = vec![
        crate::opencode::Event::Log("unprefixed chatter".into()),
        crate::opencode::Event::Log("[tool: bash] raw payload".into()),
        crate::opencode::Event::Log("[reasoning] chain of thought".into()),
        crate::opencode::Event::Log(crate::research::BROWSER_HANDOFF_LOG.into()),
        crate::opencode::Event::Log(
            "[research] Regenerating report from run #12 using its saved evidence snapshot".into(),
        ),
        crate::opencode::Event::Log("[error] [validation] Source 1 failed".into()),
        crate::opencode::Event::Log(format!("[error] {}", "x".repeat(700))),
    ];
    for i in 0..25 {
        events.push(crate::opencode::Event::Log(format!("[retry] attempt {i}")));
    }
    super::record_events(&mut *run, &mut false, events);

    assert_eq!(run.logs.len(), super::MAX_RUN_LOGS);
    assert!(
        !run.logs
            .iter()
            .any(|s| s.contains("chatter") || s.contains("[tool:") || s.contains("[reasoning]"))
    );
    assert!(
        run.logs
            .iter()
            .any(|s| s == crate::research::BROWSER_HANDOFF_LOG)
    );
    assert!(
        run.logs
            .iter()
            .any(|s| s.starts_with("[research] Regenerating report from run #12"))
    );
    assert!(
        run.logs
            .iter()
            .any(|s| s == "[error] [validation] Source 1 failed")
    );
    assert!(
        run.logs
            .iter()
            .all(|s| s.chars().count() <= crate::opencode::MAX_LOG_CHARS + 20)
    );
}
#[test]
fn dates_validate_calendar_days_not_only_shape() {
    for value in ["2024-02-29", "2000-02-29", "2026-10-28"] {
        assert!(valid_date(value));
    }
    for value in [
        "1900-02-29",
        "2026-02-29",
        "2026-04-31",
        "0000-01-01",
        "2026-00-10",
        "2026-01-00",
        "2026-1-1",
        "invalid",
    ] {
        assert!(!valid_date(value));
    }
}
