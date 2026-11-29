#![allow(clippy::unwrap_used, reason = "tests fail loudly on a broken setup")]

use proptest::prelude::*;
use saka_core::decision::{DecisionOption, Question};
use saka_core::ids::SpecDraftId;
use saka_core::model::Draft;
use saka_core::rejection::Rejection;
use saka_core::vocab::{
    EnvironmentState, LintOutcome, LintScope, SpecDraftState, SpecOrigin, SpecState, TargetKind,
    WorkItemState,
};
use saka_engine::EngineError;
use saka_testkit::{AgentScript, DraftTurn, Operator, Sim, SimConfig};
use serde_json::json;

const STEPS: usize = 5_000;
const HOUR_MS: i64 = 3_600_000;

fn good_spec(title: &str) -> Vec<u8> {
    format!(
        "---\nsaka: spec\n---\n# {title}\n\n## Acceptance criteria\n\n- **AC-01**: works.\n\n## Done when\n\n- `make test`\n"
    )
    .into_bytes()
}

fn bad_spec(title: &str) -> Vec<u8> {
    format!(
        "---\nsaka: spec\n---\n# {title}\n\n## Acceptance criteria\n\n- **AC-01**: works.\n\n## Steps\n\n| Step | Work | AC | Done when |\n|------|------|----|-----------|\n| S1 | Do it | AC-99 | `make test` |\n"
    )
    .into_bytes()
}

fn make_sim(tune: impl FnOnce(&mut SimConfig)) -> Sim {
    let mut cfg = SimConfig {
        operator: Operator::default(),
        ..SimConfig::default()
    };
    tune(&mut cfg);
    Sim::new(cfg)
}

fn run_to(sim: &mut Sim, id: SpecDraftId, done: impl Fn(&Draft) -> bool) -> Draft {
    assert!(
        sim.run_until(STEPS, |s| done(&s.draft(id))),
        "draft never reached expected state: {:?}",
        sim.draft(id).draft
    );
    sim.draft(id)
}

fn awaiting(sim: &mut Sim, id: SpecDraftId, rounds: u32) -> Draft {
    run_to(sim, id, |d| {
        d.draft.state == SpecDraftState::AwaitingOperator
            && d.attempt.as_ref().is_some_and(|a| a.rounds == rounds)
    })
}

fn finished(sim: &mut Sim, id: SpecDraftId) -> Draft {
    let d = run_to(sim, id, |d| d.draft.state.is_finished());
    assert!(
        sim.run_until(STEPS, |s| s.world.running_sessions().is_empty()),
        "runner left behind"
    );
    d
}

fn start_chat(sim: &Sim, message: &str, turns: Vec<DraftTurn>) -> SpecDraftId {
    sim.world.script_draft(turns);
    sim.create_chat(message, &[]).unwrap().draft.id
}

fn rejected(result: Result<Vec<saka_core::event::Event>, EngineError>) -> Rejection {
    match result.unwrap_err() {
        EngineError::Rejected(r) => r,
        other => panic!("expected rejection, got {other:?}"),
    }
}

fn commit(
    sim: &Sim,
    id: SpecDraftId,
    message: Option<&str>,
) -> Result<Vec<saka_core::event::Event>, EngineError> {
    let engine = sim.engine();
    let cause = engine.cause("human:operator:local");
    sim.block_on(engine.commit_spec_draft(id, message, &cause, None))
}

fn close(sim: &Sim, id: SpecDraftId) -> Result<Vec<saka_core::event::Event>, EngineError> {
    let engine = sim.engine();
    let cause = engine.cause("human:operator:local");
    sim.block_on(engine.close_spec_draft(id, &cause, None))
}

fn question() -> Question {
    Question {
        question: "Keep retries linear or exponential?".into(),
        options: vec![
            DecisionOption {
                label: "Exponential".into(),
                detail: None,
            },
            DecisionOption {
                label: "Linear".into(),
                detail: None,
            },
        ],
        context: None,
    }
}

#[test]
fn targetless_chat_stops_awaiting_operator_with_changes_round_and_no_commit() {
    let mut sim = make_sim(|_| {});
    let id = start_chat(
        &sim,
        "Summarize our retry decision.",
        vec![DraftTurn::Write {
            path: "docs/notes/retry.md".into(),
            bytes: b"# Retry notes\n".to_vec(),
        }],
    );
    let d = awaiting(&mut sim, id, 1);
    assert_eq!(d.draft.target_kind, TargetKind::None);
    assert_eq!(d.draft.path, None);
    assert_eq!(d.draft.slug, None);
    assert!(sim.world.doc_commits().is_empty());
    let rounds = sim.draft_rounds(id);
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0].1.scope, LintScope::Changes);
    assert_eq!(rounds[0].1.outcome, LintOutcome::Passed);
    assert_eq!(rounds[0].1.files, Some(1));
    assert_eq!(rounds[0].1.bytes, None);
    assert_eq!(rounds[0].1.content, None);
}

#[test]
fn changes_lint_blocks_bad_specs_passes_plain_markdown_and_caps_at_one_hundred_files() {
    let mut sim = make_sim(|_| {});
    let bad_id = start_chat(
        &sim,
        "Draft a spec",
        vec![DraftTurn::Write {
            path: "docs/specs/broken.md".into(),
            bytes: bad_spec("Broken"),
        }],
    );
    awaiting(&mut sim, bad_id, 1);
    let rounds = sim.draft_rounds(bad_id);
    assert_eq!(rounds[0].1.scope, LintScope::Changes);
    assert_eq!(rounds[0].1.outcome, LintOutcome::Failed);
    assert_eq!(rounds[0].1.files, Some(1));
    assert!(
        rounds[0]
            .1
            .issues
            .iter()
            .all(|i| i["path"] == "docs/specs/broken.md")
    );
    let err = rejected(commit(&sim, bad_id, None));
    assert_eq!(err.code(), "draft_lint_failed");
    let findings = err.params()["findings"].as_array().unwrap().clone();
    assert!(!findings.is_empty());
    assert!(findings.iter().all(|f| f["path"] == "docs/specs/broken.md"));

    let mut sim = make_sim(|_| {});
    let note_id = start_chat(
        &sim,
        "Write an ADR note",
        vec![DraftTurn::Write {
            path: "docs/adr/002-queue.md".into(),
            bytes: b"# Queue ADR\nNot a spec.\n".to_vec(),
        }],
    );
    awaiting(&mut sim, note_id, 1);
    let rounds = sim.draft_rounds(note_id);
    assert_eq!(rounds[0].1.outcome, LintOutcome::Passed);
    assert_eq!(rounds[0].1.files, Some(1));

    let mut sim = make_sim(|_| {});
    let noop_id = start_chat(&sim, "Just answer me", vec![DraftTurn::Nothing]);
    awaiting(&mut sim, noop_id, 1);
    let rounds = sim.draft_rounds(noop_id);
    assert_eq!(rounds[0].1.outcome, LintOutcome::Passed);
    assert_eq!(rounds[0].1.files, Some(0));

    let mut sim = make_sim(|_| {});
    let many: Vec<(String, Vec<u8>)> = (0..101)
        .map(|i| (format!("docs/notes/n{i:03}.md"), b"# Note\n".to_vec()))
        .collect();
    let too_many_id = start_chat(&sim, "Write too many", vec![DraftTurn::WriteAll(many)]);
    awaiting(&mut sim, too_many_id, 1);
    let rounds = sim.draft_rounds(too_many_id);
    assert_eq!(rounds[0].1.outcome, LintOutcome::Failed);
    assert_eq!(rounds[0].1.files, Some(101));
    assert_eq!(rounds[0].1.issues[0]["code"], "too_many_changes");
    assert_eq!(rounds[0].1.issues[0]["params"]["max"], 100);
}

#[test]
fn mixed_commit_registers_specs_with_architect_origin_keeps_approved_step_and_records_problems() {
    let mut sim = make_sim(|_| {});
    sim.approve();
    let approved_spec = sim.spec();
    let approved_rev_before = approved_spec.approved_revision_id;
    let task_before = sim.task(1);
    assert_eq!(task_before.item.state, WorkItemState::Queued);

    let revised_approved = b"---\nsaka: spec\n---\n# Revised approved spec\n\n## Acceptance criteria\n\n- **AC-01**: updated via chat.\n\n## Done when\n\n- `make test`\n".to_vec();
    let conflict_path = format!("docs/dup/{}.md", approved_spec.slug);
    let id = start_chat(
        &sim,
        "Add note, new spec, revise approved spec, and write one conflicting spec slug",
        vec![DraftTurn::WriteAll(vec![
            ("docs/notes/summary.md".into(), b"# Notes\n".to_vec()),
            ("docs/specs/fresh-chat.md".into(), good_spec("Fresh chat")),
            (approved_spec.path.clone(), revised_approved),
            (conflict_path.clone(), good_spec("Conflicting slug")),
        ])],
    );
    awaiting(&mut sim, id, 1);
    commit(&sim, id, Some("docs: apply chat edits")).unwrap();
    let d = finished(&mut sim, id);
    assert_eq!(d.draft.state, SpecDraftState::Succeeded, "{:?}", d.draft);
    assert!(d.draft.commit_sha.is_some());
    assert_eq!(d.draft.spec_id, None);
    assert_eq!(sim.world.doc_commits().len(), 4);

    let paths: Vec<&str> = d
        .draft
        .registered_specs
        .iter()
        .map(|s| s.path.as_str())
        .collect();
    assert!(paths.contains(&"docs/specs/fresh-chat.md"), "{paths:?}");
    assert!(paths.contains(&approved_spec.path.as_str()), "{paths:?}");
    assert_eq!(paths.len(), 2);

    let fresh = d
        .draft
        .registered_specs
        .iter()
        .find(|s| s.path == "docs/specs/fresh-chat.md")
        .unwrap();
    let fresh_spec = sim.spec_of(fresh.spec_id);
    assert_eq!(fresh_spec.origin, SpecOrigin::Architect);
    assert_eq!(fresh_spec.state, SpecState::Ready);

    let approved_after = sim.spec_of(approved_spec.id);
    assert_eq!(approved_after.approved_revision_id, approved_rev_before);
    assert_ne!(Some(approved_after.latest_revision_id), approved_rev_before);
    let task_after = sim.task(1);
    assert_eq!(task_after.item.spec_revision_id, approved_rev_before);
    assert!(!matches!(
        task_after.item.state,
        WorkItemState::Superseded | WorkItemState::Cancelled
    ));

    let view = sim.engine().spec_draft(id).unwrap();
    assert_eq!(view.register_problems.len(), 1);
    assert_eq!(view.register_problems[0]["path"], conflict_path);
    assert_eq!(view.register_problems[0]["code"], "spec_slug_conflict");
}

#[test]
fn commit_rejections_and_base_moved_race_follow_invariants() {
    let mut sim = make_sim(|_| {});
    sim.world.put_doc("docs/notes/a.md", b"# A v1\n");
    sim.world.put_doc("docs/notes/other.md", b"# Other v1\n");
    let id = start_chat(
        &sim,
        "Edit note a",
        vec![DraftTurn::Write {
            path: "docs/notes/a.md".into(),
            bytes: b"# A from chat\n".to_vec(),
        }],
    );
    assert_eq!(rejected(commit(&sim, id, None)), Rejection::DraftNotWaiting);
    awaiting(&mut sim, id, 1);

    sim.world.put_doc("docs/notes/other.md", b"# Other v2\n");
    sim.world.put_doc("docs/notes/a.md", b"# A v2\n");
    assert_eq!(
        rejected(commit(&sim, id, None)),
        Rejection::DraftBaseMoved {
            paths: vec!["docs/notes/a.md".into()]
        }
    );

    let mut sim = make_sim(|_| {});
    sim.world.put_doc("docs/notes/a.md", b"# A v1\n");
    let id = start_chat(
        &sim,
        "Edit note a",
        vec![DraftTurn::Write {
            path: "docs/notes/a.md".into(),
            bytes: b"# A from chat\n".to_vec(),
        }],
    );
    awaiting(&mut sim, id, 1);
    commit(&sim, id, None).unwrap();
    sim.world.put_doc("docs/notes/a.md", b"# A raced\n");
    let d = finished(&mut sim, id);
    assert_eq!(d.draft.state, SpecDraftState::Failed);
    let failure = d.draft.failure.as_ref().unwrap();
    assert_eq!(failure.code, "base_moved");
    assert_eq!(failure.params["paths"], json!(["docs/notes/a.md"]));
    assert!(!saka_core::draft::can_retry(&d));
    assert_eq!(saka_core::draft::primary_action(&d), None);

    let mut sim = make_sim(|_| {});
    let empty_id = start_chat(&sim, "No edits", vec![DraftTurn::Nothing]);
    awaiting(&mut sim, empty_id, 1);
    assert_eq!(
        rejected(commit(&sim, empty_id, None)),
        Rejection::DraftNoChanges
    );

    let mut sim = make_sim(|cfg| {
        cfg.agent = AgentScript {
            decisions: vec![vec![question()]].into(),
            ..AgentScript::default()
        };
    });
    let q_id = start_chat(
        &sim,
        "Ask me first",
        vec![DraftTurn::Write {
            path: "docs/notes/q.md".into(),
            bytes: b"# Q\n".to_vec(),
        }],
    );
    awaiting(&mut sim, q_id, 1);
    assert_eq!(
        rejected(commit(&sim, q_id, None)),
        Rejection::DraftDecisionOpen
    );
}

#[test]
fn close_succeeds_without_changes_refuses_changes_and_refuses_targeted_drafts() {
    let mut sim = make_sim(|_| {});
    let id = start_chat(&sim, "Quick question", vec![DraftTurn::Nothing]);
    awaiting(&mut sim, id, 1);
    let view = sim.engine().spec_draft(id).unwrap();
    assert!(view.actions.contains(&"close"));
    assert!(!view.actions.contains(&"commit"));
    close(&sim, id).unwrap();
    let d = finished(&mut sim, id);
    assert_eq!(d.draft.state, SpecDraftState::Succeeded);
    assert_eq!(d.draft.commit_sha, None);
    assert!(d.draft.registered_specs.is_empty());
    assert!(sim.world.doc_commits().is_empty());
    assert!(sim.run_until(STEPS, |s| {
        s.draft(id)
            .environment
            .as_ref()
            .is_some_and(|e| e.state == EnvironmentState::TornDown)
    }));

    let mut sim = make_sim(|_| {});
    let dirty = start_chat(
        &sim,
        "Edit file",
        vec![DraftTurn::Write {
            path: "docs/notes/dirty.md".into(),
            bytes: b"# Dirty\n".to_vec(),
        }],
    );
    awaiting(&mut sim, dirty, 1);
    assert_eq!(
        rejected(close(&sim, dirty)),
        Rejection::DraftHasChanges {
            paths: vec!["docs/notes/dirty.md".into()]
        }
    );

    let mut sim = make_sim(|_| {});
    sim.world.script_draft(vec![DraftTurn::Nothing]);
    let targeted = sim
        .create_session("docs/specs/targeted.md", "Targeted session", &[])
        .unwrap()
        .draft
        .id;
    awaiting(&mut sim, targeted, 1);
    assert_eq!(
        rejected(close(&sim, targeted)),
        Rejection::DraftNotAConversation
    );
}

#[test]
fn idle_expiry_and_restart_preserve_state_and_idle_expires_at() {
    let mut sim = make_sim(|_| {});
    let id = start_chat(
        &sim,
        "Check idle",
        vec![DraftTurn::Write {
            path: "docs/notes/idle.md".into(),
            bytes: b"# Idle\n".to_vec(),
        }],
    );
    let d = awaiting(&mut sim, id, 1);
    let awaiting_since = d.draft.awaiting_since.unwrap();
    let view = sim.engine().spec_draft(id).unwrap();
    assert_eq!(
        view.idle_expires_at.map(|t| t.0),
        Some(awaiting_since.0 + 72 * HOUR_MS)
    );

    sim.restart();
    sim.run_until(200, |_| false);
    assert_eq!(sim.draft(id).draft.state, SpecDraftState::AwaitingOperator);

    sim.clock.advance(73 * HOUR_MS);
    let d = finished(&mut sim, id);
    assert_eq!(d.draft.state, SpecDraftState::Failed);
    assert_eq!(
        d.draft.failure.as_ref().map(|f| f.code.as_str()),
        Some("session_idle_expired")
    );
    assert_eq!(sim.engine().spec_draft(id).unwrap().idle_expires_at, None);
    assert_eq!(saka_core::draft::primary_action(&d), None);
}

#[test]
fn conversation_metrics_count_every_outcome() {
    let mut sim = make_sim(|_| {});
    let c1 = start_chat(
        &sim,
        "commit me",
        vec![DraftTurn::Write {
            path: "docs/notes/logcheck.md".into(),
            bytes: b"# Note\n".to_vec(),
        }],
    );
    awaiting(&mut sim, c1, 1);
    commit(&sim, c1, None).unwrap();
    finished(&mut sim, c1);

    let c2 = start_chat(&sim, "close me", vec![DraftTurn::Nothing]);
    awaiting(&mut sim, c2, 1);
    close(&sim, c2).unwrap();
    finished(&mut sim, c2);

    let c3 = start_chat(&sim, "discard me", vec![DraftTurn::Nothing]);
    awaiting(&mut sim, c3, 1);
    let engine = sim.engine();
    let cause = engine.cause("human:operator:local");
    engine.discard_spec_draft(c3, "done", &cause, None).unwrap();
    finished(&mut sim, c3);

    let c4 = start_chat(&sim, "expire me", vec![DraftTurn::Nothing]);
    awaiting(&mut sim, c4, 1);
    sim.clock.advance(73 * HOUR_MS);
    finished(&mut sim, c4);

    let c5 = start_chat(
        &sim,
        "fail me on race",
        vec![DraftTurn::Write {
            path: "docs/notes/race.md".into(),
            bytes: b"# Mine\n".to_vec(),
        }],
    );
    awaiting(&mut sim, c5, 1);
    commit(&sim, c5, None).unwrap();
    sim.world.put_doc("docs/notes/race.md", b"# Theirs\n");
    finished(&mut sim, c5);

    let m = sim.engine().metrics().unwrap();
    let count = |outcome: &str| {
        m.architect_conversations
            .iter()
            .find(|(o, _)| o == outcome)
            .map_or(0, |(_, n)| *n)
    };
    assert_eq!(count("started"), 5);
    assert_eq!(count("committed"), 1);
    assert_eq!(count("closed"), 1);
    assert_eq!(count("discarded"), 1);
    assert_eq!(count("expired"), 1);
    assert_eq!(count("failed"), 1);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn crash_at_any_point_of_changes_round_and_commit_converges(point in 1usize..25) {
        let mut sim = make_sim(|_| {});
        let id = start_chat(
            &sim,
            "Write a note and spec",
            vec![DraftTurn::WriteAll(vec![
                ("docs/notes/crash.md".into(), b"# Crash note\n".to_vec()),
                ("docs/specs/crash-spec.md".into(), good_spec("Crash spec")),
            ])],
        );
        let mut step = 0;
        let mut committed = false;
        while step < point && !sim.draft(id).draft.state.is_finished() {
            if !committed && sim.draft(id).draft.state == SpecDraftState::AwaitingOperator {
                commit(&sim, id, None).unwrap();
                committed = true;
            }
            sim.step();
            step += 1;
        }
        sim.restart();
        if !committed {
            awaiting(&mut sim, id, 1);
            commit(&sim, id, None).unwrap();
        }
        let d = finished(&mut sim, id);
        prop_assert_eq!(d.draft.state, SpecDraftState::Succeeded);
        prop_assert!(d.draft.commit_sha.is_some());
        prop_assert_eq!(d.draft.registered_specs.len(), 1);
    }
}
