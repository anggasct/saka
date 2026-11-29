#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use saka_api::{ApiConfig, AppState, router};
use saka_core::vocab::WorkItemState;
use saka_testkit::{DOCS_REPO, Layout, SHOP_REPO, Sim, SimConfig, repo_entry, saka_toml};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Reply {
    status: StatusCode,
    replayed: bool,
    body: Value,
}

fn api(sim: &Sim) -> axum::Router {
    saka_testkit::logs::check_callsites_per_thread();
    let state = AppState::new(ApiConfig::new("0.1.0-test"));
    state.set_engine(sim.engine());
    router(state)
}

fn send(
    sim: &Sim,
    app: &axum::Router,
    method: Method,
    path: &str,
    key: Option<&str>,
    body: Option<Value>,
) -> Reply {
    sim.block_on(async {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:7420");
        if let Some(k) = key {
            builder = builder.header("idempotency-key", k);
        }
        let req = match body {
            Some(v) => builder
                .header("content-type", "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let replayed = response
            .headers()
            .get("idempotent-replayed")
            .and_then(|v| v.to_str().ok())
            == Some("true");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            replayed,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
        }
    })
}

fn layout(name: &str) -> Layout {
    Layout {
        saka_toml: saka_toml(name, &[repo_entry("shop", SHOP_REPO, "")]),
        ..Layout::default()
    }
}

#[test]
fn remove_api_guards_active_tasks_hides_from_default_list_rejects_mutations_and_restores_with_200()
{
    let mut sim = Sim::multi_repo(SimConfig::default(), &layout("shop"));
    sim.approve();
    assert!(sim.run_until(5_000, |s| {
        s.task(1).item.state == WorkItemState::InStage
    }));
    let app = api(&sim);
    let pid = sim.project_id.0.to_string();
    let remove_path = format!("/api/v1/projects/{pid}/actions/remove");

    let no_key = send(
        &sim,
        &app,
        Method::POST,
        &remove_path,
        None,
        Some(json!({ "reason": "done" })),
    );
    assert_eq!(no_key.status, StatusCode::BAD_REQUEST);
    assert_eq!(no_key.body["code"], "idempotency_key_required");

    let empty_reason = send(
        &sim,
        &app,
        Method::POST,
        &remove_path,
        Some("rem-bad-1"),
        Some(json!({ "reason": "   " })),
    );
    assert_eq!(empty_reason.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(empty_reason.body["code"], "validation_failed");

    let active_refused = send(
        &sim,
        &app,
        Method::POST,
        &remove_path,
        Some("rem-active-1"),
        Some(json!({ "reason": "done" })),
    );
    assert_eq!(active_refused.status, StatusCode::CONFLICT);
    assert_eq!(active_refused.body["code"], "project_has_active_tasks");
    assert!(
        !active_refused.body["params"]["tasks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(active_refused.body["params"]["drafts"].is_array());

    let removed = send(
        &sim,
        &app,
        Method::POST,
        &remove_path,
        Some("rem-ok-1"),
        Some(json!({ "reason": "client handoff complete", "cancel_tasks": true })),
    );
    assert_eq!(removed.status, StatusCode::OK);
    assert_eq!(removed.body["id"], pid);
    assert_eq!(removed.body["status"], "removed");
    assert!(removed.body["removed_at"].is_string());
    assert_eq!(removed.body["removed_reason"], "client handoff complete");

    let replay = send(
        &sim,
        &app,
        Method::POST,
        &remove_path,
        Some("rem-ok-1"),
        Some(json!({ "reason": "client handoff complete", "cancel_tasks": true })),
    );
    assert_eq!(replay.status, StatusCode::OK);
    assert!(replay.replayed);
    assert_eq!(replay.body["status"], "removed");

    let second = send(
        &sim,
        &app,
        Method::POST,
        &remove_path,
        Some("rem-ok-2"),
        Some(json!({ "reason": "again" })),
    );
    assert_eq!(second.status, StatusCode::CONFLICT);
    assert_eq!(second.body["code"], "project_removed");

    let list_default = send(&sim, &app, Method::GET, "/api/v1/projects", None, None);
    assert_eq!(list_default.status, StatusCode::OK);
    assert_eq!(list_default.body["items"].as_array().unwrap().len(), 0);

    let list_all = send(
        &sim,
        &app,
        Method::GET,
        "/api/v1/projects?include_removed=true",
        None,
        None,
    );
    assert_eq!(list_all.status, StatusCode::OK);
    assert_eq!(list_all.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(list_all.body["items"][0]["status"], "removed");

    let fetched = send(
        &sim,
        &app,
        Method::GET,
        &format!("/api/v1/projects/{pid}"),
        None,
        None,
    );
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.body["status"], "removed");

    let reload_refused = send(
        &sim,
        &app,
        Method::POST,
        &format!("/api/v1/projects/{pid}/actions/reload"),
        Some("mut-reload-1"),
        Some(json!({})),
    );
    assert_eq!(reload_refused.status, StatusCode::CONFLICT);
    assert_eq!(reload_refused.body["code"], "project_removed");

    let secret_refused = send(
        &sim,
        &app,
        Method::PUT,
        &format!("/api/v1/projects/{pid}/secrets/API_TOKEN"),
        Some("mut-secret-1"),
        Some(json!({ "value": "12345678-secret" })),
    );
    assert_eq!(secret_refused.status, StatusCode::CONFLICT);
    assert_eq!(secret_refused.body["code"], "project_removed");

    let authorship_refused = send(
        &sim,
        &app,
        Method::PUT,
        &format!("/api/v1/projects/{pid}/authorship"),
        Some("mut-authorship-1"),
        Some(json!({ "mode": "bot" })),
    );
    assert_eq!(authorship_refused.status, StatusCode::CONFLICT);
    assert_eq!(authorship_refused.body["code"], "project_removed");

    let spec_id = sim.spec_id.0.to_string();
    let rev_id = sim.spec().latest_revision_id.0.to_string();
    let approve_refused = sim.block_on(async {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/specs/{spec_id}/approve"))
            .header("host", "127.0.0.1:7420")
            .header("idempotency-key", "mut-approve-1")
            .header("if-match", format!("\"{rev_id}\""))
            .header("content-type", "application/json")
            .body(Body::from(json!({}).to_string()))
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    });
    assert_eq!(approve_refused.0, StatusCode::CONFLICT);
    assert_eq!(approve_refused.1["code"], "project_removed");

    let restored = send(
        &sim,
        &app,
        Method::POST,
        "/api/v1/projects",
        Some("restore-1"),
        Some(json!({
            "workspace_url": format!("https://github.com/{DOCS_REPO}"),
            "project_path": "docs",
            "base_branch": null
        })),
    );
    assert_eq!(restored.status, StatusCode::OK);
    assert_eq!(restored.body["id"], pid);
    assert_eq!(restored.body["status"], "active");
    assert!(restored.body["removed_at"].is_null());
    assert!(restored.body["removed_reason"].is_null());

    let list_after = send(&sim, &app, Method::GET, "/api/v1/projects", None, None);
    assert_eq!(list_after.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(list_after.body["items"][0]["status"], "active");
}
