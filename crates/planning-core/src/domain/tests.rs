use super::*;

#[test]
fn automation_project_is_generated_hidden_and_reused() {
    let mut store = Store::empty();
    let user_projects = store.visible_projects().count();
    let id = store
        .ensure_automation_project("/tmp/automations".into())
        .unwrap();
    assert_eq!(store.visible_projects().count(), user_projects);
    assert!(store.visible_projects().all(|project| project.id != id));
    assert_eq!(
        store
            .automation_project()
            .map(|project| project.name.as_str()),
        Some("Automations")
    );
    // A second call never creates another container.
    assert_eq!(
        store.ensure_automation_project("/other".into()).unwrap(),
        id
    );
    assert_eq!(
        store
            .projects
            .iter()
            .filter(|p| p.kind == ProjectKind::Automation)
            .count(),
        1
    );
    // The container survives serialization without leaking into user projects.
    let reopened: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    assert_eq!(reopened.visible_projects().count(), user_projects);
    assert!(reopened.automation_project().is_some());
}

#[test]
fn agent_configuration_migrates_and_prevents_cross_agent_model_inheritance() {
    use crate::research::ResearchKind;
    let legacy: crate::research::ResearchConfig =
        serde_json::from_str(r#"{"models":["test/plan","","",""],"ego_path":"ego-browser"}"#)
            .unwrap();
    assert_eq!(legacy.default_agent, "OpenCode");
    assert!(legacy.agents.iter().all(Option::is_none));
    assert_eq!(
        legacy.output_language,
        crate::research::OutputLanguage::Auto
    );
    let mut store = Store::empty();
    store.set_default_model("test/global".into());
    store.set_research_config(legacy);
    assert_eq!(store.research_agent(ResearchKind::Goal), "OpenCode");
    store.research_config_mut().agents[2] = Some("Codex".into());
    assert_eq!(store.research_model(ResearchKind::Analyze), "");
    assert!(!store.valid_research_model(ResearchKind::Analyze));
    store.research_config_mut().models[2] = "fixture-codex".into();
    assert!(store.valid_research_model(ResearchKind::Analyze));
    let reopened: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    assert_eq!(reopened, store);
    store.research_config_mut().agents[2] = None;
    store.research_config_mut().models[2].clear();
    assert_eq!(store.research_model(ResearchKind::Analyze), "test/global");
}

#[test]
fn progress_count_tracks_tasks_instead_of_attempts() {
    let mut store = Store::mock();
    store.clear_runs();
    store.project_at_mut(0).unwrap().directory = "/tmp/test-project".into();
    for stage in Stage::ALL {
        if let Some(policy) = store.policy_mut(stage) {
            policy.agent = "OpenCode".into();
            policy.model = "test/model".into();
        }
    }
    store.set_stage(1, Stage::InProgress).unwrap();
    store.simulate_run(1).unwrap();
    let template = store.pop_run().unwrap();
    let mut next_run_id = 1_000;
    for index in 0..8 {
        let id = store
            .create_task(&format!("Step {index}"), 1, Stage::InProgress, None)
            .unwrap();
        let mut run = template.clone();
        run.id = next_run_id;
        next_run_id += 1;
        run.task_id = id;
        run.status = "Failed".into();
        store.push_run(run.clone());
        run.id = next_run_id;
        next_run_id += 1;
        run.status = if index == 7 { "Running" } else { "Succeeded" }.into();
        if index != 7 {
            run.output = "Saved result".into();
        }
        store.push_run(run);
    }
    assert_eq!(store.runs.len(), 16);
    assert_eq!(store.progress_result_task_count(), 8);
    let mut planning = template.clone();
    planning.id = next_run_id;
    next_run_id += 1;
    planning.research_kind = Some(crate::research::ResearchKind::Goal);
    store.push_run(planning);
    let mut planning = template.clone();
    planning.id = next_run_id;
    next_run_id += 1;
    planning.project_plan = Some(1);
    store.push_run(planning);
    assert_eq!(store.progress_result_task_count(), 8);

    // Retrying a task with a saved result must not count it twice.
    let mut retry = store.runs[1].clone();
    retry.id = next_run_id;
    next_run_id += 1;
    retry.status = "Running".into();
    retry.output.clear();
    store.push_run(retry);
    assert_eq!(store.progress_result_task_count(), 8);
    // A later failure supersedes an old running record, but keeps saved results.
    let mut failed = store.runs[15].clone();
    failed.id = next_run_id;
    next_run_id += 1;
    failed.status = "Failed".into();
    store.push_run(failed);
    assert_eq!(store.progress_result_task_count(), 7);
    let id = store.runs[1].task_id;
    store.task_mut(id).unwrap().archived = true;
    assert_eq!(store.progress_result_task_count(), 6);

    for status in ["Failed", "Blocked", "Interrupted", "Cancelled", "Succeeded"] {
        let mut run = template.clone();
        run.id = next_run_id;
        next_run_id += 1;
        run.status = status.into();
        store.push_run(run);
        assert_eq!(store.progress_result_task_count(), 6);
    }
    for status in ["Queued", "Running", "Recovering", "Cancelling"] {
        store.last_run_mut().unwrap().status = status.into();
        assert_eq!(store.progress_result_task_count(), 7);
    }
}
#[test]
fn explicit_topic_creation_never_leaves_an_intermediate_topic() {
    let mut store = Store::empty();
    let topic = store.create_topic(1, "Earnings").unwrap();
    let goal = store
        .create_research_goal_in_topic(
            "Intel earnings".into(),
            "Review financials".into(),
            1,
            Some(topic),
        )
        .unwrap();
    assert_eq!(store.topics.len(), 1);
    assert_eq!(store.task_topic(goal).unwrap().id, topic);
    store.set_parent(goal, None).unwrap();
    assert_eq!(store.topics.len(), 1);
    assert_eq!(store.task_topic(goal).unwrap().id, topic);
    assert!(
        store
            .create_research_goal_in_topic("Invalid".into(), "Scope".into(), 1, Some(999),)
            .is_err()
    );
    assert_eq!(store.tasks.len(), 1);
    assert_eq!(store.topics.len(), 1);
}

#[test]
fn placeholder_cleanup_preserves_referenced_topics_and_is_idempotent() {
    let mut store = Store::empty();
    let populated = store.create_topic(1, "待归类").unwrap();
    store
        .create_research_goal_in_topic("Legacy".into(), "Scope".into(), 1, Some(populated))
        .unwrap();
    let requested = store.create_topic(1, "未归类").unwrap();
    store
        .create_research_request(1, Some(requested), "Review earnings")
        .unwrap();
    let empty = store.create_topic(1, "待归类").unwrap();
    store.set_topic_archived(empty, true).unwrap();
    let named_empty = store.create_topic(1, "My next research").unwrap();
    let tasks = store.tasks.clone();
    store.normalize_topics();
    assert!(!store.topics.iter().any(|t| t.id == empty));
    for id in [populated, requested, named_empty] {
        assert!(store.topics.iter().any(|t| t.id == id));
    }
    assert_eq!(store.task_at_mut(0).unwrap().title, tasks[0].title);
    assert_eq!(store.task_at_mut(0).unwrap().topic_id, tasks[0].topic_id);
    let normalized = store.clone();
    store.normalize_topics();
    assert_eq!(store, normalized);
}

#[test]
fn topic_membership_is_required_and_inherited_by_research_steps() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let topic = store.create_topic(project, "  NVIDIA  ").unwrap();
    let goal = store
        .create_research_goal("Earnings".into(), "Review earnings".into(), project)
        .unwrap();
    let step = store
        .create_task("Evidence", project, Stage::InProgress, Some(goal))
        .unwrap();
    store.task_mut(step).unwrap().research = Some(crate::research::ResearchTask {
        requires_approval: false,
        kind: crate::research::ResearchKind::Collect,
        goal_id: goal,
        depends_on: vec![],
        space_name: String::new(),
        goal_execution: crate::research::GoalExecutionState::Idle,
    });
    assert_eq!(store.task_topic(goal).unwrap().name, "Earnings");
    let signature = store.research_signature(step);
    assert!(signature.is_some());
    store.set_goal_topic(goal, Some(topic)).unwrap();
    assert_eq!(store.task_topic(step).unwrap().name, "NVIDIA");
    assert_eq!(store.task(step).unwrap().topic_id, None);
    assert_eq!(store.research_signature(step), signature);
    assert!(store.set_goal_topic(step, Some(topic)).is_err());
    let ordinary = store
        .create_task("Ordinary", project, Stage::InProgress, None)
        .unwrap();
    assert!(store.set_goal_topic(ordinary, Some(topic)).is_err());
    assert!(store.set_goal_topic(goal, None).is_err());
    assert_eq!(store.task_topic(step).unwrap().id, topic);
}

#[test]
fn ordinary_descendants_inherit_topic_and_invalid_ancestry_terminates() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let topic = store.create_topic(project, "NVIDIA").unwrap();
    let goal = store
        .create_research_goal("Earnings".into(), "Review earnings".into(), project)
        .unwrap();
    store.set_goal_topic(goal, Some(topic)).unwrap();
    let child = store
        .create_task("Follow up", project, Stage::InProgress, Some(goal))
        .unwrap();
    let descendant = store
        .create_task("Read appendix", project, Stage::InProgress, Some(child))
        .unwrap();
    assert_eq!(store.task_topic(child).unwrap().id, topic);
    assert_eq!(store.task_topic(descendant).unwrap().id, topic);
    assert_eq!(store.task(descendant).unwrap().topic_id, None);
    store.set_topic_archived(topic, true).unwrap();
    assert!(store.task_topic(descendant).unwrap().archived);
    store.set_parent(child, None).unwrap();
    assert_eq!(store.task_topic(descendant).unwrap().name, "Follow up");
    // Older or externally edited workspaces must not hang on invalid ancestry.
    store.task_mut(child).unwrap().parent_id = Some(descendant);
    assert!(store.task_topic(descendant).is_none());
}

#[test]
fn topic_archive_preserves_work_and_allows_restore() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let topic = store.create_topic(project, "NVIDIA").unwrap();
    let goal = store
        .create_research_goal("Earnings".into(), "Review earnings".into(), project)
        .unwrap();
    store.set_goal_topic(goal, Some(topic)).unwrap();
    let tasks = store.tasks.clone();
    store.set_topic_archived(topic, true).unwrap();
    assert_eq!(store.tasks, tasks);
    assert!(store.task_topic(goal).unwrap().archived);
    let second = store
        .create_research_goal("Valuation".into(), "Review valuation".into(), project)
        .unwrap();
    assert!(store.set_goal_topic(second, Some(topic)).is_err());
    store.set_topic_archived(topic, false).unwrap();
    store.set_goal_topic(second, Some(topic)).unwrap();
    store.rename_topic(topic, "  AI chips  ").unwrap();
    assert_eq!(store.task_topic(goal).unwrap().name, "AI chips");
    assert!(store.rename_topic(topic, "  ").is_err());
}

#[test]
fn topic_membership_cannot_cross_projects_and_moves_to_named_destination_topic() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let mut other = store.project_at_mut(0).unwrap().clone();
    other.id = project + 1;
    store.push_project(other);
    let topic = store.create_topic(project, "NVIDIA").unwrap();
    let goal = store
        .create_research_goal("Earnings".into(), "Review earnings".into(), project)
        .unwrap();
    let foreign_topic = store.create_topic(project + 1, "Other").unwrap();
    assert!(store.set_goal_topic(goal, Some(foreign_topic)).is_err());
    assert!(store.set_goal_topic(goal, Some(999)).is_err());
    assert!(store.create_topic(999, "Unknown").is_err());
    assert!(store.create_topic(project, " ").is_err());
    store.set_goal_topic(goal, Some(topic)).unwrap();
    store.move_project(goal, project + 1).unwrap();
    assert_eq!(store.task_topic(goal).unwrap().project_id, project + 1);
    assert_eq!(store.task_topic(goal).unwrap().name, "Earnings");
    store.set_goal_topic(goal, Some(foreign_topic)).unwrap();
}

#[test]
fn legacy_task_properties_load_without_blocking_startup() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let task = store
        .create_task("Legacy task", project, Stage::InProgress, None)
        .unwrap();
    let mut legacy = serde_json::to_value(&store).unwrap();
    for value in legacy["tasks"].as_array_mut().unwrap() {
        if value["id"].as_u64() != Some(task) {
            continue;
        }
        let object = value.as_object_mut().unwrap();
        object.insert("stage".into(), serde_json::Value::from("Planned"));
        object.insert("priority".into(), serde_json::Value::from("Medium"));
        object.insert("cycle".into(), serde_json::Value::from("Q4"));
        object.insert("bucket".into(), serde_json::Value::from("Now"));
    }
    let loaded: Store = serde_json::from_value(legacy).unwrap();
    assert_eq!(loaded.task(task).unwrap().stage, Stage::InProgress);
}

#[test]
fn legacy_stage_values_load_across_tasks_runs_and_policies() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let task = store
        .create_task("Legacy task", project, Stage::InProgress, None)
        .unwrap();
    let mut legacy = serde_json::to_value(&store).unwrap();
    for value in legacy["tasks"].as_array_mut().unwrap() {
        value
            .as_object_mut()
            .unwrap()
            .insert("stage".into(), serde_json::Value::from("Planned"));
    }
    for value in legacy["runs"].as_array_mut().into_iter().flatten() {
        value
            .as_object_mut()
            .unwrap()
            .insert("stage".into(), serde_json::Value::from("Planned"));
    }
    for value in legacy["policies"].as_array_mut().unwrap() {
        value
            .as_object_mut()
            .unwrap()
            .insert("stage".into(), serde_json::Value::from("Planned"));
    }
    let loaded: Store = serde_json::from_value(legacy).unwrap();
    assert_eq!(loaded.task(task).unwrap().stage, Stage::InProgress);
    for policy in loaded.policies() {
        assert_eq!(policy.stage, Stage::InProgress);
    }
    for run in loaded.runs() {
        assert_eq!(run.stage, Stage::InProgress);
    }
}

#[test]
fn legacy_workspaces_load_without_topics_and_membership_roundtrips() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let goal = store
        .create_research_goal("Earnings".into(), "Review earnings".into(), project)
        .unwrap();
    let mut legacy = serde_json::to_value(&store).unwrap();
    legacy.as_object_mut().unwrap().remove("topics");
    for task in legacy["tasks"].as_array_mut().unwrap() {
        task.as_object_mut().unwrap().remove("topic_id");
    }
    let loaded: Store = serde_json::from_value(legacy).unwrap();
    assert!(loaded.topics.is_empty());
    assert_eq!(loaded.task(goal).unwrap().topic_id, None);
    let topic = store.create_topic(project, "NVIDIA").unwrap();
    store.set_goal_topic(goal, Some(topic)).unwrap();
    let loaded: Store = serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
    assert_eq!(loaded, store);
}

#[test]
fn legacy_topic_normalization_preserves_content_and_is_idempotent() {
    let mut store = Store::mock();
    let before: Vec<_> = store
        .tasks
        .iter()
        .map(|t| (t.id, t.title.clone(), t.description.clone(), t.stage))
        .collect();
    store.clear_topics();
    let ids: Vec<u64> = store.tasks().iter().map(|task| task.id).collect();
    for id in ids {
        store.task_mut(id).unwrap().topic_id = None;
    }
    store.normalize_topics();
    assert!(store.tasks.iter().all(|t| store.task_topic(t.id).is_some()));
    assert_eq!(
        before,
        store
            .tasks
            .iter()
            .map(|t| (t.id, t.title.clone(), t.description.clone(), t.stage))
            .collect::<Vec<_>>()
    );
    let normalized = store.clone();
    store.normalize_topics();
    assert_eq!(store, normalized);
}

#[test]
fn loaded_legacy_goals_gain_versioned_approval_without_permanent_exemption() {
    let mut store = Store::empty();
    let goal = store
        .create_research_goal("Legacy".into(), "Review earnings".into(), 1)
        .unwrap();
    let stage = store.task(goal).unwrap().stage;
    store.normalize_topics();
    assert!(
        store
            .task(goal)
            .unwrap()
            .research
            .as_ref()
            .unwrap()
            .requires_approval
    );
    assert_eq!(store.task(goal).unwrap().stage, stage);
    assert!(store.goal_execution_approved(goal));
    store.add_comment(goal, "Expand research scope").unwrap();
    store.normalize_topics();
    assert!(
        !store.goal_execution_approved(goal),
        "Repeated migration must not approve changes"
    );
    store.reconcile_goal_approvals();
    assert_eq!(store.task(goal).unwrap().stage, Stage::Backlog);
    store.task_mut(goal).unwrap().stage = Stage::InProgress;
    store.normalize_topics();
    assert!(
        !store.goal_execution_approved(goal),
        "Explicit missing current approval cannot be inferred from Todo"
    );
}

#[test]
fn missing_legacy_approval_field_migrates_once_but_explicit_null_does_not() {
    let mut store = Store::empty();
    let goal = store
        .create_research_goal("Legacy".into(), "Review earnings".into(), 1)
        .unwrap();
    store
        .task_mut(goal)
        .unwrap()
        .research
        .as_mut()
        .unwrap()
        .requires_approval = true;
    let mut value = serde_json::to_value(&store).unwrap();
    value["tasks"][0]
        .as_object_mut()
        .unwrap()
        .remove("approved_plan");
    let mut legacy: Store = serde_json::from_value(value).unwrap();
    legacy.normalize_topics();
    assert!(legacy.goal_execution_approved(goal));
    let mut current: Store = serde_json::from_value(serde_json::to_value(&store).unwrap()).unwrap();
    current.normalize_topics();
    assert!(!current.goal_execution_approved(goal));
}

#[test]
fn research_step_identifiers_include_goal_and_keep_previous_alias() {
    use crate::research::{ResearchKind, ResearchTask};
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let key = store.project_at_mut(0).unwrap().key.clone();
    let goal = store
        .create_task("Goal", project, Stage::InProgress, None)
        .unwrap();
    let step = store
        .create_task("Evidence", project, Stage::InProgress, Some(goal))
        .unwrap();
    store.task_mut(step).unwrap().research = Some(ResearchTask {
        requires_approval: false,
        kind: ResearchKind::Collect,
        goal_id: goal,
        depends_on: vec![],
        space_name: String::new(),
        goal_execution: crate::research::GoalExecutionState::Idle,
    });
    let task = store.task(step).unwrap();
    assert_eq!(store.identifier(task), format!("{key}-G{goal}-E{step}"));
    assert!(store.matches_query(task, &format!("{key}-E{step}")));
    assert!(store.matches_query(task, &format!("{key}-G{goal}")));
    assert!(!store.matches_query(task, &format!("-{key}-E{step}")));
}
#[test]
fn research_identifiers_distinguish_types_and_keep_legacy_search() {
    use crate::research::{ResearchKind, ResearchTask};
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let key = store.project_at_mut(0).unwrap().key.clone();
    let id = store
        .create_task("Example", project, Stage::Backlog, None)
        .unwrap();
    assert_eq!(
        store.identifier(store.task(id).unwrap()),
        format!("{key}-{id}")
    );
    for (kind, code) in [
        (ResearchKind::Goal, "G"),
        (ResearchKind::Collect, "E"),
        (ResearchKind::Analyze, "A"),
        (ResearchKind::Advise, "R"),
    ] {
        store.task_mut(id).unwrap().research = Some(ResearchTask {
            requires_approval: false,
            kind,
            goal_id: id,
            depends_on: vec![],
            space_name: String::new(),
            goal_execution: crate::research::GoalExecutionState::Idle,
        });
        let expected = format!("{key}-{code}{id}");
        assert_eq!(store.identifier(store.task(id).unwrap()), expected);
        let restored: Store =
            serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        let task = restored.task(id).unwrap();
        assert_eq!(restored.identifier(task), expected);
        assert!(restored.matches_query(task, &expected.to_lowercase()));
        assert!(restored.matches_query(task, &format!("{key}-{id}")));
        assert!(!restored.matches_query(task, &format!("-{key}-{id}")));
    }
}
#[test]
fn creation_time_is_persisted_and_legacy_tasks_stay_unknown() {
    let mut store = Store::empty();
    let project = store.project_at_mut(0).unwrap().id;
    let id = store
        .create_task("New task", project, Stage::InProgress, None)
        .unwrap();
    let task = store.task(id).unwrap();
    assert!(chrono::DateTime::parse_from_str(&task.created_at, "%Y-%m-%d %H:%M:%S %:z").is_ok());
    let mut value = serde_json::to_value(task).unwrap();
    let restored: Task = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(restored.created_at, task.created_at);
    value.as_object_mut().unwrap().remove("created_at");
    let legacy: Task = serde_json::from_value(value).unwrap();
    assert!(legacy.created_at.is_empty());
}
#[test]
fn new_workspace_has_no_demo_tasks_or_assumed_models() {
    let mut store = Store::empty();
    assert!(store.tasks.is_empty());
    assert!(store.runs.is_empty());
    assert!(store.default_model.is_empty());
    assert_eq!(store.next_id, 1);
    assert_eq!(store.project_at_mut(0).unwrap().name, "Workspace");
    assert!(store.project_at_mut(0).unwrap().directory.is_empty());
    assert!(store.policies.is_empty());
    assert_eq!(store.appearance, crate::appearance::Appearance::Light);
}
#[test]
fn ordinary_tasks_cannot_start_new_runs() {
    let store = Store::mock();
    assert!(store.prepare_run(1).is_err());
}
#[test]
fn research_execution_updates_stage_and_recovers_without_overriding_completion() {
    let mut store = Store::mock();
    store.simulate_run(1).unwrap();
    let id = store.runs[0].id;
    let original = store.task(1).unwrap().stage;
    store.run_at_mut(0).unwrap().research_kind = Some(crate::research::ResearchKind::Collect);
    store.run_at_mut(0).unwrap().status = "Running".into();
    store.mark_research_running(id);
    assert_eq!(store.task(1).unwrap().stage, Stage::InProgress);
    store.recover_interrupted_runs();
    assert_eq!(store.task(1).unwrap().stage, original);
    store.mark_research_running(id);
    store.set_stage(1, Stage::Done).unwrap();
    store.restore_research_stage(id);
    assert_eq!(store.task(1).unwrap().stage, Stage::Done);
    store.mark_research_running(id);
    store.set_stage(1, Stage::Cancelled).unwrap();
    store.restore_research_stage(id);
    assert_eq!(store.task(1).unwrap().stage, Stage::Cancelled);
}
#[test]
fn restart_marks_unfinished_runs_interrupted_without_restarting_them() {
    let mut store = Store::mock();
    store.simulate_run(1).unwrap();
    store.run_at_mut(0).unwrap().status = "Running".into();
    store.recover_interrupted_runs();
    assert_eq!(store.runs[0].status, "Interrupted");
    assert!(store.runs[0].ended_at.is_some());
    let recovered = store.clone();
    store.recover_interrupted_runs();
    assert_eq!(store, recovered);
}
#[test]
fn moving_project_keeps_descendants_together_and_detaches_root() {
    let mut store = Store::mock();
    store.move_project(1, 2).unwrap();
    for id in [1, 2, 3, 4, 5] {
        assert_eq!(store.task(id).unwrap().project_id, 2);
    }
    assert_eq!(store.task(2).unwrap().parent_id, Some(1));
    store.move_project(2, 1).unwrap();
    assert_eq!(store.task(2).unwrap().parent_id, None);
    assert_eq!(store.task(1).unwrap().project_id, 2);
}
#[test]
fn rejected_project_move_does_not_mutate_workspace() {
    let mut store = Store::mock();
    let before = store.clone();
    assert!(store.move_project(1, 999).is_err());
    assert_eq!(store, before);
    store.archive(1).unwrap();
    let before = store.clone();
    assert!(store.move_project(1, 2).is_err());
    assert_eq!(store, before);
}
#[test]
fn same_stage_transition_has_no_activity_or_run_side_effect() {
    let mut store = Store::mock();
    let before = store.clone();
    store.set_stage(1, store.task(1).unwrap().stage).unwrap();
    assert_eq!(store, before);
}
#[test]
fn create_trims_title_and_rejects_invalid_input_without_consuming_id() {
    let mut store = Store::mock();
    let next = store.next_id;
    assert!(store.create_task("  ", 1, Stage::Backlog, None).is_err());
    assert!(store.create_task("Task", 99, Stage::Backlog, None).is_err());
    assert_eq!(store.next_id, next);
    let id = store
        .create_task("  新任务  ", 1, Stage::InProgress, None)
        .unwrap();
    assert_eq!(store.task(id).unwrap().title, "新任务");
}
#[test]
fn parent_changes_reject_cycles_and_cross_project_relationships() {
    let mut store = Store::mock();
    assert!(store.set_parent(1, Some(2)).is_err());
    assert!(store.set_parent(1, Some(1)).is_err());
    assert!(store.set_parent(1, Some(16)).is_err());
    assert_eq!(store.task(1).unwrap().parent_id, None);
    store.set_parent(2, None).unwrap();
    assert_eq!(store.task(2).unwrap().parent_id, None);
}
#[test]
fn changing_stage_records_one_event_and_never_launches_agent() {
    let mut store = Store::mock();
    for stage in Stage::ALL {
        if let Some(policy) = store.policy_mut(stage) {
            policy.auto_start = true;
        }
    }
    let before = store.task(5).unwrap().activity.len();
    store.task_mut(5).unwrap().stage = Stage::Backlog;
    let stage = store.task(5).unwrap().stage;
    store.set_stage(5, stage).unwrap();
    store.set_stage(5, Stage::InProgress).unwrap();
    assert_eq!(store.task(5).unwrap().activity.len(), before + 1);
    assert!(store.runs.is_empty());
    assert!(matches_query(store.task(5).unwrap(), "status:in-progress"));
}
#[test]
fn query_combines_fields_quotes_aliases_and_exclusion() {
    let store = Store::mock();
    let task = store.task(5).unwrap();
    assert!(matches_query(
        task,
        "status:in-progress label:bug Preserve Chinese IME"
    ));
    assert!(!matches_query(task, "status:done -label:bug"));
    assert!(matches_query(
        store.task(1).unwrap(),
        "status:\"in progress\""
    ));
    assert!(store.matches_query(task, "TM-5"));
    assert!(!store.matches_query(task, "AG-5"));
}
#[test]
fn blank_comment_is_rejected_and_comment_is_trimmed() {
    let mut store = Store::mock();
    assert!(store.add_comment(5, " \n ").is_err());
    store.add_comment(5, "  已验证中文输入  ").unwrap();
    assert_eq!(store.task(5).unwrap().comments[0].body, "已验证中文输入");
}
#[test]
fn archive_is_recoverable_and_blocks_stage_changes() {
    let mut store = Store::mock();
    let original = store.task(1).unwrap().title.clone();
    store.archive(1).unwrap();
    assert_eq!(store.task(1).unwrap().title, original);
    assert!(store.task(1).unwrap().archived);
    assert!(store.set_stage(1, Stage::Done).is_err());
    assert!(store.simulate_run(1).is_err());
}
#[test]
fn simulated_run_snapshots_policy_without_changing_stage() {
    let mut store = Store::mock();
    let stage = store.task(1).unwrap().stage;
    store.simulate_run(1).unwrap();
    let before = store.runs[0].clone();
    store.policy_mut(stage).unwrap().model = "another-model".into();
    assert_eq!(store.runs[0], before);
    assert_eq!(store.task(1).unwrap().stage, stage);
    assert_eq!(store.runs[0].status, "Simulated");
    assert!(
        store.runs[0]
            .logs
            .iter()
            .all(|line| line.starts_with("[simulation]"))
    );
    assert!(store.simulate_run(15).is_err());
}
#[test]
fn workspace_round_trip_preserves_tasks_policies_and_history() {
    let mut store = Store::mock();
    store.add_comment(5, "Checked").unwrap();
    store.set_stage(5, Stage::Review).unwrap();
    store.simulate_run(5).unwrap();
    let json = serde_json::to_string(&store).unwrap();
    let restored: Store = serde_json::from_str(&json).unwrap();
    assert_eq!(store, restored);
    assert_eq!(restored.next_id, 23);
}

#[test]
fn clean_load_requires_a_fresh_store() {
    // A populated store is rejected even after its dirty markers were drained.
    let mut populated = Store::mock();
    populated.simulate_run(1).unwrap();
    populated.drain_tracked_changes().unwrap();
    let (populated, error) = populated
        .with_loaded_tracked(Vec::new(), Vec::new(), Vec::new())
        .expect_err("populated stores must not be reset as a load");
    assert!(error.contains("fresh empty store"), "{error}");
    assert_eq!(
        populated.runs().len(),
        1,
        "rejected load preserves ownership"
    );

    // Tombstones left by clearing are still tracked intent and must block a load.
    let mut cleared = Store::mock();
    cleared.simulate_run(1).unwrap();
    cleared.drain_tracked_changes().unwrap();
    cleared.clear_runs();
    assert!(
        cleared
            .with_loaded_tracked(Vec::new(), Vec::new(), Vec::new())
            .is_err(),
        "cleared-but-dirty stores must not be reset as a load"
    );

    // A truly fresh builder loads cleanly with no pending tracked changes.
    let loaded = Store::empty()
        .with_loaded_tracked(Vec::new(), Vec::new(), Vec::new())
        .expect("fresh store loads");
    assert!(!loaded.has_tracked_changes());
    assert!(loaded.runs().is_empty());
}

#[test]
fn every_persistent_scalar_and_collection_emits_typed_changes() {
    use crate::persistence_journal::{EntityChange, EntityKey, MetadataDelta};
    let mut store = Store::empty();
    store.clear_all_tracking();
    assert!(!store.has_tracked_changes());

    store.set_next_id(42);
    store.set_run_id_floor(50_001);
    store.set_default_model("provider/model".into());
    store.set_opencode_path("/bin/opencode".into());
    store.set_active_model_profile(Some("review".into()));
    store.set_max_concurrent_runs(7);
    store.set_max_concurrent_automations(8);
    store.set_appearance(crate::appearance::Appearance::Dark);
    store.set_last_active_project(Some(1));
    store.set_automation_schema_version(9);
    store.research_config_mut().ego_path = "ego".into();
    store.report_publishing_mut().branch = "main".into();
    store.push_model_profile(crate::model_profiles::ModelProfile {
        name: "review".into(),
        default_agent: "OpenCode".into(),
        fallback_agent: "OpenCode".into(),
        fallback_model: String::new(),
        default_model: "provider/model".into(),
        agents: Default::default(),
        models: Default::default(),
    });
    store.push_publication(crate::report_publish::Publication {
        path_prefix: String::new(),
        id: "pub".into(),
        topic: 1,
        fingerprint: String::new(),
        config: Default::default(),
        title: String::new(),
        markdown: String::new(),
        status: "Pending".into(),
        commit: None,
        message: String::new(),
    });

    let deltas = store.pending_metadata_deltas();
    let fields: Vec<&str> = deltas.iter().map(MetadataDelta::field).collect();
    for expected in [
        "next_id",
        "run_id_floor",
        "default_model",
        "opencode_path",
        "active_model_profile",
        "max_concurrent_runs",
        "max_concurrent_automations",
        "appearance",
        "last_active_project",
        "automation_schema_version",
        "research_config",
        "report_publishing",
        "model_profiles",
        "publications",
    ] {
        assert!(fields.contains(&expected), "missing {expected}: {fields:?}");
    }

    let topic = store.create_topic(1, "Tracked topic").unwrap();
    let task = store
        .create_task_in_topic("Tracked task", 1, Stage::InProgress, None, Some(topic))
        .unwrap();
    store.task_mut(task).unwrap().title = "Changed".into();
    store.push_project(Project {
        id: 2,
        name: "Second".into(),
        key: "P2".into(),
        directory: String::new(),
        research_brief: String::new(),
        kind: ProjectKind::User,
    });
    store.push_request(crate::request_planning::ResearchRequest {
        id: 7,
        project_id: 1,
        topic_id: Some(topic),
        automation_id: None,
        expected_result: None,
        revision: 1,
        provisional_topic_name: None,
        input: "Request".into(),
        submitted_at: String::new(),
        planning_run_id: None,
        goal_ids: Vec::new(),
        brief: None,
        understanding_required: false,
        understanding: None,
        understanding_confirmed: false,
        understanding_feedback: String::new(),
        understanding_source_signature: String::new(),
        understanding_turns: Vec::new(),
        understanding_draft: String::new(),
        attachments: Vec::new(),
    });
    store.remove_project(2);

    let changes = store.pending_entity_changes().unwrap();
    assert!(changes.contains(&EntityChange::Upsert(
        crate::persistence_journal::EntityPayload::Task(store.task(task).unwrap().clone())
    )));
    assert!(changes.contains(&EntityChange::Upsert(
        crate::persistence_journal::EntityPayload::Topic(store.topic(topic).unwrap().clone())
    )));
    assert!(changes.contains(&EntityChange::Upsert(
        crate::persistence_journal::EntityPayload::ResearchRequest(
            store.research_requests()[0].clone()
        )
    )));
    assert!(changes.contains(&EntityChange::Delete(EntityKey::Project(2))));
    assert!(matches!(
        store
            .pending_entity_changes()
            .unwrap()
            .iter()
            .find(|change| { matches!(change, EntityChange::Delete(EntityKey::Project(_))) }),
        Some(_)
    ));
}

#[test]
fn acknowledgement_retires_only_the_drained_generation() {
    let mut store = Store::mock();
    store.clear_all_tracking();
    store.set_default_model("first".into());
    let drained = store.drain_store_delta().unwrap();
    assert_eq!(drained.metadata.len(), 1);
    store.retire_store_delta(&drained);
    assert!(!store.has_tracked_changes());

    store.set_default_model("second".into());
    let stale = store.drain_store_delta().unwrap();
    store.set_default_model("third".into());
    store.retire_store_delta(&stale);
    assert!(
        store.has_tracked_changes(),
        "a newer write must survive an older acknowledgement"
    );
    let current = store.drain_store_delta().unwrap();
    store.retire_store_delta(&current);
    assert!(!store.has_tracked_changes());
}

#[test]
fn same_identity_edit_after_drain_survives_an_older_ack() {
    use crate::persistence_journal::{EntityChange, EntityPayload};
    let mut store = Store::empty();
    store.clear_all_tracking();
    let topic = store.create_topic(1, "Topic").unwrap();
    let task = store
        .create_task_in_topic("First title", 1, Stage::InProgress, None, Some(topic))
        .unwrap();
    let receipt = store.drain_store_delta().unwrap();
    // Same id, edited after the group was drained but before it is acked.
    store.task_mut(task).unwrap().title = "Second title".into();
    store.retire_store_delta(&receipt);
    assert!(store.has_tracked_changes());
    let changes = store.pending_entity_changes().unwrap();
    assert!(changes.iter().any(|change| matches!(
        change,
        EntityChange::Upsert(EntityPayload::Task(value))
            if value.id == task && value.title == "Second title"
    )));

    let current = store.drain_store_delta().unwrap();
    store.retire_store_delta(&current);
    assert!(!store.has_tracked_changes());
}

#[test]
fn stale_scalar_receipt_cannot_clear_a_new_generation() {
    let mut store = Store::empty();
    store.clear_all_tracking();
    store.set_default_model("first".into());
    let first = store.drain_store_delta().unwrap();
    store.retire_store_delta(&first);
    assert!(!store.has_tracked_changes());

    store.set_default_model("second".into());
    store.retire_store_delta(&first);
    assert!(
        store.has_tracked_changes(),
        "a retired receipt must not match a later generation after ABA"
    );
    store.retire_store_delta(&first);
    assert!(store.has_tracked_changes());
}

#[test]
fn stale_list_receipt_and_out_of_order_ack_are_safe() {
    let mut store = Store::empty();
    store.clear_all_tracking();
    store.push_publication(crate::report_publish::Publication {
        path_prefix: String::new(),
        id: "a".into(),
        topic: 1,
        fingerprint: String::new(),
        config: Default::default(),
        title: String::new(),
        markdown: String::new(),
        status: "Pending".into(),
        commit: None,
        message: String::new(),
    });
    let first = store.drain_store_delta().unwrap();
    store.retire_store_delta(&first);
    store.push_publication(crate::report_publish::Publication {
        path_prefix: String::new(),
        id: "b".into(),
        topic: 1,
        fingerprint: String::new(),
        config: Default::default(),
        title: String::new(),
        markdown: String::new(),
        status: "Pending".into(),
        commit: None,
        message: String::new(),
    });
    let second = store.drain_store_delta().unwrap();
    // Out-of-order: older ack after newer drain, then newer ack.
    store.retire_store_delta(&first);
    assert!(store.has_tracked_changes());
    store.retire_store_delta(&second);
    assert!(!store.has_tracked_changes());
    // Duplicate ack of a retired generation is harmless.
    store.retire_store_delta(&first);
    assert!(!store.has_tracked_changes());
}

#[test]
fn unchanged_setter_is_not_dirty() {
    let mut store = Store::empty();
    store.clear_all_tracking();
    store.set_max_concurrent_runs(store.max_concurrent_runs());
    store.set_appearance(store.appearance());
    store.set_default_model(store.default_model().clone());
    assert!(!store.has_tracked_changes());
    assert!(store.pending_metadata_deltas().is_empty());
}

#[test]
fn run_floor_survives_json_round_trip() {
    let mut store = Store::empty();
    store.set_run_id_floor(50_001);
    store.clear_all_tracking();
    let json = serde_json::to_string(&store).unwrap();
    let restored: Store = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.run_id_floor(), 50_001);
    assert!(!restored.has_tracked_changes());
}

#[test]
fn run_storage_projection_retains_only_runtime_needed_prompts() {
    use crate::research::ResearchKind;

    let mut store = Store::mock();
    store.simulate_run(1).unwrap();
    let mut run = store.pop_run().unwrap();
    run.prompt = "full agent prompt".into();

    for (status, kind, retains) in [
        ("Succeeded", Some(ResearchKind::Analyze), false),
        ("Succeeded", Some(ResearchKind::Collect), false),
        ("Succeeded", Some(ResearchKind::Goal), false),
        ("Succeeded", Some(ResearchKind::Advise), true),
        ("Succeeded", None, false),
        ("Failed", Some(ResearchKind::Analyze), true),
        ("Interrupted", Some(ResearchKind::Collect), true),
        ("Queued", Some(ResearchKind::Goal), true),
        ("Running", Some(ResearchKind::Advise), true),
        ("Cancelled", Some(ResearchKind::Collect), false),
        ("Stale", Some(ResearchKind::Analyze), false),
        ("Blocked", Some(ResearchKind::Collect), false),
        ("Simulated", Some(ResearchKind::Advise), false),
        ("Pending", Some(ResearchKind::Analyze), true),
    ] {
        run.status = status.into();
        run.research_kind = kind;
        assert_eq!(run.retains_prompt(), retains, "{status} {kind:?}");
        let stored = run.storage_value().unwrap();
        assert_eq!(
            stored["prompt"],
            if retains {
                serde_json::json!("full agent prompt")
            } else {
                serde_json::json!("")
            },
            "{status} {kind:?}"
        );
    }

    for (attempt, plan, retains) in [
        (0, None, true),
        (2, None, true),
        (3, None, false),
        (0, Some(7), false),
    ] {
        run.status = "Failed".into();
        run.research_kind = Some(ResearchKind::Analyze);
        run.auto_retry_attempt = attempt;
        run.project_plan = plan;
        assert_eq!(run.retains_prompt(), retains, "Failed attempt {attempt}");
    }
}

#[test]
fn superseded_failed_runs_drop_their_prompts() {
    use crate::research::ResearchKind;

    let mut store = Store::mock();
    store.simulate_run(1).unwrap();
    let mut failed = store.pop_run().unwrap();
    failed.status = "Failed".into();
    failed.research_kind = Some(ResearchKind::Analyze);
    failed.prompt = "failed prompt".into();
    store.push_run(failed.clone());
    assert_eq!(store.runs()[0].prompt, "failed prompt");

    let mut retry = failed.clone();
    retry.id += 1;
    retry.status = "Queued".into();
    retry.auto_retry_attempt = 1;
    store.push_run(retry.clone());

    assert_eq!(store.runs()[0].prompt, "");
    assert_eq!(store.runs()[1].prompt, retry.prompt);
}

#[test]
fn storage_projection_keeps_only_the_latest_retryable_failed_prompt() {
    use crate::research::ResearchKind;

    let mut store = Store::mock();
    store.simulate_run(1).unwrap();
    let mut first = store.pop_run().unwrap();
    first.id = 10;
    first.status = "Failed".into();
    first.research_kind = Some(ResearchKind::Analyze);
    first.prompt = "first failure".into();
    let mut second = first.clone();
    second.id = 11;
    second.prompt = "second failure".into();
    store.push_run(first);
    store.push_run(second);

    // Rebuild the superseded prompt to prove the projection also guards stores
    // loaded from older databases or remote merges.
    store.run_mut(10).unwrap().prompt = "first failure".into();
    let projected = store.storage_projection();
    let prompt = |id: u64| {
        projected
            .runs()
            .iter()
            .find(|run| run.id == id)
            .map(|run| run.prompt.clone())
            .unwrap()
    };
    assert_eq!(prompt(10), "");
    assert_eq!(prompt(11), "second failure");

    store.run_mut(11).unwrap().auto_retry_attempt = 3;
    let projected = store.storage_projection();
    assert!(projected.runs().iter().all(|run| run.prompt.is_empty()));
}

#[test]
fn remote_id_allocator_produces_disjoint_monotonic_js_safe_ids_across_devices() {
    const JS_MAX_SAFE_INT: u64 = (1u64 << 53) - 1;
    let mut store_a = Store::empty();
    store_a.set_next_id(420);
    store_a.set_run_id_floor(500);
    store_a.set_remote_device_id(1, REMOTE_ID_EPOCH_MS);

    let mut store_b = Store::empty();
    store_b.set_next_id(420);
    store_b.set_run_id_floor(500);
    store_b.set_remote_device_id(2, REMOTE_ID_EPOCH_MS);

    let mut ids_a = Vec::new();
    let mut ids_b = Vec::new();
    for i in 0..25 {
        let ta = store_a
            .create_task(format!("A-{i}"), 1, Stage::Backlog, None)
            .unwrap();
        let tb = store_b
            .create_task(format!("B-{i}"), 1, Stage::Backlog, None)
            .unwrap();
        let ra = store_a.allocate_run_id().unwrap();
        let rb = store_b.allocate_run_id().unwrap();
        let oa = store_a.next_occurrence_id().unwrap();
        let ob = store_b.next_occurrence_id().unwrap();
        ids_a.extend([ta, ra, oa]);
        ids_b.extend([tb, rb, ob]);
    }

    for &id in ids_a.iter().chain(ids_b.iter()) {
        assert!(id > 500, "remote id {id} must exceed migrated floor");
        assert!(
            id <= JS_MAX_SAFE_INT,
            "remote id {id} exceeds 53-bit JS safe int"
        );
    }
    for window in ids_a.windows(2) {
        assert!(window[0] < window[1], "device A ids must strictly increase");
    }
    for window in ids_b.windows(2) {
        assert!(window[0] < window[1], "device B ids must strictly increase");
    }
    let set_a: std::collections::BTreeSet<u64> = ids_a.iter().copied().collect();
    let set_b: std::collections::BTreeSet<u64> = ids_b.iter().copied().collect();
    assert!(
        set_a.is_disjoint(&set_b),
        "device A and B ids must never collide"
    );

    // Reinitializing the same device_id seeds above previously minted IDs.
    let highest_a = *ids_a.last().unwrap();
    let mut restarted_a = Store::empty();
    restarted_a.push_task(Task {
        id: highest_a,
        created_at: String::new(),
        automation_id: None,
        title: "Existing".into(),
        description: String::new(),
        project_id: 1,
        topic_id: None,
        approved_plan: None,
        stage: Stage::Backlog,
        labels: Vec::new(),
        due_date: String::new(),
        parent_id: None,
        comments: Vec::new(),
        activity: Vec::new(),
        archived: false,
        attachments: Vec::new(),
        research: None,
    });
    restarted_a.set_remote_device_id(1, REMOTE_ID_EPOCH_MS);
    let next_a = restarted_a
        .create_task("After restart", 1, Stage::Backlog, None)
        .unwrap();
    assert!(next_a > highest_a);
}

#[test]
fn normalize_topics_keeps_topicless_quick_automation_tasks() {
    let mut store = Store::empty();
    let project = store.projects()[0].id;
    let id = store
        .create_root_task_without_topic("Quick check", project, Stage::InProgress)
        .unwrap();
    store.task_mut(id).unwrap().automation_id = Some(99);
    store.clear_all_tracking();
    store.normalize_topics();
    assert!(store.topics().is_empty());
    assert_eq!(store.task(id).unwrap().topic_id, None);
    assert!(!store.has_tracked_changes());
}

fn hybrid_fixture_stores() -> (Store, Store) {
    use crate::automation::{
        AutomationDefinition, AutomationOccurrence, AutomationOccurrenceSnapshot, AutomationPolicy,
        AutomationShape, DefinitionStatus, OccurrenceStatus, TimeWindow, TriggerSource,
    };
    use crate::automation_execution::build_template;
    use crate::automation_schedule::{Schedule, ScheduleSpec};

    let mut remote = Store::empty();
    let user_proj = remote.projects()[0].id;
    let user_topic = 101;
    remote.push_topic(Topic {
        id: user_topic,
        project_id: user_proj,
        name: "Ordinary Research".into(),
        archived: false,
        replanned_from: None,
        automation_id: None,
    });
    let user_task = remote
        .create_task_in_topic(
            "User Goal",
            user_proj,
            Stage::InProgress,
            None,
            Some(user_topic),
        )
        .unwrap();
    let user_req = ResearchRequest {
        id: 201,
        project_id: user_proj,
        topic_id: Some(user_topic),
        automation_id: None,
        expected_result: None,
        revision: 1,
        provisional_topic_name: None,
        input: "Research question".into(),
        submitted_at: "2026-12-01T00:00:00Z".into(),
        planning_run_id: None,
        goal_ids: vec![user_task],
        brief: None,
        understanding_required: false,
        understanding: None,
        understanding_confirmed: true,
        understanding_feedback: String::new(),
        understanding_source_signature: String::new(),
        understanding_turns: Vec::new(),
        understanding_draft: String::new(),
        attachments: Vec::new(),
    };
    remote.push_request(user_req);
    remote.push_run(AgentRun {
        automation_occurrence_id: None,
        planning_owner: None,
        deadline_at: None,
        auto_retry_attempt: 0,
        retry_not_before: None,
        project_plan: None,
        id: 301,
        task_title: "User Goal".into(),
        directory: "/tmp/research".into(),
        prompt: "p".into(),
        started_at: "2026-12-01T00:00:00Z".into(),
        queued_at: String::new(),
        workspace_source: None,
        ended_at: None,
        session_id: None,
        exit_code: None,
        task_id: user_task,
        agent: "opencode".into(),
        model: "m".into(),
        stage: Stage::InProgress,
        status: "Running".into(),
        logs: Vec::new(),
        output: String::new(),
        attachments: Vec::new(),
        research_kind: Some(crate::research::ResearchKind::Collect),
        sources: Vec::new(),
        input_signature: String::new(),
    });
    remote.push_publication(crate::report_publish::Publication {
        id: "pub-remote".into(),
        topic: user_topic,
        fingerprint: "fp-r".into(),
        config: Default::default(),
        title: "Remote report".into(),
        markdown: "# Remote".into(),
        status: "Online".into(),
        commit: None,
        message: String::new(),
        path_prefix: String::new(),
    });
    remote.replace_notification_jobs(vec![crate::notification::NotificationJob {
        id: "job-remote".into(),
        topic: user_topic,
        occurrence: None,
        status: "pending".into(),
        title: "Remote job".into(),
        summary: String::new(),
        fingerprint: "fp-r".into(),
        url: String::new(),
        destination: String::new(),
        attempts: 0,
        sent_chunks: 0,
        last_error: String::new(),
        created_at: 100,
        updated_at: 100,
    }]);
    remote.set_default_model("remote-model".into());
    remote.set_max_concurrent_runs(4);
    let remote = remote.into_durably_saved();

    let mut local = Store::empty_without_default_project();
    let auto_proj = 500;
    local.push_project(Project {
        id: auto_proj,
        name: "Automations".into(),
        key: "AUTO500".into(),
        directory: "/tmp/automations".into(),
        research_brief: String::new(),
        kind: ProjectKind::Automation,
    });
    let auto_topic = 501;
    local.push_topic(Topic {
        id: auto_topic,
        project_id: auto_proj,
        name: "Auto Topic".into(),
        archived: false,
        replanned_from: None,
        automation_id: Some(600),
    });
    let template = build_template("Check feed", "Summary").unwrap();
    local.push_automation(AutomationDefinition {
        id: 600,
        version: 1,
        project_id: auto_proj,
        shape: AutomationShape::Research,
        name: "Local Feed".into(),
        objective: "Check feed".into(),
        expected_result: "Summary".into(),
        schedule: Schedule {
            spec: ScheduleSpec::Daily { hour: 9, minute: 0 },
            timezone: "UTC".into(),
        },
        status: DefinitionStatus::Enabled,
        template: Some(template.clone()),
        plan_binding: None,
        approval: None,
        policy: AutomationPolicy::default(),
        cursor: None,
        anchor: None,
        consecutive_failures: 0,
        attention_reason: None,
        created_at: 100,
        updated_at: 100,
    });
    let auto_task = 502;
    local.push_task(Task {
        id: auto_task,
        created_at: String::new(),
        title: "Auto Goal".into(),
        description: String::new(),
        project_id: auto_proj,
        topic_id: Some(auto_topic),
        parent_id: None,
        stage: Stage::InProgress,
        labels: Vec::new(),
        due_date: String::new(),
        comments: Vec::new(),
        attachments: Vec::new(),
        activity: Vec::new(),
        research: None,
        approved_plan: None,
        archived: false,
        automation_id: Some(600),
    });
    let auto_req = ResearchRequest {
        id: 503,
        project_id: auto_proj,
        topic_id: Some(auto_topic),
        automation_id: Some(600),
        expected_result: None,
        revision: 1,
        provisional_topic_name: None,
        input: "Plan feed".into(),
        submitted_at: "2026-12-01T00:00:00Z".into(),
        planning_run_id: None,
        goal_ids: vec![auto_task],
        brief: None,
        understanding_required: false,
        understanding: None,
        understanding_confirmed: true,
        understanding_feedback: String::new(),
        understanding_source_signature: String::new(),
        understanding_turns: Vec::new(),
        understanding_draft: String::new(),
        attachments: Vec::new(),
    };
    local.push_request(auto_req);
    local.push_occurrence(AutomationOccurrence {
        id: 504,
        automation_id: 600,
        definition_version: 1,
        source: TriggerSource::Scheduled,
        trigger_key: "scheduled:600:100".into(),
        scheduled_for: Some(100),
        requested_at: None,
        actual_started_at: Some(100),
        timezone: "UTC".into(),
        reference_time: 100,
        data_window: TimeWindow::unresolved("test"),
        snapshot: AutomationOccurrenceSnapshot {
            objective: "Check feed".into(),
            expected_result: "Summary".into(),
            shape: Some(AutomationShape::Research),
            template,
            models: std::array::from_fn(|_| "m".to_string()),
            agents: Default::default(),
            materials: Vec::new(),
            policy: AutomationPolicy::default(),
            approval_version: 1,
            approval_signature: "sig".into(),
        },
        status: OccurrenceStatus::Running,
        reason: None,
        research_goal_id: Some(auto_task),
        research_goal_ids: vec![auto_task],
        research_topic_id: Some(auto_topic),
        run_ids: vec![505],
        final_run_id: None,
        unread: true,
        skipped_count: 0,
        skipped_from: None,
        skipped_to: None,
        created_at: 100,
        deadline_at: None,
        retry_requested_at: None,
    });
    local.push_run(AgentRun {
        automation_occurrence_id: Some(504),
        planning_owner: None,
        deadline_at: None,
        auto_retry_attempt: 0,
        retry_not_before: None,
        project_plan: None,
        id: 505,
        task_title: "Auto Goal".into(),
        directory: "/tmp/automations".into(),
        prompt: "p".into(),
        started_at: "2026-12-01T00:00:00Z".into(),
        queued_at: String::new(),
        workspace_source: None,
        ended_at: None,
        session_id: None,
        exit_code: None,
        task_id: auto_task,
        agent: "opencode".into(),
        model: "m".into(),
        stage: Stage::InProgress,
        status: "Running".into(),
        logs: Vec::new(),
        output: String::new(),
        attachments: Vec::new(),
        research_kind: Some(crate::research::ResearchKind::Collect),
        sources: Vec::new(),
        input_signature: String::new(),
    });
    local.mark_lazy_body(505);
    local.push_publication(crate::report_publish::Publication {
        id: "pub-local".into(),
        topic: auto_topic,
        fingerprint: "fp-l".into(),
        config: Default::default(),
        title: "Local report".into(),
        markdown: "# Local".into(),
        status: "Online".into(),
        commit: None,
        message: String::new(),
        path_prefix: String::new(),
    });
    local.replace_notification_jobs(vec![crate::notification::NotificationJob {
        id: "job-local".into(),
        topic: auto_topic,
        occurrence: Some(504),
        status: "pending".into(),
        title: "Local job".into(),
        summary: String::new(),
        fingerprint: "fp-l".into(),
        url: String::new(),
        destination: String::new(),
        attempts: 0,
        sent_chunks: 0,
        last_error: String::new(),
        created_at: 100,
        updated_at: 100,
    }]);
    local.set_max_concurrent_automations(5);
    local.set_default_model("stale-local-model".into());
    local.set_next_id(999);
    (remote, local.into_durably_saved())
}

#[test]
fn hybrid_partition_extract_merge_and_scoped_recovery() {
    let (remote, local) = hybrid_fixture_stores();
    let merged = Store::merge_local_automations(remote, &local).unwrap();
    assert!(!merged.has_tracked_changes());
    assert_eq!(merged.default_model(), "remote-model");
    assert_eq!(merged.max_concurrent_runs(), 4);
    assert_eq!(merged.max_concurrent_automations(), 5);
    assert_eq!(merged.next_id(), 999);
    assert_eq!(merged.projects().len(), 2);
    assert_eq!(merged.topics().len(), 2);
    assert_eq!(merged.research_requests().len(), 2);
    assert_eq!(merged.tasks().len(), 2);
    assert_eq!(merged.runs().len(), 2);
    assert_eq!(merged.automations().len(), 1);
    assert_eq!(merged.all_occurrences().len(), 1);
    assert_eq!(merged.publications().len(), 2);
    assert_eq!(merged.notification_jobs().len(), 2);
    assert!(merged.run_body_is_lazy(505));

    // Automation-scoped recovery interrupts only local automation runs and
    // leaves remote ordinary research runs untouched.
    let mut recovering = merged.clone();
    recovering.recover_interrupted_automation_runs();
    assert_eq!(
        recovering
            .runs()
            .iter()
            .find(|r| r.id == 301)
            .unwrap()
            .status,
        "Running"
    );
    assert_eq!(
        recovering
            .runs()
            .iter()
            .find(|r| r.id == 505)
            .unwrap()
            .status,
        "Interrupted"
    );

    // Round-trip extraction and stripping keep both sides disjoint and clean.
    let extracted = merged.extract_automation_store();
    assert_eq!(extracted.projects().len(), 1);
    assert_eq!(extracted.projects()[0].id, 500);
    assert_eq!(extracted.runs().len(), 1);
    assert_eq!(extracted.runs()[0].id, 505);
    assert!(extracted.run_body_is_lazy(505));

    let mut stripped = merged.clone();
    stripped.strip_automation_data();
    assert!(!stripped.has_tracked_changes());
    assert_eq!(stripped.projects().len(), 1);
    assert_eq!(stripped.projects()[0].kind, ProjectKind::User);
    assert_eq!(stripped.runs().len(), 1);
    assert_eq!(stripped.runs()[0].id, 301);
    assert!(stripped.automations().is_empty());
    assert!(stripped.all_occurrences().is_empty());
    assert!(!stripped.run_body_is_lazy(505));
}

#[test]
fn merge_local_automations_rejects_id_collisions() {
    let (mut remote, local) = hybrid_fixture_stores();
    // Inject a colliding task ID (502) into remote ordinary research.
    remote.push_task(Task {
        id: 502,
        created_at: String::new(),
        title: "Colliding research task".into(),
        description: String::new(),
        project_id: remote.projects()[0].id,
        topic_id: Some(101),
        parent_id: None,
        stage: Stage::Backlog,
        labels: Vec::new(),
        due_date: String::new(),
        comments: Vec::new(),
        attachments: Vec::new(),
        activity: Vec::new(),
        research: None,
        approved_plan: None,
        archived: false,
        automation_id: None,
    });
    let err = Store::merge_local_automations(remote.into_durably_saved(), &local).unwrap_err();
    assert!(err.contains("task #502"), "unexpected error: {err}");
}

#[cfg(test)]
mod activity_time_tests {
    use super::*;

    #[test]
    fn events_record_seconds_and_survive_serialization() {
        let event = activity_event("Todo → In progress");
        let (_, time) = event.rsplit_once(" · ").unwrap();
        chrono::DateTime::parse_from_str(time, "%Y-%m-%d %H:%M:%S %:z").unwrap();
        let saved = serde_json::to_string(&event).unwrap();
        let restored: String = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            activity_display(&restored, ""),
            format!(
                "Todo → In progress · {}",
                crate::time_display::timestamp(time)
            )
        );
    }

    #[test]
    fn legacy_events_do_not_invent_times() {
        let time = "2026-10-29 20:07:14 +08:00";
        assert_eq!(
            activity_display("Task created · Just now", time),
            format!("Task created · {}", crate::time_display::timestamp(time))
        );
        assert_eq!(
            activity_display("Task created · Just now", ""),
            "Task created · Time not recorded"
        );
        assert_eq!(
            activity_display("Task details updated · just now", time),
            "Task details updated · Time not recorded"
        );
        assert_eq!(
            activity_display("Todo → Done · Just now", time),
            "Todo → Done · Time not recorded"
        );
    }
}
