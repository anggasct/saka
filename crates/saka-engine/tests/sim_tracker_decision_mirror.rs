#![allow(clippy::unwrap_used, reason = "simulation tests assert test fixtures")]

use saka_core::decision::{DecisionOption, Question};
use saka_core::tracker_intake::{TrackerDecisionMirror, TrackerIntake};
use saka_core::vocab::{DecisionState, SpecState, TrackerIntakeState};
use saka_engine::TrackerIntegration;
use saka_store::tracker_intake as tracker_rows;
use saka_testkit::{
    AgentScript, DraftTurn, IssueSpec, Layout, Operator, SHOP_REPO, Sim, SimConfig, repo_entry,
    saka_toml,
};

const STEPS: usize = 10_000;
const PLANE_ID: &str = "plane";
const PLANE_PROJECT: &str = "proj-uuid-2";

const TRACKER_WORKFLOW: &str = r#"[workflow.tracker]
integration_id = "plane"
container_id = "proj-uuid-2"
trigger = "state"
trigger_state = "Ready for Spec"
allowed_actors = ["pm-allowed"]

[workflow.tracker.state_map]
drafting = "Spec Drafting"
awaiting_decision = "Needs Input"
awaiting_approval = "Ready for Approval"
in_progress = "In Progress"
in_review = "In Review"
done = "Done"
dismissed = "Cancelled"
"#;

fn option(label: &str) -> DecisionOption {
    DecisionOption {
        label: label.into(),
        detail: Some(format!("{label} detail")),
    }
}

fn question(text: &str) -> Question {
    Question {
        question: text.into(),
        options: vec![option("Local disk"), option("Managed R2")],
        context: Some("Choose storage backend.".into()),
    }
}

fn sim_with_decisions(turns: Vec<Vec<Question>>) -> Sim {
    let mut toml = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    toml.push('\n');
    toml.push_str(TRACKER_WORKFLOW);
    let layout = Layout {
        saka_toml: toml,
        ..Layout::default()
    };
    let mut cfg = SimConfig {
        agent: AgentScript {
            decisions: turns.into(),
            ..AgentScript::default()
        },
        operator: Operator {
            decide: None,
            ..Operator::default()
        },
        ..SimConfig::default()
    };
    cfg.trackers.push(TrackerIntegration {
        id: PLANE_ID.into(),
        provider: "plane".into(),
        allowed_actors: Vec::new(),
        poll_interval_ms: 15_000,
    });
    let sim = Sim::multi_repo(cfg, &layout);
    sim.world
        .set_tracker_member_role(PLANE_ID, PLANE_PROJECT, "pm-allowed", 15);
    sim.world
        .set_tracker_member_role(PLANE_ID, PLANE_PROJECT, "writer-unlisted", 15);
    sim.world
        .set_tracker_member_role(PLANE_ID, PLANE_PROJECT, "viewer-user", 10);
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

fn open_mirrors(sim: &Sim, external_id: &str) -> Vec<TrackerDecisionMirror> {
    let Some(intake) = tracker_intake(sim, external_id) else {
        return Vec::new();
    };
    sim.engine()
        .store()
        .read(|c| tracker_rows::open_decision_mirrors(c, intake.id))
        .unwrap()
}

fn draft_spec_bytes() -> Vec<u8> {
    saka_testkit::fixtures::one_step_spec("Upload storage", "").into_bytes()
}

#[test]
fn pre_approval_decision_mirrors_enforces_auth_ignores_noise_and_returns_to_drafting() {
    let mut sim = sim_with_decisions(vec![vec![question("Where should uploads live?")]]);
    sim.world.script_draft(vec![
        DraftTurn::Nothing,
        DraftTurn::Write {
            path: "docs/specs/upload-storage-app-20.md".into(),
            bytes: draft_spec_bytes(),
        },
    ]);
    sim.world.open_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "APP-20",
        "Ready for Spec",
        IssueSpec::new("Upload storage", "pm-allowed").body("Store uploaded PDFs."),
    );

    assert!(sim.run_until(STEPS, |s| {
        tracker_intake(s, "wi-20").is_some_and(|i| i.state == TrackerIntakeState::AwaitingDecision)
            && !open_mirrors(s, "wi-20").is_empty()
            && open_mirrors(s, "wi-20")[0].posted_at.is_some()
    }));
    assert!(sim.run_until(STEPS, |s| {
        s.world
            .tracker_item_state(PLANE_ID, PLANE_PROJECT, "wi-20")
            .as_deref()
            == Some("Needs Input")
    }));

    let mirror = open_mirrors(&sim, "wi-20").pop().unwrap();
    let token = mirror.token.clone();
    assert!(token.starts_with("D-"));
    assert_eq!(token.len(), 8);
    assert!(mirror.posted_comment_id.is_some());

    let posted = sim
        .world
        .tracker_item_comments(PLANE_ID, PLANE_PROJECT, "wi-20");
    assert!(
        posted
            .iter()
            .any(|c| c.contains(&token) && c.contains("Where should uploads live?")),
        "{posted:?}"
    );

    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "pm-allowed",
        &format!("> /saka decide {token} 1 quoted"),
    );
    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "pm-allowed",
        &format!("```\n/saka decide {token} 1 fenced\n```"),
    );
    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "pm-allowed",
        "looks good, maybe option 2",
    );
    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "guest-user",
        &format!("/saka decide {token} 1 from guest"),
    );
    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "viewer-user",
        &format!("/saka decide {token} 1 from viewer"),
    );
    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "writer-unlisted",
        &format!("/saka decide {token} 1 from unlisted writer"),
    );

    let report = sim
        .block_on(sim.engine().scan_tracker(sim.project_id))
        .unwrap();
    assert_eq!(report.decisions_answered, 0);
    assert_eq!(report.denied, 3);
    assert_eq!(
        tracker_intake(&sim, "wi-20").unwrap().state,
        TrackerIntakeState::AwaitingDecision
    );

    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "pm-allowed",
        &format!(
            "/saka decide {token} 2 prefer R2 with ghp_0123456789abcdefghijklmnopqrstuvwxyz0123"
        ),
    );
    sim.clock.advance(1_000);
    sim.world.comment_on_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-20",
        "pm-allowed",
        &format!("/saka decide {token} 1 duplicate second reply"),
    );

    let report = sim
        .block_on(sim.engine().scan_tracker(sim.project_id))
        .unwrap();
    assert_eq!(report.decisions_answered, 1);

    let after_answer = tracker_intake(&sim, "wi-20").unwrap();
    assert_eq!(after_answer.state, TrackerIntakeState::Drafting);

    let decision = sim
        .engine()
        .store()
        .read(|c| saka_store::list::load_decision(c, mirror.decision_id))
        .unwrap()
        .unwrap()
        .0;
    assert!(matches!(
        decision.state,
        DecisionState::Answered | DecisionState::Delivered
    ));
    let answer = decision.answer.unwrap();
    assert_eq!(answer.option, Some(1));
    assert_eq!(answer.answered_by, "tracker:plane:pm-allowed");
    let note = answer.note.unwrap();
    assert!(!note.contains("ghp_0123456789"));
    assert!(note.contains("«secret:"));

    assert!(sim.run_until(STEPS, |s| {
        tracker_intake(s, "wi-20").is_some_and(|i| i.state == TrackerIntakeState::AwaitingApproval)
    }));
}

#[test]
fn post_approval_decision_returns_to_in_progress_and_inbox_answer_posts_confirmation() {
    let mut sim = sim_with_decisions(vec![vec![], vec![question("Pick cache eviction policy?")]]);
    sim.world.script_draft(vec![DraftTurn::Write {
        path: "docs/specs/upload-storage-app-21.md".into(),
        bytes: draft_spec_bytes(),
    }]);
    sim.world.open_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-21",
        "APP-21",
        "Ready for Spec",
        IssueSpec::new("Upload storage", "pm-allowed").body("Cache uploads."),
    );

    assert!(sim.run_until(STEPS, |s| {
        tracker_intake(s, "wi-21").is_some_and(|i| i.state == TrackerIntakeState::AwaitingApproval)
    }));
    let spec_id = tracker_intake(&sim, "wi-21").unwrap().spec_id.unwrap();
    let revision = sim.engine().spec(spec_id).unwrap().unwrap().revision.id;
    sim.approve_spec(spec_id, revision).unwrap();

    assert!(sim.run_until(STEPS, |s| {
        tracker_intake(s, "wi-21").is_some_and(|i| i.state == TrackerIntakeState::AwaitingDecision)
            && !open_mirrors(s, "wi-21").is_empty()
            && open_mirrors(s, "wi-21")[0].posted_at.is_some()
    }));

    let mirror = open_mirrors(&sim, "wi-21").pop().unwrap();
    let token = mirror.token.clone();

    let cause = sim.engine().cause("human:operator:local");
    sim.engine()
        .answer_decision(
            mirror.decision_id,
            Some(0),
            Some("Keep it simple".into()),
            &cause,
        )
        .unwrap();

    assert_eq!(
        tracker_intake(&sim, "wi-21").unwrap().state,
        TrackerIntakeState::InProgress
    );

    let stored_mirror = sim
        .engine()
        .store()
        .read(|c| tracker_rows::load_decision_mirror(c, mirror.decision_id))
        .unwrap()
        .unwrap();
    assert!(stored_mirror.answered_at.is_some());
    assert_eq!(stored_mirror.reply_signal_id, None);
    assert_eq!(
        stored_mirror.reply_actor.as_deref(),
        Some(saka_engine::OPERATOR)
    );

    assert!(sim.run_until(STEPS, |s| {
        s.world
            .tracker_item_comments(PLANE_ID, PLANE_PROJECT, "wi-21")
            .iter()
            .any(|c| c.contains(&token) && c.contains("answered in Saka Inbox"))
    }));

    assert!(sim.run_until(STEPS, |s| {
        s.engine().spec(spec_id).unwrap().unwrap().spec.state == SpecState::Shipped
    }));
}

#[test]
fn answering_one_mirror_keeps_awaiting_decision_while_another_mirror_remains_open() {
    let mut sim = sim_with_decisions(vec![vec![question("Pick primary database?")]]);
    sim.world.script_draft(vec![
        DraftTurn::Nothing,
        DraftTurn::Write {
            path: "docs/specs/upload-storage-app-22.md".into(),
            bytes: draft_spec_bytes(),
        },
    ]);
    sim.world.open_tracker_item(
        PLANE_ID,
        PLANE_PROJECT,
        "wi-22",
        "APP-22",
        "Ready for Spec",
        IssueSpec::new("Upload storage", "pm-allowed").body("Database choice."),
    );

    assert!(sim.run_until(STEPS, |s| {
        tracker_intake(s, "wi-22").is_some_and(|i| i.state == TrackerIntakeState::AwaitingDecision)
            && !open_mirrors(s, "wi-22").is_empty()
            && open_mirrors(s, "wi-22")[0].posted_at.is_some()
    }));

    let intake = tracker_intake(&sim, "wi-22").unwrap();
    let first_mirror = open_mirrors(&sim, "wi-22").pop().unwrap();
    let first_decision = sim
        .engine()
        .store()
        .read(|c| saka_store::list::load_decision(c, first_mirror.decision_id))
        .unwrap()
        .unwrap()
        .0;
    let second_id = saka_core::ids::DecisionRequestId(uuid::Uuid::from_u128(999));
    let second_session_id = uuid::Uuid::from_u128(998).to_string();
    let now = sim.engine().now();
    sim.engine()
        .store()
        .transact(|tx| {
            tx.execute(
                "INSERT INTO session (id, project_id, work_item_id, stage_run_id, spec_draft_id, spec_draft_attempt_id,
                   environment_id, cli, account, state, runner_unit, socket_path, log_path, created_at, updated_at)
                 SELECT ?1, project_id, work_item_id, stage_run_id, spec_draft_id, spec_draft_attempt_id,
                   environment_id, cli, account, 'ended', runner_unit || '-2', socket_path || '-2', log_path || '-2', created_at, updated_at
                   FROM session WHERE id = ?2",
                [&second_session_id, &first_decision.session_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO decision_request (id, project_id, session_id, owner, state, question, context, options, asked_at, expires_at)
                 SELECT ?1, project_id, ?2, owner, 'asked', 'Second open question?', NULL, options, asked_at, expires_at
                   FROM decision_request WHERE id = ?3",
                [
                    second_id.to_string(),
                    second_session_id.clone(),
                    first_decision.id.to_string(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let mut batch = saka_store::Batch::new(now);
    batch.tracker_decision_mirrors.push(TrackerDecisionMirror {
        decision_id: second_id,
        intake_id: intake.id,
        token: "D-ZZZZZZ".into(),
        posted_comment_id: Some("comment:999".into()),
        reply_signal_id: None,
        reply_actor: None,
        posted_at: Some(now),
        answered_at: None,
    });
    sim.engine().store().commit(&batch).unwrap();

    let cause = sim.engine().cause("human:operator:local");
    sim.engine()
        .answer_decision(first_mirror.decision_id, Some(0), None, &cause)
        .unwrap();
    assert_eq!(
        tracker_intake(&sim, "wi-22").unwrap().state,
        TrackerIntakeState::AwaitingDecision
    );

    sim.engine()
        .answer_decision(second_id, Some(0), None, &cause)
        .unwrap();
    assert_eq!(
        tracker_intake(&sim, "wi-22").unwrap().state,
        TrackerIntakeState::Drafting
    );
}
