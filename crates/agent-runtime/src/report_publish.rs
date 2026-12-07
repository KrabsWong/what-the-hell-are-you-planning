//! Durable Topic publication snapshots. Publishing never changes research status.

/// Validate a publication configuration against GitHub and the public site origin.
pub fn validate_config(config: &PublishingConfig) -> Result<(), String> {
    crate::report_git::validate(&config.repository, &config.branch)?;
    let host = config
        .base_url
        .strip_prefix("https://")
        .ok_or("The public site URL must use HTTPS.")?;
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
        || !host.contains('.')
    {
        return Err("Enter an HTTPS site origin, without a path, credentials or query.".into());
    }
    Ok(())
}
use planning_core::domain::Store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io::Read, sync::mpsc};

pub use planning_core::report_publish::{Publication, PublishingConfig};

pub enum PublishEvent {
    Progress(String, Option<String>),
    Complete(PublishOutcome),
}
pub struct PublishOutcome {
    pub commit: Option<String>,
    pub page: Option<PageCheck>,
    pub error: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum PageCheck {
    Online,
    Awaiting(String),
    AccessError(String),
}

pub fn classify_page(curl_code: Option<i32>, output: &[u8], marker: &str) -> PageCheck {
    let synced = planning_core::i18n::tr_string("Report pushed to GitHub successfully.");
    if curl_code != Some(0) {
        let reason: &str = match curl_code {
            Some(5) => "Could not resolve the proxy",
            Some(6) => "Could not resolve the site hostname",
            Some(7) => "Could not connect to the site",
            Some(28) => "Page check timed out after 15 seconds",
            Some(35) => "TLS connection failed",
            Some(60) => "Site TLS certificate verification failed",
            Some(63) => "Page exceeds the 10 MB verification limit",
            _ => "Page request failed",
        };
        let reason = planning_core::i18n::tr_string(reason);
        let code = curl_code
            .map(|value| value.to_string())
            .unwrap_or_else(|| planning_core::i18n::tr_string("terminated"));
        return PageCheck::AccessError(format!(
            "{synced} {reason} (curl {code}). Check the site or network, then use Check status; no new push is needed."
        ));
    }
    let output = String::from_utf8_lossy(output);
    let Some((body, code)) = output.rsplit_once('\n') else {
        return PageCheck::AccessError(format!(
            "{synced} Page check returned no HTTP status. Use Check status to retry."
        ));
    };
    let code = code.trim().parse::<u16>().unwrap_or(0);
    match code {
        200..=299 if body.contains(marker) => PageCheck::Online,
        200..=299 => PageCheck::Awaiting(format!(
            "{synced} HTTP {code}: the page is reachable but does not yet contain this report version. Wait for deployment/cache refresh, then use Check status."
        )),
        404 | 423 => PageCheck::Awaiting(format!(
            "{synced} HTTP {code}: the report page is not available yet. Check EdgeOne deployment, then use Check status."
        )),
        _ => {
            let detail = if code == 545 {
                planning_core::i18n::tr_string(" EdgeOne reports an edge function execution error.")
            } else {
                String::new()
            };
            PageCheck::AccessError(format!(
                "{synced} Public page returned HTTP {code}.{detail} Check the hosting service, then use Check status; no new push is needed."
            ))
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PublicationAction {
    Publish(bool),
    Retry(String),
    Verify(String),
    Open(String),
}
impl PublicationAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Publish(false) => "Publish report",
            Self::Publish(true) => "Publish update",
            Self::Retry(_) => "Publish update",
            Self::Verify(_) => "Check status",
            Self::Open(_) => "View report",
        }
    }
    pub fn help(&self) -> &'static str {
        match self {
            Self::Publish(_) => "Publish the current final reports to GitHub",
            Self::Retry(_) => "Publish the saved snapshot again to update the report URL",
            Self::Verify(_) => "Check the public page only; does not commit or push to GitHub",
            Self::Open(_) => "Open the published report",
        }
    }
}
pub fn publication_action(publication: Option<&Publication>, changed: bool) -> PublicationAction {
    let Some(p) = publication else {
        return PublicationAction::Publish(false);
    };
    if changed {
        return PublicationAction::Publish(true);
    }
    if p.status == "Online" {
        PublicationAction::Open(p.url())
    } else if p.commit.is_some() {
        PublicationAction::Verify(p.id.clone())
    } else {
        PublicationAction::Retry(p.id.clone())
    }
}

pub fn fingerprint(config: &PublishingConfig, title: &str, markdown: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(
                &config.repository,
                &config.branch,
                &config.base_url,
                title,
                markdown
            ))
            .unwrap()
        )
    )
}
/// A Topic has one permanent public URL. The first successfully pushed
/// publication owns it; earlier builds also created one record per content
/// version, so older duplicates are treated as history rather than as new
/// canonical URLs.
pub fn current_publication_index(publications: &[Publication], topic: u64) -> Option<usize> {
    let mut first = None;
    for (index, publication) in publications.iter().enumerate() {
        if publication.topic != topic {
            continue;
        }
        if publication.commit.is_some() {
            return Some(index);
        }
        first.get_or_insert(index);
    }
    first
}

/// New reports are grouped by origin: ordinary research under `research/`,
/// research automation periods under `automations/<id>/<occurrence>/`. Legacy
/// publications keep their empty prefix and therefore their permanent root URL.
pub fn publication_path_prefix(store: &Store, topic: u64) -> String {
    let Some(automation_id) = store.topic(topic).and_then(|topic| topic.automation_id) else {
        return "research".into();
    };
    let occurrence_id = store
        .all_occurrences()
        .iter()
        .find(|occurrence| occurrence.research_topic_id == Some(topic))
        .map(|occurrence| occurrence.id);
    match occurrence_id {
        Some(occurrence_id) => format!("automations/{automation_id}/{occurrence_id}"),
        None => format!("automations/{automation_id}"),
    }
}

pub fn claim_publication(
    store: &mut Store,
    topic: u64,
    config: PublishingConfig,
    title: String,
    markdown: String,
    fingerprint: String,
) -> Result<String, String> {
    let Some(index) = current_publication_index(store.publications(), topic) else {
        let id = random_id()?;
        let path_prefix = publication_path_prefix(store, topic);
        store.push_publication(Publication {
            id: id.clone(),
            topic,
            fingerprint,
            config,
            title,
            markdown,
            status: "Pending".into(),
            commit: None,
            message: String::new(),
            path_prefix,
        });
        return Ok(id);
    };
    let mut publication = store.publications()[index].clone();
    let id = publication.id.clone();
    store.remove_publication(&id);
    // The URL is now permanent, so extra records for the same Topic are no
    // longer separate public versions. Their pages remain in Git history.
    store.retain_publications(|p| p.topic != topic);
    if publication.fingerprint != fingerprint {
        publication.fingerprint = fingerprint;
        publication.config = config;
        publication.title = title;
        publication.markdown = markdown;
        publication.status = "Pending".into();
        publication.commit = None;
        publication.message.clear();
    }
    let id = publication.id.clone();
    store.push_publication(publication);
    Ok(id)
}
pub fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| "Could not generate a secure report ID.")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
pub fn publish(
    root: std::path::PathBuf,
    publication: Publication,
    tx: &mpsc::Sender<PublishEvent>,
) -> PublishOutcome {
    let _ = tx.send(PublishEvent::Progress("Generating HTML".into(), None));
    let marker = format!("<!-- report-version:{} -->", publication.fingerprint);
    let html = format!(
        "{}\n{marker}",
        crate::report_html::render(
            &publication.title,
            &publication.markdown,
            &crate::report_html::ReportLabels::localized(),
        )
    );
    let files = vec![(
        format!("{}/index.html", publication.remote_dir()),
        html.into_bytes(),
    )];
    let commit = match crate::report_git::publish(
        &root,
        &publication.config.repository,
        &publication.config.branch,
        &files,
        &publication.config.base_url,
        |stage| {
            let _ = tx.send(PublishEvent::Progress(stage.into(), None));
        },
    ) {
        Ok(commit) => commit,
        Err(error) => {
            return PublishOutcome {
                commit: None,
                page: None,
                error: Some(error),
            };
        }
    };
    let _ = tx.send(PublishEvent::Progress(
        "Pushed · verifying live page".into(),
        Some(commit.clone()),
    ));
    verify_page(&publication, commit)
}

pub fn verify_page(publication: &Publication, commit: String) -> PublishOutcome {
    let marker = format!("<!-- report-version:{} -->", publication.fingerprint);
    // Keep HTTP status separate from the body: an error page must never verify a report.
    for attempt in 0..6 {
        let page = match std::process::Command::new("curl")
            .args([
                "--silent",
                "--show-error",
                "--location",
                "--max-redirs",
                "5",
                "--max-time",
                "15",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-filesize",
                "10000000",
                "--write-out",
                "\n%{http_code}",
                &publication.url(),
            ])
            .output()
        {
            Ok(output) => classify_page(output.status.code(), &output.stdout, &marker),
            Err(error) => PageCheck::AccessError(format!(
                "Report pushed to GitHub successfully. Could not start the page checker ({:?}). Use Check status to retry; no new push is needed.",
                error.kind()
            )),
        };
        // Deployment can take time; actual access errors should be visible immediately.
        if !matches!(page, PageCheck::Awaiting(_)) || attempt == 5 {
            return PublishOutcome {
                commit: Some(commit),
                page: Some(page),
                error: None,
            };
        }
        std::thread::sleep(std::time::Duration::from_secs(10));
    }
    unreachable!()
}

#[cfg(test)]
pub fn claim_publication_in_vec(
    publications: &mut Vec<Publication>,
    topic: u64,
    config: PublishingConfig,
    title: String,
    markdown: String,
    fingerprint: String,
) -> Result<String, String> {
    let mut store = Store::empty();
    for publication in publications.drain(..) {
        store.push_publication(publication);
    }
    let result = claim_publication(&mut store, topic, config, title, markdown, fingerprint);
    *publications = store.publications().to_vec();
    result
}

#[cfg(test)]
mod tests {
    use super::{PublishingConfig, fingerprint, validate_config};
    use planning_core::domain::{Stage, Store};
    #[test]
    pub fn page_checks_distinguish_deployment_from_access_errors() {
        use super::{PageCheck, classify_page};
        let marker = "<!-- report-version:snapshot -->";
        assert_eq!(
            classify_page(Some(0), format!("{marker}\n200").as_bytes(), marker),
            PageCheck::Online
        );
        assert!(
            matches!(classify_page(Some(0), b"older report\n200", marker), PageCheck::Awaiting(message) if message.contains("HTTP 200") && message.contains("version"))
        );
        for code in [404, 423] {
            assert!(
                matches!(classify_page(Some(0), format!("not ready\n{code}").as_bytes(), marker), PageCheck::Awaiting(message) if message.contains(&format!("HTTP {code}")))
            );
        }
        for code in [403, 500, 545] {
            assert!(
                matches!(classify_page(Some(0), format!("{marker} private error details\n{code}").as_bytes(), marker), PageCheck::AccessError(message) if message.contains(&format!("HTTP {code}")) && message.contains("GitHub successfully") && !message.contains("private error details"))
            );
        }
        for (code, reason) in [(6, "hostname"), (28, "timed out"), (60, "certificate")] {
            assert!(
                matches!(classify_page(Some(code), format!("{marker}\n200").as_bytes(), marker), PageCheck::AccessError(message) if message.contains(reason) && message.contains(&format!("curl {code}")))
            );
        }
    }
    #[test]
    pub fn deployment_presentation_keeps_push_success_and_specific_error_visible() {
        use super::{Publication, PublicationAction, publication_action};
        let mut p = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "snapshot".into(),
            config: Default::default(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "Report".into(),
            status: "Pushed · awaiting deployment".into(),
            commit: Some("commit".into()),
            message: String::new(),
        };
        assert!(p.presentation().0.contains("GitHub synced"));
        assert!(p.presentation().1.contains("pushed to GitHub successfully"));
        p.status = "Pushed · site access error".into();
        p.message =
            "Report pushed to GitHub successfully. HTTP 545: EdgeOne execution error.".into();
        assert!(p.presentation().0.contains("site access error"));
        assert_eq!(p.presentation().1, p.message);
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Verify(p.id.clone())
        );
        p.status = "Pushed · verifying live page".into();
        p.message.clear();
        assert!(p.presentation().0.contains("checking page"));
        assert!(p.presentation().1.contains("no new push"));
    }
    #[test]
    pub fn header_action_matches_publication_state_and_current_content() {
        use super::{Publication, PublicationAction, publication_action};
        let mut p = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "snapshot".into(),
            config: Default::default(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "Report".into(),
            status: "Failed".into(),
            commit: None,
            message: String::new(),
        };
        assert_eq!(
            publication_action(None, false),
            PublicationAction::Publish(false)
        );
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Retry(p.id.clone())
        );
        p.status = "Pushed · awaiting deployment".into();
        p.commit = Some("commit".into());
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Verify(p.id.clone())
        );
        p.status = "Online".into();
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Open(p.url())
        );
        assert_eq!(
            publication_action(Some(&p), true),
            PublicationAction::Publish(true)
        );
        p.status = "Failed".into();
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Verify(p.id.clone())
        );
    }
    #[test]
    pub fn new_content_overwrites_the_topic_url_instead_of_creating_a_new_one() {
        use super::{Publication, current_publication_index};
        let config = PublishingConfig::default();
        let first = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "first".into(),
            config: config.clone(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "First report".into(),
            status: "Online".into(),
            commit: Some("first-commit".into()),
            message: String::new(),
        };
        let mut stale = first.clone();
        stale.id = "b".repeat(32);
        stale.fingerprint = "second".into();
        stale.markdown = "Second report".into();
        let mut other_topic = first.clone();
        other_topic.id = "c".repeat(32);
        other_topic.topic = 2;
        let mut publications = vec![first.clone(), stale, other_topic];

        let id = super::claim_publication_in_vec(
            &mut publications,
            1,
            config.clone(),
            "Topic".into(),
            "Third report".into(),
            "third".into(),
        )
        .unwrap();
        assert_eq!(id, first.id);
        let current = publications.iter().find(|p| p.topic == 1).unwrap();
        assert_eq!(current.id, first.id);
        assert_eq!(current.markdown, "Third report");
        assert_eq!(current.fingerprint, "third");
        assert_eq!(current.status, "Pending");
        assert_eq!(current.commit, None);
        // Duplicate records from the old per-version URL behavior are removed;
        // other Topics keep their own publication.
        assert_eq!(publications.iter().filter(|p| p.topic == 1).count(), 1);
        assert_eq!(publications.iter().filter(|p| p.topic == 2).count(), 1);
        assert_eq!(
            current_publication_index(&publications, 1),
            Some(publications.len() - 1)
        );

        // Republishing the identical snapshot keeps the URL and its live state.
        let mut same = current.clone();
        same.status = "Online".into();
        same.commit = Some("third-commit".into());
        *publications.last_mut().unwrap() = same;
        let id = super::claim_publication_in_vec(
            &mut publications,
            1,
            config,
            "Topic".into(),
            "Third report".into(),
            "third".into(),
        )
        .unwrap();
        assert_eq!(id, first.id);
        assert_eq!(publications.last().unwrap().status, "Online");
        assert_eq!(
            publications.last().unwrap().commit.as_deref(),
            Some("third-commit")
        );
    }

    #[test]
    pub fn an_unpushed_earlier_record_does_not_steal_the_shared_url() {
        use super::{Publication, current_publication_index};
        let config = PublishingConfig::default();
        let failed = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "failed".into(),
            config: config.clone(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "Never pushed".into(),
            status: "Failed".into(),
            commit: None,
            message: String::new(),
        };
        let mut pushed = failed.clone();
        pushed.id = "b".repeat(32);
        pushed.status = "Online".into();
        pushed.commit = Some("commit".into());
        let mut publications = vec![failed.clone(), pushed.clone()];
        assert_eq!(current_publication_index(&publications, 1), Some(1));
        let id = super::claim_publication_in_vec(
            &mut publications,
            1,
            config,
            "Topic".into(),
            "Updated".into(),
            "updated".into(),
        )
        .unwrap();
        assert_eq!(id, pushed.id);
        assert_eq!(publications.len(), 1);
        assert_ne!(publications[0].id, failed.id);
    }
    #[test]
    pub fn settings_reject_credentials_and_non_github_remotes() {
        for repository in [
            "https://token@github.com/a/b",
            "https://evil.com/a/b",
            "git@github.com:a/../b",
            "https://github.com/a/b?token=x",
        ] {
            assert!(
                validate_config(&PublishingConfig {
                    repository: repository.into(),
                    ..Default::default()
                })
                .is_err()
            );
        }
        assert!(
            validate_config(&PublishingConfig {
                repository: "git@github.com:owner/reports.git".into(),
                ..Default::default()
            })
            .is_ok()
        );
    }
    #[test]
    pub fn snapshot_identity_tracks_content_and_destination_not_toggle() {
        let mut config = PublishingConfig::default();
        let original = fingerprint(&config, "Title", "Report");
        config.automatic = true;
        assert_eq!(original, fingerprint(&config, "Title", "Report"));
        config.branch = "publish".into();
        assert_ne!(original, fingerprint(&config, "Title", "Report"));
        assert_ne!(
            original,
            fingerprint(&PublishingConfig::default(), "Title", "Updated report")
        );
    }
    #[test]
    pub fn empty_or_pending_topics_cannot_publish() {
        let mut store = Store::empty();
        let topic = store.create_topic(1, "Topic").unwrap();
        assert!(store.topic_share_content(topic).is_none());
        store
            .create_research_goal_in_topic("Goal".into(), "Brief".into(), 1, Some(topic))
            .unwrap();
        assert!(store.topic_share_content(topic).is_none());
    }

    #[test]
    pub fn only_current_complete_topic_reports_are_shared_and_snapshots_persist() {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory = "/tmp".into();
        store.set_default_model("test/model".into());
        let topic = store.create_topic(1, "Research").unwrap();
        let goal = store
            .create_research_goal_in_topic("Goal".into(), "Scope".into(), 1, Some(topic))
            .unwrap();
        let ids = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Evidence","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analysis","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#).unwrap();
        for id in &ids {
            let mut run = store.prepare_run(*id).unwrap();
            run.status = "Succeeded".into();
            run.output = if *id == ids[2] {
                "Public final report"
            } else {
                "PRIVATE_WORKING_NOTES"
            }
            .into();
            store.push_run(run);
            store.task_mut(*id).unwrap().stage = Stage::Done;
        }
        store.sync_goal_progress(goal);
        let (title, markdown) = store.topic_share_content(topic).unwrap();
        assert!(markdown.contains("Public final report"));
        assert!(!markdown.contains("PRIVATE_WORKING_NOTES"));
        let bodies: Vec<_> = store
            .runs()
            .iter()
            .map(|run| (run.id, run.output.clone()))
            .collect();
        for (run_id, _) in &bodies {
            store.run_mut(*run_id).unwrap().output.clear();
        }
        for (run_id, _) in &bodies {
            store.mark_lazy_body(*run_id);
        }
        assert!(store.topic_publication_blocker(topic).is_none());
        assert_eq!(
            store.topic_publication_result_run_ids(topic).len(),
            bodies.len()
        );
        assert!(store.topic_share_content(topic).is_none());
        for (run_id, body) in bodies {
            assert!(store.hydrate_run_body(run_id, body));
        }
        assert!(store.topic_share_content(topic).is_some());
        store.task_mut(ids[2]).unwrap().stage = Stage::InProgress;
        store.last_run_mut().unwrap().status = "Running".into();
        assert_eq!(store.task(goal).unwrap().stage, Stage::Done);
        let blocker = store.topic_publication_blocker(topic).unwrap();
        assert!(blocker.contains("Wait for the research step"));
        assert!(blocker.contains("Current status: In progress"));
        store.task_mut(ids[2]).unwrap().stage = Stage::Done;
        store.last_run_mut().unwrap().status = "Succeeded".into();
        let config = PublishingConfig::default();
        store.push_publication(super::Publication {
            id: "a".repeat(32),
            topic,
            path_prefix: String::new(),
            fingerprint: fingerprint(&config, &title, &markdown),
            config,
            title,
            markdown,
            status: "Interrupted".into(),
            commit: None,
            message: "Retry".into(),
        });
        let restored: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        assert_eq!(restored.publications(), store.publications());
        store
            .task_mut(ids[0])
            .unwrap()
            .description
            .push_str(" Changed evidence");
        assert!(store.topic_share_content(topic).is_none());
        assert!(restored.topic_share_content(topic).is_some());
        let mut store = restored;
        store
            .create_research_goal_in_topic(
                "Unfinished second goal".into(),
                "Scope".into(),
                1,
                Some(topic),
            )
            .unwrap();
        assert!(store.topic_share_content(topic).is_none());
    }

    #[test]
    pub fn publication_urls_and_paths_follow_the_namespace_prefix() {
        use super::Publication;
        let mut publication = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "snapshot".into(),
            config: PublishingConfig::default(),
            title: "Topic".into(),
            markdown: "Report".into(),
            status: "Pending".into(),
            commit: None,
            message: String::new(),
            path_prefix: String::new(),
        };
        assert_eq!(publication.remote_dir(), publication.id);
        assert_eq!(
            publication.url(),
            format!("https://report.krabs.wang/{}/", publication.id)
        );
        publication.path_prefix = "research".into();
        assert_eq!(
            publication.remote_dir(),
            format!("research/{}", publication.id)
        );
        assert_eq!(
            publication.url(),
            format!("https://report.krabs.wang/research/{}/", publication.id)
        );
        publication.path_prefix = "automations/7/12".into();
        assert_eq!(
            publication.remote_dir(),
            format!("automations/7/12/{}", publication.id)
        );
        assert_eq!(
            publication.url(),
            format!(
                "https://report.krabs.wang/automations/7/12/{}/",
                publication.id
            )
        );
    }

    #[test]
    pub fn new_publications_are_grouped_by_origin_and_legacy_ones_keep_their_root() {
        use super::{claim_publication, fingerprint};
        let config = PublishingConfig::default();
        let mut store = Store::empty();
        let topic = store.create_topic(1, "Topic").unwrap();
        let title = "Topic".to_string();
        let markdown = "Report".to_string();
        let snapshot = fingerprint(&config, &title, &markdown);
        claim_publication(
            &mut store,
            topic,
            config.clone(),
            title.clone(),
            markdown.clone(),
            snapshot.clone(),
        )
        .unwrap();
        assert_eq!(store.publications()[0].path_prefix, "research");

        let next = fingerprint(&config, &title, &"Updated".to_string());
        claim_publication(
            &mut store,
            topic,
            config.clone(),
            title,
            "Updated".into(),
            next,
        )
        .unwrap();
        assert_eq!(store.publications()[0].path_prefix, "research");
        assert_eq!(
            store.publications()[0].url(),
            format!(
                "https://report.krabs.wang/research/{}/",
                store.publications()[0].id
            )
        );

        let automation_topic = store.create_topic(1, "Automation").unwrap();
        store.topic_mut(automation_topic).unwrap().automation_id = Some(42);
        claim_publication(
            &mut store,
            automation_topic,
            config,
            "Automation".into(),
            "Report".into(),
            "automation-snapshot".into(),
        )
        .unwrap();
        let automation = store
            .publications()
            .iter()
            .find(|p| p.topic == automation_topic)
            .unwrap();
        assert_eq!(automation.path_prefix, "automations/42");
        assert_eq!(
            automation.remote_dir(),
            format!("automations/42/{}", automation.id)
        );
    }
}
