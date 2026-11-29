#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use saka_api::{ApiConfig, AppState, router};
use saka_core::vocab::{Stage, StagePhase, WorkItemState};
use saka_testkit::fixtures::{TWO_STEP_PATH, TWO_STEP_SPEC};
use saka_testkit::{
    AgentOutcome, AgentScript, CiScript, CommandScript, DOCS_REPO, Layout, SHOP_REPO, Sim,
    SimConfig, WEB_REPO, approval_spec, one_step_spec, repo_entry, saka_toml,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const STEPS: usize = 5_000;

struct Api {
    sim: Sim,
    state: AppState,
    app: Router,
    next_key: u32,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Api {
    fn new(cfg: SimConfig) -> Api {
        Api::with(Sim::new(cfg))
    }

    fn with(sim: Sim) -> Api {
        saka_testkit::logs::check_callsites_per_thread();
        let mut api_cfg = ApiConfig::new("0.1.0-test");
        api_cfg.keep_alive = Duration::from_millis(200);
        api_cfg.allowed_origins = vec!["http://localhost:5173".into()];
        let state = AppState::new(api_cfg);
        state.set_engine(sim.engine());
        let app = router(state.clone());
        Api {
            sim,
            state,
            app,
            next_key: 0,
        }
    }

    fn send(&self, req: Request<Body>) -> Reply {
        self.sim.block_on(async {
            let response = self.app.clone().oneshot(req).await.unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            Reply {
                status,
                headers,
                body,
            }
        })
    }

    fn get(&self, path: &str) -> Reply {
        self.send(
            Request::get(path)
                .header("host", "127.0.0.1:7420")
                .body(Body::empty())
                .unwrap(),
        )
    }

    fn key(&mut self) -> String {
        self.next_key += 1;
        format!("key-{}", self.next_key)
    }

    fn post_with(
        &self,
        path: &str,
        key: Option<&str>,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Reply {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header("host", "127.0.0.1:7420")
            .header("content-type", "application/json");
        if let Some(k) = key {
            req = req.header("idempotency-key", k);
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(req.body(Body::from(body.to_string())).unwrap())
    }

    fn post(&mut self, path: &str, headers: &[(&str, &str)], body: Value) -> Reply {
        let key = self.key();
        self.post_with(path, Some(&key), headers, &body)
    }

    fn last_seq(&self) -> i64 {
        self.sim.engine().last_seq().unwrap()
    }

    fn add_other_project(&mut self, spec_file: &str, spec: &str) -> String {
        self.sim.world.put_doc(
            "other/saka.toml",
            b"[project]\nname = \"other\"\n\n[[repo]]\nname = \"app\"\nurl = \"https://github.com/acme/tasks\"\n",
        );
        self.sim
            .world
            .put_doc(&format!("other/specs/{spec_file}"), spec.as_bytes());
        let r = self.post(
            "/api/v1/projects",
            &[],
            json!({ "workspace_url": "https://github.com/acme/tasks", "project_path": "other", "base_branch": null }),
        );
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        r.body["id"].as_str().unwrap().to_string()
    }
}

fn problem(r: &Reply, status: StatusCode, code: &str) {
    assert_eq!(r.status, status, "{}", r.body);
    assert_eq!(
        r.headers["content-type"].to_str().unwrap(),
        "application/problem+json"
    );
    assert_eq!(r.body["code"], code, "{}", r.body);
    assert_eq!(r.body["title"], code);
    assert_eq!(r.body["type"], format!("urn:saka:problem:{code}"));
    assert_eq!(r.body["status"], status.as_u16());
    assert!(r.body["params"].is_object());
    assert!(r.body["correlation_id"].is_string());
}

fn ask_script() -> AgentScript {
    AgentScript {
        outcome: AgentOutcome::Commit,
        ask: Some((
            "Bash".into(),
            json!({ "command": "make deploy && echo ok" }),
        )),
        ..AgentScript::default()
    }
}

#[test]
fn a_spec_is_read_from_the_base_branch_linted_and_approved_with_if_match() {
    let mut api = Api::new(SimConfig::default());
    let project = api.add_other_project(
        "feature.md",
        &TWO_STEP_SPEC.replace("Mark tasks as done", "Feature"),
    );
    let created = api.get(&format!("/api/v1/projects/{project}"));
    assert_eq!(created.body["workspace"]["project_path"], "other");
    assert_eq!(created.body["config_commit"].as_str().unwrap().len(), 40);
    assert_eq!(created.body["repos"][0]["full_name"], "acme/tasks");

    let r = api.post(
        &format!("/api/v1/projects/{project}/specs"),
        &[],
        json!({ "path": "other/specs/feature.md" }),
    );
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let spec = r.body["id"].as_str().unwrap().to_string();
    let revision = r.body["revision"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        r.headers["etag"].to_str().unwrap(),
        format!("\"{revision}\"")
    );
    assert_eq!(
        r.body["revision"]["source_commit"],
        api.sim.world.base_head()
    );
    assert_eq!(r.body["lint"], json!({ "ok": true, "issues": [] }));
    assert_eq!(r.body["state"], "ready");
    assert_eq!(r.body["slug"], "feature");
    assert_eq!(r.body["acceptance_criteria"][1]["id"], "AC-02");
    let steps: Vec<(&str, &Value)> = r.body["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["id"].as_str().unwrap(), &s["commands"]))
        .collect();
    assert_eq!(steps.len(), 2);
    assert_eq!(
        steps[1],
        (
            "S2",
            &json!(["cd cli && go test ./...", "npm --prefix web test"])
        )
    );

    let again = api.post(
        &format!("/api/v1/projects/{project}/specs"),
        &[],
        json!({ "path": "other/specs/feature.md" }),
    );
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.body["revision"]["id"], revision.as_str());

    let approve = format!("/api/v1/specs/{spec}/approve");
    problem(
        &api.post(&approve, &[], json!({})),
        StatusCode::PRECONDITION_REQUIRED,
        "precondition_required",
    );
    let stale = format!("\"{}\"", uuid::Uuid::now_v7());
    problem(
        &api.post(&approve, &[("if-match", &stale)], json!({})),
        StatusCode::PRECONDITION_FAILED,
        "revision_stale",
    );

    let before = api.last_seq();
    let tag = format!("\"{revision}\"");
    let r = api.post(
        &approve,
        &[("if-match", &tag)],
        json!({ "reason": "ready to go" }),
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["state"], "approved");
    assert_eq!(r.body["approved_revision"]["id"], revision.as_str());
    assert_eq!(
        r.body["approved_revision"]["content_hash"],
        r.body["revision"]["content_hash"]
    );
    assert_eq!(
        r.body["approved_revision"]["source_commit"],
        r.body["revision"]["source_commit"]
    );
    assert!(r.body["steps"][0]["work_item_id"].is_string());

    let events = api.sim.engine().events_after(before, 100).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        &kinds[..3],
        [
            "spec.spec.approved",
            "delivery.work_item.created",
            "delivery.work_item.created"
        ]
    );
    assert_eq!(events[2].seq - events[0].seq, 2);
    assert!(
        events[..3]
            .iter()
            .all(|e| e.correlation_id == events[0].correlation_id)
    );
    let items = api.get(&format!("/api/v1/work-items?spec_id={spec}"));
    assert_eq!(items.body["items"].as_array().unwrap().len(), 2);

    problem(
        &api.post(&approve, &[("if-match", &tag)], json!({})),
        StatusCode::CONFLICT,
        "spec_already_approved",
    );
}

#[test]
fn registration_refusals_carry_their_codes() {
    let mut api = Api::new(SimConfig::default());
    api.sim.world.put_doc(
        "docs/saka.toml",
        b"[project]\nname = \"tasks\"\n\n[[repo]]\nname = \"app\"\nurl = \"https://github.com/acme/tasks\"\n",
    );
    let r = api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": "https://github.com/acme/tasks", "project_path": "docs" }),
    );
    problem(&r, StatusCode::CONFLICT, "project_exists");
    let r = api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": "https://gitlab.example/acme/tasks", "project_path": "docs" }),
    );
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "scm_integration_unknown",
    );
    let r = api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": "https://github.com/acme/tasks", "project_path": "missing" }),
    );
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "project_config_invalid",
    );
    assert_eq!(r.body["params"]["issues"][0]["code"], "file_missing");
    api.sim.world.put_doc(
        "two/saka.toml",
        b"[project]\nname = \"two\"\n\n[[repo]]\nname = \"a\"\nurl = \"https://github.com/acme/tasks\"\ndefault = true\n\n[[repo]]\nname = \"b\"\nurl = \"https://gitlab.example/acme/web\"\n",
    );
    let r = api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": "https://github.com/acme/tasks", "project_path": "two" }),
    );
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "scm_integration_unknown",
    );
    assert_eq!(
        r.body["params"],
        json!({ "host": "gitlab.example", "repo": "b" })
    );
    api.sim.world.make_inaccessible("acme/gone");
    let r = api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": "https://github.com/acme/gone", "project_path": "docs" }),
    );
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "scm_repo_inaccessible",
    );
    let r = api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": "https://github.com/acme/tasks", "project_path": "../up" }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        r.body["params"]["errors"][0],
        json!({ "field": "project_path", "code": "invalid" })
    );
    let r = api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": "x", "project_path": "docs", "colour": 1 }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        r.body["params"]["errors"][0],
        json!({ "field": "colour", "code": "unknown" })
    );
    let key = api.key();
    let bad = api.send(
        Request::post("/api/v1/projects")
            .header("host", "127.0.0.1")
            .header("idempotency-key", key)
            .body(Body::from("{not json"))
            .unwrap(),
    );
    problem(&bad, StatusCode::BAD_REQUEST, "malformed_json");

    let project = api.sim.project_id.0;
    let specs = format!("/api/v1/projects/{project}/specs");
    problem(
        &api.post(&specs, &[], json!({ "path": "docs/specs/nope.md" })),
        StatusCode::NOT_FOUND,
        "spec_file_not_found",
    );
    let r = api.post(&specs, &[], json!({ "path": "src/main.md" }));
    assert_eq!(r.body["params"]["errors"][0]["code"], "outside_project");
    api.sim
        .world
        .put_doc("docs/specs/tasks-done-copy.md", TWO_STEP_SPEC.as_bytes());
    let r = api.post(
        &specs,
        &[],
        json!({ "path": "docs/specs/tasks-done-copy.md" }),
    );
    assert_eq!(
        r.status,
        StatusCode::CREATED,
        "a different slug: {}",
        r.body
    );

    api.sim
        .world
        .put_doc("docs/specs/broken.md", b"---\nsaka: spec\n---\n# Broken\n");
    let r = api.post(&specs, &[], json!({ "path": "docs/specs/broken.md" }));
    assert_eq!(r.body["lint"]["ok"], false);
    assert_eq!(r.body["state"], "draft");
    let tag = format!("\"{}\"", r.body["revision"]["id"].as_str().unwrap());
    let r = api.post(
        &format!("/api/v1/specs/{}/approve", r.body["id"].as_str().unwrap()),
        &[("if-match", &tag)],
        json!({}),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "spec_not_ready");
    assert!(
        r.body["params"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "ac_section_missing")
    );
}

#[test]
fn a_task_branch_taken_by_another_project_in_the_repo_is_refused() {
    let mut api = Api::new(SimConfig::default());
    api.sim.approve();
    let project = api.add_other_project("tasks-done.md", TWO_STEP_SPEC);
    let r = api.post(
        &format!("/api/v1/projects/{project}/specs"),
        &[],
        json!({ "path": "other/specs/tasks-done.md" }),
    );
    let tag = format!("\"{}\"", r.body["revision"]["id"].as_str().unwrap());
    let r = api.post(
        &format!("/api/v1/specs/{}/approve", r.body["id"].as_str().unwrap()),
        &[("if-match", &tag)],
        json!({}),
    );
    problem(&r, StatusCode::CONFLICT, "task_branch_conflict");
    assert_eq!(
        r.body["params"]["branches"],
        json!(["saka/tasks-done/s1", "saka/tasks-done/s2"])
    );
}

#[test]
fn a_repeated_key_replays_the_response_and_a_reused_key_is_refused() {
    let mut api = Api::new(SimConfig::default());
    let project = api.add_other_project(
        "feature.md",
        &TWO_STEP_SPEC.replace("Mark tasks as done", "Feature"),
    );
    let path = format!("/api/v1/projects/{project}/specs");
    let body = json!({ "path": "other/specs/feature.md" });
    let first = api.post_with(&path, Some("same-key"), &[], &body);
    assert_eq!(first.status, StatusCode::CREATED);
    let seq = api.last_seq();
    let replay = api.post_with(&path, Some("same-key"), &[], &body);
    assert_eq!(replay.status, StatusCode::CREATED);
    assert_eq!(replay.body, first.body);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(api.last_seq(), seq, "a replay writes no event");

    let other = api.post_with(
        &path,
        Some("same-key"),
        &[],
        &json!({ "path": "other/specs/other.md" }),
    );
    problem(
        &other,
        StatusCode::UNPROCESSABLE_ENTITY,
        "idempotency_key_reused",
    );
    problem(
        &api.post_with(&path, None, &[], &body),
        StatusCode::BAD_REQUEST,
        "idempotency_key_required",
    );

    api.sim.approve();
    let id = api.sim.task(1).item.id.0;
    let retry = format!("/api/v1/work-items/{id}/actions/retry");
    let r1 = api.post_with(&retry, Some("retry-1"), &[], &json!({ "reason": "again" }));
    problem(&r1, StatusCode::CONFLICT, "invalid_state");
    let r2 = api.post_with(&retry, Some("retry-1"), &[], &json!({ "reason": "again" }));
    assert_eq!(
        (r2.status, &r2.body["code"]),
        (StatusCode::CONFLICT, &json!("invalid_state"))
    );
    assert_eq!(r2.headers["idempotent-replayed"], "true");
}

#[test]
fn a_failed_check_at_the_merge_commit_shows_the_gate_of_that_commit() {
    let mut cfg = SimConfig {
        ci: CiScript::Silent,
        ..SimConfig::default()
    };
    cfg.operator.merge = false;
    cfg.operator.retry = vec![];
    let mut api = Api::new(cfg);
    api.sim
        .world
        .set_recipe(Some("[gate]\nsource = \"saka\"\n"));
    for _ in 0..2 {
        api.sim
            .world
            .script_command("cd cli && go test ./...", CommandScript::Exit(1));
    }
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).item.state == WorkItemState::Blocked
    }));
    let number = api.sim.task(1).change_request.unwrap().number;
    api.sim.world.merge_outside(number);
    let merge_commit = api.sim.world.base_head();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1)
            .open_blocker()
            .is_some_and(|b| b.code.as_str() == "dod_failed")
    }));
    let id = api.sim.task(1).item.id.0;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["blocker"]["code"], "dod_failed");
    assert_eq!(detail.body["blocker"]["params"]["reason"], "verify_failed");
    let gates = detail.body["gates"].as_array().unwrap();
    assert_eq!(gates.len(), 1, "{}", detail.body);
    assert_eq!(gates[0]["source"], "saka");
    assert_eq!(gates[0]["head_sha"], merge_commit.as_str());
    assert_eq!(gates[0]["outcome"], "failed");
    assert_eq!(detail.body["available_actions"], json!(["retry", "cancel"]));
}

#[test]
fn a_repo_shows_what_the_operator_allows_what_its_file_asks_and_the_level_in_force() {
    let layout = Layout {
        saka_toml: saka_toml(
            "shop",
            &[repo_entry("shop", SHOP_REPO, "autonomy = \"autonomous\"\n")],
        ),
        ..Layout::default()
    };
    let api = Api::with(Sim::multi_repo(SimConfig::default(), &layout));
    let project = api.sim.project_id.0;
    let shown = api.get(&format!("/api/v1/projects/{project}"));
    assert_eq!(
        shown.body["repos"][0]["autonomy"],
        json!({ "requested": "autonomous", "allowed": "standard", "effective": "standard" }),
        "a repo file cannot raise the operator's ceiling"
    );
    assert!(shown.body.get("autonomy").is_none());

    let mut cfg = SimConfig::default();
    cfg.loop_cfg.autonomy = saka_core::autonomy::Ceilings {
        default: saka_core::vocab::Autonomy::Standard,
        repos: vec![(
            SHOP_REPO.to_ascii_uppercase(),
            saka_core::vocab::Autonomy::Autonomous,
        )],
    };
    let mut api = Api::with(Sim::multi_repo(cfg, &layout));
    let project = api.sim.project_id.0;
    let shown = api.get(&format!("/api/v1/projects/{project}"));
    assert_eq!(
        shown.body["repos"][0]["autonomy"],
        json!({ "requested": "autonomous", "allowed": "autonomous", "effective": "autonomous" })
    );
    api.sim.approve();
    let id = api.sim.task(1).item.id.0;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["autonomy"], "autonomous");
    assert_eq!(detail.body["merge_auto"], true);
    let listed = api.get(&format!("/api/v1/work-items?project_id={project}"));
    assert_eq!(listed.body["items"][0]["autonomy"], "autonomous");
    assert_eq!(listed.body["items"][0]["merge_auto"], true);
}

const BUGFIX_SPEC: &str = "---
saka: spec
kind: bugfix
---
# Fix the loop

## Acceptance criteria

- **AC-01**: the loop is gone.

## Regression

- `make test-regression`

## Done when

- `make test`
";

#[test]
fn kind_overrides_show_on_the_project_and_the_kind_on_its_specs_and_tasks() {
    let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    text.push_str(
        "\n[workflow.kinds.bugfix]\nstages = { merge = \"manual\" }\nautonomy = \"standard\"\ntest_paths = [\"src/**/fixtures/**\"]\n\n[workflow.kinds.chore]\nstages = { review = \"off\" }\n",
    );
    let layout = Layout {
        saka_toml: text,
        ..Layout::default()
    };
    let mut cfg = SimConfig::default();
    cfg.workflow_policy.allow_unreviewed_chore = true;
    let mut api = Api::with(Sim::multi_repo(cfg, &layout));
    let project = api.sim.project_id.0;
    let shown = api.get(&format!("/api/v1/projects/{project}"));
    assert_eq!(
        shown.body["workflow"]["kinds"],
        json!({
            "bugfix": {
                "stages": { "merge": "manual" },
                "autonomy": "standard",
                "test_paths": ["src/**/fixtures/**"],
            },
            "chore": { "stages": { "review": "off" }, "autonomy": null, "test_paths": [] },
        })
    );
    assert_eq!(shown.body["allow_unreviewed_chore"], true);

    let spec = api.register_doc("docs/specs/fix-loop.md", BUGFIX_SPEC);
    assert_eq!(spec.body["kind"], "bugfix");
    assert_eq!(spec.body["regression"], json!(["make test-regression"]));
    assert_eq!(spec.body["lint"]["ok"], true);
    let id = spec.body["id"].as_str().unwrap().to_string();
    let shown_spec = api.get(&format!("/api/v1/specs/{id}"));
    assert_eq!(shown_spec.body["kind"], "bugfix");
    assert_eq!(
        shown_spec.body["regression"],
        json!(["make test-regression"])
    );

    let feature = api.get(&format!("/api/v1/specs/{}", api.sim.spec_id.0));
    assert_eq!(feature.body["kind"], "feature");
    assert_eq!(feature.body["regression"], json!([]));
    let listed = api.get(&format!("/api/v1/projects/{project}/specs"));
    let kinds: Vec<_> = listed.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["slug"].as_str().unwrap().to_string(), s["kind"].clone()))
        .collect();
    assert!(
        kinds.contains(&("fix-loop".to_string(), json!("bugfix"))),
        "{kinds:?}"
    );

    let approved = api.approve_reply(&spec);
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.body);
    let items = api.get(&format!("/api/v1/work-items?spec_id={id}"));
    assert_eq!(items.body["items"][0]["kind"], "bugfix");
    let task = items.body["items"][0]["id"].as_str().unwrap().to_string();
    let detail = api.get(&format!("/api/v1/work-items/{task}"));
    assert_eq!(detail.body["kind"], "bugfix");
    assert_eq!(detail.body["autonomy"], "standard");
    assert_eq!(detail.body["merge_auto"], false);
}

fn quick_body(extra: Value) -> Value {
    let mut body = json!({
        "kind": "bugfix",
        "title": "Login redirect loop",
        "description": "Signing in sends the user back to the form.",
        "done_when": ["make test"],
        "regression": ["cargo test --test login"],
        "approve": true,
    });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

#[test]
fn a_quick_bugfix_answers_201_with_the_spec_the_commit_and_the_task_and_replays_by_key() {
    let api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let path = format!("/api/v1/projects/{project}/quick-specs");
    let commits_before = api.sim.world.doc_commits().len();
    let first = api.post_with(&path, Some("quick-1"), &[], &quick_body(json!({})));
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    assert_eq!(
        first.body["path"],
        "docs/specs/bugfix-login-redirect-loop.md"
    );
    assert!(first.body["commit_sha"].as_str().unwrap().len() >= 7);
    let spec = &first.body["spec"];
    assert_eq!(spec["origin"], "quick");
    assert_eq!(spec["kind"], "bugfix");
    assert_eq!(spec["state"], "approved");
    assert_eq!(spec["regression"], json!(["cargo test --test login"]));
    assert_eq!(spec["lint"]["ok"], true);
    let items = first.body["work_items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["state"], "queued");
    assert_eq!(items[0]["kind"], "bugfix");
    assert_eq!(items[0]["task_key"], "bugfix-login-redirect-loop/s1");
    assert_eq!(api.sim.world.doc_commits().len(), commits_before + 1);

    let replay = api.post_with(&path, Some("quick-1"), &[], &quick_body(json!({})));
    assert_eq!(replay.status, StatusCode::CREATED);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(replay.body, first.body);
    assert_eq!(api.sim.world.doc_commits().len(), commits_before + 1);

    let changed = api.post_with(
        &path,
        Some("quick-1"),
        &[],
        &quick_body(json!({ "title": "Other" })),
    );
    problem(
        &changed,
        StatusCode::UNPROCESSABLE_ENTITY,
        "idempotency_key_reused",
    );

    assert_eq!(
        rows(
            &api,
            "SELECT action || ':' || target_type || ':' || response_status FROM action_request WHERE action = 'spec.quick'"
        ),
        ["spec.quick:project:201"]
    );
    let shown = api.get(&format!("/api/v1/specs/{}", spec["id"].as_str().unwrap()));
    assert_eq!(shown.body["origin"], "quick");
}

#[test]
fn create_only_leaves_the_spec_ready_without_a_task() {
    let api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let reply = api.post_with(
        &format!("/api/v1/projects/{project}/quick-specs"),
        Some("quick-only"),
        &[],
        &quick_body(json!({ "approve": false, "kind": "chore", "regression": [], "locale": "id" })),
    );
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(reply.body["spec"]["state"], "ready");
    assert_eq!(reply.body["work_items"], json!([]));
    assert_eq!(
        reply.body["path"],
        "docs/specs/chore-login-redirect-loop.md"
    );
    let text = String::from_utf8(
        api.sim
            .world
            .doc("docs/specs/chore-login-redirect-loop.md")
            .unwrap(),
    )
    .unwrap();
    assert!(text.contains("semua perintah di Done when lulus"), "{text}");
}

#[test]
fn a_quick_task_that_cannot_be_written_is_refused_and_a_refusal_replays() {
    let api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let path = format!("/api/v1/projects/{project}/quick-specs");
    let before = api.sim.world.doc_commits().len();

    let no_regression = api.post_with(
        &path,
        Some("k1"),
        &[],
        &quick_body(json!({ "regression": [] })),
    );
    problem(
        &no_regression,
        StatusCode::UNPROCESSABLE_ENTITY,
        "spec_not_ready",
    );
    assert_eq!(
        no_regression.body["params"]["issues"][0]["code"],
        "regression_missing"
    );
    let replayed = api.post_with(
        &path,
        Some("k1"),
        &[],
        &quick_body(json!({ "regression": [] })),
    );
    assert_eq!(replayed.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(replayed.headers["idempotent-replayed"], "true");

    for (extra, field, code) in [
        (json!({ "title": "" }), "title", "required"),
        (json!({ "done_when": [] }), "done_when", "required"),
        (json!({ "kind": "chore" }), "regression", "not_allowed"),
        (json!({ "kind": "hotfix" }), "kind", "invalid"),
        (json!({ "locale": "fr" }), "locale", "invalid"),
        (json!({ "path": "src/a.md" }), "path", "outside_project"),
        (json!({ "repo": "ghost" }), "repo", "unknown"),
        (json!({ "done_when": ["a\nb"] }), "done_when[0]", "invalid"),
    ] {
        let reply = api.post_with(
            &path,
            Some(&format!("bad-{field}-{code}")),
            &[],
            &quick_body(extra),
        );
        problem(
            &reply,
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        );
        assert_eq!(reply.body["params"]["errors"][0]["field"], field);
        assert_eq!(reply.body["params"]["errors"][0]["code"], code);
    }
    let mut unknown_field = quick_body(json!({}));
    unknown_field["flavour"] = json!("x");
    problem(
        &api.post_with(&path, Some("k-unknown"), &[], &unknown_field),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.post_with(&path, None, &[], &quick_body(json!({}))),
        StatusCode::BAD_REQUEST,
        "idempotency_key_required",
    );
    problem(
        &api.post_with(
            &format!("/api/v1/projects/{}/quick-specs", uuid::Uuid::nil()),
            Some("k-missing"),
            &[],
            &quick_body(json!({})),
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    assert_eq!(
        api.sim.world.doc_commits().len(),
        before,
        "nothing was written"
    );
}

#[test]
fn a_quick_task_never_replaces_a_file_and_names_the_slug_it_would_clash_with() {
    let api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let path = format!("/api/v1/projects/{project}/quick-specs");
    let first = api.post_with(&path, Some("a"), &[], &quick_body(json!({})));
    assert_eq!(first.status, StatusCode::CREATED);

    let clash = api.post_with(&path, Some("b"), &[], &quick_body(json!({})));
    problem(&clash, StatusCode::CONFLICT, "spec_slug_conflict");
    assert_eq!(clash.body["params"]["slug"], "bugfix-login-redirect-loop");

    api.sim.world.put_doc("docs/specs/taken.md", b"# taken\n");
    let head = api.sim.world.base_head();
    let taken = api.post_with(
        &path,
        Some("c"),
        &[],
        &quick_body(json!({ "path": "docs/specs/taken.md", "title": "Another" })),
    );
    problem(&taken, StatusCode::CONFLICT, "file_path_conflict");
    assert_eq!(taken.body["params"]["path"], "docs/specs/taken.md");
    assert_eq!(api.sim.world.base_head(), head);
}

#[test]
fn an_approval_that_fails_after_the_commit_answers_409_with_the_registered_spec() {
    let api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let reply = api.post_with(
        &format!("/api/v1/projects/{project}/quick-specs"),
        Some("late"),
        &[],
        &quick_body(json!({
            "kind": "chore",
            "regression": [],
            "description": "See [the plan](missing-plan.md)."
        })),
    );
    problem(&reply, StatusCode::CONFLICT, "quick_spec_not_approved");
    assert_eq!(reply.body["params"]["code"], "spec_not_ready");
    let spec = &reply.body["params"]["spec"];
    assert_eq!(spec["path"], "docs/specs/chore-login-redirect-loop.md");
    assert_eq!(spec["state"], "draft");
    let shown = api.get(&format!("/api/v1/specs/{}", spec["id"].as_str().unwrap()));
    assert_eq!(shown.status, StatusCode::OK);
    assert_eq!(shown.body["origin"], "quick");
    let again = api.post_with(
        &format!("/api/v1/projects/{project}/quick-specs"),
        Some("late"),
        &[],
        &quick_body(json!({
            "kind": "chore",
            "regression": [],
            "description": "See [the plan](missing-plan.md)."
        })),
    );
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.headers["idempotent-replayed"], "true");
}

#[test]
fn a_quick_security_patch_runs_at_the_strict_level_and_waits_for_its_start() {
    let mut cfg = SimConfig::default();
    cfg.operator.start = false;
    let mut api = Api::new(cfg);
    let project = api.sim.project_id.0;
    let reply = api.post_with(
        &format!("/api/v1/projects/{project}/quick-specs"),
        Some("sec-1"),
        &[],
        &quick_body(
            json!({ "kind": "security_patch", "regression": [], "title": "Close the hole" }),
        ),
    );
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let item = &reply.body["work_items"][0];
    assert_eq!(item["autonomy"], "strict");
    assert_eq!(item["kind"], "security_patch");
    let spec = uuid::Uuid::parse_str(reply.body["spec"]["id"].as_str().unwrap()).unwrap();
    assert!(api.sim.run_until(STEPS, |s| {
        s.tasks_of(saka_core::ids::SpecId(spec))[0].item.state
            == saka_core::vocab::WorkItemState::AwaitingStart
    }));
    let id = item["id"].as_str().unwrap();
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["state"], "awaiting_start");
    assert_eq!(
        rows(
            &api,
            "SELECT json_extract(payload, '$.reason') FROM event WHERE kind = 'spec.spec.approved' ORDER BY seq DESC LIMIT 1"
        ),
        ["quick task"]
    );
}

#[test]
fn quick_tasks_are_counted_by_kind_and_outcome() {
    let api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let path = format!("/api/v1/projects/{project}/quick-specs");
    api.post_with(&path, Some("m1"), &[], &quick_body(json!({})));
    api.post_with(
        &path,
        Some("m2"),
        &[],
        &quick_body(json!({ "regression": [] })),
    );
    api.post_with(
        &path,
        Some("m3"),
        &[],
        &quick_body(json!({ "kind": "chore", "regression": [], "approve": false })),
    );
    let metrics = api.get_text("/metrics");
    assert!(metrics.contains("# TYPE saka_quick_specs_total counter"));
    for line in [
        "saka_quick_specs_total{kind=\"bugfix\",outcome=\"approved\"} 1",
        "saka_quick_specs_total{kind=\"bugfix\",outcome=\"refused\"} 1",
        "saka_quick_specs_total{kind=\"chore\",outcome=\"created\"} 1",
    ] {
        assert!(metrics.contains(line), "{line}\n{metrics}");
    }
}

#[test]
fn a_bugfix_task_shows_its_regression_evidence_and_a_feature_shows_none() {
    let mut api = Api::new(SimConfig::default());
    let spec = api.register_doc("docs/specs/fix-loop.md", BUGFIX_SPEC);
    let spec_id = spec.body["id"].as_str().unwrap().to_string();
    assert_eq!(api.approve_reply(&spec).status, StatusCode::OK);
    api.sim.world.script_edits(vec![
        vec![("tests/loop.rs".to_string(), Some("a test".to_string()))],
        vec![("src/lib.rs".to_string(), Some("the fix".to_string()))],
    ]);
    api.sim.world.script_regression_calls(vec![true, false]);
    api.sim
        .world
        .script_command("make test-regression", CommandScript::Exit(1));
    let bugfix = api
        .get(&format!("/api/v1/work-items?spec_id={spec_id}"))
        .body["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let uuid: uuid::Uuid = bugfix.parse().unwrap();

    let first = api.get(&format!("/api/v1/work-items/{bugfix}"));
    assert_eq!(
        first.body["regression"],
        json!({
            "state": "pending",
            "attempts": 0,
            "commit_sha": null,
            "last_outcome": null,
            "commands": [],
            "paths": [],
        })
    );

    api.sim.run_until(STEPS, |s| {
        s.all_tasks()
            .iter()
            .any(|t| t.item.id.0 == uuid && t.reproduced_regression().is_some())
    });
    let shown = api.get(&format!("/api/v1/work-items/{bugfix}"));
    let evidence = &shown.body["regression"];
    assert_eq!(evidence["state"], "reproduced");
    assert_eq!(evidence["attempts"], 1);
    assert_eq!(evidence["last_outcome"], "reproduced");
    assert_eq!(evidence["commit_sha"].as_str().unwrap().len(), 40);
    assert_eq!(
        evidence["commands"],
        json!([{
            "command": "make test-regression",
            "result": "failed",
            "exit_code": 1,
            "duration_ms": 5,
        }])
    );
    assert_eq!(evidence["paths"], json!(["tests/loop.rs"]));
    let listed = api.get(&format!("/api/v1/work-items?spec_id={spec_id}"));
    assert_eq!(listed.body["items"][0]["regression"]["state"], "reproduced");

    let feature = api.sim.approve()[0].0;
    let other = api.get(&format!("/api/v1/work-items/{feature}"));
    assert_eq!(other.body["regression"], Value::Null);
}

#[test]
fn a_reload_that_names_an_unknown_kind_answers_with_the_issue() {
    let api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    text.push_str("\n[workflow.kinds.hotfix]\nstages = {}\n");
    api.sim.world.put_doc("docs/saka.toml", text.as_bytes());
    let reply = api.post_with(
        &format!("/api/v1/projects/{project}/actions/reload"),
        Some("reload-kinds"),
        &[],
        &json!({}),
    );
    problem(
        &reply,
        StatusCode::UNPROCESSABLE_ENTITY,
        "project_config_invalid",
    );
    assert_eq!(reply.body["params"]["issues"][0]["code"], "field_unknown");
    assert_eq!(
        reply.body["params"]["issues"][0]["field"],
        "workflow.kinds.hotfix"
    );
}

#[test]
fn a_build_only_project_shows_its_workflow_and_offers_and_accepts_no_merge() {
    let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    text.push_str("\n[workflow]\npreset = \"build_only\"\n");
    let layout = Layout {
        saka_toml: text,
        ..Layout::default()
    };
    let mut cfg = SimConfig::default();
    cfg.operator.merge = false;
    let mut api = Api::with(Sim::multi_repo(cfg, &layout));
    let project = api.sim.project_id.0;
    let shown = api.get(&format!("/api/v1/projects/{project}"));
    assert_eq!(
        shown.body["workflow"],
        json!({
            "preset": "build_only",
            "spec": true,
            "change_request": null,
            "issue": null,
            "tracker": null,
            "stages": [{ "stage": "dev", "trigger": "auto" }],
            "fix_rounds": 2,
            "ci_reruns": 1,
            "kinds": {},
        })
    );

    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingMerge)
    }));
    let id = api.sim.task(1).item.id.0;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["available_actions"],
        json!(["cancel", "takeover"])
    );
    let listed = api.get(&format!("/api/v1/work-items?project_id={project}"));
    assert_eq!(
        listed.body["items"][0]["available_actions"],
        json!(["cancel"])
    );

    let etag = detail.headers["etag"].to_str().unwrap().to_string();
    let merge = format!("/api/v1/work-items/{id}/actions/merge");
    let r = api.post(&merge, &[("if-match", &etag)], json!({}));
    problem(&r, StatusCode::CONFLICT, "stage_not_in_workflow");
    assert_eq!(r.body["params"], json!({ "stage": "merge" }));
}

#[test]
fn a_step_waiting_for_its_start_offers_start_and_cancel_and_starts_once() {
    let mut cfg = SimConfig::default();
    cfg.operator.start = false;
    cfg.loop_cfg.autonomy.default = saka_core::vocab::Autonomy::Strict;
    let mut api = Api::new(cfg);
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).item.state == WorkItemState::AwaitingStart
    }));
    let id = api.sim.task(1).item.id.0;
    let path = format!("/api/v1/work-items/{id}");
    let detail = api.get(&path);
    assert_eq!(detail.body["state"], "awaiting_start");
    assert_eq!(detail.body["autonomy"], "strict");
    assert_eq!(detail.body["available_actions"], json!(["start", "cancel"]));
    let etag = detail.headers["etag"].to_str().unwrap().to_string();

    let start = format!("{path}/actions/start");
    let missing = api.post(&start, &[], json!({}));
    problem(
        &missing,
        StatusCode::PRECONDITION_REQUIRED,
        "precondition_required",
    );
    let stale = api.post(&start, &[("if-match", "W/\"1\"")], json!({}));
    problem(&stale, StatusCode::PRECONDITION_FAILED, "version_stale");

    let key = api.key();
    let ok = api.post_with(&start, Some(&key), &[("if-match", &etag)], &json!({}));
    assert_eq!(ok.status, StatusCode::ACCEPTED, "{}", ok.body);
    assert_eq!(ok.body["state"], "queued");
    let replay = api.post_with(&start, Some(&key), &[("if-match", &etag)], &json!({}));
    assert_eq!(replay.status, StatusCode::ACCEPTED);
    assert_eq!(replay.headers["idempotent-replayed"], "true");

    let again = api.get(&path);
    let etag = again.headers["etag"].to_str().unwrap().to_string();
    let twice = api.post(&start, &[("if-match", &etag)], json!({}));
    problem(&twice, StatusCode::CONFLICT, "invalid_state");
}

#[test]
fn an_outside_pull_request_shows_who_opened_it_and_that_no_spec_stands_behind_it() {
    let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    text.push_str(
        "\n[workflow]\npreset = \"review_only\"\n\n[workflow.stages]\nreview = \"manual\"\n",
    );
    let layout = Layout {
        saka_toml: text,
        ..Layout::default()
    };
    let mut api = Api::with(Sim::multi_repo(SimConfig::default(), &layout));
    let number = api.sim.world.open_external_change(
        SHOP_REPO,
        saka_testkit::ChangeSpec::new("Implements tasks-done/s1", "alice", "feature/retries")
            .body("Closes tasks-done/s1"),
    );
    let project = api.sim.project_id.0;
    assert!(api.sim.run_until(STEPS, |s| {
        s.world.change_listings() > 0 && !s.all_tasks().is_empty()
    }));
    let listed = api.get(&format!("/api/v1/work-items?project_id={project}"));
    let item = &listed.body["items"][0];
    assert_eq!(item["origin"], "external_change");
    assert_eq!(item["task_key"], format!("shop#{number}"));
    assert_eq!(item["work"], "Implements tasks-done/s1");
    assert_eq!(item["state"], "in_stage");
    assert_eq!(item["stage"], "review");
    assert_eq!(item["stage_phase"], "awaiting_trigger");
    assert_eq!(item["spec_id"], Value::Null);
    assert_eq!(item["change_request"]["number"], number);
    assert_eq!(item["available_actions"], json!(["cancel", "review"]));
    assert_eq!(
        item["external"],
        json!({
            "title": "Implements tasks-done/s1", "author": "alice", "from_fork": false, "draft": false,
            "spec": { "spec_id": api.sim.spec_id.0, "slug": "tasks-done", "step_id": "S1" },
            "cause": "auto", "actor": null,
        })
    );
    let id = item["id"].as_str().unwrap();
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["external"], item["external"]);
    assert_eq!(detail.body["stage_runs"], json!([]));
}

fn outside_api(workflow: &str) -> Api {
    let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    text.push('\n');
    text.push_str(workflow);
    let layout = Layout {
        saka_toml: text,
        ..Layout::default()
    };
    Api::with(Sim::multi_repo(SimConfig::default(), &layout))
}

fn wait_for_outside_task(api: &mut Api) {
    assert!(api.sim.run_until(STEPS, |s| !s.all_tasks().is_empty()));
}

fn reviewed_outside_task(api: &Api) -> bool {
    api.sim
        .externals()
        .iter()
        .any(|t| t.is_at(Stage::Review, StagePhase::Reviewed))
}

#[test]
fn a_verdict_is_shown_with_what_it_judged_and_where_it_was_posted() {
    let mut api = outside_api(
        "[workflow]\npreset = \"custom\"\n\n[workflow.change_request]\n\n[workflow.stages]\nreview = \"auto\"\n",
    );
    api.sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    assert!(api.sim.run_until(STEPS, |s| {
        s.externals()
            .iter()
            .any(|t| t.is_at(Stage::Review, StagePhase::Reviewed))
    }));
    assert!(reviewed_outside_task(&api));
    let project = api.sim.project_id.0;
    let listed = api.get(&format!("/api/v1/work-items?project_id={project}"));
    let item = &listed.body["items"][0];
    let review = &item["review"];
    assert_eq!(review["outcome"], "approved");
    assert_eq!(review["basis"], "none");
    assert_eq!(review["current"], true);
    assert_eq!(review["finding_count"], 0);
    assert_eq!(review["posted"]["event"], "approve");
    assert!(
        review["posted"]["url"]
            .as_str()
            .unwrap()
            .contains("scm.test")
    );
    assert_eq!(review["head_sha"], item["change_request"]["head_sha"]);
    let id = item["id"].as_str().unwrap();
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    let reviews = detail.body["reviews"].as_array().unwrap();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0]["id"], review["id"]);
    assert_eq!(reviews[0]["findings"], json!([]));
    assert_eq!(reviews[0]["questions"], json!([]));
}

#[test]
fn a_verdict_that_asks_for_changes_lists_its_findings() {
    let mut api = outside_api("[workflow]\npreset = \"review_only\"\n");
    api.sim
        .world
        .script_reviews(vec![saka_testkit::ReviewReply::request_changes(
            "The retry loop never backs off.",
        )]);
    api.sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    assert!(api.sim.run_until(STEPS, |s| {
        s.externals()
            .iter()
            .any(|t| t.is_at(Stage::Review, StagePhase::Reviewed))
    }));
    let project = api.sim.project_id.0;
    let listed = api.get(&format!("/api/v1/work-items?project_id={project}"));
    let item = &listed.body["items"][0];
    assert_eq!(item["review"]["outcome"], "changes_requested");
    assert_eq!(item["review"]["finding_count"], 1);
    assert_eq!(item["review"]["posted"]["event"], "request_changes");
    let id = item["id"].as_str().unwrap();
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["reviews"][0]["findings"],
        json!([{
            "path": "src/lib.rs", "line": 1, "severity": "major",
            "body": "The retry loop never backs off.",
        }])
    );
}

#[test]
fn a_task_nobody_reviewed_has_no_verdict() {
    let mut api = outside_api(
        "[workflow]\npreset = \"review_only\"\n\n[workflow.stages]\nreview = \"manual\"\n",
    );
    api.sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    wait_for_outside_task(&mut api);
    let project = api.sim.project_id.0;
    let listed = api.get(&format!("/api/v1/work-items?project_id={project}"));
    let item = &listed.body["items"][0];
    assert_eq!(item["review"], Value::Null);
    let id = item["id"].as_str().unwrap();
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["reviews"], json!([]));
}

#[test]
fn an_operator_takes_a_pull_request_by_number_and_every_refusal_has_its_code() {
    let mut api = outside_api(
        "[workflow]\npreset = \"review_only\"\n\n[workflow.change_request]\ntrigger = \"manual\"\n",
    );
    let project = api.sim.project_id.0;
    let take = format!("/api/v1/projects/{project}/external-changes");
    let fork = api.sim.world.open_external_change(
        SHOP_REPO,
        saka_testkit::ChangeSpec::new("From a fork", "mallory", "patch-1")
            .fork()
            .draft(),
    );

    let r = api.post_with(
        &take,
        Some("take-1"),
        &[],
        &json!({ "repo": null, "number": fork }),
    );
    assert_eq!(
        (r.status, &r.body["state"]),
        (StatusCode::CREATED, &json!("in_stage"))
    );
    assert_eq!(r.body["stage_phase"], "awaiting_review");
    assert_eq!(r.body["external"]["cause"], "operator");
    assert_eq!(r.body["external"]["actor"], Value::Null);
    assert_eq!(r.body["external"]["from_fork"], true);
    assert_eq!(r.body["available_actions"], json!(["cancel"]));
    let replay = api.post_with(
        &take,
        Some("take-1"),
        &[],
        &json!({ "repo": null, "number": fork }),
    );
    assert_eq!(
        (replay.status, &replay.headers["idempotent-replayed"]),
        (
            StatusCode::CREATED,
            &json!("true").as_str().unwrap().parse().unwrap()
        )
    );
    assert_eq!(replay.body, r.body);
    let id = r.body["id"].as_str().unwrap().to_string();
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["stage_runs"][0]["reason"], "operator");
    assert_eq!(detail.body["stage_runs"][0]["state"], "pending");

    problem(
        &api.post(&take, &[], json!({ "repo": "shop", "number": fork })),
        StatusCode::CONFLICT,
        "review_already_requested",
    );
    problem(
        &api.post(&take, &[], json!({ "repo": null, "number": 999 })),
        StatusCode::NOT_FOUND,
        "change_request_not_found",
    );
    let shut = api.sim.world.open_external_change(
        SHOP_REPO,
        saka_testkit::ChangeSpec::new("Shut", "alice", "shut"),
    );
    api.sim.world.close_outside(shut);
    let r = api.post(&take, &[], json!({ "repo": null, "number": shut }));
    problem(&r, StatusCode::CONFLICT, "change_request_not_open");
    assert_eq!(r.body["params"]["state"], "closed");
    problem(
        &api.post(&take, &[], json!({ "repo": null, "number": 0 })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.post(&take, &[], json!({ "repo": "nope", "number": fork })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.post(
            &take,
            &[],
            json!({ "repo": null, "number": fork, "extra": 1 }),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    api.post(
        &format!("/api/v1/work-items/{id}/actions/cancel"),
        &[],
        json!({ "reason": "not needed" }),
    );
    problem(
        &api.post(&take, &[], json!({ "repo": null, "number": fork })),
        StatusCode::CONFLICT,
        "change_request_tracked",
    );
}

#[test]
fn the_fix_action_starts_a_round_once_and_says_why_it_cannot() {
    let mut api = outside_api(
        "[workflow]\npreset = \"review_only\"\n\n[workflow.stages]\nfix = \"manual\"\n",
    );
    api.sim
        .world
        .script_reviews(vec![saka_testkit::ReviewReply::request_changes(
            "Cover the empty list.",
        )]);
    api.sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    assert!(api.sim.run_until(STEPS, |s| {
        s.externals()
            .iter()
            .any(|t| t.is_at(Stage::Review, StagePhase::Reviewed))
    }));
    let id = api.sim.externals()[0].item.id.0;
    let fix = format!("/api/v1/work-items/{id}/actions/fix");
    let shown = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(shown.body["available_actions"], json!(["cancel", "fix"]));

    problem(
        &api.post(&fix, &[], json!({ "extra": true })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    let r = api.post(&fix, &[], json!({}));
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(
        r.body["stage"],
        Value::Null,
        "the environment is being made"
    );
    assert_eq!(r.body["available_actions"], json!(["cancel"]));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["stage_runs"][1],
        json!({
            "id": detail.body["stage_runs"][1]["id"], "stage": "fix", "attempt": 1,
            "state": "pending", "trigger": "manual", "reason": "operator",
            "head_sha": null, "round": 1, "failure": null,
            "started_at": null, "ended_at": null,
        })
    );
    let again = api.post(&fix, &[], json!({}));
    problem(&again, StatusCode::CONFLICT, "fix_not_available");
    assert_eq!(again.body["params"]["reason"], "no_findings");
}

#[test]
fn the_fix_action_refuses_a_task_made_from_a_spec_step() {
    let mut api = takeover_api();
    let id = api.sim.task(1).item.id.0;
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingMerge)
    }));
    problem(
        &api.post(
            &format!("/api/v1/work-items/{id}/actions/fix"),
            &[],
            json!({}),
        ),
        StatusCode::CONFLICT,
        "unsupported_in_this_version",
    );
}

#[test]
fn the_review_action_asks_once_per_head_and_again_after_a_push() {
    let mut api = outside_api(
        "[workflow]\npreset = \"review_only\"\n\n[workflow.stages]\nreview = \"manual\"\n",
    );
    let number = api
        .sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    wait_for_outside_task(&mut api);
    let id = api.sim.all_tasks()[0].item.id.0;
    let review = format!("/api/v1/work-items/{id}/actions/review");
    let shown = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(shown.body["available_actions"], json!(["cancel", "review"]));

    let r = api.post(&review, &[], json!({}));
    assert_eq!(
        (r.status, &r.body["stage_phase"]),
        (StatusCode::ACCEPTED, &json!("awaiting_review"))
    );
    assert_eq!(r.body["available_actions"], json!(["cancel"]));
    let again = api.post(&review, &[], json!({}));
    problem(&again, StatusCode::CONFLICT, "review_already_requested");
    assert_eq!(
        again.body["params"]["head_sha"],
        r.body["change_request"]["head_sha"]
    );
    problem(
        &api.post(&review, &[], json!({ "extra": true })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );

    let moved = api.sim.world.push_to_change(SHOP_REPO, number);
    assert!(api.sim.run_until(STEPS, |s| {
        s.all_tasks()[0].is_at(Stage::Review, StagePhase::AwaitingTrigger)
    }));
    let r = api.post(&review, &[], json!({}));
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["change_request"]["head_sha"], moved);
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["stage_runs"].as_array().unwrap().len(), 2);

    api.sim.world.merge_outside(number);
    assert!(api.sim.run_until(STEPS, |s| s.all_tasks().is_empty()));
    problem(
        &api.post(&review, &[], json!({})),
        StatusCode::CONFLICT,
        "invalid_state",
    );
}

#[test]
fn taking_an_existing_waiting_task_answers_ok() {
    let mut api = outside_api(
        "[workflow]\npreset = \"review_only\"\n\n[workflow.stages]\nreview = \"manual\"\n",
    );
    let project = api.sim.project_id.0;
    let take = format!("/api/v1/projects/{project}/external-changes");
    let number = api
        .sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    wait_for_outside_task(&mut api);
    let r = api.post(&take, &[], json!({ "repo": null, "number": number }));
    assert_eq!(
        (r.status, &r.body["stage_phase"]),
        (StatusCode::OK, &json!("awaiting_review"))
    );
}

#[test]
fn a_spec_task_is_not_an_outside_change() {
    let mut api = outside_api(
        "[workflow]\npreset = \"custom\"\nspec = true\n\n[workflow.change_request]\n\n[workflow.stages]\ndev = \"auto\"\nreview = \"auto\"\nmerge = \"manual\"\n",
    );
    let project = api.sim.project_id.0;
    let take = format!("/api/v1/projects/{project}/external-changes");
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| !s.world.prs().is_empty()));
    let own = s_own_number(&api);
    problem(
        &api.post(&take, &[], json!({ "repo": null, "number": own })),
        StatusCode::CONFLICT,
        "change_request_owned",
    );
    let step = api.sim.task(1).item.id.0;
    problem(
        &api.post(
            &format!("/api/v1/work-items/{step}/actions/review"),
            &[],
            json!({}),
        ),
        StatusCode::CONFLICT,
        "unsupported_in_this_version",
    );
}

fn s_own_number(api: &Api) -> u64 {
    api.sim
        .world
        .prs()
        .iter()
        .find(|p| p.meta.author == saka_testkit::BOT_AUTHOR)
        .map(|p| p.number)
        .unwrap()
}

#[test]
fn a_project_without_the_entry_refuses_to_take_a_pull_request() {
    let mut api = outside_api("");
    let project = api.sim.project_id.0;
    let number = api
        .sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    let r = api.post(
        &format!("/api/v1/projects/{project}/external-changes"),
        &[],
        json!({ "repo": null, "number": number }),
    );
    problem(&r, StatusCode::CONFLICT, "entry_point_disabled");
    assert_eq!(r.body["params"], json!({ "entry": "change_request" }));
}

#[test]
fn merge_waits_for_the_gate_and_actions_check_state_and_reason() {
    let cfg = SimConfig {
        ci: CiScript::Silent,
        ..SimConfig::default()
    };
    let mut cfg = cfg;
    cfg.operator.merge = false;
    let mut api = Api::new(cfg);
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingCi)
    }));
    let id = api.sim.task(1).item.id.0;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    let etag = detail.headers["etag"].to_str().unwrap().to_string();
    assert_eq!(etag, format!("W/\"{}\"", detail.body["version"]));
    assert_eq!(
        detail.body["available_actions"],
        json!(["cancel", "takeover"])
    );
    assert_eq!(detail.body["stage_runs"][0]["stage"], "dev");

    let merge = format!("/api/v1/work-items/{id}/actions/merge");
    problem(
        &api.post(&merge, &[], json!({})),
        StatusCode::PRECONDITION_REQUIRED,
        "precondition_required",
    );
    problem(
        &api.post(&merge, &[("if-match", "W/\"1\"")], json!({})),
        StatusCode::PRECONDITION_FAILED,
        "version_stale",
    );
    let r = api.post(&merge, &[("if-match", &etag)], json!({}));
    problem(&r, StatusCode::CONFLICT, "merge_not_ready");
    assert_eq!(r.body["params"]["gate_outcome"], Value::Null);
    assert_eq!(
        r.body["params"]["head_sha"],
        detail.body["change_request"]["head_sha"]
    );

    api.sim.world.set_ci(CiScript::Pass);
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingMerge)
    }));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["available_actions"],
        json!(["merge", "cancel", "takeover"])
    );
    let gates = detail.body["gates"].as_array().unwrap();
    let sources: Vec<(&str, &str, bool)> = gates
        .iter()
        .map(|g| {
            (
                g["source"].as_str().unwrap(),
                g["outcome"].as_str().unwrap(),
                g["required"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(sources, [("scm", "passed", true), ("saka", "passed", true)]);
    assert_eq!(detail.body["change_request"]["merged_at"], Value::Null);
    let etag = detail.headers["etag"].to_str().unwrap().to_string();
    let r = api.post(&merge, &[("if-match", &etag)], json!({ "reason": null }));
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["stage_phase"], "queued");
    assert!(
        api.sim
            .run_until(STEPS, |s| s.task(1).item.stage == Some(Stage::Sync)
                || s.task(1).item.state == WorkItemState::Done)
    );
    let merged = api.get(&format!("/api/v1/work-items/{id}"));
    let merged_at = merged.body["change_request"]["merged_at"].as_str().unwrap();
    assert!(merged_at.ends_with('Z'), "{merged_at}");

    let retry = format!("/api/v1/work-items/{id}/actions/retry");
    let r = api.post(&retry, &[], json!({}));
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        r.body["params"]["errors"][0],
        json!({ "field": "reason", "code": "required" })
    );
    let r = api.post(&retry, &[], json!({ "reason": "" }));
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    problem(
        &api.post(&retry, &[], json!({ "reason": "why not" })),
        StatusCode::CONFLICT,
        "invalid_state",
    );

    let s2 = api.sim.task(2).item.id.0;
    let r = api.post(
        &format!("/api/v1/work-items/{s2}/actions/cancel"),
        &[],
        json!({ "reason": "not needed" }),
    );
    assert_eq!(
        (r.status, &r.body["state"]),
        (StatusCode::ACCEPTED, &json!("cancelled"))
    );
    problem(
        &api.post(
            &format!("/api/v1/work-items/{s2}/actions/cancel"),
            &[],
            json!({ "reason": "again" }),
        ),
        StatusCode::CONFLICT,
        "invalid_state",
    );
}

#[test]
fn a_permission_answer_is_delivered_once_and_a_second_answer_is_refused() {
    let mut api = Api::new(SimConfig {
        agent: ask_script(),
        ..SimConfig::default()
    });
    api.sim.approve();
    assert!(
        api.sim
            .run_until(STEPS, |s| !s.task(1).permissions.is_empty())
    );
    let list = api.get("/api/v1/permission-requests?state=pending");
    let items = list.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["summary"], "Bash: make deploy && echo ok");
    let id = items[0]["id"].as_str().unwrap().to_string();
    let work = api.get(&format!(
        "/api/v1/work-items/{}",
        items[0]["owner"]["work_item_id"].as_str().unwrap()
    ));
    assert_eq!(work.body["pending_permission_count"], 1);
    assert_eq!(work.body["permissions_asked"], 1);
    let session = api.get(&format!(
        "/api/v1/sessions/{}",
        items[0]["session_id"].as_str().unwrap()
    ));
    assert_eq!(session.body["state"], "waiting");

    let answer = format!("/api/v1/permission-requests/{id}/answer");
    let r = api.post(
        &answer,
        &[],
        json!({ "decision": "allow", "message": null }),
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        (&r.body["state"], &r.body["answer_source"]),
        (&json!("allowed"), &json!("human:operator:local"))
    );
    problem(
        &api.post(&answer, &[], json!({ "decision": "deny" })),
        StatusCode::CONFLICT,
        "permission_already_answered",
    );
    problem(
        &api.post(&answer, &[], json!({ "decision": "maybe" })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    assert!(api.sim.run_until(STEPS, |s| s.stats().answers_to_cli >= 1));
    for _ in 0..50 {
        api.sim.step();
    }
    assert_eq!(api.sim.stats().answer_frames, 1, "delivered exactly once");
}

#[test]
fn guards_errors_meta_and_pagination_follow_the_conventions() {
    let mut api = Api::new(SimConfig::default());
    let forbidden = api.send(
        Request::get("/api/v1/meta")
            .header("host", "saka.example.com")
            .body(Body::empty())
            .unwrap(),
    );
    problem(&forbidden, StatusCode::FORBIDDEN, "host_not_allowed");
    let r = api.post(
        "/api/v1/projects",
        &[("origin", "https://evil.example")],
        json!({}),
    );
    problem(&r, StatusCode::FORBIDDEN, "origin_not_allowed");
    let r = api.post(
        "/api/v1/projects",
        &[("origin", "http://127.0.0.1:7420")],
        json!({ "nope": 1 }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let r = api.post(
        "/api/v1/projects",
        &[("origin", "http://localhost:5173")],
        json!({ "nope": 1 }),
    );
    assert_eq!(
        r.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "configured origins pass"
    );

    problem(
        &api.get("/api/v1/nothing-here"),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    problem(
        &api.get("/api/v1/specs/not-a-uuid"),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    problem(
        &api.get("/api/v1/work-items?state=sleeping"),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.get("/api/v1/work-items?cursor=%%%"),
        StatusCode::UNPROCESSABLE_ENTITY,
        "cursor_invalid",
    );

    let meta = api.get("/api/v1/meta");
    assert_eq!(
        meta.body,
        json!({
            "server_version": "0.1.0-test",
            "api_version": "1",
            "min_client_api_version": "1",
            "capabilities": ["projects", "spec_approve", "work_item_merge", "work_item_retry", "work_item_cancel", "permission_answer", "events_sse", "spec_draft", "work_item_primary_action", "work_item_takeover"],
        })
    );

    api.sim.approve();
    let first = api.get("/api/v1/work-items?limit=1");
    assert_eq!(first.body["items"].as_array().unwrap().len(), 1);
    let cursor = first.body["next_cursor"].as_str().unwrap().to_string();
    let second = api.get(&format!("/api/v1/work-items?limit=1&cursor={cursor}"));
    assert_eq!(second.body["items"].as_array().unwrap().len(), 1);
    assert_ne!(second.body["items"][0]["id"], first.body["items"][0]["id"]);
    assert!(second.body["next_cursor"].is_null());
    problem(
        &api.get(&format!(
            "/api/v1/work-items?limit=1&state=queued&cursor={cursor}"
        )),
        StatusCode::UNPROCESSABLE_ENTITY,
        "cursor_invalid",
    );
}

#[test]
fn the_committed_openapi_document_matches_the_code() {
    let committed =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/openapi.json")).unwrap();
    assert!(
        committed == saka_api::openapi_json(),
        "run `cargo run -p saka-api --example openapi`"
    );
    let doc: Value = serde_json::from_str(&committed).unwrap();
    assert_eq!(doc["openapi"], "3.1.0");
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            for (status, response) in op["responses"].as_object().unwrap() {
                if status.starts_with('4') || status.starts_with('5') {
                    if path == "/readyz" {
                        continue;
                    }
                    assert!(
                        response["content"]["application/problem+json"].is_object(),
                        "{method} {path} {status} is not problem+json"
                    );
                }
            }
        }
    }
}

#[test]
fn ops_endpoints_report_health_readiness_and_metrics() {
    let api = Api::new(SimConfig::default());
    let waiting = AppState::new(ApiConfig::new("0.1.0-test"));
    let early = router(waiting.clone());
    let r = api.sim.block_on(async {
        early
            .oneshot(
                Request::get("/readyz")
                    .header("host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(api.get("/healthz").body, json!({ "status": "ok" }));

    let r = api.get("/readyz");
    assert_eq!(
        r.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "workers not started yet"
    );
    assert_eq!(r.body["checks"]["db"], "ok");
    assert_eq!(r.body["checks"]["worker"], "failing");

    let engine = api.sim.engine();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let ready = api.sim.block_on(async {
        let running = tokio::spawn(engine.run(1, rx));
        let mut status = StatusCode::SERVICE_UNAVAILABLE;
        for _ in 0..100 {
            let r = api
                .app
                .clone()
                .oneshot(
                    Request::get("/readyz")
                        .header("host", "localhost")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            status = r.status();
            if status == StatusCode::OK {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(true).unwrap();
        running.await.unwrap();
        status
    });
    assert_eq!(ready, StatusCode::OK);

    let text = api.sim.block_on(async {
        let r = api
            .app
            .clone()
            .oneshot(
                Request::get("/metrics")
                    .header("host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.headers()["content-type"], "text/plain; version=0.0.4");
        String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    });
    for family in [
        "saka_build_info",
        "saka_jobs",
        "saka_job_oldest_ready_age_seconds",
        "saka_job_runs_total",
        "saka_sessions_active",
        "saka_permission_requests_pending",
        "saka_environments_teardown_failed",
        "saka_work_items",
        "saka_stage_duration_seconds",
        "saka_adapter_requests_total",
        "saka_http_requests_total",
        "saka_sessions_resumed_total",
        "saka_budget_exhausted_total",
        "saka_usage_tokens_total",
        "saka_usage_cost_usd_micros_total",
        "saka_account_utilization",
        "saka_step_advance_seconds",
        "saka_dod_verifications_total",
    ] {
        assert!(
            text.contains(&format!("# TYPE {family} ")),
            "{family} missing:\n{text}"
        );
    }
    assert!(text.contains("saka_build_info{version=\"0.1.0-test\"} 1"));
    assert!(
        text.contains("saka_http_requests_total{route=\"/readyz\",status=\"200\"}"),
        "{text}"
    );
    let _ = &api.state;
}

#[test]
fn the_event_stream_resumes_after_the_last_event_id_with_keep_alives() {
    let api = Api::new(SimConfig::default());
    let engine = api.sim.engine();
    let start = engine.last_seq().unwrap();
    assert!(start >= 3, "registration wrote events");
    let read = |headers: &[(&str, &str)], until_events: usize| -> String {
        let mut req = Request::get("/api/v1/events").header("host", "127.0.0.1");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = req.body(Body::empty()).unwrap();
        api.sim.block_on(async {
            let r = api.app.clone().oneshot(req).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK);
            assert_eq!(r.headers()["content-type"], "text/event-stream");
            let mut body = r.into_body();
            let mut text = String::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while text.matches("\nid: ").count() + usize::from(text.starts_with("id: "))
                < until_events
                || !text.contains(": keep-alive")
            {
                let frame = tokio::time::timeout_at(deadline, body.frame()).await;
                let Ok(Some(Ok(frame))) = frame else { break };
                if let Some(data) = frame.data_ref() {
                    text.push_str(std::str::from_utf8(data).unwrap());
                }
            }
            text
        })
    };
    let all = read(&[("last-event-id", "0")], usize::try_from(start).unwrap());
    let ids: Vec<i64> = all
        .lines()
        .filter_map(|l| l.strip_prefix("id: "))
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(
        ids,
        (1..=start).collect::<Vec<_>>(),
        "in order, no gap, no duplicate"
    );
    assert!(all.contains(": keep-alive"));
    assert!(all.contains("event: workspace.project.registered.v1"));
    let data = all.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
    let first: Value = serde_json::from_str(data).unwrap();
    assert_eq!(first["seq"], 1);
    assert!(first["occurred_at"].as_str().unwrap().ends_with('Z'));

    let after = read(
        &[("last-event-id", "2")],
        usize::try_from(start - 2).unwrap(),
    );
    let ids: Vec<i64> = after
        .lines()
        .filter_map(|l| l.strip_prefix("id: "))
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(ids, (3..=start).collect::<Vec<_>>());
    let both = read(&[("last-event-id", &start.to_string())], 0);
    assert!(!both.contains("id: "));
    problem(
        &api.get("/api/v1/events?after=abc"),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
}

impl Api {
    fn register_doc(&mut self, path: &str, text: &str) -> Reply {
        self.sim.world.put_doc(path, text.as_bytes());
        let project = self.sim.project_id.0.to_string();
        let r = self.post(
            &format!("/api/v1/projects/{project}/specs"),
            &[],
            json!({ "path": path }),
        );
        assert!(r.status.is_success(), "{}", r.body);
        r
    }

    fn approve_reply(&mut self, spec: &Reply) -> Reply {
        let id = spec.body["id"].as_str().unwrap().to_string();
        let tag = format!("\"{}\"", spec.body["revision"]["id"].as_str().unwrap());
        self.post(
            &format!("/api/v1/specs/{id}/approve"),
            &[("if-match", &tag)],
            json!({}),
        )
    }
}

const PARALLEL_WITH_WARNINGS: &str = "---
saka: spec
depends_on: [base-spec, ghost]
priority: 7
---
# Feature

## Acceptance criteria

- **AC-01**: one.
- **AC-02**: two.

## Steps

| Step | Work | AC | After | Done when |
|------|------|----|-------|-----------|
| S1 | First | AC-01 | | `make test` |
| S2 | Second | AC-01 | S1 | `make test` |
| S3 | Third | AC-01 | | `make test` |
";

#[test]
fn a_spec_shows_priority_dependencies_effective_steps_and_severities() {
    let mut api = Api::new(SimConfig::default());
    let base = api.register_doc("docs/specs/base-spec.md", &one_step_spec("Base", ""));
    let r = api.register_doc("docs/specs/feature.md", PARALLEL_WITH_WARNINGS);
    let spec = r.body["id"].as_str().unwrap().to_string();
    let detail = api.get(&format!("/api/v1/specs/{spec}"));
    let b = &detail.body;
    assert_eq!(b["priority"], 7);
    assert_eq!(
        b["depends_on"],
        json!([
            {"slug": "base-spec", "spec_id": base.body["id"], "state": "ready"},
            {"slug": "ghost", "spec_id": null, "state": null},
        ])
    );
    let after: Vec<&Value> = b["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["after"])
        .collect();
    assert_eq!(after, [&json!([]), &json!(["S1"]), &json!([])]);
    assert_eq!(b["revision"]["parser_version"], 6);
    assert_eq!(b["lint"]["ok"], true);
    assert_eq!(
        b["lint"]["issues"],
        json!([
            {"code": "ac_uncovered", "severity": "warning", "line": 11, "params": {"ac": "AC-02"}},
            {"code": "step_parallel_start", "severity": "warning", "line": 19, "params": {"step": "S3"}},
        ])
    );

    let before = api.last_seq();
    let refused = api.approve_reply(&detail);
    problem(&refused, StatusCode::UNPROCESSABLE_ENTITY, "spec_not_ready");
    assert_eq!(
        refused.body["params"]["issues"],
        json!([{"code": "depends_on_unknown", "severity": "error", "line": 3, "params": {"slug": "ghost"}}])
    );
    assert_eq!(api.last_seq(), before);
}

#[test]
fn a_warnings_only_spec_is_ready_and_approves_and_tasks_show_what_they_wait_for() {
    let mut api = Api::new(SimConfig {
        max_active_tasks: 1,
        ..SimConfig::default()
    });
    let base = api.register_doc("docs/specs/base-spec.md", &one_step_spec("Base", ""));
    let text =
        PARALLEL_WITH_WARNINGS.replace("depends_on: [base-spec, ghost]", "depends_on: [base-spec]");
    let feature = api.register_doc("docs/specs/feature.md", &text);
    assert_eq!(feature.body["state"], "ready");
    let approved = api.approve_reply(&feature);
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.body);
    assert_eq!(approved.body["depends_on"][0]["state"], "ready");
    let base_id = base.body["id"].as_str().unwrap().to_string();
    let spec = feature.body["id"].as_str().unwrap().to_string();

    let items = api.get(&format!("/api/v1/work-items?spec_id={spec}"));
    let items = items.body["items"].as_array().unwrap().clone();
    let by_step = |id: &str| items.iter().find(|i| i["step_id"] == id).unwrap().clone();
    let (s1, s2) = (by_step("S1"), by_step("S2"));
    let waits_on_base = json!({"kind": "spec", "slug": "base-spec", "spec_id": base_id});
    assert_eq!(s1["waiting_on"], json!([waits_on_base]));
    assert_eq!(
        s2["waiting_on"],
        json!([
            {"kind": "step", "step_id": "S1", "work_item_id": s1["id"]},
            waits_on_base,
        ])
    );
    let detail = api.get(&format!(
        "/api/v1/work-items/{}",
        s2["id"].as_str().unwrap()
    ));
    assert_eq!(detail.body["waiting_on"], s2["waiting_on"]);

    let base_approved = api.approve_reply(&base);
    assert_eq!(
        base_approved.status,
        StatusCode::OK,
        "{}",
        base_approved.body
    );
    let base_task = base_approved.body["steps"][0]["work_item_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(api.sim.run_until(STEPS, |s| {
        s.all_tasks().iter().any(|t| {
            t.item.id.0.to_string() == base_task
                && t.item.state != saka_core::vocab::WorkItemState::Queued
        })
    }));
    let running = api.get(&format!("/api/v1/work-items/{base_task}"));
    assert_ne!(running.body["state"], "queued");
    assert_eq!(running.body["waiting_on"], json!([]));
}

#[test]
fn a_revision_from_an_older_parser_must_be_read_again_before_approve() {
    let mut api = Api::new(SimConfig::default());
    let text = one_step_spec("Kept", "");
    let (spec, old) = api.sim.old_parser_spec("kept", &text);
    let before = api.last_seq();
    problem(
        &api.post(
            &format!("/api/v1/specs/{}/approve", spec.0),
            &[("if-match", &format!("\"{}\"", old.0))],
            json!({}),
        ),
        StatusCode::CONFLICT,
        "spec_reparse_required",
    );
    assert_eq!(api.last_seq(), before);

    let again = api.register_doc("docs/specs/kept.md", &text);
    assert_eq!(again.body["id"], spec.0.to_string());
    assert_ne!(again.body["revision"]["id"], old.0.to_string());
    assert_eq!(again.body["revision"]["parser_version"], 6);
    let versions: Vec<i64> = api
        .sim
        .engine()
        .store()
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT parser_version FROM spec_revision WHERE spec_id = ?1 ORDER BY parser_version",
            )?;
            let rows = stmt.query_map([spec.0.to_string()], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<i64>, _>>()?)
        })
        .unwrap();
    assert_eq!(versions, vec![1, 6]);
    assert_eq!(api.approve_reply(&again).status, StatusCode::OK);
}

#[test]
fn an_open_decision_blocks_approve_until_one_option_is_checked() {
    let mut api = Api::new(SimConfig::default());
    let open = format!(
        "{}\n## Decisions\n\n### Q1: Where are uploads stored?\n\n- [ ] **Local disk** (recommended) — one node.\n- [ ] **Object storage** — scales out.\n",
        one_step_spec("Uploads", "")
    );
    let path = "docs/specs/uploads.md";
    let spec = api.register_doc(path, &open);
    assert_eq!(spec.body["state"], "draft");
    assert_eq!(spec.body["lint"]["ok"], false);
    let issues = spec.body["lint"]["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0]["code"], "decision_unanswered");
    assert_eq!(issues[0]["params"], json!({"id": "Q1"}));
    assert_eq!(spec.body["decisions"][0]["chosen"], Value::Null);

    let before = api.last_seq();
    let refused = api.approve_reply(&spec);
    problem(&refused, StatusCode::UNPROCESSABLE_ENTITY, "spec_not_ready");
    assert_eq!(
        refused.body["params"]["issues"][0]["code"],
        "decision_unanswered"
    );
    assert_eq!(api.last_seq(), before);

    let answered = open.replacen("- [ ] **Local disk**", "- [x] **Local disk**", 1);
    assert_eq!(answered.len(), open.len());
    let spec = api.register_doc(path, &answered);
    assert_eq!(spec.body["state"], "ready");
    assert_eq!(spec.body["lint"]["ok"], true);
    assert_eq!(
        spec.body["decisions"],
        json!([{
            "id": "Q1",
            "question": "Where are uploads stored?",
            "line": 16,
            "options": [
                {"text": "**Local disk** (recommended) — one node.", "line": 18, "recommended": true, "chosen": true},
                {"text": "**Object storage** — scales out.", "line": 19, "recommended": false, "chosen": false},
            ],
            "chosen": 1,
        }])
    );
    let id = spec.body["id"].as_str().unwrap().to_string();
    let listed = api.get(&format!("/api/v1/projects/{}/specs", api.sim.project_id.0));
    let item = listed.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(item["decisions"], json!([]));
    assert_eq!(api.approve_reply(&spec).status, StatusCode::OK);
}

#[test]
fn the_spec_template_comes_in_english_and_indonesian() {
    let api = Api::new(SimConfig::default());
    let en = api.get("/api/v1/spec-template");
    assert_eq!(en.status, StatusCode::OK);
    assert_eq!(en.body["locale"], "en");
    assert_eq!(en.body["kind"], "feature");
    assert_eq!(en.body["parser_version"], 6);
    let id = api.get("/api/v1/spec-template?locale=id");
    assert_eq!(id.body["locale"], "id");
    assert_ne!(id.body["content"], en.body["content"]);
    for reply in [&en, &id] {
        let content = reply.body["content"].as_str().unwrap();
        let parsed = saka_spec::parse("example-spec.md", content.as_bytes());
        assert!(parsed.issues.is_empty(), "{:?}", parsed.issues);
        assert!(parsed.is_ready());
    }
    let bad = api.get("/api/v1/spec-template?locale=fr");
    problem(&bad, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(bad.body["params"]["errors"][0]["field"], "locale");
}

#[test]
fn the_spec_template_follows_the_kind() {
    let api = Api::new(SimConfig::default());
    for locale in saka_spec::Locale::ALL {
        for &kind in saka_spec::WorkKind::ALL {
            let reply = api.get(&format!(
                "/api/v1/spec-template?locale={}&kind={}",
                locale.as_str(),
                kind.as_str()
            ));
            assert_eq!(reply.status, StatusCode::OK);
            assert_eq!(reply.body["kind"], kind.as_str());
            assert_eq!(reply.body["locale"], locale.as_str());
            let content = reply.body["content"].as_str().unwrap();
            assert_eq!(content, saka_spec::template(locale, kind));
            let parsed = saka_spec::parse("example-spec.md", content.as_bytes());
            assert!(parsed.issues.is_empty(), "{:?}", parsed.issues);
            assert_eq!(parsed.model.unwrap().kind, kind);
        }
    }
    let bad = api.get("/api/v1/spec-template?kind=hotfix");
    problem(&bad, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(bad.body["params"]["errors"][0]["field"], "kind");
    assert_eq!(bad.body["params"]["errors"][0]["code"], "invalid");
}

const APPROVAL: &str = "docs/specs/approval.md";

fn rows(api: &Api, sql: &str) -> Vec<String> {
    api.sim
        .engine()
        .store()
        .read(|c| {
            let mut stmt = c.prepare(sql)?;
            let out = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
        .unwrap()
}

impl Api {
    fn spec_id(r: &Reply) -> saka_core::ids::SpecId {
        saka_core::ids::SpecId(r.body["id"].as_str().unwrap().parse().unwrap())
    }

    fn run_to(&mut self, spec: saka_core::ids::SpecId, step: usize, state: WorkItemState) {
        assert!(
            self.sim
                .run_until(STEPS, |s| s.tasks_of(spec)[step - 1].item.state == state),
            "S{step} never reached {state}"
        );
    }

    fn items(&self, spec: &str) -> Vec<Value> {
        let r = self.get(&format!("/api/v1/work-items?spec_id={spec}&limit=200"));
        let mut items = r.body["items"].as_array().unwrap().clone();
        items.sort_by_key(|i| i["step_index"].as_u64());
        items
    }

    fn approve_tag(&mut self, spec: &str, revision: &str) -> Reply {
        let tag = format!("\"{revision}\"");
        self.post(
            &format!("/api/v1/specs/{spec}/approve"),
            &[("if-match", &tag)],
            json!({}),
        )
    }

    fn get_text(&self, path: &str) -> String {
        self.sim.block_on(async {
            let r = self
                .app
                .clone()
                .oneshot(
                    Request::get(path)
                        .header("host", "localhost")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
        })
    }

    fn withdraw(&mut self, spec: &str, reason: &str) -> Reply {
        self.post(
            &format!("/api/v1/specs/{spec}/withdraw"),
            &[],
            json!({ "reason": reason }),
        )
    }
}

fn kinds(events: &[saka_engine::StoredEvent]) -> Vec<&str> {
    events.iter().map(|e| e.kind.as_str()).collect()
}

#[test]
fn re_approval_repins_supersedes_restores_and_adds_as_the_plan_said() {
    let mut api = Api::new(SimConfig {
        max_active_tasks: 1,
        ..SimConfig::default()
    });
    let base = api.register_doc("docs/specs/base-spec.md", &one_step_spec("Base", ""));
    let base_id = base.body["id"].as_str().unwrap().to_string();
    let v1 = api.register_doc(
        APPROVAL,
        &approval_spec(
            "",
            &[("One", "AC-01"), ("Two", "AC-02"), ("Three", "AC-02")],
        ),
    );
    let spec = v1.body["id"].as_str().unwrap().to_string();
    let first = api.approve_reply(&v1);
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["revision_plan"], Value::Null);
    let approved_at = first.body["approved_at"].clone();
    api.run_to(Api::spec_id(&v1), 1, WorkItemState::Done);
    let items = api.items(&spec);
    let ids: Vec<String> = items
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(items[1]["state"], "queued");
    assert_eq!(items[2]["state"], "queued");

    let v2 = api.register_doc(
        APPROVAL,
        &approval_spec(
            "depends_on: [base-spec]\npriority: 5\n",
            &[("One", "AC-01"), ("Two, rewritten", "AC-01, AC-02")],
        ),
    );
    let v1_rev = v1.body["revision"]["id"].as_str().unwrap().to_string();
    let v2_rev = v2.body["revision"]["id"].as_str().unwrap().to_string();
    assert_eq!(v2.body["state"], "approved");
    let plan = api.get(&format!("/api/v1/specs/{spec}")).body["revision_plan"].clone();
    assert_eq!(
        plan,
        json!({
            "from_revision_id": v1_rev,
            "to_revision_id": v2_rev,
            "ready": true,
            "steps": [
                {"step_id": "S1", "action": "keep", "work_item_id": ids[0], "reason": null, "fields": []},
                {"step_id": "S2", "action": "repin", "work_item_id": ids[1], "reason": null, "fields": []},
                {"step_id": "S3", "action": "supersede", "work_item_id": ids[2], "reason": null, "fields": []},
            ]
        })
    );

    let before = api.last_seq();
    let r = api.approve_tag(&spec, &v2_rev);
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["approved_revision"]["id"], v2_rev.as_str());
    assert_eq!(r.body["approved_at"], approved_at);
    assert_eq!(r.body["priority"], 5);
    assert_eq!(r.body["revision_plan"], Value::Null);
    let events = api.sim.engine().events_after(before, 100).unwrap();
    let mine: Vec<_> = events
        .iter()
        .filter(|e| e.correlation_id == events[0].correlation_id)
        .cloned()
        .collect();
    assert_eq!(
        kinds(&mine),
        [
            "spec.spec.approved",
            "delivery.work_item.repinned",
            "delivery.work_item.superseded"
        ]
    );
    assert_eq!(mine[0].payload["previous_revision_id"], v1_rev.as_str());
    let planned: Vec<(&str, &Value)> = plan["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["action"] != "keep")
        .map(|s| (s["action"].as_str().unwrap(), &s["work_item_id"]))
        .collect();
    let happened: Vec<(&str, &Value)> = mine[1..]
        .iter()
        .map(|e| {
            let action = match e.kind.as_str() {
                "delivery.work_item.repinned" => "repin",
                "delivery.work_item.superseded" => "supersede",
                other => other,
            };
            (action, &e.payload["work_item_id"])
        })
        .collect();
    assert_eq!(planned, happened);

    let items = api.items(&spec);
    assert_eq!(items[0]["spec_revision_id"], v1_rev.as_str());
    assert_eq!(items[1]["spec_revision_id"], v2_rev.as_str());
    assert_eq!(items[1]["work"], "Two, rewritten");
    assert_eq!(items[1]["priority"], 5);
    assert_eq!(items[2]["state"], "superseded");
    assert_eq!(items[2]["available_actions"], json!([]));
    assert_eq!(items[2]["waiting_on"], json!([]));
    assert_eq!(
        items[1]["waiting_on"],
        json!([{"kind": "spec", "slug": "base-spec", "spec_id": base_id}])
    );
    assert_eq!(
        rows(&api, "SELECT depends_on_slug FROM spec_dependency"),
        vec!["base-spec"]
    );
    assert_eq!(
        rows(
            &api,
            "SELECT w.step_id || '>' || p.step_id FROM work_item_dependency d
               JOIN work_item w ON w.id = d.work_item_id JOIN work_item p ON p.id = d.depends_on_work_item_id
             WHERE w.spec_id = (SELECT id FROM spec WHERE slug = 'approval') ORDER BY 1"
        ),
        vec!["S2>S1", "S3>S2"]
    );
    problem(
        &api.post(
            &format!("/api/v1/work-items/{}/actions/cancel", ids[2]),
            &[],
            json!({ "reason": "stop" }),
        ),
        StatusCode::CONFLICT,
        "invalid_state",
    );
    let metrics = api.get_text("/metrics");
    assert!(
        metrics.contains("saka_work_items{state=\"superseded\"} 1"),
        "{metrics}"
    );
    problem(
        &api.approve_tag(&spec, &v2_rev),
        StatusCode::CONFLICT,
        "spec_already_approved",
    );

    let v3 = api.register_doc(
        APPROVAL,
        &approval_spec(
            "",
            &[
                ("One", "AC-01"),
                ("Two, rewritten", "AC-01, AC-02"),
                ("Three, back", "AC-02"),
                ("Four", "AC-02"),
            ],
        ),
    );
    let v3_rev = v3.body["revision"]["id"].as_str().unwrap().to_string();
    let before = api.last_seq();
    let r = api.approve_tag(&spec, &v3_rev);
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["approved_at"], approved_at);
    let events = api.sim.engine().events_after(before, 100).unwrap();
    let mine: Vec<_> = events
        .iter()
        .filter(|e| e.correlation_id == events[0].correlation_id)
        .cloned()
        .collect();
    assert_eq!(
        kinds(&mine),
        [
            "spec.spec.approved",
            "delivery.work_item.repinned",
            "delivery.work_item.repinned",
            "delivery.work_item.created"
        ]
    );
    assert_eq!(mine[1].payload["restored"], false);
    assert_eq!(mine[2].payload["work_item_id"], ids[2].as_str());
    assert_eq!(mine[2].payload["restored"], true);
    let items = api.items(&spec);
    assert_eq!(items.len(), 4);
    assert_eq!(items[2]["state"], "queued");
    assert_eq!(items[2]["task_key"], "approval/s3");
    assert_eq!(items[2]["branch"], "saka/approval/s3");
    assert_eq!(items[2]["spec_revision_id"], v3_rev.as_str());
    assert_eq!(items[3]["task_key"], "approval/s4");
    assert_eq!(
        rows(&api, "SELECT depends_on_slug FROM spec_dependency"),
        Vec::<String>::new()
    );
    assert_eq!(
        rows(
            &api,
            "SELECT w.step_id || '>' || p.step_id FROM work_item_dependency d
               JOIN work_item w ON w.id = d.work_item_id JOIN work_item p ON p.id = d.depends_on_work_item_id
             WHERE w.spec_id = (SELECT id FROM spec WHERE slug = 'approval') ORDER BY 1"
        ),
        vec!["S2>S1", "S3>S2", "S4>S3"]
    );
}

#[test]
fn re_approval_refuses_changes_to_started_steps_without_writing() {
    let mut api = Api::new(SimConfig {
        max_active_tasks: 1,
        ..SimConfig::default()
    });
    let v1 = api.register_doc(
        APPROVAL,
        "---\nsaka: spec\n---\n# Approval\n\n## Acceptance criteria\n\n- **AC-01**: one.\n- **AC-02**: two.\n\n## Steps\n\n| Step | Work | AC | After | Done when |\n|------|------|----|-------|-----------|\n| S1 | One | AC-01 | | `make test` |\n| S2 | Two | AC-02 | S1 | `make test` |\n| S3 | Three | AC-02 | S2 | `make test` |\n",
    );
    let spec = v1.body["id"].as_str().unwrap().to_string();
    assert_eq!(api.approve_reply(&v1).status, StatusCode::OK);
    api.run_to(Api::spec_id(&v1), 1, WorkItemState::Done);
    let s1 = api.items(&spec)[0]["id"].as_str().unwrap().to_string();
    let table = |s1_row: &str| {
        format!(
            "---\nsaka: spec\n---\n# Approval\n\n## Acceptance criteria\n\n- **AC-01**: one.\n- **AC-02**: two.\n\n## Steps\n\n| Step | Work | AC | After | Done when |\n|------|------|----|-------|-----------|\n{s1_row}\n| S2 | Two | AC-01, AC-02 | | `make test` |\n| S3 | Three | AC-02 | S2 | `make test` |\n"
        )
    };
    let snapshot = |api: &Api| {
        (
            rows(
                api,
                "SELECT id || state || spec_revision_id || work || version FROM work_item ORDER BY id",
            ),
            rows(
                api,
                "SELECT state || approved_revision_id || approved_at FROM spec WHERE slug = 'approval'",
            ),
            api.last_seq(),
        )
    };
    let cases = [
        ("| S1 | One, changed | AC-01 | | `make test` |", "work"),
        ("| S1 | One | AC-01, AC-02 | | `make test` |", "ac"),
        ("| S1 | One | AC-01 | | `make check` |", "commands"),
        ("| S1 | One | AC-01 | S2 | `make test` |", "after"),
    ];
    for (row, field) in cases {
        let r = api.register_doc(APPROVAL, &table(row));
        let revision = r.body["revision"]["id"].as_str().unwrap().to_string();
        let before = snapshot(&api);
        let refused = api.approve_tag(&spec, &revision);
        problem(&refused, StatusCode::CONFLICT, "revision_conflict");
        assert_eq!(
            refused.body["params"]["steps"],
            json!([{"step_id": "S1", "reason": "changed", "fields": [field], "work_item_id": s1, "state": "done"}]),
            "{field}"
        );
        assert_eq!(snapshot(&api), before, "{field}");
        let plan = api.get(&format!("/api/v1/specs/{spec}")).body["revision_plan"].clone();
        assert_eq!(plan["ready"], false);
        assert_eq!(plan["steps"][0]["action"], "conflict");
    }

    let mut api = Api::new(SimConfig {
        max_active_tasks: 1,
        ..SimConfig::default()
    });
    let v1 = api.register_doc(
        APPROVAL,
        &approval_spec("", &[("One", "AC-01"), ("Two", "AC-02")]),
    );
    let spec = v1.body["id"].as_str().unwrap().to_string();
    assert_eq!(api.approve_reply(&v1).status, StatusCode::OK);
    api.run_to(Api::spec_id(&v1), 2, WorkItemState::Admitted);
    let s2 = api.items(&spec)[1]["id"].as_str().unwrap().to_string();
    let shorter = api.register_doc(APPROVAL, &approval_spec("", &[("One", "AC-01")]));
    let revision = shorter.body["revision"]["id"].as_str().unwrap().to_string();
    let before = snapshot(&api);
    let refused = api.approve_tag(&spec, &revision);
    problem(&refused, StatusCode::CONFLICT, "revision_conflict");
    assert_eq!(
        refused.body["params"]["steps"],
        json!([{"step_id": "S2", "reason": "removed", "fields": [], "work_item_id": s2, "state": "admitted"}])
    );
    assert_eq!(snapshot(&api), before);
}

#[test]
fn re_approval_runs_the_checks_of_the_first_approval() {
    let mut api = Api::new(SimConfig {
        max_active_tasks: 0,
        ..SimConfig::default()
    });
    let v1 = api.register_doc(
        APPROVAL,
        &approval_spec("", &[("One", "AC-01"), ("Two", "AC-02")]),
    );
    let spec = v1.body["id"].as_str().unwrap().to_string();
    let v1_rev = v1.body["revision"]["id"].as_str().unwrap().to_string();
    assert_eq!(api.approve_reply(&v1).status, StatusCode::OK);
    let unchanged = |api: &Api| {
        (
            rows(
                api,
                "SELECT state || approved_revision_id FROM spec WHERE slug = 'approval'",
            ),
            api.last_seq(),
        )
    };

    let bad = api.register_doc(
        APPROVAL,
        &approval_spec("", &[("One", "AC-01"), ("Two", "AC-09")]),
    );
    assert_eq!(bad.body["state"], "approved");
    assert_eq!(bad.body["lint"]["ok"], false);
    let before = unchanged(&api);
    problem(
        &api.approve_reply(&bad),
        StatusCode::UNPROCESSABLE_ENTITY,
        "spec_not_ready",
    );
    problem(
        &api.approve_tag(&spec, &v1_rev),
        StatusCode::PRECONDITION_FAILED,
        "revision_stale",
    );
    assert_eq!(unchanged(&api), before);

    let ghost = api.register_doc(
        APPROVAL,
        &approval_spec(
            "depends_on: [ghost]\n",
            &[("One", "AC-01"), ("Two", "AC-02"), ("Three", "AC-02")],
        ),
    );
    let before = unchanged(&api);
    let refused = api.approve_reply(&ghost);
    problem(&refused, StatusCode::UNPROCESSABLE_ENTITY, "spec_not_ready");
    assert_eq!(
        refused.body["params"]["issues"][0]["code"],
        "depends_on_unknown"
    );
    assert_eq!(unchanged(&api), before);

    let old = api
        .sim
        .old_parser_revision(Api::spec_id(&v1), "an old reading");
    let before = unchanged(&api);
    problem(
        &api.approve_tag(&spec, &old.0.to_string()),
        StatusCode::CONFLICT,
        "spec_reparse_required",
    );
    assert_eq!(unchanged(&api), before);

    let other = api.add_other_project("unused.md", &one_step_spec("Unused", ""));
    let other = saka_core::ids::ProjectId(other.parse().unwrap());
    api.sim.occupy_branch(other, "saka/approval/s3");
    let longer = api.register_doc(
        APPROVAL,
        &approval_spec(
            "",
            &[("One", "AC-01"), ("Two", "AC-02"), ("Three", "AC-02")],
        ),
    );
    let before = unchanged(&api);
    let refused = api.approve_reply(&longer);
    problem(&refused, StatusCode::CONFLICT, "task_branch_conflict");
    assert_eq!(
        refused.body["params"]["branches"],
        json!(["saka/approval/s3"])
    );
    assert_eq!(unchanged(&api), before);

    let mut api = Api::new(SimConfig::default());
    let solo = api.register_doc("docs/specs/solo.md", &one_step_spec("Solo", ""));
    let solo_id = solo.body["id"].as_str().unwrap().to_string();
    assert_eq!(api.approve_reply(&solo).status, StatusCode::OK);
    assert!(api.sim.run_until(STEPS, |s| {
        s.spec_of(Api::spec_id(&solo)).state == saka_core::vocab::SpecState::Shipped
    }));
    let later = api.register_doc("docs/specs/solo.md", &one_step_spec("Solo again", ""));
    assert_eq!(later.body["state"], "shipped");
    assert_eq!(later.body["revision_plan"], Value::Null);
    let refused = api.approve_reply(&later);
    problem(&refused, StatusCode::CONFLICT, "invalid_state");
    assert_eq!(refused.body["params"]["state"], "shipped");
    problem(
        &api.withdraw(&solo_id, "late"),
        StatusCode::CONFLICT,
        "invalid_state",
    );
}

#[test]
fn withdraw_closes_a_spec_that_has_no_active_tasks() {
    let mut api = Api::new(SimConfig {
        max_active_tasks: 1,
        ..SimConfig::default()
    });
    let draft = api.register_doc(
        "docs/specs/draft.md",
        &approval_spec("", &[("One", "AC-09")]),
    );
    assert_eq!(draft.body["state"], "draft");
    let r = api.withdraw(draft.body["id"].as_str().unwrap(), "not now");
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["state"], "withdrawn");
    let ready = api.register_doc("docs/specs/ready.md", &one_step_spec("Ready", ""));
    let r = api.withdraw(ready.body["id"].as_str().unwrap(), "not now");
    assert_eq!(r.body["state"], "withdrawn");
    assert_eq!(r.body["approved_revision"], Value::Null);

    let target = api.register_doc(
        APPROVAL,
        &approval_spec(
            "",
            &[("One", "AC-01"), ("Two", "AC-02"), ("Three", "AC-02")],
        ),
    );
    let spec = target.body["id"].as_str().unwrap().to_string();
    let later = api.register_doc(
        "docs/specs/later.md",
        &one_step_spec("Later", "depends_on: [approval]\n"),
    );
    assert_eq!(api.approve_reply(&target).status, StatusCode::OK);
    assert_eq!(api.approve_reply(&later).status, StatusCode::OK);
    for reason in [String::new(), "x".repeat(501)] {
        problem(
            &api.withdraw(&spec, &reason),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        );
    }

    api.run_to(Api::spec_id(&target), 1, WorkItemState::InStage);
    let items = api.items(&spec);
    let before = api.last_seq();
    let busy = api.withdraw(&spec, "not needed");
    problem(&busy, StatusCode::CONFLICT, "spec_has_active_tasks");
    assert_eq!(
        busy.body["params"]["tasks"],
        json!([{"work_item_id": items[0]["id"], "step_id": "S1", "state": "in_stage"}])
    );
    assert_eq!(api.last_seq(), before);

    api.run_to(Api::spec_id(&target), 1, WorkItemState::Done);
    let cancelled = api.post(
        &format!(
            "/api/v1/work-items/{}/actions/cancel",
            items[1]["id"].as_str().unwrap()
        ),
        &[],
        json!({ "reason": "not this one" }),
    );
    assert_eq!(cancelled.status, StatusCode::ACCEPTED, "{}", cancelled.body);

    let path = format!("/api/v1/specs/{spec}/withdraw");
    let body = json!({ "reason": "not needed" });
    let before = api.last_seq();
    let r = api.post_with(&path, Some("withdraw-once"), &[], &body);
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["state"], "withdrawn");
    assert_eq!(
        r.body["approved_revision"]["id"],
        target.body["revision"]["id"]
    );
    let events = api.sim.engine().events_after(before, 100).unwrap();
    assert_eq!(
        kinds(&events),
        ["spec.spec.withdrawn", "delivery.work_item.superseded"]
    );
    assert_eq!(events[0].payload["reason"], "not needed");
    assert_eq!(events[1].payload["reason"], "spec_withdrawn");
    let states: Vec<Value> = api
        .items(&spec)
        .iter()
        .map(|i| i["state"].clone())
        .collect();
    assert_eq!(states, ["done", "cancelled", "superseded"]);
    let replay = api.post_with(&path, Some("withdraw-once"), &[], &body);
    assert_eq!(replay.status, StatusCode::OK);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(replay.body, r.body);
    problem(
        &api.withdraw(&spec, "again"),
        StatusCode::CONFLICT,
        "invalid_state",
    );

    let again = api.register_doc(
        APPROVAL,
        &approval_spec(
            "",
            &[
                ("One", "AC-01"),
                ("Two", "AC-02"),
                ("Three, changed", "AC-02"),
            ],
        ),
    );
    assert_eq!(again.body["state"], "withdrawn");
    problem(
        &api.approve_reply(&again),
        StatusCode::CONFLICT,
        "invalid_state",
    );

    let waiting = api.items(later.body["id"].as_str().unwrap());
    assert_eq!(waiting[0]["state"], "queued");
    assert_eq!(
        waiting[0]["waiting_on"],
        json!([{"kind": "spec", "slug": "approval", "spec_id": spec}])
    );
}

#[test]
fn metrics_count_the_environments_that_wait_for_cleanup() {
    let mut api = Api::new(SimConfig::default());
    let before = api.get_text("/metrics");
    assert!(
        before.contains("\nsaka_environments_teardown_failed 0\n"),
        "{before}"
    );
    api.sim.world.refuse_teardowns(true);
    api.sim.approve();
    assert!(api.sim.run_to_shipped(STEPS));
    let after = api.get_text("/metrics");
    assert!(
        after.contains("\nsaka_environments_teardown_failed 2\n"),
        "{after}"
    );
}

fn hang_script() -> AgentScript {
    AgentScript {
        outcome: AgentOutcome::Hang,
        ..AgentScript::default()
    }
}

fn running_session(api: &mut Api) -> (String, String) {
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).session.is_some_and(|x| {
            x.state == saka_core::vocab::SessionState::Running && x.cli_session_id.is_some()
        })
    }));
    let t = api.sim.task(1);
    (t.item.id.to_string(), t.session.unwrap().id.to_string())
}

fn rejected(api: &Api, path: &str, field: &str, code: &str) {
    let r = api.get(path);
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        r.body["params"]["errors"][0],
        json!({ "field": field, "code": code }),
        "{path}"
    );
}

#[test]
fn runtime_lists_filter_by_exactly_one_run_owner() {
    let mut api = Api::new(SimConfig {
        agent: hang_script(),
        ..SimConfig::default()
    });
    let (item, sid) = running_session(&mut api);
    let stage_run = api.sim.task(1).session.unwrap().owner.stage_run_id();
    let draft = uuid::Uuid::now_v7();

    let list = api.get(&format!("/api/v1/sessions?work_item_id={item}"));
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.body["items"][0]["id"], sid.as_str());
    assert_eq!(
        list.body["items"][0]["owner"],
        json!({ "kind": "stage_run", "work_item_id": item, "stage_run_id": stage_run })
    );
    assert!(list.body["items"][0].get("work_item_id").is_none());
    assert!(list.body["items"][0].get("stage_run_id").is_none());
    let drafts = api.get(&format!("/api/v1/sessions?spec_draft_id={draft}"));
    assert_eq!(drafts.status, StatusCode::OK);
    assert_eq!(drafts.body["items"], json!([]));

    rejected(&api, "/api/v1/sessions", "work_item_id", "required");
    for path in [
        "/api/v1/sessions",
        "/api/v1/permission-requests",
        "/api/v1/usage-records",
    ] {
        rejected(
            &api,
            &format!("{path}?work_item_id={item}&spec_draft_id={draft}"),
            "spec_draft_id",
            "exclusive",
        );
        rejected(
            &api,
            &format!("{path}?spec_draft_id=nope"),
            "spec_draft_id",
            "invalid",
        );
    }
    for path in ["/api/v1/permission-requests", "/api/v1/usage-records"] {
        let r = api.get(&format!("{path}?spec_draft_id={draft}"));
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(r.body["items"], json!([]));
    }
}

#[test]
fn operators_steer_interrupt_and_stop_a_session_over_the_api() {
    let mut api = Api::new(SimConfig {
        agent: hang_script(),
        ..SimConfig::default()
    });
    let (item, sid) = running_session(&mut api);
    let list = api.get(&format!("/api/v1/sessions?work_item_id={item}"));
    assert_eq!(list.status, StatusCode::OK);
    let items = list.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0]["available_actions"],
        json!(["steer", "interrupt", "stop"])
    );
    assert_eq!(items[0]["resumed_from_session_id"], Value::Null);
    problem(
        &api.get("/api/v1/sessions"),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );

    let steer = format!("/api/v1/sessions/{sid}/steer");
    let r = api.post_with(
        &steer,
        Some("steer-1"),
        &[],
        &json!({ "text": "use the helper" }),
    );
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["state"], "running");
    let again = api.post_with(
        &steer,
        Some("steer-1"),
        &[],
        &json!({ "text": "use the helper" }),
    );
    assert_eq!((again.status, &again.body), (r.status, &r.body), "replayed");
    for bad in [
        json!({ "text": "" }),
        json!({ "text": "x".repeat(4001) }),
        json!({}),
    ] {
        problem(
            &api.post(&steer, &[], bad),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        );
    }
    assert!(api.sim.run_until(STEPS, |s| s.stats().steers_to_cli == 1));
    assert_eq!(
        rows(
            &api,
            "SELECT action || ':' || actor FROM action_request WHERE action = 'session.steer' AND response_status = 202"
        ),
        vec!["session.steer:operator:local"]
    );

    let interrupt = format!("/api/v1/sessions/{sid}/interrupt");
    let r = api.post(&interrupt, &[], json!({}));
    assert_eq!(
        (r.status, &r.body["state"]),
        (StatusCode::ACCEPTED, &json!("interrupted"))
    );
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1)
            .session
            .is_some_and(|x| x.state == saka_core::vocab::SessionState::Idle)
    }));
    assert_eq!(api.sim.task(1).open_blocker(), None);
    problem(
        &api.post(&interrupt, &[], json!({})),
        StatusCode::CONFLICT,
        "invalid_state",
    );
    let r = api.post(&steer, &[], json!({ "text": "try the other way" }));
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);

    let stop = format!("/api/v1/sessions/{sid}/stop");
    problem(
        &api.post(&stop, &[], json!({ "reason": "" })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    let r = api.post(&stop, &[], json!({ "reason": "wrong approach" }));
    assert_eq!(
        (r.status, &r.body["state"]),
        (StatusCode::ACCEPTED, &json!("failed"))
    );
    assert_eq!(
        r.body["end_reason"],
        json!({ "code": "operator_stop", "params": { "reason": "wrong approach" } })
    );
    let work = api.get(&format!("/api/v1/work-items/{item}"));
    assert_eq!(
        (
            &work.body["blocker"]["code"],
            &work.body["blocker"]["params"]
        ),
        (
            &json!("session_failed"),
            &json!({ "cause": "operator_stop", "reason": "wrong approach" })
        )
    );
    problem(
        &api.post(&stop, &[], json!({ "reason": "again" })),
        StatusCode::CONFLICT,
        "invalid_state",
    );
    let missing = format!("/api/v1/sessions/{}/steer", uuid::Uuid::nil());
    problem(
        &api.post(&missing, &[], json!({ "text": "x" })),
        StatusCode::NOT_FOUND,
        "not_found",
    );

    let timeline = api.get(&format!("/api/v1/sessions/{sid}/timeline"));
    assert_eq!(timeline.status, StatusCode::OK);
    let items = timeline.body["items"].as_array().unwrap();
    let offsets: Vec<u64> = items
        .iter()
        .map(|i| i["offset"].as_u64().unwrap())
        .collect();
    assert!(offsets.windows(2).all(|w| w[0] < w[1]), "{offsets:?}");
    let kinds: Vec<&str> = items.iter().map(|i| i["kind"].as_str().unwrap()).collect();
    for kind in ["system", "steer", "result"] {
        assert!(kinds.contains(&kind), "{kinds:?}");
    }
    let page = api.get(&format!("/api/v1/sessions/{sid}/timeline?limit=1"));
    assert_eq!(page.body["items"].as_array().unwrap().len(), 1);
    let next = page.body["next_after"].as_u64().unwrap();
    let rest = api.get(&format!("/api/v1/sessions/{sid}/timeline?after={next}"));
    assert_eq!(
        rest.body["items"].as_array().unwrap().len(),
        items.len() - 1
    );
    problem(
        &api.get(&format!("/api/v1/sessions/{sid}/timeline?limit=501")),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.get(&format!("/api/v1/sessions/{}/timeline", uuid::Uuid::nil())),
        StatusCode::NOT_FOUND,
        "not_found",
    );
}

#[test]
fn a_project_rule_is_added_listed_replayed_and_refused_when_it_is_wrong() {
    let mut api = Api::new(SimConfig {
        rules: vec![saka_core::policy::RuleSpec {
            id: "safe".into(),
            effect: saka_core::policy::Effect::Allow,
            tools: vec!["Bash".into()],
            paths: vec![],
            commands: vec!["ls*".into()],
        }],
        ..SimConfig::default()
    });
    let project = api.sim.project_id.to_string();
    let path = format!("/api/v1/projects/{project}/permission-rules");
    let rule = json!({
        "effect": "deny", "tool": "Bash", "match": "glob", "command": "rm *", "path": null,
        "note": "never delete"
    });

    let first = api.post_with(&path, Some("rule-key"), &[], &rule);
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    assert_eq!(first.body["effect"], json!("deny"));
    assert_eq!(first.body["match"], json!("glob"));
    assert_eq!(first.body["command"], json!("rm *"));
    assert_eq!(first.body["note"], json!("never delete"));
    assert_eq!(first.body["permission_request_id"], Value::Null);
    assert_eq!(first.body["created_by"], json!("human:operator:local"));
    let seq = api.last_seq();
    let replay = api.post_with(&path, Some("rule-key"), &[], &rule);
    assert_eq!(replay.status, StatusCode::CREATED);
    assert_eq!(replay.body, first.body);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(api.last_seq(), seq, "a replay writes no event");

    let duplicate = api.post(&path, &[], rule.clone());
    problem(&duplicate, StatusCode::CONFLICT, "rule_duplicate");
    assert_eq!(duplicate.body["params"]["rule_id"], first.body["id"]);

    let refused = |api: &mut Api, body: Value, status, code| {
        let r = api.post(&path, &[], body);
        problem(&r, status, code);
    };
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    refused(
        &mut api,
        json!({ "effect": "allow", "tool": "Bash", "match": "glob", "command": "*" }),
        unprocessable,
        "rule_too_broad",
    );
    refused(
        &mut api,
        json!({ "effect": "allow", "tool": "Bash", "match": "glob", "command": "[unclosed" }),
        unprocessable,
        "rule_invalid",
    );
    refused(
        &mut api,
        json!({ "effect": "allow", "tool": "Bash", "match": "exact" }),
        unprocessable,
        "rule_invalid",
    );
    refused(
        &mut api,
        json!({ "effect": "deny", "tool": "Edit", "match": "exact", "command": "ls" }),
        unprocessable,
        "rule_invalid",
    );
    refused(
        &mut api,
        json!({ "effect": "deny", "tool": "", "match": "exact" }),
        unprocessable,
        "validation_failed",
    );
    refused(
        &mut api,
        json!({ "effect": "deny", "tool": "Bash", "match": "exact", "command": "x".repeat(2001) }),
        unprocessable,
        "validation_failed",
    );
    refused(
        &mut api,
        json!({ "effect": "deny", "tool": "Bash", "match": "exact", "command": "ls", "note": "n".repeat(501) }),
        unprocessable,
        "validation_failed",
    );
    refused(
        &mut api,
        json!({ "effect": "deny", "tool": "Bash", "match": "exact", "command": "ls", "extra": 1 }),
        unprocessable,
        "validation_failed",
    );
    problem(
        &api.post(
            &format!("/api/v1/projects/{}/permission-rules", uuid::Uuid::nil()),
            &[],
            rule.clone(),
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    );

    let listed = api.get(&path);
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed.body["items"][0]["id"], first.body["id"]);
    assert_eq!(
        listed.body["operator_rules"],
        json!([{
            "id": "safe", "effect": "allow", "tools": ["Bash"], "paths": [], "commands": ["ls*"]
        }])
    );
}

fn asking_npm() -> AgentScript {
    AgentScript {
        ask: Some(("Bash".into(), json!({ "command": "npm install" }))),
        ..AgentScript::default()
    }
}

fn row_counts(api: &Api) -> Vec<(String, i64)> {
    api.sim
        .engine()
        .store()
        .read(|c| {
            let names: Vec<String> = c
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let mut out = Vec::new();
            for name in names {
                let n: i64 = c.query_row(&format!("SELECT count(*) FROM \"{name}\""), [], |r| r.get(0))?;
                out.push((name, n));
            }
            Ok(out)
        })
        .unwrap()
}

#[test]
fn a_preview_lists_the_recent_requests_a_rule_would_change_and_writes_nothing() {
    let mut api = Api::new(SimConfig {
        agent: asking_npm(),
        ..SimConfig::default()
    });
    api.sim.approve();
    assert!(
        api.sim
            .run_until(STEPS, |s| !s.task(1).permissions.is_empty())
    );
    let request = api.sim.task(1).permissions[0].id.to_string();
    let project = api.sim.project_id.to_string();
    let path = format!("/api/v1/projects/{project}/permission-rules/preview");
    let before = row_counts(&api);

    let allow = api.post_with(
        &path,
        None,
        &[],
        &json!({ "effect": "allow", "tool": "Bash", "match": "glob", "command": "npm *" }),
    );
    assert_eq!(allow.status, StatusCode::OK, "{}", allow.body);
    assert_eq!(allow.body["scanned"], json!(1));
    assert_eq!(
        allow.body["changed"],
        json!([{
            "permission_request_id": request, "tool": "Bash", "command": "npm install",
            "before": "ask", "after": "allow"
        }])
    );
    let deny = api.post_with(
        &path,
        None,
        &[],
        &json!({ "effect": "deny", "tool": "Bash", "match": "exact", "command": "npm install" }),
    );
    assert_eq!(deny.body["changed"][0]["after"], json!("deny"));
    let unrelated = api.post_with(
        &path,
        None,
        &[],
        &json!({ "effect": "allow", "tool": "Bash", "match": "glob", "command": "go *" }),
    );
    assert_eq!(unrelated.body["changed"], json!([]));
    assert_eq!(unrelated.body["scanned"], json!(1));

    problem(
        &api.post_with(
            &path,
            None,
            &[],
            &json!({ "effect": "allow", "tool": "Bash", "match": "glob", "command": "*" }),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "rule_too_broad",
    );
    problem(
        &api.post_with(
            &format!(
                "/api/v1/projects/{}/permission-rules/preview",
                uuid::Uuid::nil()
            ),
            None,
            &[],
            &json!({ "effect": "allow", "tool": "Bash", "match": "glob", "command": "go *" }),
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    assert_eq!(row_counts(&api), before, "a preview writes no row");
}

#[test]
fn an_evaluation_names_the_deciding_source_and_each_part_and_writes_nothing() {
    let mut api = Api::new(SimConfig {
        rules: vec![saka_core::policy::RuleSpec {
            id: "safe".into(),
            effect: saka_core::policy::Effect::Allow,
            tools: vec!["Bash".into()],
            paths: vec![],
            commands: vec!["ls*".into()],
        }],
        ..SimConfig::default()
    });
    let project = api.sim.project_id.to_string();
    let rule = api.post(
        &format!("/api/v1/projects/{project}/permission-rules"),
        &[],
        json!({ "effect": "allow", "tool": "Bash", "match": "exact", "command": "git status" }),
    );
    assert_eq!(rule.status, StatusCode::CREATED);
    let path = format!("/api/v1/projects/{project}/permission-rules/evaluate");
    let before = row_counts(&api);

    let mixed = api.post_with(
        &path,
        None,
        &[],
        &json!({ "tool": "Bash", "command": "git status && ls && rm -rf x" }),
    );
    assert_eq!(mixed.status, StatusCode::OK, "{}", mixed.body);
    assert_eq!(mixed.body["effect"], json!("ask"));
    assert_eq!(
        mixed.body["source"],
        json!({ "kind": "default", "name": null })
    );
    assert_eq!(
        mixed.body["parts"],
        json!([
            { "command": "git status", "effect": "allow",
              "source": { "kind": "project", "name": rule.body["id"] } },
            { "command": "ls", "effect": "allow", "source": { "kind": "rule", "name": "safe" } },
            { "command": "rm -rf x", "effect": "ask", "source": { "kind": "default", "name": null } },
        ])
    );
    let allowed = api.post_with(
        &path,
        None,
        &[],
        &json!({ "tool": "Bash", "command": "ls -la" }),
    );
    assert_eq!(allowed.body["effect"], json!("allow"));
    let push = api.post_with(
        &path,
        None,
        &[],
        &json!({ "tool": "Bash", "command": "ls; git push" }),
    );
    assert_eq!(push.body["effect"], json!("deny"));
    assert_eq!(
        push.body["source"],
        json!({ "kind": "builtin", "name": "git_push" })
    );
    assert_eq!(push.body["parts"], json!([]));
    let unsplittable = api.post_with(
        &path,
        None,
        &[],
        &json!({ "tool": "Bash", "command": "ls $(pwd)" }),
    );
    assert_eq!(unsplittable.body["effect"], json!("ask"));
    assert_eq!(unsplittable.body["parts"], json!([]));
    let file = api.post_with(
        &path,
        None,
        &[],
        &json!({ "tool": "Edit", "path": "src/a.rs" }),
    );
    assert_eq!(file.body["effect"], json!("ask"));
    assert_eq!(file.body["parts"], json!([]));

    problem(
        &api.post_with(&path, None, &[], &json!({ "tool": "" })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.post_with(
            &format!(
                "/api/v1/projects/{}/permission-rules/evaluate",
                uuid::Uuid::nil()
            ),
            None,
            &[],
            &json!({ "tool": "Bash", "command": "ls" }),
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    assert_eq!(row_counts(&api), before, "an evaluation writes no row");
}

#[test]
fn the_history_filters_by_who_answered_and_pages_with_a_cursor() {
    let mut api = Api::new(SimConfig {
        agent: asking_npm(),
        operator: saka_testkit::Operator {
            start: true,
            merge: true,
            retry: vec![],
            answer: None,
            decide: None,
        },
        ..SimConfig::default()
    });
    api.sim.approve();
    assert!(
        api.sim
            .run_until(STEPS, |s| !s.task(1).permissions.is_empty())
    );
    let first = api.sim.task(1).permissions[0].id.to_string();
    let r = api.post(
        &format!("/api/v1/permission-requests/{first}/answer"),
        &[],
        json!({ "decision": "allow", "remember": true }),
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(2)
            .permissions
            .iter()
            .any(|p| p.answer_source.is_some())
    }));
    let project = api.sim.project_id.to_string();
    let list = |query: &str| {
        api.get(&format!(
            "/api/v1/permission-requests?project_id={project}{query}"
        ))
    };
    let all = list("");
    assert_eq!(all.body["items"].as_array().unwrap().len(), 2);
    let human = list("&source=human");
    assert_eq!(human.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(human.body["items"][0]["id"], json!(first));
    let policy = list("&source=policy");
    assert_eq!(policy.body["items"].as_array().unwrap().len(), 1);
    assert!(
        policy.body["items"][0]["answer_source"]
            .as_str()
            .unwrap()
            .starts_with("policy:project:")
    );
    let page = list("&limit=1");
    assert_eq!(page.body["items"].as_array().unwrap().len(), 1);
    let cursor = page.body["next_cursor"].as_str().unwrap();
    let next = list(&format!("&limit=1&cursor={cursor}"));
    assert_eq!(next.body["items"].as_array().unwrap().len(), 1);
    assert_ne!(next.body["items"][0]["id"], page.body["items"][0]["id"]);
    problem(
        &list("&source=robot"),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
}

#[test]
fn a_redacted_input_stays_redacted_in_the_history_and_the_preview() {
    const SECRET: &str = "hunter2-very-secret";
    let command = "deploy --token «secret:DEPLOY_TOKEN»";
    let mut api = Api::new(SimConfig {
        agent: AgentScript {
            ask: Some(("Bash".into(), json!({ "command": command }))),
            ..AgentScript::default()
        },
        ..SimConfig::default()
    });
    api.sim.approve();
    assert!(
        api.sim
            .run_until(STEPS, |s| !s.task(1).permissions.is_empty())
    );
    let project = api.sim.project_id.to_string();
    let history = api.get(&format!("/api/v1/permission-requests?project_id={project}"));
    let preview = api.post_with(
        &format!("/api/v1/projects/{project}/permission-rules/preview"),
        None,
        &[],
        &json!({ "effect": "deny", "tool": "Bash", "match": "glob", "command": "deploy *" }),
    );
    for reply in [&history, &preview] {
        let text = reply.body.to_string();
        assert!(text.contains("«secret:DEPLOY_TOKEN»"), "{text}");
        assert!(!text.contains(SECRET), "{text}");
    }
    assert_eq!(preview.body["changed"][0]["command"], json!(command));
    problem(
        &api.post_with(
            &format!("/api/v1/projects/{project}/permission-rules/preview"),
            None,
            &[],
            &json!({ "effect": "allow", "tool": "Bash", "match": "exact", "command": command }),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
}

#[test]
fn a_remembered_answer_makes_a_project_rule_that_can_be_revoked() {
    let mut api = Api::new(SimConfig {
        agent: ask_script(),
        ..SimConfig::default()
    });
    api.sim.approve();
    assert!(
        api.sim
            .run_until(STEPS, |s| !s.task(1).permissions.is_empty())
    );
    let id = api.sim.task(1).permissions[0].id.to_string();
    let answer = format!("/api/v1/permission-requests/{id}/answer");
    let r = api.post(
        &answer,
        &[],
        json!({ "decision": "allow", "remember": true }),
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let project = api.sim.project_id.to_string();
    let rules = api.get(&format!("/api/v1/projects/{project}/permission-rules"));
    let items = rules.body["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2, "one rule per part");
    assert_eq!(
        (
            &items[0]["tool"],
            &items[0]["command"],
            &items[0]["created_by"]
        ),
        (
            &json!("Bash"),
            &json!("make deploy"),
            &json!("human:operator:local")
        )
    );
    assert_eq!(items[1]["command"], json!("echo ok"));
    let rule = items[0]["id"].as_str().unwrap().to_string();
    let revoke = format!("/api/v1/permission-rules/{rule}/revoke");
    problem(
        &api.post(&revoke, &[], json!({ "reason": "" })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    let r = api.post(&revoke, &[], json!({ "reason": "too broad" }));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["revoked_at"].is_string());
    problem(
        &api.post(&revoke, &[], json!({ "reason": "again" })),
        StatusCode::CONFLICT,
        "invalid_state",
    );
    let left = api
        .get(&format!("/api/v1/projects/{project}/permission-rules"))
        .body["items"]
        .clone();
    assert_eq!(left.as_array().unwrap().len(), 1);
    assert_eq!(left[0]["command"], json!("echo ok"));
    problem(
        &api.get(&format!(
            "/api/v1/projects/{}/permission-rules",
            uuid::Uuid::nil()
        )),
        StatusCode::NOT_FOUND,
        "not_found",
    );

    let mut deny = Api::new(SimConfig {
        agent: ask_script(),
        ..SimConfig::default()
    });
    deny.sim.approve();
    assert!(
        deny.sim
            .run_until(STEPS, |s| !s.task(1).permissions.is_empty())
    );
    let id = deny.sim.task(1).permissions[0].id.to_string();
    let r = deny.post(
        &format!("/api/v1/permission-requests/{id}/answer"),
        &[],
        json!({ "decision": "deny", "remember": true }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        r.body["params"]["errors"],
        json!([{ "field": "remember", "code": "allow_only" }])
    );
}

#[test]
fn accounts_usage_records_and_budgets_are_readable() {
    let mut api = Api::new(SimConfig {
        agent: hang_script(),
        ..SimConfig::without_review()
    });
    let (item, sid) = running_session(&mut api);
    let work = api.get(&format!("/api/v1/work-items/{item}"));
    let budget = &work.body["budget"];
    assert_eq!(budget["warn_percent"], 80);
    assert_eq!(budget["turns"], json!({ "used": 1, "limit": 10 }));
    assert_eq!(budget["running_minutes"]["limit"], 60);
    assert_eq!(budget["cost_usd"]["limit"], "0.000000");

    let now = api.sim.engine().now().0;
    api.sim.world.set_script(AgentScript {
        rate_limit: Some(json!({ "unifiedWindows": {
            "seven_day": { "utilization": 0.95, "status": "allowed_warning", "resets_at": now + 7_200_000 },
        }})),
        ..AgentScript::default()
    });
    api.post(&format!("/api/v1/sessions/{sid}/interrupt"), &[], json!({}));
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1)
            .session
            .is_some_and(|x| x.state == saka_core::vocab::SessionState::Idle)
    }));
    api.post(
        &format!("/api/v1/sessions/{sid}/steer"),
        &[],
        json!({ "text": "commit now" }),
    );
    assert!(
        api.sim
            .run_until(STEPS, |s| s.task(1).item.state == WorkItemState::Done)
    );

    let accounts = api.get("/api/v1/agent-accounts");
    assert_eq!(accounts.status, StatusCode::OK);
    let a = &accounts.body["items"][0];
    assert_eq!(
        (&a["cli"], &a["name"], &a["paused"]),
        (&json!("claude"), &json!("default"), &json!(true))
    );
    assert_eq!(a["windows"][0]["window"], "seven_day");
    assert_eq!(a["windows"][0]["utilization"], 0.95);

    let usage = api.get(&format!("/api/v1/usage-records?work_item_id={item}"));
    let records = usage.body["items"].as_array().unwrap();
    assert_eq!(records.len(), 2, "{}", usage.body);
    assert_eq!(records[0]["account"], "claude:default");
    assert_eq!(records[1]["cost_usd"], "0.001000");
    let first = api.get(&format!("/api/v1/usage-records?session_id={sid}&limit=1"));
    let cursor = first.body["next_cursor"].as_str().unwrap().to_string();
    let second = api.get(&format!(
        "/api/v1/usage-records?session_id={sid}&limit=1&cursor={cursor}"
    ));
    assert_eq!(second.body["items"][0]["turn"], 2);
    problem(
        &api.get("/api/v1/usage-records"),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );

    let s2 = api.sim.task(2).item.id.to_string();
    let waiting = api.get(&format!("/api/v1/work-items/{s2}"));
    assert_eq!(
        waiting.body["waiting_on"][0]["kind"], "quota",
        "{}",
        waiting.body
    );
    assert_eq!(waiting.body["waiting_on"][0]["window"], "seven_day");
    assert_eq!(
        api.get(&format!("/api/v1/work-items/{item}")).body["budget"],
        Value::Null
    );
}

#[test]
fn new_timeline_rows_are_announced_on_the_event_stream() {
    let mut api = Api::new(SimConfig {
        agent: hang_script(),
        ..SimConfig::default()
    });
    let (_, sid) = running_session(&mut api);
    let session = saka_core::ids::SessionId(sid.parse().unwrap());
    let engine = api.sim.engine();
    let offset = api.sim.world.session_log(session).len() as u64;
    let text = api.sim.block_on(async {
        let req = Request::get("/api/v1/events")
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        let r = api.app.clone().oneshot(req).await.unwrap();
        let mut body = r.into_body();
        engine
            .on_runner_event(saka_engine::RunnerEvent {
                session_id: session,
                offset,
                at: engine.now(),
                kind: saka_engine::RunnerEventKind::Activity {
                    category: "text".into(),
                    summary: "working on it".into(),
                    tool: None,
                    is_error: None,
                },
            })
            .unwrap();
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !text.contains("runtime.session.activity.v1") {
            let frame = tokio::time::timeout_at(deadline, body.frame()).await;
            let Ok(Some(Ok(frame))) = frame else { break };
            if let Some(data) = frame.data_ref() {
                text.push_str(std::str::from_utf8(data).unwrap());
            }
        }
        while !text.ends_with("\n\n") {
            let frame = tokio::time::timeout_at(deadline, body.frame()).await;
            let Ok(Some(Ok(frame))) = frame else { break };
            if let Some(data) = frame.data_ref() {
                text.push_str(std::str::from_utf8(data).unwrap());
            }
        }
        text
    });
    let block = text
        .split("\n\n")
        .find(|b| b.contains("event: runtime.session.activity.v1"))
        .unwrap();
    assert!(
        !block.contains("\nid: ") && !block.starts_with("id: "),
        "{block}"
    );
    let data: Value = serde_json::from_str(
        block
            .lines()
            .find_map(|l| l.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        data,
        json!({
            "session_id": sid,
            "owner": {
                "kind": "stage_run",
                "work_item_id": api.sim.task(1).item.id,
                "stage_run_id": api.sim.task(1).session.unwrap().owner.stage_run_id(),
            },
            "offset": offset,
            "kind": "message",
        })
    );
}

#[derive(Clone, Default)]
struct LogBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn keyed(api: &Api, method: Method, path: &str, key: &str, body: Option<&Value>) -> Reply {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:7420")
        .header("content-type", "application/json")
        .header("idempotency-key", key);
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    api.send(req.body(body).unwrap())
}

fn database_bytes(api: &Api) -> Vec<u8> {
    let db = api.sim.engine().store().path().to_path_buf();
    let mut bytes = Vec::new();
    for suffix in ["", "-wal", "-shm"] {
        let mut path = db.clone().into_os_string();
        path.push(suffix);
        bytes.extend(std::fs::read(path).unwrap_or_default());
    }
    bytes
}

#[test]
fn secrets_are_write_only_and_their_values_never_leave_the_request() {
    const VALUE: &str = "npm-token-0123456789abcdef";
    let mut api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let path = format!("/api/v1/projects/{project}/secrets/NPM_TOKEN");
    let logs = LogBuffer::default();
    let out = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || out.clone())
        .finish();
    let before = api.last_seq();
    tracing::subscriber::with_default(subscriber, || {
        let key = api.key();
        let set = keyed(
            &api,
            Method::PUT,
            &path,
            &key,
            Some(&json!({ "value": VALUE })),
        );
        assert_eq!(set.status, StatusCode::NO_CONTENT, "{:?}", set.body);
        assert_eq!(set.body, Value::Null);
        let replay = keyed(
            &api,
            Method::PUT,
            &path,
            &key,
            Some(&json!({ "value": VALUE })),
        );
        assert_eq!(replay.status, StatusCode::NO_CONTENT);
        assert_eq!(replay.headers["idempotent-replayed"], "true");
        let other = keyed(
            &api,
            Method::PUT,
            &path,
            &key,
            Some(&json!({ "value": "another-value-12345" })),
        );
        problem(
            &other,
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
        );
        let key = api.key();
        let rotated = keyed(
            &api,
            Method::PUT,
            &path,
            &key,
            Some(&json!({ "value": "rotated-value-12345" })),
        );
        assert_eq!(rotated.status, StatusCode::NO_CONTENT);
        let key = api.key();
        let second = format!("/api/v1/projects/{project}/secrets/API_KEY");
        let set = keyed(
            &api,
            Method::PUT,
            &second,
            &key,
            Some(&json!({ "value": VALUE })),
        );
        assert_eq!(set.status, StatusCode::NO_CONTENT);

        let list = api.get(&format!("/api/v1/projects/{project}/secrets"));
        assert_eq!(list.status, StatusCode::OK);
        let names: Vec<&str> = list.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["API_KEY", "NPM_TOKEN"]);
        assert!(list.body["items"][0]["updated_at"].is_string());
        assert!(!list.body.to_string().contains("value"));

        let key = api.key();
        let gone = keyed(&api, Method::DELETE, &second, &key, None);
        assert_eq!(gone.status, StatusCode::NO_CONTENT);
        let key = api.key();
        let again = keyed(&api, Method::DELETE, &second, &key, None);
        assert_eq!(again.status, StatusCode::NO_CONTENT);
    });

    let events = api.sim.engine().events_after(before, 100).unwrap();
    let kinds: Vec<(&str, &str)> = events
        .iter()
        .map(|e| (e.kind.as_str(), e.payload["name"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(
        kinds,
        [
            ("workspace.secret.set", "NPM_TOKEN"),
            ("workspace.secret.set", "NPM_TOKEN"),
            ("workspace.secret.set", "API_KEY"),
            ("workspace.secret.removed", "API_KEY"),
        ],
        "a second delete records no event"
    );
    for e in &events {
        assert_eq!(e.payload.as_object().unwrap().len(), 2, "{:?}", e.payload);
    }
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let db = database_bytes(&api);
    for value in [VALUE, "another-value-12345", "rotated-value-12345"] {
        assert!(!text.contains(value), "a value reached the logs");
        assert!(
            !db.windows(value.len()).any(|w| w == value.as_bytes()),
            "a value is stored in plain text"
        );
    }
    assert!(text.contains("secret set"), "{text}");
}

#[test]
fn secret_refusals_carry_their_codes() {
    let mut api = Api::new(SimConfig::default());
    let project = api.sim.project_id.0;
    let put = |api: &mut Api, project: String, name: &str, body: Value| {
        let key = api.key();
        keyed(
            api,
            Method::PUT,
            &format!("/api/v1/projects/{project}/secrets/{name}"),
            &key,
            Some(&body),
        )
    };
    let ok = json!({ "value": "long-enough-value" });
    let r = put(
        &mut api,
        project.to_string(),
        "NPM_TOKEN",
        json!({ "value": "short" }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "secret_too_short");
    for name in ["lower", "GIT_TOKEN", "PATH", "SAKA_X", "1ABC"] {
        let r = put(&mut api, project.to_string(), name, ok.clone());
        problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "secret_name_invalid");
    }
    let r = put(
        &mut api,
        project.to_string(),
        "NPM_TOKEN",
        json!({ "value": "x".repeat(65_537) }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let r = put(
        &mut api,
        project.to_string(),
        "NPM_TOKEN",
        json!({ "value": "has\u{0}nul-byte" }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let r = put(
        &mut api,
        project.to_string(),
        "NPM_TOKEN",
        json!({ "value": "long-enough-value", "to": ["session"] }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let missing = uuid::Uuid::now_v7().to_string();
    let r = put(&mut api, missing.clone(), "NPM_TOKEN", ok.clone());
    problem(&r, StatusCode::NOT_FOUND, "not_found");
    problem(
        &api.get(&format!("/api/v1/projects/{missing}/secrets")),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    let no_key = api.send(
        Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/v1/projects/{project}/secrets/NPM_TOKEN"))
            .header("host", "127.0.0.1:7420")
            .header("content-type", "application/json")
            .body(Body::from(ok.to_string()))
            .unwrap(),
    );
    assert_eq!(no_key.status.as_u16() / 100, 4);
    for i in 0..200 {
        let r = put(&mut api, project.to_string(), &format!("S{i}"), ok.clone());
        assert_eq!(r.status, StatusCode::NO_CONTENT);
    }
    let r = put(&mut api, project.to_string(), "S0", ok.clone());
    assert_eq!(r.status, StatusCode::NO_CONTENT, "replacing one is fine");
    let r = put(&mut api, project.to_string(), "ONE_MORE", ok);
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(r.body["params"]["errors"][0]["code"], "too_many_secrets");
}

#[test]
fn a_spec_shows_its_pinned_context_and_context_issues_block_approve() {
    let mut api = Api::new(SimConfig::default());
    api.sim
        .world
        .put_doc("docs/architecture.md", b"# Architecture\n");
    api.sim
        .world
        .put_doc("docs/glossary.md", b"---\ncontext: always\n---\n# Terms\n");
    let text = one_step_spec("Linked", "").replace(
        "# Linked\n",
        "# Linked\n\nRead [the architecture](../architecture.md).\n",
    );
    let r = api.register_doc("docs/specs/linked.md", &text);
    assert_eq!(r.body["lint"]["ok"], true, "{}", r.body);
    let context = &r.body["revision"]["context"];
    assert_eq!(context.as_array().unwrap().len(), 2, "{context}");
    assert_eq!(context[0]["path"], "docs/architecture.md");
    assert_eq!(context[0]["origin"], "link");
    assert_eq!(context[0]["bytes"], 15);
    assert!(
        context[0]["content_hash"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    assert_eq!(context[1]["path"], "docs/glossary.md");
    assert_eq!(context[1]["origin"], "always");
    assert_eq!(context[1]["line"], 1);
    assert_eq!(
        r.body["revision"]["context_hash"].as_str().unwrap().len(),
        71
    );

    let broken = one_step_spec("Broken", "")
        .replace("# Broken\n", "# Broken\n\nRead [the plan](../plan.md).\n");
    let r = api.register_doc("docs/specs/broken.md", &broken);
    assert_eq!(r.body["lint"]["ok"], false);
    let issue = r.body["lint"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["code"] == "reference_missing")
        .cloned()
        .unwrap();
    assert_eq!(issue["severity"], "error");
    assert_eq!(issue["params"], json!({ "path": "docs/plan.md" }));
    let reply = api.approve_reply(&r);
    problem(&reply, StatusCode::UNPROCESSABLE_ENTITY, "spec_not_ready");
    assert!(
        reply.body["params"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "reference_missing")
    );
}

#[test]
fn a_task_shows_the_exact_work_packet_once_its_environment_is_ready() {
    let mut api = Api::new(SimConfig::default());
    let (spec, revision) = (api.sim.spec_id, api.sim.revision_id);
    api.sim.approve_spec(spec, revision).unwrap();
    let task = api.sim.task(1);
    let path = format!("/api/v1/work-items/{}/work-packet", task.item.id.0);

    let early = api.get(&path);
    problem(&early, StatusCode::CONFLICT, "work_packet_unavailable");
    assert_eq!(
        early.body["params"],
        json!({ "reason": "environment_not_ready" })
    );

    assert!(api.sim.run_until(8_000, |s| !s.world.prompts().is_empty()));
    let r = api.get(&path);
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let first = api.sim.world.prompts()[0].clone();
    let b = &r.body;
    assert_eq!(b["text"], first.as_str());
    assert_eq!(b["bytes"], first.len());
    assert_eq!(b["work_item_id"], task.item.id.0.to_string());
    assert_eq!(b["revision_id"], revision.0.to_string());
    assert_eq!(b["source_commit"].as_str().unwrap().len(), 40);
    assert!(b["environment_id"].as_str().is_some());
    assert!(b["sha256"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(
        b["documents"],
        json!([{
            "index": 1, "kind": "spec", "path": TWO_STEP_PATH, "origin": null,
            "bytes": TWO_STEP_SPEC.len(), "content_hash": b["documents"][0]["content_hash"]
        }])
    );

    let missing = api.get(&format!(
        "/api/v1/work-items/{}/work-packet",
        uuid::Uuid::now_v7()
    ));
    problem(&missing, StatusCode::NOT_FOUND, "not_found");
}

#[test]
fn a_fourth_manual_retry_in_a_stage_is_refused_and_cancel_still_works() {
    let mut cfg = SimConfig {
        ci: CiScript::Fail(vec!["test".into()]),
        ..SimConfig::default()
    };
    cfg.operator.retry = vec![];
    let mut api = Api::new(cfg);
    let (spec, revision) = (api.sim.spec_id, api.sim.revision_id);
    api.sim.approve_spec(spec, revision).unwrap();
    let id = api.sim.task(1).item.id.0;
    let retry = format!("/api/v1/work-items/{id}/actions/retry");
    let blocked = |s: &Sim| s.task(1).item.state == WorkItemState::Blocked;
    for n in 1..=3 {
        assert!(api.sim.run_until(STEPS, blocked), "block {n}");
        let r = api.post(&retry, &[], json!({ "reason": format!("try {n}") }));
        assert_eq!(r.status, StatusCode::ACCEPTED, "retry {n}: {}", r.body);
    }
    assert!(api.sim.run_until(STEPS, blocked));
    let before = api.last_seq();
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["available_actions"],
        json!(["cancel", "takeover"])
    );
    let r = api.post(&retry, &[], json!({ "reason": "once more" }));
    problem(&r, StatusCode::CONFLICT, "retry_limit_reached");
    assert_eq!(r.body["params"], json!({ "stage": "dev", "limit": 3 }));
    assert_eq!(api.last_seq(), before);
    let cancel = api.post(
        &format!("/api/v1/work-items/{id}/actions/cancel"),
        &[],
        json!({ "reason": "giving up" }),
    );
    assert_eq!(cancel.status, StatusCode::ACCEPTED, "{}", cancel.body);
}

#[test]
fn a_timeline_is_read_from_its_end_and_backwards() {
    let mut api = Api::new(SimConfig {
        agent: hang_script(),
        ..SimConfig::default()
    });
    let (_, sid) = running_session(&mut api);
    let session = saka_core::ids::SessionId(sid.parse().unwrap());
    let engine = api.sim.engine();
    let base = api.sim.world.session_log(session).len() as u64;
    for i in 0..450 {
        engine
            .on_runner_event(saka_engine::RunnerEvent {
                session_id: session,
                offset: base + i,
                at: engine.now(),
                kind: saka_engine::RunnerEventKind::Activity {
                    category: "text".into(),
                    summary: format!("row {i}"),
                    tool: None,
                    is_error: None,
                },
            })
            .unwrap();
    }
    let url = format!("/api/v1/sessions/{sid}/timeline");
    let offsets = |body: &Value| -> Vec<u64> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["offset"].as_u64().unwrap())
            .collect()
    };
    let all = offsets(&api.get(&format!("{url}?limit=500")).body);
    assert!(all.len() >= 450, "{}", all.len());
    let n = all.len();

    let tail = api.get(&format!("{url}?tail=true&limit=200"));
    assert_eq!(tail.status, StatusCode::OK);
    assert_eq!(offsets(&tail.body), all[n - 200..]);
    assert_eq!(tail.body["prev_before"], json!(all[n - 200]));
    assert_eq!(tail.body["next_after"], Value::Null);

    let before = api.get(&format!("{url}?before={}&limit=200", all[n - 200]));
    assert_eq!(offsets(&before.body), all[n - 400..n - 200]);
    assert_eq!(before.body["prev_before"], json!(all[n - 400]));
    assert_eq!(before.body["next_after"], json!(all[n - 201]));

    let after = api.get(&format!("{url}?after={}&limit=10", all[n - 400]));
    assert_eq!(offsets(&after.body), all[n - 399..n - 389]);
    assert_eq!(after.body["prev_before"], json!(all[n - 399]));
    assert_eq!(after.body["next_after"], json!(all[n - 390]));

    let first = api.get(&format!("{url}?limit=5"));
    assert_eq!(offsets(&first.body), all[..5]);
    assert_eq!(first.body["prev_before"], Value::Null);

    let empty = api.get(&format!("{url}?before={}", all[0]));
    assert_eq!(
        (
            &empty.body["items"],
            &empty.body["prev_before"],
            &empty.body["next_after"]
        ),
        (&json!([]), &Value::Null, &Value::Null)
    );

    let both = api.get(&format!("{url}?after=1&tail=true"));
    problem(&both, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        both.body["params"],
        json!({ "errors": [{ "field": "before", "code": "exclusive" }] })
    );
    let bad = api.get(&format!("{url}?tail=yes"));
    problem(&bad, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        bad.body["params"],
        json!({ "errors": [{ "field": "tail", "code": "invalid" }] })
    );
}

fn docs_only() -> Api {
    let layout = Layout {
        saka_toml: saka_toml("docs", &[repo_entry("docs", DOCS_REPO, "")]),
        ..Layout::default()
    };
    Api::with(Sim::multi_repo(SimConfig::default(), &layout))
}

fn register_at(api: &mut Api, folder: &str, toml: &str) -> Reply {
    api.sim
        .world
        .put_doc(&format!("{folder}/saka.toml"), toml.as_bytes());
    api.post(
        "/api/v1/projects",
        &[],
        json!({ "workspace_url": format!("https://github.com/{DOCS_REPO}"), "project_path": folder }),
    )
}

fn project_count(api: &Api) -> usize {
    api.get("/api/v1/projects").body["items"]
        .as_array()
        .unwrap()
        .len()
}

#[test]
fn a_separate_docs_repo_registers_its_code_repos_as_bindings() {
    let mut api = docs_only();
    api.sim.world.create_branch(WEB_REPO, "develop");
    let toml = saka_toml(
        "shop",
        &[
            repo_entry(
                "shop",
                SHOP_REPO,
                "default = true\npath_scope = [\"services/api/**\", \"pnpm-lock.yaml\"]\n",
            ),
            repo_entry("web", WEB_REPO, "base_branch = \"develop\"\n"),
        ],
    );
    let r = register_at(&mut api, "shop", &toml);
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_string();
    let get = api.get(&format!("/api/v1/projects/{id}"));
    assert_eq!(get.body, r.body);
    let repos = &r.body["repos"];
    let pick = |i: usize| {
        let b = &repos[i];
        json!([
            b["name"],
            b["full_name"],
            b["base_branch"],
            b["is_default"],
            b["is_workspace"],
            b["path_scope"],
            b["effective_path_scope"],
        ])
    };
    assert_eq!(repos.as_array().unwrap().len(), 2);
    assert_eq!(
        pick(0),
        json!([
            "shop",
            SHOP_REPO,
            "main",
            true,
            false,
            ["services/api/**", "pnpm-lock.yaml"],
            ["services/api/**", "pnpm-lock.yaml"],
        ])
    );
    assert_eq!(
        pick(1),
        json!(["web", WEB_REPO, "develop", false, false, ["**"], ["**"]])
    );
    assert_eq!(r.body["workspace"]["full_name"], DOCS_REPO);
    let sha = r.body["config_sha256"].as_str().unwrap();
    assert!(sha.starts_with("sha256:") && sha.len() == 71, "{sha}");
    assert_eq!(r.body["config_error"], Value::Null);
    assert_eq!(r.body["warnings"], json!([]));

    let projects = project_count(&api);
    let unknown_host = saka_toml(
        "a",
        &[
            repo_entry("shop", SHOP_REPO, "default = true\n"),
            "[[repo]]\nname = \"web\"\nurl = \"https://gitlab.example/acme/web\"\n".into(),
        ],
    );
    let r = register_at(&mut api, "a", &unknown_host);
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "scm_integration_unknown",
    );
    assert_eq!(
        r.body["params"],
        json!({ "host": "gitlab.example", "repo": "web" })
    );

    api.sim.world.make_inaccessible("acme/private");
    let private = saka_toml(
        "b",
        &[
            repo_entry("shop", SHOP_REPO, "default = true\n"),
            repo_entry("private", "acme/private", ""),
        ],
    );
    let r = register_at(&mut api, "b", &private);
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "scm_repo_inaccessible",
    );
    assert_eq!(r.body["params"], json!({ "repo": "private" }));

    let missing_branch = saka_toml(
        "c",
        &[
            repo_entry("shop", SHOP_REPO, "default = true\n"),
            repo_entry("web", WEB_REPO, "base_branch = \"release\"\n"),
        ],
    );
    let r = register_at(&mut api, "c", &missing_branch);
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "project_config_invalid",
    );
    assert_eq!(
        r.body["params"]["issues"],
        json!([{ "code": "base_branch_not_found", "field": "repo[1].base_branch", "line": 12 }])
    );
    assert_eq!(project_count(&api), projects, "a refusal registers nothing");

    let openapi = include_str!("../openapi.json");
    let en = include_str!("../../../web/src/i18n/en.json");
    let id_catalog = include_str!("../../../web/src/i18n/id.json");
    for text in [openapi, en, id_catalog] {
        assert!(!text.contains("multi_repo_unsupported"));
    }
}

#[test]
fn projects_bound_to_one_repo_warn_when_their_scopes_overlap() {
    let mut api = docs_only();
    let scoped = |name: &str, scope: &str| {
        saka_toml(
            name,
            &[repo_entry(
                "shop",
                SHOP_REPO,
                &format!("path_scope = [\"{scope}\"]\n"),
            )],
        )
    };
    let api_id = register_at(&mut api, "api", &scoped("api", "services/api/**")).body["id"].clone();
    let all_id = register_at(&mut api, "all", &scoped("all", "services/**")).body["id"].clone();
    let web_id = register_at(&mut api, "web", &scoped("web", "services/web/**")).body["id"].clone();
    let warnings = |id: &Value| {
        let r = api.get(&format!("/api/v1/projects/{}", id.as_str().unwrap()));
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body["warnings"].clone()
    };
    let overlap = |other_id: &Value, other: &str| {
        json!({
            "code": "path_scope_overlap",
            "params": {
                "repo": "shop",
                "repo_id": warnings_repo(&api),
                "other_project_id": other_id,
                "other_project": other,
                "other_repo": "shop",
            },
        })
    };
    assert_eq!(warnings(&api_id), json!([overlap(&all_id, "all")]));
    assert_eq!(
        warnings(&all_id),
        json!([overlap(&api_id, "api"), overlap(&web_id, "web")])
    );
    assert_eq!(warnings(&web_id), json!([overlap(&all_id, "all")]));
}

fn warnings_repo(api: &Api) -> Value {
    let items = api.get("/api/v1/projects").body["items"].clone();
    items
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p["repos"].as_array().unwrap().clone())
        .find(|r| r["full_name"] == SHOP_REPO)
        .map(|r| r["repo_id"].clone())
        .unwrap()
}

#[test]
fn reload_reports_its_outcome_refusals_and_replays_by_key() {
    let layout = Layout {
        saka_toml: saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]),
        ..Layout::default()
    };
    let mut api = Api::with(Sim::multi_repo(SimConfig::default(), &layout));
    let id = api.sim.project_id.0;
    let path = format!("/api/v1/projects/{id}/actions/reload");

    let r = api.post_with(&path, None, &[], &json!({}));
    problem(&r, StatusCode::BAD_REQUEST, "idempotency_key_required");
    let r = api.post(&path, &[], json!({ "force": true }));
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let r = api.post(&path, &[], json!({}));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["outcome"], "unchanged");
    assert_eq!(r.body["project"]["id"], id.to_string());
    let r = api.post(
        &format!("/api/v1/projects/{}/actions/reload", uuid::Uuid::nil()),
        &[],
        json!({}),
    );
    problem(&r, StatusCode::NOT_FOUND, "not_found");

    let two = saka_toml(
        "shop",
        &[
            repo_entry("shop", SHOP_REPO, "default = true\n"),
            repo_entry("web", WEB_REPO, ""),
        ],
    );
    api.sim.world.put_doc("docs/saka.toml", two.as_bytes());
    let r = api.post_with(&path, Some("reload-1"), &[], &json!({}));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["outcome"], "changed");
    assert_eq!(r.body["project"]["repos"][1]["name"], "web");
    let replay = api.post_with(&path, Some("reload-1"), &[], &json!({}));
    assert_eq!(replay.status, StatusCode::OK);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(replay.body, r.body);
    let metrics = api.get_text("/metrics");
    assert!(metrics.contains("saka_project_config_reloads_total{outcome=\"changed\"} 1"));

    api.sim
        .world
        .put_doc("docs/saka.toml", b"[project]\nname = \"shop\"\n");
    let r = api.post(&path, &[], json!({}));
    problem(
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "project_config_invalid",
    );
    let error = &api.get(&format!("/api/v1/projects/{id}")).body["config_error"];
    assert_eq!(error["code"], "project_config_invalid");
    assert_eq!(error["commit"], api.sim.world.base_head());
    assert!(error["observed_at"].is_string());

    api.sim.world.put_doc("docs/saka.toml", two.as_bytes());
    api.sim.approve();
    let items = api.get(&format!("/api/v1/work-items?project_id={id}")).body["items"].clone();
    assert!(
        items
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["repo_name"] == "shop"),
        "{items}"
    );
    let only_web = saka_toml("shop", &[repo_entry("web", WEB_REPO, "")]);
    api.sim.world.put_doc("docs/saka.toml", only_web.as_bytes());
    let r = api.post(&path, &[], json!({}));
    problem(&r, StatusCode::CONFLICT, "project_repo_in_use");
    let repos = r.body["params"]["repos"].as_array().unwrap();
    assert_eq!(repos[0]["name"], "shop");
    assert_eq!(repos[0]["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(
        api.get(&format!("/api/v1/projects/{id}")).body["config_error"]["code"],
        "project_repo_in_use"
    );
}

const REPO_COLUMN_SPEC: &str = "---
saka: spec
---
# Multi

## Acceptance criteria

- **AC-01**: every part works.

## Steps

| Step | Work | AC | Repo | Done when |
|------|------|----|------|-----------|
| S1 | Part 1 | AC-01 |  | `make test` |
| S2 | Part 2 | AC-01 | mobile | `make test` |
";

#[test]
fn approve_refuses_a_repo_the_project_does_not_bind_until_a_reload_binds_it() {
    let layout = Layout {
        saka_toml: saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]),
        ..Layout::default()
    };
    let mut api = Api::with(Sim::multi_repo(SimConfig::default(), &layout));
    let project = api.sim.project_id.0;
    let repo_named = |api: &Api, name: &str| {
        api.get(&format!("/api/v1/projects/{project}")).body["repos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .map(|r| r["repo_id"].clone())
            .unwrap()
    };
    let shop = repo_named(&api, "shop");

    let spec = api.register_doc("docs/specs/multi.md", REPO_COLUMN_SPEC);
    let id = spec.body["id"].as_str().unwrap().to_string();
    let steps = |api: &Api| {
        api.get(&format!("/api/v1/specs/{id}")).body["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["repo"].clone(), s["repo_id"].clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        steps(&api),
        [(Value::Null, shop.clone()), (json!("mobile"), Value::Null)]
    );

    let before = api.last_seq();
    let refused = api.approve_reply(&spec);
    problem(&refused, StatusCode::UNPROCESSABLE_ENTITY, "spec_not_ready");
    assert_eq!(
        refused.body["params"]["issues"],
        json!([{"code": "step_repo_unknown", "severity": "error", "line": 15, "params": {"step": "S2", "repo": "mobile"}}])
    );
    assert_eq!(api.last_seq(), before);

    let bound = saka_toml(
        "shop",
        &[
            repo_entry("shop", SHOP_REPO, "default = true\n"),
            repo_entry("mobile", WEB_REPO, ""),
        ],
    );
    api.sim.world.put_doc("docs/saka.toml", bound.as_bytes());
    let r = api.post(
        &format!("/api/v1/projects/{project}/actions/reload"),
        &[],
        json!({}),
    );
    assert_eq!(r.body["outcome"], "changed", "{}", r.body);
    let mobile = repo_named(&api, "mobile");
    assert_eq!(
        steps(&api),
        [
            (Value::Null, shop.clone()),
            (json!("mobile"), mobile.clone())
        ]
    );

    let approved = api.approve_reply(&spec);
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.body);
    assert_eq!(approved.body["revision"]["id"], spec.body["revision"]["id"]);
    let created = api.sim.events_of("delivery.work_item.created");
    let placed: Vec<_> = created
        .iter()
        .filter(|e| {
            e.payload["task_key"]
                .as_str()
                .unwrap()
                .starts_with("multi/")
        })
        .map(|e| e.payload["repo_id"].clone())
        .collect();
    assert_eq!(placed, [shop.clone(), mobile.clone()]);
    assert_eq!(
        steps(&api),
        [(Value::Null, shop), (json!("mobile"), mobile)]
    );
}

#[test]
fn metrics_count_path_scope_violations_by_stage_and_the_blocker_names_them() {
    let layout = Layout {
        saka_toml: saka_toml(
            "shop",
            &[repo_entry(
                "shop",
                SHOP_REPO,
                "path_scope = [\"services/api/**\"]\n",
            )],
        ),
        ..Layout::default()
    };
    let cfg = SimConfig {
        max_active_tasks: 1,
        ..SimConfig::default()
    };
    let mut api = Api::with(Sim::multi_repo(cfg, &layout));
    let metrics = api.get_text("/metrics");
    assert!(metrics.contains("# TYPE saka_project_config_reloads_total counter"));
    assert!(metrics.contains("# TYPE saka_path_scope_violations_total counter"));

    api.sim.world.script_edits(vec![vec![(
        "services/web/a.ts".into(),
        Some("export {}\n".into()),
    )]]);
    api.sim.approve();
    assert!(
        api.sim
            .run_until(5_000, |s| s.task(1).item.state == WorkItemState::Blocked)
    );
    let id = api.sim.task(1).item.id;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.body);
    let blocker = &detail.body["blocker"];
    assert_eq!(blocker["code"], "path_scope_violation");
    assert_eq!(blocker["params"]["stage"], "dev");
    assert_eq!(blocker["params"]["paths"], json!(["services/web/a.ts"]));
    assert_eq!(blocker["params"]["scope"], json!(["services/api/**"]));
    let metrics = api.get_text("/metrics");
    assert!(
        metrics.contains("saka_path_scope_violations_total{stage=\"dev\"} 2"),
        "{metrics}"
    );
}

const LINK: &str = "/api/v1/scm/github/user-link";
const AUTHORIZE: &str = "/api/v1/scm/github/user-link/authorizations";

fn table_text(api: &Api, table: &str) -> String {
    let columns = rows(
        api,
        &format!("SELECT name FROM pragma_table_info('{table}')"),
    );
    let all = columns
        .iter()
        .map(|c| format!("COALESCE(CAST({c} AS TEXT), '')"))
        .collect::<Vec<_>>()
        .join(" || '|' || ");
    rows(api, &format!("SELECT {all} FROM {table}")).join("\n")
}

#[test]
fn linking_an_account_never_shows_a_token_in_events_jobs_actions_logs_or_responses() {
    let mut api = Api::new(SimConfig::default());
    let logs = LogBuffer::default();
    let out = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || out.clone())
        .finish();
    let mut bodies = Vec::new();
    tracing::subscriber::with_default(subscriber, || {
        let key = api.key();
        let started = api.post_with(AUTHORIZE, Some(&key), &[], &json!({}));
        assert_eq!(started.status, StatusCode::ACCEPTED, "{}", started.body);
        let id = started.body["id"].as_str().unwrap().to_string();
        assert_eq!(
            started.headers["location"].to_str().unwrap(),
            format!("{AUTHORIZE}/{id}")
        );
        assert_eq!(started.body["state"], "pending");
        assert_eq!(started.body["integration_id"], "github");
        assert_eq!(started.body["user_code"], "FAKE-0001");
        assert_eq!(
            started.body["verification_uri"],
            "https://github.com/login/device"
        );
        assert_eq!(started.body["interval_secs"], 5);
        assert_eq!(started.body["failure"], Value::Null);
        assert_eq!(started.body["link"], Value::Null);
        let replay = api.post_with(AUTHORIZE, Some(&key), &[], &json!({}));
        assert_eq!(replay.status, StatusCode::ACCEPTED);
        assert_eq!(replay.headers["idempotent-replayed"], "true");
        let again = api.post(AUTHORIZE, &[], json!({}));
        assert_eq!(
            again.body["id"], started.body["id"],
            "the pending one is reused"
        );
        let missing = api.get(LINK);
        problem(&missing, StatusCode::NOT_FOUND, "user_link_not_found");
        bodies.extend([started.body, replay.body, again.body, missing.body]);

        api.sim
            .world
            .accounts()
            .answer(saka_testkit::DeviceAnswer::Approve);
        assert!(api.sim.run_until(STEPS, |s| {
            s.engine()
                .user_link("github", saka_engine::OPERATOR)
                .is_ok()
        }));
        let done = api.get(&format!("{AUTHORIZE}/{id}"));
        assert_eq!(done.status, StatusCode::OK);
        assert_eq!(done.body["state"], "completed");
        assert_eq!(done.body["link"]["login"], "octo");
        let link = api.get(LINK);
        assert_eq!(link.status, StatusCode::OK, "{}", link.body);
        assert_eq!(link.body["state"], "active");
        assert_eq!(link.body["relink_cause"], Value::Null);
        assert_eq!(link.body["provider_user_id"], 1);
        assert_eq!(link.body["name"], "Octo Cat");
        assert_eq!(link.body["email"], "1+octo@users.noreply.github.com");
        assert_eq!(link.body["refreshed_at"], Value::Null);
        assert!(
            link.body["access_expires_at"]
                .as_str()
                .unwrap()
                .ends_with('Z')
        );
        bodies.extend([done.body, link.body]);

        let engine = api.sim.engine();
        let current = engine.user_link("github", saka_engine::OPERATOR).unwrap();
        api.sim
            .clock
            .set(current.access_expires_at.plus_ms(-60_000));
        let used = api
            .sim
            .block_on(engine.refresh_user_link(current.id, saka_core::vocab::RefreshReason::Use));
        assert!(matches!(used, Ok(saka_engine::LinkCredential::Ready(_))));
        api.sim
            .clock
            .set(current.refresh_expires_at.plus_ms(-3 * 86_400_000));
        let refreshes = api.sim.world.accounts().calls_of("refresh").len();
        assert!(api.sim.run_until(STEPS, |s| {
            s.world.accounts().calls_of("refresh").len() > refreshes
        }));
        let refreshed = api.get(LINK);
        assert!(refreshed.body["refreshed_at"].is_string());
        bodies.push(refreshed.body);
        let metrics = api.get_text("/metrics");
        for line in [
            "saka_user_link_authorizations_total{integration=\"github\",state=\"pending\"} 1",
            "saka_user_link_authorizations_total{integration=\"github\",state=\"completed\"} 1",
            "saka_user_link_refresh_total{integration=\"github\",outcome=\"refreshed\"} 2",
        ] {
            assert!(metrics.contains(line), "{line}\n{metrics}");
        }

        let authorship = format!("/api/v1/projects/{}/authorship", api.sim.project_id);
        let key = api.key();
        let user = keyed(
            &api,
            Method::PUT,
            &authorship,
            &key,
            Some(&json!({ "mode": "user" })),
        );
        assert_eq!(user.status, StatusCode::OK, "{}", user.body);
        api.sim.approve();
        assert!(
            api.sim
                .run_until(STEPS, |s| s.task(1).change_request.is_some())
        );
        let opened_with: Vec<String> = api
            .sim
            .world
            .scm_calls()
            .into_iter()
            .filter(|c| c.op == "open_change_request")
            .map(|c| c.credential)
            .collect();
        assert!(
            opened_with.iter().all(|c| c.starts_with("ghu_")),
            "{opened_with:?}"
        );
        let id = api.sim.task(1).item.id;
        let detail = api.get(&format!("/api/v1/work-items/{id}"));
        assert_eq!(detail.status, StatusCode::OK);
        let metrics = api.get_text("/metrics");
        assert!(
            metrics.contains("saka_change_requests_opened_total{credential=\"user_link\"} 1"),
            "{metrics}"
        );
        bodies.extend([user.body, detail.body]);
        let key = api.key();
        let bot = keyed(
            &api,
            Method::PUT,
            &authorship,
            &key,
            Some(&json!({ "mode": "bot" })),
        );
        assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);

        let key = api.key();
        let gone = keyed(&api, Method::DELETE, LINK, &key, None);
        assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
        let key = api.key();
        let again = keyed(&api, Method::DELETE, LINK, &key, None);
        assert_eq!(again.status, StatusCode::NO_CONTENT);
        problem(&api.get(LINK), StatusCode::NOT_FOUND, "user_link_not_found");
    });
    assert_eq!(api.sim.events_of("scm.user_link.removed").len(), 1);

    let mut secrets: Vec<String> = api.sim.world.accounts().device_codes();
    secrets.extend(api.sim.world.accounts().issued_tokens());
    assert!(secrets.iter().any(|s| s.starts_with("ghu_")));
    assert!(secrets.iter().any(|s| s.starts_with("ghr_")));
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("scm.user_link.linked"), "{logs}");
    assert!(logs.contains("scm.change_request.opened"), "{logs}");
    let mut haystacks = vec![
        ("logs", logs),
        ("responses", bodies.iter().map(Value::to_string).collect()),
    ];
    for table in ["event", "action_request", "job"] {
        haystacks.push((table, table_text(&api, table)));
    }
    for (name, text) in &haystacks {
        for marker in ["ghu_", "ghr_", "github_pat_"] {
            assert!(!text.contains(marker), "{marker} in {name}");
        }
        for secret in &secrets {
            assert!(!text.contains(secret.as_str()), "a secret in {name}");
        }
    }
}

#[test]
fn account_link_refusals_carry_their_codes() {
    let mut api = Api::new(SimConfig::default());
    for (method, path) in [
        (Method::POST, "/api/v1/scm/gitlab/user-link/authorizations"),
        (Method::DELETE, "/api/v1/scm/gitlab/user-link"),
    ] {
        let key = api.key();
        let r = keyed(&api, method, path, &key, Some(&json!({})));
        problem(&r, StatusCode::NOT_FOUND, "not_found");
    }
    problem(
        &api.get("/api/v1/scm/gitlab/user-link"),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    problem(
        &api.get(&format!("{AUTHORIZE}/{}", uuid::Uuid::now_v7())),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    let r = api.post_with(AUTHORIZE, None, &[], &json!({}));
    problem(&r, StatusCode::BAD_REQUEST, "idempotency_key_required");
    let r = api.post(AUTHORIZE, &[], json!({ "scope": "repo" }));
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");

    api.sim.world.accounts().set_device_flow(false);
    let r = api.post(AUTHORIZE, &[], json!({}));
    problem(&r, StatusCode::CONFLICT, "device_flow_unconfigured");
    assert_eq!(r.body["params"]["integration_id"], "github");

    api.sim.world.set_capabilities(saka_ports::ScmCapabilities {
        user_authorship: false,
        ..saka_testkit::FAKE_CAPABILITIES
    });
    let r = api.post(AUTHORIZE, &[], json!({}));
    problem(&r, StatusCode::CONFLICT, "user_authorship_unsupported");
    assert_eq!(r.body["params"]["integration_id"], "github");
    assert!(api.sim.world.accounts().calls_of("device_code").is_empty());
}

#[test]
fn the_authorship_mode_needs_a_usable_link_and_is_recorded_once() {
    let mut api = Api::new(SimConfig::default());
    let project = api.sim.project_id;
    let path = format!("/api/v1/projects/{project}/authorship");
    let initial = api.get(&path);
    assert_eq!(initial.status, StatusCode::OK, "{}", initial.body);
    assert_eq!(
        initial.body,
        json!({
            "project_id": project,
            "mode": "bot",
            "mode_updated_at": null,
            "author": { "source": "saka", "name": "Saka Agent", "email": "agent@saka.invalid", "login": null },
            "integrations": [{ "integration_id": "github", "user_link_state": "missing" }],
            "user_token": null,
        })
    );
    let put = |api: &mut Api, body: Value| {
        let key = api.key();
        keyed(api, Method::PUT, &path, &key, Some(&body))
    };
    let missing = put(&mut api, json!({ "mode": "user" }));
    problem(&missing, StatusCode::CONFLICT, "user_link_missing");
    assert_eq!(
        missing.body["params"],
        json!({ "integrations": [{ "integration_id": "github", "state": "missing" }] })
    );
    let robot = put(&mut api, json!({ "mode": "robot" }));
    problem(
        &robot,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    assert_eq!(robot.body["params"]["errors"][0]["field"], "mode");
    let extra = put(&mut api, json!({ "mode": "bot", "why": "x" }));
    problem(
        &extra,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    let token = put(&mut api, json!({ "mode": "user_pat" }));
    problem(&token, StatusCode::CONFLICT, "user_token_missing");
    let unkeyed = api.send(
        Request::builder()
            .method(Method::PUT)
            .uri(&path)
            .header("host", "127.0.0.1:7420")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "mode": "bot" }).to_string()))
            .unwrap(),
    );
    problem(
        &unkeyed,
        StatusCode::BAD_REQUEST,
        "idempotency_key_required",
    );
    problem(
        &api.get(&format!(
            "/api/v1/projects/{}/authorship",
            uuid::Uuid::now_v7()
        )),
        StatusCode::NOT_FOUND,
        "not_found",
    );

    let engine = api.sim.engine();
    let cause = engine.cause(saka_engine::OPERATOR);
    let started = api
        .sim
        .block_on(engine.start_user_link("github", &cause, None))
        .unwrap();
    api.sim
        .world
        .accounts()
        .answer(saka_testkit::DeviceAnswer::Approve);
    let auth = started.authorization.id;
    assert!(api.sim.run_until(STEPS, |s| {
        s.engine()
            .user_link_authorization("github", saka_engine::OPERATOR, auth)
            .is_ok_and(|v| v.link.is_some())
    }));
    let key = api.key();
    let set = keyed(
        &api,
        Method::PUT,
        &path,
        &key,
        Some(&json!({ "mode": "user" })),
    );
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["mode"], "user");
    assert!(set.body["mode_updated_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        set.body["author"],
        json!({ "source": "user_link", "name": "Octo Cat", "email": "1+octo@users.noreply.github.com", "login": "octo" })
    );
    assert_eq!(
        set.body["integrations"],
        json!([{ "integration_id": "github", "user_link_state": "active" }])
    );
    let replay = keyed(
        &api,
        Method::PUT,
        &path,
        &key,
        Some(&json!({ "mode": "user" })),
    );
    assert_eq!(replay.status, StatusCode::OK);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    let again = put(&mut api, json!({ "mode": "user" }));
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.body["mode_updated_at"], set.body["mode_updated_at"]);
    assert_eq!(
        api.sim.events_of("workspace.project.authorship_set").len(),
        1,
        "the same mode twice is one event"
    );
    let shown = api.get(&format!("/api/v1/projects/{project}"));
    assert_eq!(shown.body["authorship_mode"], "user");

    let key = api.key();
    let in_use = keyed(&api, Method::DELETE, LINK, &key, None);
    problem(&in_use, StatusCode::CONFLICT, "user_link_in_use");
    assert_eq!(
        in_use.body["params"],
        json!({ "projects": [{ "project_id": project, "name": "tasks" }] })
    );
    assert!(api.sim.events_of("scm.user_link.removed").is_empty());
    let bot = put(&mut api, json!({ "mode": "bot" }));
    assert_eq!(bot.status, StatusCode::OK);
    assert_eq!(bot.body["author"]["source"], "saka");
    let key = api.key();
    let gone = keyed(&api, Method::DELETE, LINK, &key, None);
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let after = api.get(&path);
    assert_eq!(
        after.body["integrations"],
        json!([{ "integration_id": "github", "user_link_state": "missing" }])
    );
}

fn user_token_path(api: &Api) -> String {
    format!(
        "/api/v1/projects/{}/authorship/user-token",
        api.sim.project_id
    )
}

fn put_token(api: &mut Api, value: &str) -> Reply {
    let key = api.key();
    let path = user_token_path(api);
    keyed(
        api,
        Method::PUT,
        &path,
        &key,
        Some(&json!({ "value": value })),
    )
}

#[test]
fn a_user_token_is_checked_stored_write_only_and_never_shown_anywhere() {
    let mut api = Api::new(SimConfig::default());
    let authorship = format!("/api/v1/projects/{}/authorship", api.sim.project_id);
    let logs = LogBuffer::default();
    let out = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || out.clone())
        .finish();
    let mut bodies = Vec::new();
    let accounts = api.sim.world.accounts();
    accounts.set_user(7, "ann", None);
    let end_of_january = saka_core::time::Timestamp(1_801_353_600_000);
    let dated = accounts.issue_pat(Some(end_of_january));
    let lasting = accounts.issue_pat(None);
    let past = accounts.issue_pat(Some(saka_ports::Clock::now(&*api.sim.clock)));
    tracing::subscriber::with_default(subscriber, || {
        let classic = put_token(&mut api, &format!("ghp_{}", "a".repeat(36)));
        problem(
            &classic,
            StatusCode::UNPROCESSABLE_ENTITY,
            "user_token_not_fine_grained",
        );
        let short = put_token(&mut api, "github_pat_short");
        problem(
            &short,
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        );
        assert_eq!(short.body["params"]["errors"][0]["code"], "length");
        let unknown = put_token(&mut api, &format!("github_pat_{}", "z".repeat(40)));
        problem(
            &unknown,
            StatusCode::UNPROCESSABLE_ENTITY,
            "user_token_rejected",
        );
        assert_eq!(unknown.body["params"], json!({ "status": 401 }));
        let expired = put_token(&mut api, &past);
        problem(
            &expired,
            StatusCode::UNPROCESSABLE_ENTITY,
            "user_token_rejected",
        );
        assert_eq!(expired.body["params"], json!({ "status": 401 }));
        api.sim
            .world
            .accounts()
            .deny_pat_repo(saka_testkit::HOME_REPO, Some(404));
        let blind = put_token(&mut api, &lasting);
        problem(
            &blind,
            StatusCode::UNPROCESSABLE_ENTITY,
            "user_token_repo_inaccessible",
        );
        let refused = &blind.body["params"]["repos"];
        assert_eq!(refused.as_array().unwrap().len(), 1, "{refused}");
        assert_eq!(refused[0]["full_name"], saka_testkit::HOME_REPO);
        assert_eq!(refused[0]["status"], 404);
        assert!(refused[0]["name"].is_string());
        api.sim
            .world
            .accounts()
            .deny_pat_repo(saka_testkit::HOME_REPO, None);
        assert!(
            api.sim
                .events_of("workspace.project.user_token_set")
                .is_empty()
        );
        bodies.extend([
            classic.body,
            short.body,
            unknown.body,
            expired.body,
            blind.body,
        ]);

        let key = api.key();
        let path = user_token_path(&api);
        let set = keyed(
            &api,
            Method::PUT,
            &path,
            &key,
            Some(&json!({ "value": dated })),
        );
        assert_eq!(set.status, StatusCode::OK, "{}", set.body);
        let token = &set.body["user_token"];
        assert_eq!(token["expires_at"], "2027-01-31T00:00:00.000Z");
        assert_eq!(token["integration_id"], "github");
        assert_eq!(token["login"], "ann");
        assert_eq!(token["provider_user_id"], 7);
        assert_eq!(token["state"], "active");
        assert_eq!(token["invalid_cause"], Value::Null);
        assert!(token["set_at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(set.body["mode"], "bot");
        let replay = keyed(
            &api,
            Method::PUT,
            &path,
            &key,
            Some(&json!({ "value": dated })),
        );
        assert_eq!(replay.status, StatusCode::OK);
        assert_eq!(replay.headers["idempotent-replayed"], "true");
        let other = keyed(
            &api,
            Method::PUT,
            &path,
            &key,
            Some(&json!({ "value": lasting })),
        );
        problem(
            &other,
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
        );
        let renewed = put_token(&mut api, &lasting);
        assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.body);
        assert_eq!(renewed.body["user_token"]["expires_at"], Value::Null);
        let set_events = api.sim.events_of("workspace.project.user_token_set");
        assert_eq!(set_events.len(), 2);
        assert_eq!(
            set_events[0].payload,
            json!({
                "project_id": api.sim.project_id,
                "integration_id": "github",
                "provider_user_id": 7,
                "login": "ann",
                "expires_at": end_of_january.0,
            })
        );

        let key = api.key();
        let mode = keyed(
            &api,
            Method::PUT,
            &authorship,
            &key,
            Some(&json!({ "mode": "user_pat" })),
        );
        assert_eq!(mode.status, StatusCode::OK, "{}", mode.body);
        assert_eq!(
            mode.body["author"],
            json!({ "source": "user_token", "name": "ann", "email": "7+ann@users.noreply.github.com", "login": "ann" })
        );
        let key = api.key();
        let in_use = keyed(&api, Method::DELETE, &path, &key, None);
        problem(&in_use, StatusCode::CONFLICT, "user_token_in_use");

        api.sim.approve();
        assert!(
            api.sim
                .run_until(STEPS, |s| s.task(1).change_request.is_some())
        );
        let opened_with: Vec<String> = api
            .sim
            .world
            .scm_calls()
            .into_iter()
            .filter(|c| c.op == "open_change_request")
            .map(|c| c.credential)
            .collect();
        assert_eq!(opened_with, std::slice::from_ref(&lasting));
        let metrics = api.get_text("/metrics");
        assert!(
            metrics.contains("saka_change_requests_opened_total{credential=\"user_token\"} 1"),
            "{metrics}"
        );
        let id = api.sim.task(1).item.id;
        let detail = api.get(&format!("/api/v1/work-items/{id}"));
        assert_eq!(detail.status, StatusCode::OK);
        let shown = api.get(&authorship);
        assert_eq!(shown.body["user_token"]["login"], "ann");
        bodies.extend([
            set.body,
            replay.body,
            other.body,
            renewed.body,
            mode.body,
            in_use.body,
            detail.body,
            shown.body,
        ]);

        let key = api.key();
        let bot = keyed(
            &api,
            Method::PUT,
            &authorship,
            &key,
            Some(&json!({ "mode": "bot" })),
        );
        assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
        let key = api.key();
        let gone = keyed(&api, Method::DELETE, &path, &key, None);
        assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
        let key = api.key();
        let again = keyed(&api, Method::DELETE, &path, &key, None);
        assert_eq!(again.status, StatusCode::NO_CONTENT);
        assert_eq!(api.get(&authorship).body["user_token"], Value::Null);
    });
    assert_eq!(
        api.sim
            .events_of("workspace.project.user_token_removed")
            .len(),
        1
    );

    let secrets = [dated, lasting, past];
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("workspace.project.user_token_set"), "{logs}");
    let mut haystacks = vec![
        ("logs", logs),
        ("responses", bodies.iter().map(Value::to_string).collect()),
    ];
    for table in ["event", "action_request", "job", "project_authorship"] {
        haystacks.push((table, table_text(&api, table)));
    }
    for (name, text) in &haystacks {
        assert!(!text.contains("github_pat_"), "github_pat_ in {name}");
        for secret in &secrets {
            assert!(!text.contains(secret.as_str()), "a token in {name}");
        }
    }
}

#[test]
fn user_token_refusals_carry_their_codes() {
    let mut api = Api::new(SimConfig::default());
    let pat = api.sim.world.accounts().issue_pat(None);
    let missing = format!(
        "/api/v1/projects/{}/authorship/user-token",
        uuid::Uuid::now_v7()
    );
    let key = api.key();
    let r = keyed(
        &api,
        Method::PUT,
        &missing,
        &key,
        Some(&json!({ "value": pat })),
    );
    problem(&r, StatusCode::NOT_FOUND, "not_found");
    let key = api.key();
    problem(
        &keyed(&api, Method::DELETE, &missing, &key, None),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    let path = user_token_path(&api);
    let unkeyed = api.send(
        Request::builder()
            .method(Method::PUT)
            .uri(&path)
            .header("host", "127.0.0.1:7420")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "value": pat }).to_string()))
            .unwrap(),
    );
    problem(
        &unkeyed,
        StatusCode::BAD_REQUEST,
        "idempotency_key_required",
    );
    let key = api.key();
    let extra = keyed(
        &api,
        Method::PUT,
        &path,
        &key,
        Some(&json!({ "value": pat, "scope": "repo" })),
    );
    problem(
        &extra,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    let spaced = put_token(
        &mut api,
        &format!("github_pat_{} {}", "a".repeat(20), "b".repeat(20)),
    );
    problem(
        &spaced,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    assert_eq!(spaced.body["params"]["errors"][0]["code"], "invalid");
    let key = api.key();
    let none = keyed(&api, Method::DELETE, &path, &key, None);
    assert_eq!(none.status, StatusCode::NO_CONTENT);
    assert!(
        api.sim
            .events_of("workspace.project.user_token_removed")
            .is_empty()
    );
    let key = api.key();
    let mode = keyed(
        &api,
        Method::PUT,
        &format!("/api/v1/projects/{}/authorship", api.sim.project_id),
        &key,
        Some(&json!({ "mode": "user_pat" })),
    );
    problem(&mode, StatusCode::CONFLICT, "user_token_missing");

    let layout = Layout {
        saka_toml: saka_toml(
            "two-hosts",
            &[
                repo_entry("shop", SHOP_REPO, "default = true\n"),
                format!(
                    "[[repo]]\nname = \"web\"\nurl = \"{}/{WEB_REPO}\"\n",
                    saka_testkit::SECOND_WEB_URL
                ),
            ],
        ),
        ..Layout::default()
    };
    let mut api = Api::with(Sim::multi_repo(SimConfig::default(), &layout));
    let pat = api.sim.world.accounts().issue_pat(None);
    let split = put_token(&mut api, &pat);
    problem(&split, StatusCode::CONFLICT, "user_token_multi_integration");
    assert_eq!(
        split.body["params"],
        json!({ "integrations": [saka_testkit::SECOND_INTEGRATION, "github"] })
    );
    assert!(
        api.sim.world.accounts().calls_of("user").is_empty(),
        "nothing is sent to a code host before the project is known to fit one token"
    );
}

#[test]
fn a_task_shows_its_docs_checkout_in_the_environment_and_null_without_one() {
    let layout = Layout {
        saka_toml: saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]),
        ..Layout::default()
    };
    let cfg = SimConfig {
        agent: hang_script(),
        ..SimConfig::default()
    };
    let mut api = Api::with(Sim::multi_repo(cfg, &layout));
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| !s.world.prompts().is_empty()));
    let task = api.sim.task(1);
    let docs = task.environment.as_ref().unwrap().docs.clone().unwrap();
    let r = api.get(&format!("/api/v1/work-items/{}", task.item.id.0));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["environment"]["docs"],
        json!({
            "repo_id": docs.repo_id.0.to_string(),
            "full_name": DOCS_REPO,
            "commit": docs.commit,
            "project_path": "docs",
            "path": docs.path,
            "mode": "writable",
            "branch": "saka/tasks-done/s1-docs",
            "base_sha": docs.commit,
        })
    );
    assert_eq!(r.body["docs_change_request"], Value::Null);

    let mut api = Api::new(SimConfig {
        agent: hang_script(),
        ..SimConfig::default()
    });
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| !s.world.prompts().is_empty()));
    let r = api.get(&format!("/api/v1/work-items/{}", api.sim.task(1).item.id.0));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["environment"].is_object());
    assert_eq!(r.body["environment"]["docs"], Value::Null);
}

const CHECK_CONFIG: &str = "/api/v1/projects/actions/check-config";

fn check(api: &mut Api, workspace: &str, folder: &str, content: &str) -> Reply {
    api.post(
        CHECK_CONFIG,
        &[],
        json!({ "workspace_url": format!("https://{workspace}"), "project_path": folder, "base_branch": null, "content": content }),
    )
}

fn count(api: &Api, table: &str) -> String {
    rows(api, &format!("SELECT CAST(COUNT(*) AS TEXT) FROM {table}")).remove(0)
}

fn table_counts(api: &Api) -> Vec<String> {
    ["event", "project", "repo", "project_repo"]
        .iter()
        .map(|t| count(api, t))
        .collect()
}

#[test]
fn a_config_check_resolves_bindings_and_compares_the_remote_without_writing() {
    let mut api = docs_only();
    api.sim.world.create_branch(WEB_REPO, "develop");
    let toml = saka_toml(
        "shop",
        &[
            repo_entry("web", WEB_REPO, "base_branch = \"develop\"\n"),
            repo_entry(
                "shop",
                SHOP_REPO,
                "default = true\npath_scope = [\"services/api/**\"]\n",
            ),
        ],
    );
    let before = table_counts(&api);
    let actions = count(&api, "action_request");
    let mirror_reads = api.sim.world.stats().mirror_reads;
    let workspace = format!("github.com/{DOCS_REPO}");
    let r = check(&mut api, &workspace, "shop", &toml);
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["ok"], true);
    assert_eq!(r.body["problems"], json!([]));
    assert_eq!(
        r.body["workspace"],
        json!({ "integration_id": "github", "full_name": DOCS_REPO, "default_branch": "main", "base_branch": "main" })
    );
    assert_eq!(
        r.body["repos"],
        json!([
            { "name": "shop", "integration_id": "github", "full_name": SHOP_REPO, "url": format!("https://github.com/{SHOP_REPO}"),
              "is_workspace": false, "is_default": true, "base_branch": "main",
              "path_scope": ["services/api/**"], "effective_path_scope": ["services/api/**"] },
            { "name": "web", "integration_id": "github", "full_name": WEB_REPO, "url": format!("https://github.com/{WEB_REPO}"),
              "is_workspace": false, "is_default": false, "base_branch": "develop",
              "path_scope": ["**"], "effective_path_scope": ["**"] },
        ])
    );
    let digest = <sha2::Sha256 as sha2::Digest>::digest(toml.as_bytes());
    let sha = format!(
        "sha256:{}",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    assert_eq!(r.body["content_sha256"], sha);
    assert_eq!(r.body["remote"]["present"], false);
    assert_eq!(r.body["remote"]["config_sha256"], Value::Null);
    assert_eq!(r.body["remote"]["matches"], false);
    assert_eq!(r.body["project"], Value::Null);
    assert_eq!(table_counts(&api), before);
    assert_eq!(api.sim.world.stats().mirror_reads, mirror_reads);
    assert_eq!(
        count(&api, "action_request"),
        (actions.parse::<u32>().unwrap() + 1).to_string()
    );

    let other = api
        .sim
        .world
        .put_doc("shop/saka.toml", b"[project]\nname = \"x\"\n");
    let r = check(&mut api, &workspace, "shop", &toml);
    assert_eq!(r.body["remote"]["commit"], other);
    assert_eq!(r.body["remote"]["present"], true);
    assert_eq!(r.body["remote"]["matches"], false);
    let same = api.sim.world.put_doc("shop/saka.toml", toml.as_bytes());
    let r = check(&mut api, &workspace, "shop", &toml);
    assert_eq!(
        r.body["remote"],
        json!({ "commit": same, "present": true, "config_sha256": sha, "matches": true })
    );
    assert_eq!(table_counts(&api), before);
}

#[test]
fn a_config_check_names_the_registered_project_and_the_workspace_scope() {
    let mut api = docs_only();
    let remote = String::from_utf8(api.sim.world.doc("docs/saka.toml").unwrap()).unwrap();
    let r = check(
        &mut api,
        &format!("github.com/{DOCS_REPO}"),
        "docs",
        &remote,
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let projects = api.get("/api/v1/projects");
    let project = &projects.body["items"][0];
    assert!(project["id"].is_string(), "{}", projects.body);
    assert_eq!(r.body["project"]["id"], project["id"]);
    assert_eq!(r.body["project"]["name"], project["name"]);
    assert_eq!(r.body["project"]["config_sha256"], project["config_sha256"]);
    assert_eq!(r.body["project"]["config_commit"], project["config_commit"]);
    assert_eq!(r.body["remote"]["matches"], true);
    assert_eq!(r.body["remote"]["config_sha256"], project["config_sha256"]);
    assert_eq!(r.body["repos"][0]["is_workspace"], true);
    assert_eq!(
        r.body["repos"][0]["effective_path_scope"],
        project["repos"][0]["effective_path_scope"]
    );
}

#[test]
fn a_config_check_reports_every_problem_in_one_response() {
    let mut api = docs_only();
    api.sim.world.make_inaccessible("acme/gone");
    let toml = saka_toml(
        "shop",
        &[
            "[[repo]]\nname = \"a\"\nurl = \"https://gitlab.example/acme/a\"\ndefault = true\n"
                .to_string(),
            repo_entry("b", "acme/gone", ""),
            repo_entry("web", WEB_REPO, "base_branch = \"nope\"\n"),
        ],
    );
    let r = check(&mut api, &format!("github.com/{DOCS_REPO}"), "shop", &toml);
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["ok"], false);
    assert_eq!(
        r.body["problems"],
        json!([
            { "code": "project_config_invalid", "params": { "issues": [
                { "code": "base_branch_not_found", "field": "repo[2].base_branch", "line": 16 }
            ] } },
            { "code": "scm_integration_unknown", "params": { "host": "gitlab.example", "repo": "a" } },
            { "code": "scm_repo_inaccessible", "params": { "repo": "b" } },
        ])
    );
    assert_eq!(r.body["repos"].as_array().unwrap().len(), 1);

    let r = check(
        &mut api,
        &format!("github.com/{DOCS_REPO}"),
        "shop",
        "[project]\nname = \"x\"\n",
    );
    assert_eq!(r.body["problems"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["problems"][0]["code"], "project_config_invalid");
    assert_eq!(r.body["repos"], json!([]));

    let r = check(&mut api, "gitlab.example/acme/docs", "shop", &toml);
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["workspace"], Value::Null);
    assert_eq!(r.body["remote"], Value::Null);
    assert_eq!(
        r.body["problems"][1],
        json!({ "code": "scm_integration_unknown", "params": { "host": "gitlab.example", "repo": null } })
    );

    let missing = api.post(
        CHECK_CONFIG,
        &[],
        json!({ "workspace_url": format!("https://github.com/{DOCS_REPO}"), "project_path": "shop", "base_branch": "nope", "content": toml }),
    );
    assert_eq!(missing.status, StatusCode::OK);
    assert_eq!(missing.body["remote"], Value::Null);
    assert_eq!(
        missing.body["problems"][0]["params"]["issues"][0],
        json!({ "code": "base_branch_not_found", "field": "base_branch", "line": null })
    );
}

#[test]
fn config_check_refusals_carry_their_codes() {
    let mut api = docs_only();
    let workspace = format!("https://github.com/{DOCS_REPO}");
    let big = "#".repeat(65_537);
    let r = api.post(
        CHECK_CONFIG,
        &[],
        json!({ "workspace_url": workspace, "project_path": "shop", "content": big }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(
        r.body["params"]["errors"][0],
        json!({ "field": "content", "code": "too_large" })
    );
    let r = api.post_with(
        CHECK_CONFIG,
        None,
        &[],
        &json!({ "workspace_url": workspace, "project_path": "shop", "content": "x" }),
    );
    problem(&r, StatusCode::BAD_REQUEST, "idempotency_key_required");
    for (field, body) in [
        (
            "project_path",
            json!({ "workspace_url": workspace, "project_path": "../x", "content": "x" }),
        ),
        (
            "workspace_url",
            json!({ "workspace_url": "git@github.com:a/b", "project_path": "x", "content": "x" }),
        ),
        (
            "content",
            json!({ "workspace_url": workspace, "project_path": "x", "content": "" }),
        ),
    ] {
        let r = api.post(CHECK_CONFIG, &[], body);
        problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
        assert_eq!(r.body["params"]["errors"][0]["field"], field);
    }
    api.sim.world.fail_provider_reads(true);
    let r = api.post(
        CHECK_CONFIG,
        &[],
        json!({ "workspace_url": workspace, "project_path": "shop", "content": "x" }),
    );
    problem(&r, StatusCode::BAD_GATEWAY, "scm_unavailable");
}

#[test]
fn config_checks_are_counted_and_logged() {
    let mut api = docs_only();
    let logs = LogBuffer::default();
    let out = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || out.clone())
        .finish();
    let workspace = format!("github.com/{DOCS_REPO}");
    let good = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    tracing::subscriber::with_default(subscriber, || {
        assert_eq!(check(&mut api, &workspace, "shop", &good).body["ok"], true);
        assert_eq!(
            check(&mut api, &workspace, "shop", "[project]\n").body["ok"],
            false
        );
    });
    let metrics = api.get_text("/metrics");
    assert!(
        metrics.contains("saka_project_config_checks_total{outcome=\"ok\"} 1\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("saka_project_config_checks_total{outcome=\"problems\"} 1\n"),
        "{metrics}"
    );
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let checked: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["fields"]["message"] == "workspace.config.checked")
        .collect();
    assert_eq!(checked.len(), 2, "{text}");
    assert_eq!(checked[0]["fields"]["ok"], true);
    assert_eq!(checked[1]["fields"]["problems"], 1);
    assert!(
        !text.contains("[project]"),
        "the file content is never logged"
    );
}

#[test]
fn a_merged_docs_pr_shows_on_the_task_and_is_counted_in_the_metrics() {
    let layout = Layout {
        saka_toml: saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]),
        ..Layout::default()
    };
    let mut api = Api::with(Sim::multi_repo(SimConfig::default(), &layout));
    api.sim
        .world
        .script_docs(vec![saka_testkit::DocsTurn::Commit(vec![(
            "docs/api.md".into(),
            Some("api\n".into()),
        )])]);
    api.sim.approve();
    assert!(
        api.sim
            .run_until(STEPS, |s| s.task(1).item.state == WorkItemState::Done)
    );
    let task = api.sim.task(1);
    let cr = task.docs_change.clone().unwrap();
    let r = api.get(&format!("/api/v1/work-items/{}", task.item.id.0));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let docs = &r.body["docs_change_request"];
    assert_eq!(docs["id"], cr.id.0.to_string());
    assert_eq!(docs["number"], cr.number);
    assert_eq!(docs["url"], cr.url);
    assert_eq!(docs["state"], "merged");
    assert_eq!(docs["head_sha"], cr.head_sha);
    assert_eq!(docs["base_branch"], "main");
    assert_eq!(docs["merge_commit_sha"], json!(cr.merge_commit_sha));
    assert_eq!(docs["skipped"], false);
    assert_ne!(r.body["change_request"]["number"], docs["number"]);

    let metrics = api.get_text("/metrics");
    assert!(
        metrics.contains("saka_docs_changes_total{outcome=\"merged\"} 1"),
        "{metrics}"
    );
    assert!(
        metrics.contains("saka_docs_changes_total{outcome=\"skipped\"} 0"),
        "{metrics}"
    );
}

fn blocked_ci_api() -> Api {
    let mut cfg = SimConfig {
        ci: CiScript::Fail(vec!["test".into()]),
        ..SimConfig::default()
    };
    cfg.operator.retry = vec![];
    let api = Api::new(cfg);
    let (spec, revision) = (api.sim.spec_id, api.sim.revision_id);
    api.sim.approve_spec(spec, revision).unwrap();
    api
}

fn blocked(s: &Sim) -> bool {
    s.task(1).item.state == WorkItemState::Blocked
}

#[test]
fn a_blocked_task_shows_its_primary_action_and_the_primary_action_retries_it() {
    let mut api = blocked_ci_api();
    let id = api.sim.task(1).item.id.0;
    let path = format!("/api/v1/work-items/{id}/actions/primary");
    assert!(api.sim.run_until(STEPS, blocked));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["blocker"]["code"], "ci_red");
    assert_eq!(
        detail.body["blocker"]["primary_action"],
        json!({ "kind": "retry", "params": {} })
    );
    let listed = api.get("/api/v1/work-items");
    let first = listed.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == detail.body["id"])
        .unwrap();
    assert_eq!(first["blocker"]["primary_action"]["kind"], "retry");
    let blocker = detail.body["blocker"]["id"].as_str().unwrap().to_string();

    let r = api.post_with(
        &path,
        Some("tap-1"),
        &[],
        &json!({ "blocker_id": blocker, "reason": "fix it" }),
    );
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["state"], "in_stage");
    assert_eq!(r.body["blocker"], Value::Null);
    let seq = api.last_seq();
    let replay = api.post_with(
        &path,
        Some("tap-1"),
        &[],
        &json!({ "blocker_id": blocker, "reason": "fix it" }),
    );
    assert_eq!(replay.status, StatusCode::ACCEPTED);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(api.last_seq(), seq);

    let stale = api.post(
        &path,
        &[],
        json!({ "blocker_id": blocker, "reason": "again" }),
    );
    problem(&stale, StatusCode::CONFLICT, "blocker_not_open");
    assert_eq!(stale.body["params"], json!({ "blocker_id": blocker }));
    assert_eq!(api.last_seq(), seq);
    let runs: i64 = api
        .sim
        .engine()
        .store()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM blocker WHERE resolution = 'retried'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(runs, 1);
}

fn rerun_api(ci_reruns: u32, rerun: saka_testkit::RerunScript) -> Api {
    let mut cfg = SimConfig {
        ci: CiScript::Fail(vec!["test".into()]),
        ..SimConfig::default()
    };
    cfg.operator.retry = vec![];
    cfg.operator.merge = false;
    cfg.workflow.ci_reruns = ci_reruns;
    let api = Api::new(cfg);
    api.sim.world.set_rerun(rerun);
    let (spec, revision) = (api.sim.spec_id, api.sim.revision_id);
    api.sim.approve_spec(spec, revision).unwrap();
    api
}

#[test]
fn a_red_check_that_can_be_run_again_offers_rerun_checks_first_and_the_action_waits_at_the_same_head()
 {
    let mut api = rerun_api(0, saka_testkit::RerunScript::Passes);
    let id = api.sim.task(1).item.id.0;
    assert!(api.sim.run_until(STEPS, blocked));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["blocker"]["primary_action"],
        json!({ "kind": "rerun_checks", "params": {} })
    );
    assert_eq!(detail.body["blocker"]["params"]["rerunnable"], true);
    let actions = detail.body["available_actions"].as_array().unwrap();
    assert!(actions.contains(&json!("rerun_checks")) && actions.contains(&json!("retry")));
    let head = detail.body["change_request"]["head_sha"].clone();

    let r = api.post(
        &format!("/api/v1/work-items/{id}/actions/rerun-checks"),
        &[],
        json!({ "reason": "unrelated flaky test" }),
    );
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["state"], "in_stage");
    assert_eq!(r.body["stage_phase"], "awaiting_ci");
    assert_eq!(r.body["change_request"]["head_sha"], head);
    assert_eq!(r.body["change_request"]["ci_rerun"]["pending"], true);
    assert_eq!(r.body["change_request"]["ci_rerun"]["count"], 1);
    assert_eq!(r.body["blocker"], Value::Null);

    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(
            saka_core::vocab::Stage::Merge,
            saka_core::vocab::StagePhase::AwaitingMerge,
        )
    }));
    let done = api.get(&format!("/api/v1/work-items/{id}"));
    let scm = &done.body["gates"][0];
    assert_eq!(scm["source"], "scm");
    assert_eq!(
        scm["passed_after_rerun"],
        json!({ "reruns": 1, "checks": ["test"] })
    );
    assert_eq!(done.body["change_request"]["ci_rerun"]["pending"], false);
}

#[test]
fn the_primary_action_endpoint_runs_rerun_checks_and_a_stale_kind_is_refused() {
    let mut api = rerun_api(0, saka_testkit::RerunScript::Passes);
    let id = api.sim.task(1).item.id.0;
    assert!(api.sim.run_until(STEPS, blocked));
    let blocker = api.get(&format!("/api/v1/work-items/{id}")).body["blocker"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/api/v1/work-items/{id}/actions/primary");
    let stale = api.post(
        &path,
        &[],
        json!({ "blocker_id": blocker, "action": "retry", "reason": "x" }),
    );
    problem(&stale, StatusCode::CONFLICT, "blocker_action_changed");
    let r = api.post(
        &path,
        &[],
        json!({ "blocker_id": blocker, "action": "rerun_checks", "reason": "flaky" }),
    );
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["stage_phase"], "awaiting_ci");
    assert_eq!(r.body["change_request"]["ci_rerun"]["pending"], true);
}

#[test]
fn rerun_checks_is_refused_when_the_provider_cannot_run_the_checks_again_or_nothing_is_red() {
    let mut api = rerun_api(1, saka_testkit::RerunScript::Unsupported);
    let id = api.sim.task(1).item.id.0;
    let path = format!("/api/v1/work-items/{id}/actions/rerun-checks");
    let early = api.post(&path, &[], json!({ "reason": "too early" }));
    problem(&early, StatusCode::CONFLICT, "invalid_state");

    assert!(api.sim.run_until(STEPS, blocked));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["blocker"]["primary_action"]["kind"], "retry");
    assert!(
        !detail.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("rerun_checks"))
    );
    let seq = api.last_seq();
    let refused = api.post(&path, &[], json!({ "reason": "try" }));
    problem(&refused, StatusCode::CONFLICT, "ci_rerun_unavailable");
    assert_eq!(
        refused.body["params"],
        json!({ "reason": "not_rerunnable" })
    );
    assert_eq!(api.last_seq(), seq);
}

#[test]
fn the_primary_action_becomes_cancel_after_three_retries_and_cancels_through_the_endpoint() {
    let mut api = blocked_ci_api();
    let id = api.sim.task(1).item.id.0;
    let path = format!("/api/v1/work-items/{id}/actions/primary");
    for n in 1..=3 {
        assert!(api.sim.run_until(STEPS, blocked), "block {n}");
        let detail = api.get(&format!("/api/v1/work-items/{id}"));
        assert_eq!(detail.body["blocker"]["primary_action"]["kind"], "retry");
        let blocker = detail.body["blocker"]["id"].clone();
        let r = api.post(&path, &[], json!({ "blocker_id": blocker, "reason": "go" }));
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    }
    assert!(api.sim.run_until(STEPS, blocked));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["blocker"]["primary_action"],
        json!({ "kind": "cancel", "params": {} })
    );
    let blocker = detail.body["blocker"]["id"].clone();
    let r = api.post(
        &path,
        &[],
        json!({ "blocker_id": blocker, "reason": "give up" }),
    );
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["state"], "cancelled");
}

#[test]
fn the_primary_action_runs_only_the_kind_the_caller_was_shown() {
    let mut api = blocked_ci_api();
    let id = api.sim.task(1).item.id.0;
    let path = format!("/api/v1/work-items/{id}/actions/primary");
    assert!(api.sim.run_until(STEPS, blocked));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    let blocker = detail.body["blocker"]["id"].clone();
    let seq = api.last_seq();

    let changed = api.post(
        &path,
        &[],
        json!({ "blocker_id": blocker, "action": "cancel", "reason": "stale button" }),
    );
    problem(&changed, StatusCode::CONFLICT, "blocker_action_changed");
    assert_eq!(
        changed.body["params"],
        json!({ "blocker_id": blocker, "expected": "cancel", "actual": "retry" })
    );
    assert_eq!(api.last_seq(), seq);
    problem(
        &api.post(
            &path,
            &[],
            json!({ "blocker_id": blocker, "action": "explode", "reason": "x" }),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    assert_eq!(api.last_seq(), seq);
    let shown = api.post(
        &path,
        &[],
        json!({ "blocker_id": blocker, "action": "retry", "reason": "fresh button" }),
    );
    assert_eq!(shown.status, StatusCode::ACCEPTED, "{}", shown.body);
    assert_eq!(shown.body["blocker"], Value::Null);
}

#[test]
fn the_primary_action_refuses_what_it_cannot_run_without_writing_anything() {
    let mut api = blocked_ci_api();
    let id = api.sim.task(1).item.id.0;
    let path = format!("/api/v1/work-items/{id}/actions/primary");
    let before = api.last_seq();
    let early = api.post(
        &path,
        &[],
        json!({ "blocker_id": uuid::Uuid::now_v7(), "reason": "too early" }),
    );
    problem(&early, StatusCode::CONFLICT, "blocker_not_open");
    assert!(api.sim.run_until(STEPS, blocked));
    let before = before.max(api.last_seq());
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    let blocker = detail.body["blocker"]["id"].clone();

    let other = api.post(
        &path,
        &[],
        json!({ "blocker_id": uuid::Uuid::now_v7(), "reason": "wrong one" }),
    );
    problem(&other, StatusCode::CONFLICT, "blocker_not_open");
    problem(
        &api.post(&path, &[], json!({ "blocker_id": blocker })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.post(&path, &[], json!({ "blocker_id": blocker, "reason": "" })),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.post(
            &path,
            &[],
            json!({ "blocker_id": blocker, "reason": "x", "extra": 1 }),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    problem(
        &api.post_with(
            &path,
            None,
            &[],
            &json!({ "blocker_id": blocker, "reason": "x" }),
        ),
        StatusCode::BAD_REQUEST,
        "idempotency_key_required",
    );
    problem(
        &api.post(
            &format!(
                "/api/v1/work-items/{}/actions/primary",
                uuid::Uuid::now_v7()
            ),
            &[],
            json!({ "blocker_id": blocker, "reason": "x" }),
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    );
    assert_eq!(api.last_seq(), before);
}

#[test]
fn a_primary_action_that_needs_input_names_itself_and_is_not_run() {
    let mut api = Api::new(SimConfig::default());
    api.sim.world.set_recipe(Some(
        "[secrets]\nNPM_TOKEN = {}\nTEST_API_KEY = { to = [\"setup\", \"session\"] }\n",
    ));
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, blocked));
    let id = api.sim.task(1).item.id.0;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["blocker"]["code"], "secret_missing");
    let action = &detail.body["blocker"]["primary_action"];
    assert_eq!(action["kind"], "set_secret");
    assert_eq!(action["params"]["names"].as_array().unwrap().len(), 2);
    assert_eq!(
        detail.body["available_actions"],
        json!(["retry", "cancel", "takeover"])
    );

    let before = api.last_seq();
    let r = api.post(
        &format!("/api/v1/work-items/{id}/actions/primary"),
        &[],
        json!({ "blocker_id": detail.body["blocker"]["id"], "reason": "try" }),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "action_needs_input");
    assert_eq!(r.body["params"], json!({ "action": "set_secret" }));
    assert_eq!(api.last_seq(), before);
}

fn takeover_api() -> Api {
    let mut cfg = SimConfig {
        ci: CiScript::Pass,
        ..SimConfig::default()
    };
    cfg.operator.merge = false;
    let api = Api::new(cfg);
    let (spec, revision) = (api.sim.spec_id, api.sim.revision_id);
    api.sim.approve_spec(spec, revision).unwrap();
    api
}

#[test]
fn a_fix_round_shows_on_the_task_and_on_the_stage_run_that_belongs_to_it() {
    let mut api = takeover_api();
    api.sim.world.script_reviews(vec![
        saka_testkit::ReviewReply::request_changes("Cover the empty list."),
        saka_testkit::ReviewReply::approve(),
    ]);
    api.sim.world.script_edits(
        (1..=4)
            .map(|n| vec![(format!("src/change{n}.rs"), Some("x\n".to_string()))])
            .collect(),
    );
    let id = api.sim.task(1).item.id.0;
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingMerge)
    }));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["fix"],
        json!({ "round": 1, "max_rounds": 2, "cause": "review" })
    );
    let rounds: Vec<(&str, &Value)> = detail.body["stage_runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["stage"].as_str().unwrap(), &r["round"]))
        .collect();
    assert_eq!(
        rounds,
        [
            ("dev", &Value::Null),
            ("merge", &Value::Null),
            ("review", &Value::Null),
            ("fix", &json!(1)),
            ("merge", &Value::Null),
            ("review", &Value::Null),
            ("merge", &Value::Null),
        ]
    );
}

#[test]
fn a_task_is_taken_over_and_handed_back_through_the_actions() {
    let mut api = takeover_api();
    let id = api.sim.task(1).item.id.0;
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingMerge)
    }));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["available_actions"],
        json!(["merge", "cancel", "takeover"])
    );

    let path = format!("/api/v1/work-items/{id}/actions/takeover");
    let bad = api.post(&path, &[], json!({ "reason": "" }));
    problem(&bad, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let r = api.post_with(&path, Some("take-1"), &[], &json!({ "reason": "by hand" }));
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["state"], "taken_over");
    assert_eq!(r.body["stage"], Value::Null);
    assert_eq!(r.body["available_actions"], json!(["cancel", "return"]));
    let seq = api.last_seq();
    let replay = api.post_with(&path, Some("take-1"), &[], &json!({ "reason": "by hand" }));
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(api.last_seq(), seq);
    let twice = api.post(&path, &[], json!({ "reason": "again" }));
    problem(&twice, StatusCode::CONFLICT, "invalid_state");
    let retry = api.post(
        &format!("/api/v1/work-items/{id}/actions/retry"),
        &[],
        json!({ "reason": "again" }),
    );
    problem(&retry, StatusCode::CONFLICT, "invalid_state");

    let back = format!("/api/v1/work-items/{id}/actions/return");
    let bad = api.post(&back, &[], json!({ "stage": "sync", "reason": "x" }));
    problem(&bad, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let nothing = api.post(&back, &[], json!({ "stage": "fix", "reason": "x" }));
    problem(
        &nothing,
        StatusCode::UNPROCESSABLE_ENTITY,
        "return_target_invalid",
    );
    let r = api.post(&back, &[], json!({ "stage": "merge", "reason": "done" }));
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["state"], "in_stage");
    assert_eq!(r.body["stage"], "merge");
    assert_eq!(r.body["stage_phase"], "awaiting_ci");
    let again = api.post(&back, &[], json!({ "reason": "again" }));
    problem(&again, StatusCode::CONFLICT, "invalid_state");
}

#[test]
fn a_task_that_cannot_be_taken_over_or_returned_is_refused_without_events() {
    let mut api = takeover_api();
    let id = api.sim.task(1).item.id.0;
    let take = format!("/api/v1/work-items/{id}/actions/takeover");
    let back = format!("/api/v1/work-items/{id}/actions/return");
    let seq = api.last_seq();
    let queued = api.post(&take, &[], json!({ "reason": "early" }));
    problem(&queued, StatusCode::CONFLICT, "invalid_state");
    let never = api.post(&back, &[], json!({ "reason": "early" }));
    problem(&never, StatusCode::CONFLICT, "invalid_state");
    let missing = api.post(
        "/api/v1/work-items/00000000-0000-7000-8000-000000000000/actions/takeover",
        &[],
        json!({ "reason": "x" }),
    );
    problem(&missing, StatusCode::NOT_FOUND, "not_found");
    assert_eq!(api.last_seq(), seq);

    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingMerge)
    }));
    let task = api.sim.task(1);
    let merge = api.post_with(
        &format!("/api/v1/work-items/{id}/actions/merge"),
        Some("merge-1"),
        &[("if-match", &format!("W/\"{}\"", task.item.version))],
        &json!({ "reason": null }),
    );
    assert_eq!(merge.status, StatusCode::ACCEPTED, "{}", merge.body);
    assert_eq!(merge.body["stage_phase"], "queued");
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::Integrating)
    }));
    let integrating = api.post(&take, &[], json!({ "reason": "too late" }));
    problem(&integrating, StatusCode::CONFLICT, "stage_not_takeable");
    assert_eq!(
        integrating.body["params"],
        json!({ "stage": "merge", "phase": "integrating" })
    );
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::Merging)
    }));
    let merging = api.post(&take, &[], json!({ "reason": "too late" }));
    problem(&merging, StatusCode::CONFLICT, "stage_not_takeable");
    assert_eq!(
        merging.body["params"],
        json!({ "stage": "merge", "phase": "merging" })
    );
}

#[test]
fn a_task_in_the_merge_queue_shows_its_place_on_reads_only() {
    let mut cfg = SimConfig::default();
    cfg.operator.merge = false;
    let mut api = Api::new(cfg);
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::AwaitingMerge)
    }));
    let task = api.sim.task(1);
    let id = task.item.id.0;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["merge_queue"], Value::Null);

    let merge = api.post_with(
        &format!("/api/v1/work-items/{id}/actions/merge"),
        Some("queue-1"),
        &[("if-match", &format!("W/\"{}\"", task.item.version))],
        &json!({ "reason": null }),
    );
    assert_eq!(merge.status, StatusCode::ACCEPTED, "{}", merge.body);
    assert_eq!(merge.body["merge_queue"], Value::Null);

    let waiting = json!({ "base_branch": "main", "position": 1, "size": 1 });
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["stage_phase"], "queued");
    assert_eq!(detail.body["merge_queue"], waiting);
    let listed = api.get("/api/v1/work-items?state=in_stage");
    assert_eq!(listed.body["items"][0]["merge_queue"], waiting);

    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).is_at(Stage::Merge, StagePhase::Integrating)
    }));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(
        detail.body["merge_queue"],
        json!({ "base_branch": "main", "position": 0, "size": 1 })
    );

    assert!(
        api.sim
            .run_until(STEPS, |s| s.task(1).item.stage == Some(Stage::Sync))
    );
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["merge_queue"], Value::Null);
}

#[test]
fn an_outside_change_shows_its_place_in_the_merge_queue_and_runs_the_update_action() {
    let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    text.push_str("\n[workflow]\npreset = \"review_only\"\n");
    let layout = Layout {
        saka_toml: text,
        ..Layout::default()
    };
    let mut cfg = SimConfig::default();
    cfg.operator.merge = false;
    let mut api = Api::with(Sim::multi_repo(cfg, &layout));
    api.sim
        .world
        .script_reviews(vec![saka_testkit::ReviewReply::approve()]);
    let number = api
        .sim
        .world
        .open_external_change(SHOP_REPO, saka_testkit::ChangeSpec::new("A", "alice", "a"));
    assert!(api.sim.run_until(STEPS, |s| {
        s.externals()
            .iter()
            .any(|t| t.is_at(Stage::Merge, StagePhase::AwaitingMerge))
    }));
    api.sim.world.push_to_base_of(SHOP_REPO);
    let task = api.sim.externals().remove(0);
    let id = task.item.id.0;

    let merge = api.post_with(
        &format!("/api/v1/work-items/{id}/actions/merge"),
        Some("queue-1"),
        &[("if-match", &format!("W/\"{}\"", task.item.version))],
        &json!({ "reason": null }),
    );
    assert_eq!(merge.status, StatusCode::ACCEPTED, "{}", merge.body);
    let waiting = json!({ "base_branch": "main", "position": 1, "size": 1 });
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["stage_phase"], "queued");
    assert_eq!(detail.body["merge_queue"], waiting);

    assert!(api.sim.run_until(STEPS, |s| {
        s.externals().iter().any(|t| {
            t.open_blocker()
                .is_some_and(|b| b.code.as_str() == "change_behind_base")
        })
    }));
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert_eq!(detail.body["blocker"]["code"], "change_behind_base");
    assert_eq!(detail.body["blocker"]["params"]["updatable"], true);
    assert_eq!(
        detail.body["blocker"]["primary_action"],
        json!({ "kind": "update_branch", "params": {} })
    );
    let blocker = detail.body["blocker"]["id"].as_str().unwrap().to_string();

    let run = api.post_with(
        &format!("/api/v1/work-items/{id}/actions/primary"),
        Some("update-1"),
        &[],
        &json!({ "blocker_id": blocker, "reason": "catch up" }),
    );
    assert_eq!(run.status, StatusCode::ACCEPTED, "{}", run.body);
    assert_eq!(run.body["blocker"], Value::Null);
    assert!(
        api.sim
            .run_until(STEPS, |s| !s.world.update_calls().is_empty())
    );
    assert_eq!(api.sim.world.update_calls()[0].0, number);
    let spec = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("openapi.json"),
    )
    .unwrap();
    assert!(spec.contains("update_branch"));
}

#[test]
fn active_sessions_list_every_live_session_with_its_owner_and_pending_counts() {
    let mut api = Api::new(SimConfig {
        agent: ask_script(),
        ..SimConfig::default()
    });
    api.sim.approve();
    assert!(
        api.sim
            .run_until(STEPS, |s| !s.task(1).permissions.is_empty())
    );
    let project = api.sim.project_id.0.to_string();
    let list = api.get("/api/v1/sessions?active=true");
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let items = list.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{}", list.body);
    assert_eq!(list.body["next_cursor"], Value::Null);
    let item = &items[0];
    assert_eq!(item["state"], "waiting");
    assert_eq!(item["role"], "dev");
    assert_eq!(item["project_id"], project.as_str());
    assert_eq!(item["project_name"], "tasks");
    assert_eq!(item["owner"]["kind"], "stage_run");
    assert_eq!(item["pending"], json!({ "permissions": 1, "decisions": 0 }));
    assert!(item["title"].as_str().unwrap().contains("/s"));
    let timeline = api.get(&format!(
        "/api/v1/sessions/{}/timeline?tail=true",
        item["id"].as_str().unwrap()
    ));
    let last = timeline.body["items"].as_array().unwrap().last().unwrap();
    assert_eq!(item["last_activity_at"], last["at"]);
    assert!(item["last_activity_at"].as_str() >= item["started_at"].as_str());

    let mine = api.get(&format!(
        "/api/v1/sessions?active=true&project_id={project}"
    ));
    assert_eq!(mine.body["items"][0]["id"], item["id"]);
    let other = api.get(&format!(
        "/api/v1/sessions?active=true&project_id={}",
        uuid::Uuid::nil()
    ));
    assert_eq!(other.body["items"], json!([]));

    let one = api.get(&format!(
        "/api/v1/sessions/{}",
        item["id"].as_str().unwrap()
    ));
    assert_eq!(
        (
            &one.body["title"],
            &one.body["role"],
            &one.body["project_name"]
        ),
        (&item["title"], &json!("dev"), &json!("tasks"))
    );
    let env = &one.body["environment"];
    assert_eq!(env["setup_state"], "ready");
    assert!(env["branch"].as_str().is_some());
    assert!(env["toolchains"].is_array());
}

#[test]
fn active_sessions_leave_the_list_when_they_end_and_need_a_filter_or_active() {
    let mut api = Api::new(SimConfig::default());
    api.sim.approve();
    assert!(api.sim.run_to_shipped(STEPS));
    let list = api.get("/api/v1/sessions?active=true");
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    assert_eq!(list.body["items"], json!([]));

    rejected(&api, "/api/v1/sessions", "work_item_id", "required");
    rejected(
        &api,
        "/api/v1/sessions?active=false",
        "work_item_id",
        "required",
    );
    rejected(&api, "/api/v1/sessions?active=maybe", "active", "invalid");
    rejected(
        &api,
        &format!(
            "/api/v1/sessions?active=true&work_item_id={}",
            uuid::Uuid::nil()
        ),
        "active",
        "exclusive",
    );
    rejected(
        &api,
        "/api/v1/sessions?active=true&limit=0",
        "limit",
        "out_of_range",
    );
    rejected(
        &api,
        "/api/v1/sessions?active=true&project_id=nope",
        "project_id",
        "invalid",
    );
    problem(
        &api.get("/api/v1/sessions?active=true&cursor=garbage"),
        StatusCode::UNPROCESSABLE_ENTITY,
        "cursor_invalid",
    );
}

#[test]
fn a_merged_task_is_reverted_through_the_action_and_both_tasks_link_to_each_other() {
    let mut api = Api::new(SimConfig::default());
    api.sim.world.script_edits(vec![vec![(
        "src/change.rs".to_string(),
        Some("change\n".to_string()),
    )]]);
    api.sim.approve();
    assert!(api.sim.run_to_shipped(STEPS));
    let origin = api.sim.task(1);
    let path = format!("/api/v1/work-items/{}", origin.item.id.0);
    let detail = api.get(&path);
    assert!(
        detail.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("revert")),
        "{}",
        detail.body
    );
    let etag = detail.headers["etag"].to_str().unwrap().to_string();
    let revert = format!("{path}/actions/revert");

    let missing = api.post(&revert, &[], json!({ "reason": "broken" }));
    problem(
        &missing,
        StatusCode::PRECONDITION_REQUIRED,
        "precondition_required",
    );
    let stale = api.post(
        &revert,
        &[("if-match", "W/\"1\"")],
        json!({ "reason": "broken" }),
    );
    problem(&stale, StatusCode::PRECONDITION_FAILED, "version_stale");
    for reason in ["", "  ", &"x".repeat(501)] {
        let r = api.post(&revert, &[("if-match", &etag)], json!({ "reason": reason }));
        problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    }
    let extra = api.post(
        &revert,
        &[("if-match", &etag)],
        json!({ "reason": "ok", "paths": [] }),
    );
    assert_eq!(
        extra.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        extra.body
    );

    let key = api.key();
    let body = json!({ "reason": "it broke the build\nbadly" });
    let before = api.last_seq();
    let made = api.post_with(&revert, Some(&key), &[("if-match", &etag)], &body);
    assert_eq!(made.status, StatusCode::ACCEPTED, "{}", made.body);
    assert_eq!(made.body["origin"], "revert");
    assert_eq!(made.body["state"], "queued");
    assert_eq!(
        made.body["task_key"],
        format!("{}-R1", origin.item.task_key)
    );
    assert_eq!(made.body["revert_of"]["id"], origin.item.id.0.to_string());
    assert_eq!(made.body["revert_of"]["key"], origin.item.task_key);
    assert_eq!(made.body["reverted_by"], Value::Null);
    assert_eq!(made.body["spec_id"], Value::Null);
    let kinds: Vec<String> = api
        .sim
        .engine()
        .events_after(before, 50)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            "delivery.work_item.revert_requested",
            "delivery.work_item.revert_created"
        ]
    );
    let replay = api.post_with(&revert, Some(&key), &[("if-match", &etag)], &body);
    assert_eq!(replay.status, StatusCode::ACCEPTED);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(replay.body, made.body);

    let shown = api.get(&path);
    let by = &shown.body["reverted_by"];
    assert_eq!(by["id"], made.body["id"]);
    assert_eq!(by["state"], "queued");
    assert!(
        !shown.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("revert"))
    );
    let new_etag = shown.headers["etag"].to_str().unwrap().to_string();
    let second = api.post(
        &revert,
        &[("if-match", &new_etag)],
        json!({ "reason": "again" }),
    );
    problem(&second, StatusCode::CONFLICT, "revert_in_progress");
    assert_eq!(second.body["params"]["work_item_id"], made.body["id"]);

    let revert_path = format!("/api/v1/work-items/{}", made.body["id"].as_str().unwrap());
    let child = api.get(&revert_path);
    assert_eq!(child.body["revert_of"]["key"], origin.item.task_key);
    let child_etag = child.headers["etag"].to_str().unwrap().to_string();
    let nested = api.post(
        &format!("{revert_path}/actions/revert"),
        &[("if-match", &child_etag)],
        json!({ "reason": "revert the revert" }),
    );
    problem(&nested, StatusCode::CONFLICT, "revert_not_allowed");
    assert_eq!(nested.body["params"]["reason"], "revert_task");

    assert!(api.sim.run_until(STEPS, |s| {
        s.engine()
            .work_item(saka_core::ids::WorkItemId(
                made.body["id"].as_str().unwrap().parse().unwrap(),
            ))
            .unwrap()
            .is_some_and(|d| d.task.item.state == WorkItemState::Done)
    }));
    let done = api.get(&path);
    assert_eq!(done.body["state"], "done");
    assert_eq!(done.body["reverted_by"]["state"], "done");
    let after = done.headers["etag"].to_str().unwrap().to_string();
    let once_more = api.post(
        &revert,
        &[("if-match", &after)],
        json!({ "reason": "late" }),
    );
    problem(&once_more, StatusCode::CONFLICT, "already_reverted");
    let metrics = api.get_text("/metrics");
    for (outcome, n) in [("merged", 1), ("conflict", 0), ("cancelled", 0)] {
        let line = format!("saka_reverts_total{{outcome=\"{outcome}\"}} {n}");
        assert!(metrics.contains(&line), "{line}\n{metrics}");
    }
}

#[test]
fn a_task_without_a_merged_change_cannot_be_reverted() {
    let mut api = Api::new(SimConfig::default());
    api.sim.approve();
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).item.state == WorkItemState::InStage
    }));
    let id = api.sim.task(1).item.id.0;
    let detail = api.get(&format!("/api/v1/work-items/{id}"));
    assert!(
        !detail.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("revert"))
    );
    let etag = detail.headers["etag"].to_str().unwrap().to_string();
    let r = api.post(
        &format!("/api/v1/work-items/{id}/actions/revert"),
        &[("if-match", &etag)],
        json!({ "reason": "too early" }),
    );
    problem(&r, StatusCode::CONFLICT, "invalid_state");
}

#[test]
fn a_cancelled_step_is_redone_through_the_action_and_both_tasks_link_to_each_other() {
    let mut api = Api::new(SimConfig::default());
    api.sim.approve();
    let origin = api.sim.task(1);
    let path = format!("/api/v1/work-items/{}", origin.item.id.0);
    let redo = format!("{path}/actions/redo");
    let running = api.get(&path);
    assert!(
        !running.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("redo"))
    );
    let running_tag = running.headers["etag"].to_str().unwrap().to_string();
    let early = api.post(
        &redo,
        &[("if-match", &running_tag)],
        json!({ "reason": "too early" }),
    );
    problem(&early, StatusCode::CONFLICT, "invalid_state");

    let engine = api.sim.engine();
    engine
        .cancel_with(
            origin.item.id,
            "not now",
            &engine.cause("human:operator:local"),
            None,
        )
        .unwrap();
    let detail = api.get(&path);
    assert!(
        detail.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("redo")),
        "{}",
        detail.body
    );
    let etag = detail.headers["etag"].to_str().unwrap().to_string();

    problem(
        &api.post(&redo, &[], json!({ "reason": "again" })),
        StatusCode::PRECONDITION_REQUIRED,
        "precondition_required",
    );
    problem(
        &api.post(
            &redo,
            &[("if-match", "W/\"1\"")],
            json!({ "reason": "again" }),
        ),
        StatusCode::PRECONDITION_FAILED,
        "version_stale",
    );
    for reason in ["", "  ", &"x".repeat(501)] {
        let r = api.post(&redo, &[("if-match", &etag)], json!({ "reason": reason }));
        problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    }
    let long_note = api.post(
        &redo,
        &[("if-match", &etag)],
        json!({ "reason": "ok", "note": "n".repeat(2001) }),
    );
    problem(
        &long_note,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    );
    let extra = api.post(
        &redo,
        &[("if-match", &etag)],
        json!({ "reason": "ok", "paths": [] }),
    );
    assert_eq!(extra.status, StatusCode::UNPROCESSABLE_ENTITY);

    let key = api.key();
    let body = json!({ "reason": "try again", "note": "keep the old route" });
    let before = api.last_seq();
    let made = api.post_with(&redo, Some(&key), &[("if-match", &etag)], &body);
    assert_eq!(made.status, StatusCode::ACCEPTED, "{}", made.body);
    assert_eq!(made.body["state"], "queued");
    assert_eq!(made.body["task_key"], format!("{}.2", origin.item.task_key));
    assert_eq!(made.body["redo_of"]["id"], origin.item.id.0.to_string());
    assert_eq!(made.body["redo_of"]["key"], origin.item.task_key);
    assert_eq!(made.body["redone_by"], Value::Null);
    assert_eq!(made.body["step_id"], origin.item.step_id.clone().unwrap());
    let kinds: Vec<String> = api
        .sim
        .engine()
        .events_after(before, 50)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            "delivery.work_item.redo_requested",
            "delivery.work_item.superseded",
            "delivery.work_item.redo_created"
        ]
    );
    let recorded: i64 = api
        .sim
        .engine()
        .store()
        .read(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM action_request WHERE action = 'work_item.redo' AND response_status = 202",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(recorded, 1);
    let replay = api.post_with(&redo, Some(&key), &[("if-match", &etag)], &body);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(replay.body, made.body);

    let shown = api.get(&path);
    assert_eq!(shown.body["state"], "superseded");
    assert_eq!(shown.body["redone_by"]["id"], made.body["id"]);
    assert_eq!(shown.body["redone_by"]["state"], "queued");
    let again = api.post(
        &redo,
        &[("if-match", shown.headers["etag"].to_str().unwrap())],
        json!({ "reason": "twice" }),
    );
    problem(&again, StatusCode::CONFLICT, "already_redone");
    assert_eq!(again.body["params"]["work_item_id"], made.body["id"]);
}

fn cancelled_first_step(api: &mut Api) -> (saka_core::model::Task, saka_core::ids::SpecId) {
    let first = api.sim.register(
        saka_testkit::APPROVAL_PATH,
        &approval_spec(
            "",
            &[("Build the base", "AC-01"), ("Finish the rest", "AC-02")],
        ),
    );
    api.sim
        .approve_spec(first.spec_id, first.revision_id)
        .unwrap();
    api.sim.spec_id = first.spec_id;
    assert!(api.sim.run_until(STEPS, |s| {
        s.task(1).item.state == WorkItemState::InStage
    }));
    let origin = api.sim.task(1);
    let engine = api.sim.engine();
    let cause = engine.cause("human:operator:local");
    engine
        .cancel_with(origin.item.id, "not now", &cause, None)
        .unwrap();
    (origin, first.spec_id)
}

#[test]
fn a_step_of_a_withdrawn_spec_cannot_be_redone() {
    let mut api = Api::new(SimConfig::default());
    let (origin, spec_id) = cancelled_first_step(&mut api);
    let cause = api.sim.engine().cause("human:operator:local");
    api.sim
        .engine()
        .withdraw_spec(spec_id, "dropped", &cause)
        .unwrap();

    let path = format!("/api/v1/work-items/{}", origin.item.id.0);
    let detail = api.get(&path);
    assert!(
        !detail.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("redo"))
    );
    let etag = detail.headers["etag"].to_str().unwrap().to_string();
    let withdrawn = api.post(
        &format!("{path}/actions/redo"),
        &[("if-match", &etag)],
        json!({ "reason": "again" }),
    );
    problem(&withdrawn, StatusCode::CONFLICT, "invalid_state");
}

#[test]
fn a_step_is_redone_after_the_spec_was_approved_again_with_another_step_changed() {
    let mut api = Api::new(SimConfig::default());
    let (origin, _) = cancelled_first_step(&mut api);
    let changed = api.sim.register(
        saka_testkit::APPROVAL_PATH,
        &approval_spec(
            "",
            &[
                ("Build the base", "AC-01"),
                ("Finish the rest, changed", "AC-02"),
            ],
        ),
    );
    assert!(changed.lint_ok, "{:?}", changed.issues);
    api.sim
        .approve_spec(changed.spec_id, changed.revision_id)
        .unwrap();

    let path = format!("/api/v1/work-items/{}", origin.item.id.0);
    let detail = api.get(&path);
    assert!(
        detail.body["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("redo"))
    );
    let etag = detail.headers["etag"].to_str().unwrap().to_string();
    let redone = api.post(
        &format!("{path}/actions/redo"),
        &[("if-match", &etag)],
        json!({ "reason": "again" }),
    );
    assert_eq!(redone.status, StatusCode::ACCEPTED, "{}", redone.body);
}
