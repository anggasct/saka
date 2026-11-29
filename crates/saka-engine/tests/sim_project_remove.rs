#![allow(clippy::unwrap_used, reason = "tests fail loudly on a broken setup")]

use saka_core::rejection::Rejection;
use saka_core::vocab::{
    CheckId, DiagnosticStatus, EnvironmentState, InboxState, SpecDraftState, SpecState,
    WorkItemState,
};
use saka_engine::webhooks::WebhookOutcome;
use saka_engine::{AddProject, CheckConfig, DiagnosticFilter, EngineError};
use saka_ports::{WebhookDelivery, WebhookTarget};
use saka_store::inbox::InboxFilter;
use saka_store::list::Page;
use saka_testkit::{DOCS_REPO, Layout, SHOP_REPO, Sim, SimConfig, repo_entry, saka_toml};

const STEPS: usize = 5_000;

fn polling() -> SimConfig {
    SimConfig {
        config_poll_secs: 300,
        ..SimConfig::default()
    }
}

fn single_repo_layout(name: &str) -> Layout {
    Layout {
        saka_toml: saka_toml(name, &[repo_entry("shop", SHOP_REPO, "")]),
        ..Layout::default()
    }
}

#[test]
fn remove_refuses_active_work_then_cancels_tasks_drafts_and_dismisses_inbox() {
    let mut sim = Sim::multi_repo(polling(), &single_repo_layout("shop"));
    sim.approve();
    assert!(sim.run_until(STEPS, |s| {
        s.task(1).item.state == WorkItemState::InStage
    }));
    let draft = sim
        .create_draft("docs/specs/later.md", "Plan the migration", &[])
        .unwrap();
    let engine = sim.engine();
    let cause = engine.cause("operator:local");

    let refused = engine
        .remove_project(sim.project_id, "client finished", false, &cause, None)
        .unwrap_err();
    match refused {
        EngineError::Rejected(Rejection::ProjectHasActiveTasks { tasks, drafts }) => {
            assert!(!tasks.as_array().unwrap().is_empty());
            assert_eq!(drafts.as_array().unwrap().len(), 1);
            assert_eq!(drafts[0]["spec_draft_id"], draft.draft.id.0.to_string());
        }
        other => panic!("expected ProjectHasActiveTasks, got {other:?}"),
    }
    assert!(!sim.project().project.is_removed());

    let removed = engine
        .remove_project(sim.project_id, "client finished", true, &cause, None)
        .unwrap();
    assert!(removed.project.is_removed());
    assert_eq!(
        removed.project.removed_reason.as_deref(),
        Some("client finished")
    );
    assert_eq!(
        removed.project.removed_by.as_deref(),
        Some("operator:local")
    );
    assert_eq!(sim.events_of("workspace.project.removed").len(), 1);
    assert!(
        sim.all_tasks()
            .iter()
            .all(|t| t.item.state == WorkItemState::Cancelled)
    );
    assert_eq!(
        sim.draft(draft.draft.id).draft.state,
        SpecDraftState::Cancelled
    );

    let open_inbox = engine
        .inbox(
            &InboxFilter {
                project: Some(sim.project_id),
                kind: None,
                closed: false,
                ..Default::default()
            },
            &Page {
                after: None,
                limit: 50,
            },
        )
        .unwrap();
    assert!(open_inbox.items.is_empty());

    let again = engine
        .remove_project(sim.project_id, "duplicate", false, &cause, None)
        .unwrap_err();
    assert!(matches!(
        again,
        EngineError::Rejected(Rejection::ProjectRemoved)
    ));

    assert!(sim.run_until(STEPS, |s| {
        s.all_tasks().iter().all(|t| {
            t.environment
                .as_ref()
                .is_none_or(|e| e.state == EnvironmentState::TornDown)
        })
    }));
}

#[test]
fn removed_project_stops_reconciler_webhooks_and_doctor_failures() {
    let sim = Sim::multi_repo(polling(), &single_repo_layout("shop"));
    sim.world.put_doc("docs/saka.toml", b"not = [toml");
    let _ = sim.reload();
    assert!(sim.project().project.config_error.is_some());

    let engine = sim.engine();
    let cause = engine.cause("operator:local");
    let unapproved = sim.register(
        "docs/specs/unapproved.md",
        "# Unapproved\n\n## Acceptance Criteria\n- AC-01: works\n\n## Steps\n| Step | Title | AC |\n|---|---|---|\n| S1 | One | AC-01 |\n",
    );
    engine
        .remove_project(sim.project_id, "retired", true, &cause, None)
        .unwrap();
    assert_eq!(sim.spec_of(unapproved.spec_id).state, SpecState::Withdrawn);

    let open_inbox = engine
        .inbox(
            &InboxFilter {
                project: Some(sim.project_id),
                kind: None,
                closed: false,
                ..Default::default()
            },
            &Page {
                after: None,
                limit: 50,
            },
        )
        .unwrap();
    assert!(open_inbox.items.is_empty());
    let closed_inbox = engine
        .inbox(
            &InboxFilter {
                project: Some(sim.project_id),
                kind: None,
                closed: true,
                ..Default::default()
            },
            &Page {
                after: None,
                limit: 50,
            },
        )
        .unwrap();
    assert!(
        closed_inbox
            .items
            .iter()
            .all(|i| i.state == InboxState::Dismissed)
    );

    let jobs_before: i64 = engine
        .store()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM job WHERE project_id = ?1",
                [sim.project_id.0.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    sim.clock.advance(400_000);
    engine.reconcile().unwrap();
    let jobs_after: i64 = engine
        .store()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM job WHERE project_id = ?1",
                [sim.project_id.0.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(jobs_before, jobs_after);

    let delivery = WebhookDelivery {
        delivery_id: "d-removed-1".into(),
        event: "pull_request".into(),
        action: Some("opened".into()),
        repo_full_name: Some(SHOP_REPO.into()),
        targets: vec![WebhookTarget::Intake, WebhookTarget::IssueIntake],
    };
    let accepted = engine.accept_webhook("github", &delivery).unwrap();
    assert_eq!(accepted.outcome, WebhookOutcome::Ignored);
    assert_eq!(accepted.change_requests, 0);

    let all_report = sim
        .block_on(engine.diagnostics(&DiagnosticFilter::default(), "0.1.0-test"))
        .unwrap();
    assert!(
        !all_report
            .checks
            .iter()
            .any(|c| c.subject.id == sim.project_id.0.to_string())
    );

    let targeted = sim
        .block_on(engine.diagnostics(
            &DiagnosticFilter {
                project_id: Some(sim.project_id),
                checks: Some([CheckId::ProjectConfig].into()),
                ..DiagnosticFilter::default()
            },
            "0.1.0-test",
        ))
        .unwrap();
    let cfg = targeted
        .checks
        .iter()
        .find(|c| c.id == CheckId::ProjectConfig)
        .unwrap();
    assert_eq!(cfg.finding.status, DiagnosticStatus::Skip);
    assert_eq!(cfg.finding.code, "project_removed");
    assert_eq!(targeted.summary.fail, 0);
}

#[test]
fn re_registering_restores_same_project_id_and_resumes_polling_and_doctor() {
    let mut sim = Sim::multi_repo(polling(), &single_repo_layout("shop"));
    sim.approve();
    assert!(sim.run_to_shipped(STEPS));
    let original_id = sim.project_id;
    let task_count_before = sim.all_tasks().len();

    let engine = sim.engine();
    let cause = engine.cause("operator:local");
    engine
        .remove_project(original_id, "paused", false, &cause, None)
        .unwrap();

    let fresh_toml = saka_toml("shop-restored", &[repo_entry("shop", SHOP_REPO, "")]);
    sim.world.put_doc("docs/saka.toml", fresh_toml.as_bytes());
    let checked = sim
        .block_on(engine.check_project_config(
            &CheckConfig {
                workspace_url: format!("https://github.com/{DOCS_REPO}"),
                project_path: "docs".into(),
                base_branch: None,
                content: fresh_toml,
            },
            &cause,
            None,
        ))
        .unwrap();
    assert!(checked.project.is_none());

    let restored = sim
        .block_on(engine.add_project(
            &AddProject {
                workspace_url: format!("https://github.com/{DOCS_REPO}"),
                project_path: "docs".into(),
                base_branch: None,
            },
            &cause,
            None,
        ))
        .unwrap();
    assert_eq!(restored.project.id, original_id);
    assert!(!restored.project.is_removed());
    assert_eq!(restored.project.name, "shop-restored");
    assert_eq!(restored.project.removed_at, None);
    assert_eq!(restored.project.removed_reason, None);
    assert_eq!(restored.project.removed_by, None);
    assert_eq!(sim.events_of("workspace.project.restored").len(), 1);
    assert_eq!(sim.all_tasks().len(), task_count_before);

    sim.clock.advance(400_000);
    engine.reconcile().unwrap();
    let reload_jobs: i64 = engine
        .store()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM job WHERE project_id = ?1 AND kind = 'workspace.reload_config'",
                [original_id.0.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(reload_jobs >= 1);

    let report = sim
        .block_on(engine.diagnostics(
            &DiagnosticFilter {
                project_id: Some(original_id),
                checks: Some([CheckId::ProjectConfig].into()),
                ..DiagnosticFilter::default()
            },
            "0.1.0-test",
        ))
        .unwrap();
    let cfg = report
        .checks
        .iter()
        .find(|c| c.id == CheckId::ProjectConfig)
        .unwrap();
    assert_eq!(cfg.finding.status, DiagnosticStatus::Pass);
    assert_eq!(cfg.finding.code, "project_config_ok");
}
