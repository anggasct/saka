#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use saka_api::{ApiConfig, AppState, router};
use saka_core::Ctx;
use saka_core::ids::{DecisionRequestId, IdSource, ProjectId};
use saka_core::issue_intake::{self, Input, IssueIntake, NewIntake};
use saka_core::tracker_intake::{
    self, NewTrackerIntake, TrackerDecisionMirror, TrackerInput, TrackerIntake,
};
use saka_core::vocab::{IssueCause, IssueLane, TrackerCause, WorkKind};
use saka_engine::TrackerIntegration;
use saka_testkit::{IssueSpec, Layout, SHOP_REPO, Sim, SimConfig, repo_entry, saka_toml};
use serde_json::{Value, json};
use tower::ServiceExt;

const WORKFLOW: &str = "[workflow.issue]\ntrigger = \"auto\"\ntrigger_label = \"run-saka\"\nkind_labels = { bug = \"bugfix\" }\ndefault_kind = \"chore\"\nmax_open = 7\n\n[workflow.issue.bugfix]\ndone_when = [\"cargo test\"]\nregression = [\"cargo test bug\"]\n";

const TRACKER_WORKFLOW: &str = r#"[workflow.tracker]
integration_id = "plane"
container_id = "proj-uuid-1"
trigger = "state"
trigger_state = "Ready for Spec"
allowed_actors = ["pm-user-1"]
max_open = 12

[workflow.tracker.state_map]
drafting = "Spec Drafting"
awaiting_decision = "Needs Input"
awaiting_approval = "Ready for Approval"
in_progress = "In Progress"
in_review = "In Review"
done = "Done"
dismissed = "Cancelled"
"#;

struct Seq(u128);

impl IdSource for Seq {
    fn next_id(&mut self) -> uuid::Uuid {
        self.0 += 1;
        uuid::Uuid::from_u128(self.0)
    }
}

struct Api {
    sim: Sim,
    app: Router,
    project: ProjectId,
}

struct Reply {
    status: StatusCode,
    body: Value,
}

impl Api {
    fn new(workflow: &str) -> Api {
        Self::with_trackers(workflow, Vec::new())
    }

    fn with_trackers(workflow: &str, trackers: Vec<TrackerIntegration>) -> Api {
        let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
        text.push('\n');
        text.push_str(workflow);
        let cfg = SimConfig {
            trackers,
            ..SimConfig::default()
        };
        let sim = Sim::multi_repo(
            cfg,
            &Layout {
                saka_toml: text,
                ..Layout::default()
            },
        );
        let state = AppState::new(ApiConfig::new("0.1.0-test"));
        state.set_engine(sim.engine());
        let project = sim.project_id;
        Api {
            sim,
            app: router(state),
            project,
        }
    }

    fn plane() -> Api {
        Self::with_trackers(
            TRACKER_WORKFLOW,
            vec![TrackerIntegration {
                id: "plane".into(),
                provider: "plane".into(),
                allowed_actors: Vec::new(),
                poll_interval_ms: 15_000,
            }],
        )
    }

    fn get(&self, path: &str) -> Reply {
        self.sim.block_on(async {
            let response = self
                .app
                .clone()
                .oneshot(
                    Request::get(path)
                        .header("host", "127.0.0.1:7420")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            Reply {
                status,
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            }
        })
    }

    fn post(&self, path: &str, key: &str, body: &Value) -> Reply {
        self.sim.block_on(async {
            let response = self
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("host", "127.0.0.1:7420")
                        .header("content-type", "application/json")
                        .header("idempotency-key", key)
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            Reply {
                status,
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            }
        })
    }

    fn list_url(&self) -> String {
        format!("/api/v1/projects/{}/tracker-intakes", self.project)
    }

    fn seed(&mut self, number: u64, lane: IssueLane, kind: WorkKind) -> IssueIntake {
        let engine = self.sim.engine();
        let project = engine.project(self.project).unwrap().unwrap();
        let repo_id = project
            .repos
            .iter()
            .find(|r| r.full_name == SHOP_REPO)
            .unwrap()
            .id;
        self.sim.clock.advance(1000);
        let now = engine.now();
        let mut ids = Seq(u128::from(number) * 1000);
        let mut ctx = Ctx { now, ids: &mut ids };
        let new = NewIntake {
            project_id: self.project,
            repo_id,
            number,
            url: format!("https://github.com/acme/shop/issues/{number}"),
            title: format!("Issue {number}"),
            author: "alice".into(),
            lane,
            kind,
            cause: IssueCause::Label,
            actor: "maintainer".into(),
        };
        let events = issue_intake::decide(None, Input::Accept(new), &mut ctx).unwrap();
        let intake = issue_intake::evolve_all(None, &events, now).unwrap();
        self.sim.store_issue_intake(&intake);
        intake
    }

    fn apply(&mut self, intake: &IssueIntake, input: Input) -> IssueIntake {
        let engine = self.sim.engine();
        let now = engine.now();
        let mut ids = Seq(0);
        let mut ctx = Ctx { now, ids: &mut ids };
        let events = issue_intake::decide(Some(intake), input, &mut ctx).unwrap();
        let next = issue_intake::evolve_all(Some(intake.clone()), &events, now).unwrap();
        self.sim.store_issue_intake(&next);
        next
    }

    fn seed_plane(
        &mut self,
        external_id: &str,
        display_key: &str,
        synced: Option<&str>,
    ) -> TrackerIntake {
        let engine = self.sim.engine();
        self.sim.clock.advance(1000);
        let now = engine.now();
        let mut ids = Seq(u128::try_from(now.0).unwrap_or(1));
        let mut ctx = Ctx { now, ids: &mut ids };
        let events = tracker_intake::decide(
            None,
            TrackerInput::Accept(NewTrackerIntake {
                project_id: self.project,
                integration_id: "plane".into(),
                provider: "plane".into(),
                container_id: "proj-uuid-1".into(),
                external_id: external_id.into(),
                display_key: display_key.into(),
                repo_id: None,
                url: format!("https://plane.test/acme/projects/proj-uuid-1/issues/{external_id}"),
                title: format!("Plane {display_key}"),
                author: "pm-user-1".into(),
                lane: IssueLane::Draft,
                kind: WorkKind::Feature,
                cause: TrackerCause::State,
                actor: "pm-user-1".into(),
            }),
            &mut ctx,
        )
        .unwrap();
        let mut intake = tracker_intake::evolve_all(None, &events, now).unwrap();
        intake.synced_state = synced.map(String::from);
        self.sim.store_tracker_intake(&intake);
        intake
    }
}

fn problem(r: &Reply, status: StatusCode, code: &str) {
    assert_eq!(r.status, status, "{}", r.body);
    assert_eq!(r.body["code"], code, "{}", r.body);
}

const BUGFIX: &str = "[workflow.issue]\n\n[workflow.issue.bugfix]\ndone_when = [\"cargo test\"]\nregression = [\"cargo test bug\"]\n";

#[test]
fn the_project_shows_its_issue_and_tracker_entries_or_none() {
    let with_issue = Api::new(WORKFLOW);
    let project = with_issue.get(&format!("/api/v1/projects/{}", with_issue.project));
    assert_eq!(project.status, StatusCode::OK, "{}", project.body);
    let issue = &project.body["workflow"]["issue"];
    assert_eq!(issue["trigger"], "auto");
    assert_eq!(issue["trigger_label"], "run-saka");
    assert_eq!(issue["default_kind"], "chore");
    assert_eq!(issue["max_open"], 7);
    assert!(project.body["workflow"]["tracker"].is_null());

    let with_tracker = Api::plane();
    let project = with_tracker.get(&format!("/api/v1/projects/{}", with_tracker.project));
    assert_eq!(project.status, StatusCode::OK, "{}", project.body);
    let tracker = &project.body["workflow"]["tracker"];
    assert_eq!(tracker["integration_id"], "plane");
    assert_eq!(tracker["container_id"], "proj-uuid-1");
    assert_eq!(tracker["trigger"], "state");
    assert_eq!(tracker["trigger_state"], "Ready for Spec");
    assert_eq!(tracker["max_open"], 12);
    assert_eq!(tracker["allowed_actors"], json!(["pm-user-1"]));
    assert_eq!(tracker["state_map"]["in_review"], "In Review");
    assert!(project.body["workflow"]["issue"].is_null());
}

#[test]
fn intakes_are_listed_newest_first_and_filtered_by_state_and_integration() {
    let mut api = Api::plane();
    let first = api.seed(1, IssueLane::Bugfix, WorkKind::Bugfix);
    let second = api.seed_plane("wi-12", "APP-12", Some("Spec Drafting"));
    let base = api.list_url();

    let all = api.get(&base);
    assert_eq!(all.status, StatusCode::OK, "{}", all.body);
    let keys: Vec<&str> = all.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["item"]["display_key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["APP-12", "#1"]);
    assert_eq!(all.body["items"][0]["synced_state"], "Spec Drafting");
    assert_eq!(all.body["items"][0]["provider"], "plane");
    assert!(all.body["items"][0]["repo"].is_null());
    assert_eq!(all.body["items"][1]["repo"]["full_name"], SHOP_REPO);

    let plane_only = api.get(&format!("{base}?integration_id=plane"));
    assert_eq!(plane_only.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(plane_only.body["items"][0]["id"], second.id.to_string());

    let gh_only = api.get(&format!("{base}?integration_id=github"));
    assert_eq!(gh_only.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(gh_only.body["items"][0]["id"], first.id.to_string());

    let awaiting = api.get(&format!("{base}?state=awaiting_decision,in_review"));
    assert!(awaiting.body["items"].as_array().unwrap().is_empty());
}

#[test]
fn a_page_ends_with_a_cursor_that_continues_the_list() {
    let mut api = Api::new(WORKFLOW);
    for number in 1..=3 {
        api.seed(number, IssueLane::Bugfix, WorkKind::Bugfix);
    }
    let base = api.list_url();
    let page = api.get(&format!("{base}?limit=2"));
    assert_eq!(page.body["items"].as_array().unwrap().len(), 2);
    let cursor = page.body["next_cursor"].as_str().unwrap().to_string();
    let rest = api.get(&format!("{base}?limit=2&cursor={cursor}"));
    let keys: Vec<&str> = rest.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["item"]["display_key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["#1"]);
    assert!(rest.body["next_cursor"].is_null());
}

#[test]
fn an_unknown_state_or_project_is_refused() {
    let api = Api::new(WORKFLOW);
    let base = api.list_url();
    let bad = api.get(&format!("{base}?state=paused"));
    problem(&bad, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let missing = api.get(&format!(
        "/api/v1/projects/{}/tracker-intakes",
        uuid::Uuid::from_u128(77)
    ));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[test]
fn the_detail_includes_item_synced_state_decision_mirrors_spec_draft_and_failure() {
    let mut api = Api::plane();
    let intake = api.seed_plane("wi-42", "APP-42", Some("Needs Input"));
    let draft = api
        .sim
        .create_draft("docs/specs/app-42.md", "Add export", &[])
        .unwrap();
    let mut updated = intake.clone();
    updated.draft_id = Some(draft.draft.id);
    api.sim.store_tracker_intake(&updated);
    let decision_id = DecisionRequestId(uuid::Uuid::from_u128(4201));
    let now = api.sim.engine().now();
    let project_id = api.project.to_string();
    let draft_id = draft.draft.id.to_string();
    let project_view = api.sim.engine().project(api.project).unwrap().unwrap();
    let repo_id = project_view.repos[0].id.to_string();
    let attempt_id = uuid::Uuid::from_u128(4204).to_string();
    api.sim
        .engine()
        .store()
        .transact(|tx| {
            let sess_id = uuid::Uuid::from_u128(4202).to_string();
            let env_id = uuid::Uuid::from_u128(4203).to_string();
            let now_ms = now.0;
            let expires_ms = now.0 + 3_600_000;
            tx.execute(
                &format!(
                    "INSERT INTO spec_draft_attempt (id, spec_draft_id, project_id, attempt, trigger, state, budget, budget_warnings, rounds, code_commits, started_at)
                     VALUES ('{attempt_id}', '{draft_id}', '{project_id}', 1, 'auto', 'running', '{{}}', '[]', 0, '[]', {now_ms})"
                ),
                [],
            )?;
            tx.execute(
                &format!(
                    "INSERT INTO environment (id, project_id, spec_draft_id, spec_draft_attempt_id, repo_id, root_path, worktree_path, branch, base_sha, state, created_at, updated_at, port_start, port_count, recipe_json, recipe_sha256, toolchains_json)
                     VALUES ('{env_id}', '{project_id}', '{draft_id}', '{attempt_id}', '{repo_id}', '/tmp/r', '/tmp/e', 'main', '0000000000000000000000000000000000000000', 'ready', {now_ms}, {now_ms}, NULL, NULL, NULL, NULL, '[]')"
                ),
                [],
            )?;
            tx.execute(
                &format!(
                    "INSERT INTO session (id, project_id, spec_draft_id, spec_draft_attempt_id, environment_id, cli, account, state, runner_unit, socket_path, log_path, created_at, updated_at)
                     VALUES ('{sess_id}', '{project_id}', '{draft_id}', '{attempt_id}', '{env_id}', 'claude', 'claude:default', 'ended', 'u-42', '/tmp/s-42', '/tmp/l-42', {now_ms}, {now_ms})"
                ),
                [],
            )?;
            tx.execute(
                &format!(
                    "INSERT INTO decision_request (id, project_id, session_id, owner, state, question, context, options, asked_at, expires_at)
                     VALUES ('{decision_id}', '{project_id}', '{sess_id}', '{{\"kind\":\"spec_draft\"}}', 'asked', 'CSV or XLSX?', NULL, '[]', {now_ms}, {expires_ms})"
                ),
                [],
            )?;
            Ok(())
        })
        .unwrap();
    api.sim
        .store_tracker_decision_mirror(&TrackerDecisionMirror {
            decision_id,
            intake_id: intake.id,
            token: "D-7K3M9Q".into(),
            posted_comment_id: Some("comment-1".into()),
            reply_signal_id: None,
            reply_actor: None,
            posted_at: Some(now),
            answered_at: None,
        });

    let detail = api.get(&format!("/api/v1/tracker-intakes/{}", intake.id));
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.body);
    let b = &detail.body;
    assert_eq!(b["integration_id"], "plane");
    assert_eq!(b["provider"], "plane");
    assert_eq!(b["container_id"], "proj-uuid-1");
    assert_eq!(b["item"]["external_id"], "wi-42");
    assert_eq!(b["item"]["display_key"], "APP-42");
    assert_eq!(b["synced_state"], "Needs Input");
    assert_eq!(b["draft"]["id"], draft.draft.id.to_string());
    assert_eq!(b["decision_mirrors"].as_array().unwrap().len(), 1);
    assert_eq!(b["decision_mirrors"][0]["token"], "D-7K3M9Q");
    assert!(b["decision_mirrors"][0]["answered_at"].is_null());

    for id in [uuid::Uuid::from_u128(5).to_string(), "nope".to_string()] {
        let r = api.get(&format!("/api/v1/tracker-intakes/{id}"));
        problem(&r, StatusCode::NOT_FOUND, "not_found");
    }
}

#[test]
fn an_operator_adds_a_plane_item_and_replays_idempotently() {
    let api = Api::plane();
    api.sim.world.open_tracker_item(
        "plane",
        "proj-uuid-1",
        "wi-77",
        "APP-77",
        "Backlog",
        IssueSpec::new("Add webhooks", "pm-user-1").body("Support Plane webhooks."),
    );
    let created = api.post(
        &api.list_url(),
        "plane-1",
        &json!({ "external_id": "wi-77" }),
    );
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["state"], "accepted");
    assert_eq!(created.body["cause"], "operator");
    assert_eq!(created.body["item"]["display_key"], "APP-77");
    assert_eq!(created.body["provider"], "plane");

    let replay = api.post(
        &api.list_url(),
        "plane-1",
        &json!({ "external_id": "wi-77" }),
    );
    assert_eq!(replay.status, StatusCode::CREATED);
    assert_eq!(replay.body["id"], created.body["id"]);

    let dup = api.post(
        &api.list_url(),
        "plane-2",
        &json!({ "external_id": "wi-77" }),
    );
    problem(&dup, StatusCode::CONFLICT, "intake_active");
    assert_eq!(dup.body["params"]["intake_id"], created.body["id"]);

    let wrong_int = api.post(
        &api.list_url(),
        "plane-3",
        &json!({ "integration_id": "jira", "external_id": "wi-77" }),
    );
    problem(
        &wrong_int,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
}

#[test]
fn workflow_tracker_pointing_at_a_bound_scm_repo_preserves_repo_id_on_manual_intake() {
    let wf = format!(
        "[workflow.tracker]\nintegration_id = \"github\"\ncontainer_id = \"{SHOP_REPO}\"\ntrigger = \"label\"\ntrigger_label = \"saka:intake\"\n"
    );
    let api = Api::new(&wf);
    api.sim.world.open_issue(
        SHOP_REPO,
        IssueSpec::new("Keep repo id", "alice").labels(&["bug"]),
    );
    let created = api.post(
        &api.list_url(),
        "gh-tracker-1",
        &json!({ "external_id": "1" }),
    );
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["integration_id"], "github");
    assert_eq!(created.body["container_id"], SHOP_REPO);
    assert_eq!(created.body["repo"]["name"], "shop");
    assert_eq!(created.body["repo"]["full_name"], SHOP_REPO);
    assert_eq!(created.body["item"]["display_key"], "#1");
}

#[test]
fn an_operator_puts_an_issue_in_and_checks_errors_and_dismiss_and_retry() {
    let mut api = Api::new(BUGFIX);
    api.sim.world.open_issue(
        SHOP_REPO,
        IssueSpec::new("Crash on start", "alice").labels(&["bug"]),
    );
    api.sim
        .world
        .open_issue(SHOP_REPO, IssueSpec::new("A PR", "alice"));
    api.sim.world.mark_issue_as_change_request(SHOP_REPO, 2);
    let closed = api
        .sim
        .world
        .open_issue(SHOP_REPO, IssueSpec::new("Closed", "alice"));
    api.sim.world.close_issue(SHOP_REPO, closed, "alice");

    let missing = api.post(&api.list_url(), "k-miss", &json!({ "external_id": "99" }));
    problem(&missing, StatusCode::NOT_FOUND, "issue_not_found");
    let pr = api.post(&api.list_url(), "k-pr", &json!({ "external_id": "2" }));
    problem(&pr, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(pr.body["params"]["errors"][0]["code"], "is_change_request");
    let closed_resp = api.post(
        &api.list_url(),
        "k-closed",
        &json!({ "external_id": closed.to_string() }),
    );
    problem(
        &closed_resp,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    let empty_id = api.post(&api.list_url(), "k-empty", &json!({ "external_id": "  " }));
    problem(
        &empty_id,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );

    let plain = Api::new("");
    let off = plain.post(&plain.list_url(), "k-off", &json!({ "external_id": "1" }));
    problem(&off, StatusCode::CONFLICT, "entry_point_disabled");

    let created = api.post(&api.list_url(), "k-1", &json!({ "external_id": "1" }));
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().unwrap().to_string();
    let intake_id = saka_core::ids::IssueIntakeId(id.parse().unwrap());
    assert!(api.sim.run_until(8_000, |s| {
        s.engine()
            .tracker_intake(intake_id)
            .unwrap()
            .is_some_and(|i| i.state.as_str() == "awaiting_approval")
    }));
    let not_failed = api.post(
        &format!("/api/v1/tracker-intakes/{id}/actions/retry"),
        "k-nf",
        &json!({}),
    );
    problem(&not_failed, StatusCode::CONFLICT, "intake_not_failed");

    let current = api.sim.engine().issue_intake(intake_id).unwrap().intake;
    let failed = api.apply(
        &current,
        Input::Fail {
            code: "draft_failed".into(),
            params: json!({}),
        },
    );
    assert_eq!(failed.state.as_str(), "failed");
    let retried = api.post(
        &format!("/api/v1/tracker-intakes/{id}/actions/retry"),
        "k-retry",
        &json!({}),
    );
    assert_eq!(retried.status, StatusCode::ACCEPTED, "{}", retried.body);
    assert_eq!(retried.body["retries"], 1);
    assert_eq!(retried.body["state"], "accepted");

    let dismissed = api.post(
        &format!("/api/v1/tracker-intakes/{id}/actions/dismiss"),
        "k-dismiss",
        &json!({ "reason": "duplicate of #7" }),
    );
    assert_eq!(dismissed.status, StatusCode::OK, "{}", dismissed.body);
    assert_eq!(dismissed.body["state"], "dismissed");
    let twice = api.post(
        &format!("/api/v1/tracker-intakes/{id}/actions/dismiss"),
        "k-dismiss-2",
        &json!({}),
    );
    problem(&twice, StatusCode::CONFLICT, "intake_closed");
}
