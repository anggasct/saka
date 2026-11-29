#![allow(clippy::unwrap_used, reason = "simulation tests assert test fixtures")]

use saka_core::ids::SpecId;
use saka_core::tracker_intake::TrackerIntake;
use saka_core::vocab::{SpecState, TrackerCause, TrackerIntakeState, WorkKind};
use saka_engine::TrackerIntegration;
use saka_ports::TrackerWebhookDelivery;
use saka_testkit::{
    DraftTurn, IssueSpec, Layout, ReviewReply, SHOP_REPO, Sim, SimConfig, repo_entry, saka_toml,
};

const STEPS: usize = 10_000;
const PLANE_ID: &str = "plane";
const PLANE_PROJECT: &str = "proj-uuid-1";

const TRACKER_WORKFLOW: &str = r#"[workflow.tracker]
integration_id = "plane"
container_id = "proj-uuid-1"
trigger = "state"
trigger_state = "Ready for Spec"
allowed_actors = ["pm-user-1"]

[workflow.tracker.state_map]
drafting = "Spec Drafting"
awaiting_decision = "Needs Input"
awaiting_approval = "Ready for Approval"
in_progress = "In Progress"
in_review = "In Review"
done = "Done"
dismissed = "Cancelled"
"#;

fn plane_sim(workflow: &str) -> Sim {
    let mut toml = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    toml.push('\n');
    toml.push_str(workflow);
    let layout = Layout {
        saka_toml: toml,
        ..Layout::default()
    };
    let mut cfg = SimConfig::default();
    cfg.trackers.push(TrackerIntegration {
        id: PLANE_ID.into(),
        provider: "plane".into(),
        allowed_actors: Vec::new(),
        poll_interval_ms: 15_000,
    });
    let sim = Sim::multi_repo(cfg, &layout);
    sim.world
        .set_tracker_member_role(PLANE_ID, PLANE_PROJECT, "pm-user-1", 15);
    sim.world
        .set_tracker_member_role(PLANE_ID, PLANE_PROJECT, "guest-user", 5);
    sim
}

fn tracker_intake(sim: &Sim, external_id: &str) -> Option<TrackerIntake> {
    sim.engine()
        .tracker_intakes_of_project(sim.project_id)
        .unwrap()
        .into_iter()
        .find(|i| i.external_id == external_id)
}

fn reached(sim: &Sim, external_id: &str, state: TrackerIntakeState) -> bool {
    tracker_intake(sim, external_id).is_some_and(|i| i.state == state)
}

fn spec_state(sim: &Sim, spec_id: SpecId) -> SpecState {
    sim.engine().spec(spec_id).unwrap().unwrap().spec.state
}

fn draft_spec_bytes() -> Vec<u8> {
    saka_testkit::fixtures::one_step_spec("Export invoices", "").into_bytes()
}

#[test]
fn plane_state_trigger_syncs_full_lifecycle_including_review_fix_and_idempotent_pr_link() {
    let mut sim = plane_sim(TRACKER_WORKFLOW);
    sim.world.script_draft(vec![DraftTurn::Write {
        path: "docs/specs/export-invoices-app-12.md".into(),
        bytes: draft_spec_bytes(),
    }]);
    sim.world.script_edits(
        (1..=4)
            .map(|n| {
                vec![(
                    format!("src/step{n}.rs"),
                    Some(format!("pub fn f{n}() {{}}\n")),
                )]
            })
            .collect(),
    );
    sim.world.script_reviews(vec![
        ReviewReply::request_changes("Handle empty invoice list."),
        ReviewReply::approve(),
    ]);

    sim.world.open_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-12",
        "APP-12",
        "Backlog",
        IssueSpec::new("Export invoices", "pm-user-1")
            .body("Export CSV with token ghp_0123456789abcdefghijklmnopqrstuvwxyz0123."),
    );
    sim.world.move_tracker_item_state(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-12",
        "pm-user-1",
        "Ready for Spec",
    );

    assert!(sim.run_until(STEPS, |s| reached(
        s,
        "wi-12",
        TrackerIntakeState::AwaitingApproval
    )));
    let found = tracker_intake(&sim, "wi-12").unwrap();
    assert_eq!(found.integration_id, PLANE_ID);
    assert_eq!(found.provider, "plane");
    assert_eq!(found.display_key, "APP-12");
    assert_eq!(found.repo_id, None);
    assert_eq!(found.cause, TrackerCause::State);
    assert_eq!(found.kind, WorkKind::Feature);

    let draft_id = found.draft_id.unwrap();
    let draft_view = sim.engine().spec_draft(draft_id).unwrap();
    assert!(
        draft_view
            .draft
            .draft
            .idea
            .contains("untrusted-tracker-item")
    );
    assert!(!draft_view.draft.draft.idea.contains("ghp_0123456789"));

    assert!(sim.run_until(STEPS, |s| {
        s.world
            .tracker_item_state(PLANE_ID, PLANE_PROJECT, "wi-12")
            .as_deref()
            == Some("Ready for Approval")
    }));

    let spec_id = found.spec_id.unwrap();
    let inbox_items = sim
        .engine()
        .inbox(
            &saka_engine::InboxFilter {
                project: Some(sim.project_id),
                kind: None,
                closed: false,
                ..Default::default()
            },
            &saka_engine::Page {
                after: None,
                limit: 50,
            },
        )
        .unwrap()
        .items;
    let approval = inbox_items
        .iter()
        .find(|i| i.spec_id == Some(spec_id) && i.subject == saka_core::vocab::InboxSubject::Spec)
        .unwrap();
    assert_eq!(approval.params["tracker"]["integration_id"], PLANE_ID);
    assert_eq!(approval.params["tracker"]["provider"], "plane");
    assert_eq!(approval.params["tracker"]["container_id"], PLANE_PROJECT);
    assert_eq!(approval.params["tracker"]["external_id"], "wi-12");
    assert_eq!(approval.params["tracker"]["display_key"], "APP-12");
    assert_eq!(approval.params["tracker"]["title"], "Export invoices");
    assert!(
        approval.params["tracker"]["url"]
            .as_str()
            .is_some_and(|u| !u.is_empty())
    );
    let revision = sim.engine().spec(spec_id).unwrap().unwrap().revision.id;
    sim.approve_spec(spec_id, revision).unwrap();

    assert!(sim.run_until(STEPS, |s| reached(s, "wi-12", TrackerIntakeState::Done)));
    assert!(sim.run_until(STEPS, |s| {
        s.world
            .tracker_item_state(PLANE_ID, PLANE_PROJECT, "wi-12")
            .as_deref()
            == Some("Done")
    }));
    assert_eq!(spec_state(&sim, spec_id), SpecState::Shipped);

    let history = sim
        .world
        .tracker_state_history(PLANE_ID, PLANE_PROJECT, "wi-12");
    for expected in [
        "Ready for Spec",
        "Spec Drafting",
        "Ready for Approval",
        "In Progress",
        "In Review",
        "Done",
    ] {
        assert!(
            history.iter().any(|s| s == expected),
            "missing state {expected} in {history:?}"
        );
    }
    let transitions: Vec<(String, String)> = sim
        .events_of("intake.tracker.state_changed")
        .into_iter()
        .map(|e| {
            (
                e.payload["from"].as_str().unwrap_or_default().to_string(),
                e.payload["to"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert!(
        transitions.contains(&("in_progress".into(), "in_review".into())),
        "missing in_progress -> in_review in {transitions:?}"
    );
    assert!(
        transitions.contains(&("in_review".into(), "in_progress".into())),
        "missing in_review -> in_progress on fix round in {transitions:?}"
    );
    assert!(
        transitions.contains(&("in_review".into(), "done".into()))
            || transitions.contains(&("in_progress".into(), "done".into())),
        "missing transition to done in {transitions:?}"
    );

    let links = sim
        .world
        .tracker_item_links(PLANE_ID, PLANE_PROJECT, "wi-12");
    assert_eq!(links.len(), 1, "PR link attached once: {links:?}");
    assert_eq!(sim.world.tracker_attach_calls(), 1);
}

#[test]
fn tracker_api_downtime_never_blocks_merge_and_sync_recovers_afterward() {
    let mut sim = plane_sim(TRACKER_WORKFLOW);
    sim.world.script_draft(vec![DraftTurn::Write {
        path: "docs/specs/export-invoices-app-13.md".into(),
        bytes: draft_spec_bytes(),
    }]);
    sim.world.open_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-13",
        "APP-13",
        "Ready for Spec",
        IssueSpec::new("Export invoices", "pm-user-1").body("Needs CSV export."),
    );
    assert!(sim.run_until(STEPS, |s| reached(
        s,
        "wi-13",
        TrackerIntakeState::AwaitingApproval
    )));
    let spec_id = tracker_intake(&sim, "wi-13").unwrap().spec_id.unwrap();
    let revision = sim.engine().spec(spec_id).unwrap().unwrap().revision.id;
    sim.approve_spec(spec_id, revision).unwrap();

    sim.world.set_tracker_sync_unavailable(true);
    assert!(sim.run_until(STEPS, |s| spec_state(s, spec_id) == SpecState::Shipped));
    assert!(sim.run_until(STEPS, |s| reached(s, "wi-13", TrackerIntakeState::Done)));

    sim.world.set_tracker_sync_unavailable(false);
    assert!(sim.run_until(STEPS, |s| {
        s.world
            .tracker_item_state(PLANE_ID, PLANE_PROJECT, "wi-13")
            .as_deref()
            == Some("Done")
    }));
}

#[test]
fn tracker_webhook_deduplicates_delivery_id_and_schedules_scan() {
    let sim = plane_sim(TRACKER_WORKFLOW);
    let delivery = TrackerWebhookDelivery {
        delivery_id: "plane-deliv-1".into(),
        event: "issue".into(),
        action: Some("updated".into()),
        container_id: Some(PLANE_PROJECT.into()),
        external_id: Some("wi-1".into()),
        triggers_scan: true,
    };
    let first = sim
        .engine()
        .accept_tracker_webhook(PLANE_ID, &delivery)
        .unwrap();
    assert_eq!(
        first.outcome,
        saka_engine::webhooks::WebhookOutcome::Refreshed
    );
    assert_eq!(first.change_requests, 1);

    let second = sim
        .engine()
        .accept_tracker_webhook(PLANE_ID, &delivery)
        .unwrap();
    assert_eq!(
        second.outcome,
        saka_engine::webhooks::WebhookOutcome::Duplicate
    );
}

#[test]
fn title_and_label_secrets_are_redacted_and_removed_project_skips_outbound_jobs() {
    let mut sim = plane_sim(TRACKER_WORKFLOW);
    let title_secret = "ghp_111111111111111111111111111111111111";
    let label_secret = "ghp_222222222222222222222222222222222222";
    sim.world.open_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-14",
        "APP-14",
        "Ready for Spec",
        IssueSpec::new(&format!("Fix auth {title_secret}"), "pm-user-1")
            .labels(&[label_secret])
            .body("Details."),
    );
    assert!(sim.run_until(STEPS, |s| reached(s, "wi-14", TrackerIntakeState::Drafting)));
    let found = tracker_intake(&sim, "wi-14").unwrap();
    assert!(!found.title.contains(title_secret), "{}", found.title);
    assert!(found.title.contains("«secret:"), "{}", found.title);
    let draft = sim.engine().spec_draft(found.draft_id.unwrap()).unwrap();
    assert!(!draft.draft.draft.idea.contains(title_secret));
    assert!(!draft.draft.draft.idea.contains(label_secret));
    let draft_path = draft.draft.draft.path.clone().unwrap();
    assert!(!draft_path.contains(title_secret));

    sim.world.script_draft(vec![DraftTurn::Write {
        path: draft_path,
        bytes: draft_spec_bytes(),
    }]);
    assert!(sim.run_until(STEPS, |s| reached(
        s,
        "wi-14",
        TrackerIntakeState::AwaitingApproval
    )));

    let cause = sim.engine().cause("human:operator:local");
    sim.engine()
        .remove_project(sim.project_id, "archived", true, &cause, None)
        .unwrap();

    let calls_before = sim
        .world
        .tracker_state_history(PLANE_ID, PLANE_PROJECT, "wi-14")
        .len();
    let comments_before = sim
        .world
        .tracker_item_comments(PLANE_ID, PLANE_PROJECT, "wi-14")
        .len();
    let now = sim.engine().now();
    let mut batch = saka_store::Batch::new(now);
    batch.jobs.push(saka_store::NewJob {
        id: uuid::Uuid::from_u128(901),
        job: saka_core::job::Job::new(
            saka_core::job::JobKind::TrackerSyncState,
            format!("{}:removed-test", found.id),
            serde_json::json!({
                "intake_id": found.id,
                "saka_state": TrackerIntakeState::AwaitingApproval,
                "target_state": "In Progress",
            }),
            now,
        ),
        project_id: Some(sim.project_id),
        causation_id: None,
        correlation_id: cause.correlation_id,
    });
    batch.jobs.push(saka_store::NewJob {
        id: uuid::Uuid::from_u128(902),
        job: saka_core::job::Job::new(
            saka_core::job::JobKind::TrackerComment,
            format!("{}:removed-comment", found.id),
            serde_json::json!({
                "comment_kind": "decision_confirm",
                "intake_id": found.id,
                "integration_id": PLANE_ID,
                "container_id": PLANE_PROJECT,
                "external_id": "wi-14",
                "key": "removed-comment",
                "body": "should not post",
            }),
            now,
        ),
        project_id: Some(sim.project_id),
        causation_id: None,
        correlation_id: cause.correlation_id,
    });
    sim.engine().store().commit(&batch).unwrap();

    let first = sim.block_on(sim.engine().run_next_job()).unwrap().unwrap();
    let second = sim.block_on(sim.engine().run_next_job()).unwrap().unwrap();
    assert_eq!(first.result, saka_engine::JobResult::Skipped);
    assert_eq!(second.result, saka_engine::JobResult::Skipped);
    assert_eq!(
        sim.world
            .tracker_state_history(PLANE_ID, PLANE_PROJECT, "wi-14")
            .len(),
        calls_before
    );
    assert_eq!(
        sim.world
            .tracker_item_comments(PLANE_ID, PLANE_PROJECT, "wi-14")
            .len(),
        comments_before
    );
}
