#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

mod support;

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use saka_core::time::Timestamp;
use saka_ports::{MAX_TRACKER_ITEMS, TrackerCapabilities, TrackerListQuery, WorkTracker};
use saka_scm::{GITHUB_TRACKER_CAPABILITIES, GITLAB_TRACKER_CAPABILITIES};
use saka_testkit::tracker_conformance::{
    ListedItem, NOW_MS, RETRY_AFTER_SECS, SINCE, T1, T2, T3, TrackerAccess, TrackerActivity,
    TrackerHarness, TrackerHook, item_ref,
};
use serde_json::{Value, json};
use sha2::Sha256;
use support::gitlab::GitLabWorld;
use support::{World, rfc3339};
use wiremock::matchers::{body_json, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, ResponseTemplate};

const SECRET: &[u8] = b"conformance-secret-0123456789abcdef";

fn hmac_hex(body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET).unwrap();
    mac.update(body);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct GitHubHarness {
    w: World,
}

impl GitHubHarness {
    async fn new() -> GitHubHarness {
        let mut w = World::new().await;
        w.gh = saka_scm::GitHub::new(w.app.clone(), std::sync::Arc::new(support::NoRepos))
            .with_webhook_secret(SECRET.to_vec());
        w.mount_tokens().await;
        GitHubHarness { w }
    }

    fn item(listed: &ListedItem) -> Value {
        let number: u64 = listed.external_id.parse().unwrap();
        json!({
            "number": number, "title": listed.title, "state": if listed.closed { "closed" } else { "open" },
            "html_url": format!("https://github.example/acme/app/issues/{number}"),
            "created_at": rfc3339(listed.updated - 1000), "updated_at": rfc3339(listed.updated), "user": { "login": listed.author },
            "labels": listed.labels.iter().map(|l| json!({ "name": l })).collect::<Vec<_>>(),
        })
    }

    async fn serve(&self, tail: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(format!("/repos/acme/app/{tail}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.w.server)
            .await;
    }
}

#[async_trait]
impl TrackerHarness for GitHubHarness {
    fn tracker(&self) -> &dyn WorkTracker {
        &self.w.gh
    }

    fn integration_id(&self) -> &str {
        "github"
    }

    fn container_id(&self) -> &str {
        "acme/app"
    }

    fn expected_capabilities(&self) -> TrackerCapabilities {
        GITHUB_TRACKER_CAPABILITIES
    }

    async fn mount_listing(&self, items: &[ListedItem]) {
        let mut raw: Vec<Value> = items.iter().map(Self::item).collect();
        raw.insert(
            0,
            json!({ "number": 999, "title": "A pull request", "state": "open", "updated_at": rfc3339(SINCE),
                    "pull_request": { "url": "x" }, "user": { "login": "mallory" }, "labels": [] }),
        );
        Mock::given(method("GET"))
            .and(path("/repos/acme/app/issues"))
            .and(query_param("state", "all"))
            .and(query_param("sort", "updated"))
            .and(query_param("direction", "asc"))
            .and(query_param("since", Timestamp(SINCE).to_rfc3339()))
            .and(query_param("labels", "bug,saka:intake"))
            .respond_with(ResponseTemplate::new(200).set_body_json(raw))
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_paginated_listing(&self, page1: &[ListedItem], page2: &[ListedItem]) {
        let p1: Vec<Value> = page1.iter().map(Self::item).collect();
        let p2: Vec<Value> = page2.iter().map(Self::item).collect();
        let next_link = format!(
            "<{}/repos/acme/app/issues?state=all&page=2>; rel=\"next\"",
            self.w.server.uri()
        );
        Mock::given(method("GET"))
            .and(path("/repos/acme/app/issues"))
            .and(query_param_is_missing("page"))
            .and(query_param("labels", "bug,saka:intake"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("link", next_link.as_str())
                    .set_body_json(p1),
            )
            .expect(1)
            .mount(&self.w.server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/app/issues"))
            .and(query_param("page", "2"))
            .and(query_param("labels", "bug,saka:intake"))
            .respond_with(ResponseTemplate::new(200).set_body_json(p2))
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_item(&self, listed: &ListedItem, body: &str) {
        let mut item = Self::item(listed);
        item["body"] = json!(body);
        self.serve(&format!("issues/{}", listed.external_id), item)
            .await;
    }

    async fn mount_missing_item(&self, external_id: &str) {
        Mock::given(method("GET"))
            .and(path(
                format!("/repos/acme/app/issues/{external_id}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" })),
            )
            .mount(&self.w.server)
            .await;
    }

    async fn mount_activity(&self, external_id: &str, activity: &[TrackerActivity]) {
        let mut comments = Vec::new();
        let mut events = vec![
            json!({ "id": 99, "event": "unlabeled", "created_at": rfc3339(NOW_MS),
                    "actor": { "login": "zed" }, "label": { "name": "saka:intake" } }),
            json!({ "id": 98, "event": "assigned", "created_at": rfc3339(NOW_MS), "actor": { "login": "zed" } }),
        ];
        for a in activity {
            match a {
                TrackerActivity::Comment {
                    id,
                    actor,
                    body,
                    at,
                } => comments.push(json!({
                    "id": id, "body": body, "created_at": rfc3339(*at), "user": { "login": actor } })),
                TrackerActivity::Label {
                    id,
                    actor,
                    label,
                    at,
                } => events.push(json!({
                    "id": id, "event": "labeled", "created_at": rfc3339(*at),
                    "actor": { "login": actor }, "label": { "name": label } })),
                TrackerActivity::Closed { id, actor, at } => events.push(json!({
                    "id": id, "event": "closed", "created_at": rfc3339(*at), "actor": { "login": actor } })),
                TrackerActivity::Reopened { id, actor, at } => events.push(json!({
                    "id": id, "event": "reopened", "created_at": rfc3339(*at), "actor": { "login": actor } })),
                TrackerActivity::StateChanged { .. } => {}
            }
        }
        self.serve(&format!("issues/{external_id}/comments"), json!(comments))
            .await;
        self.serve(&format!("issues/{external_id}/events"), json!(events))
            .await;
    }

    async fn mount_write_access(&self, actor: &str, access: TrackerAccess) {
        let answer = match access {
            TrackerAccess::Write => ResponseTemplate::new(200)
                .set_body_json(json!({ "permission": "write", "role_name": "maintain" })),
            TrackerAccess::ReadOnly => ResponseTemplate::new(200)
                .set_body_json(json!({ "permission": "read", "role_name": "triage" })),
            TrackerAccess::Stranger => {
                ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" }))
            }
        };
        Mock::given(method("GET"))
            .and(path(
                format!("/repos/acme/app/collaborators/{actor}/permission").as_str(),
            ))
            .respond_with(answer)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_comment_accepted(&self, external_id: &str, body: &str) {
        Mock::given(method("POST"))
            .and(path(
                format!("/repos/acme/app/issues/{external_id}/comments").as_str(),
            ))
            .and(body_json(json!({ "body": body })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 1 })))
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_comment_refused(&self, external_id: &str, status: u16) {
        Mock::given(method("POST"))
            .and(path(
                format!("/repos/acme/app/issues/{external_id}/comments").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({ "message": "refused" })),
            )
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_rate_limited(&self) {
        Mock::given(method("GET"))
            .and(path("/repos/acme/app/issues"))
            .respond_with(
                ResponseTemplate::new(403)
                    .insert_header("retry-after", RETRY_AFTER_SECS.to_string().as_str())
                    .set_body_json(json!({ "message": "secondary rate limit" })),
            )
            .mount(&self.w.server)
            .await;
    }

    async fn mount_close(&self, external_id: &str, status: u16, expected_calls: u64) {
        Mock::given(method("PATCH"))
            .and(path(
                format!("/repos/acme/app/issues/{external_id}").as_str(),
            ))
            .and(body_json(
                json!({ "state": "closed", "state_reason": "completed" }),
            ))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({ "number": external_id })),
            )
            .expect(expected_calls)
            .mount(&self.w.server)
            .await;
    }

    fn webhook(&self, hook: TrackerHook) -> (Vec<(String, String)>, Vec<u8>) {
        let repository = json!({ "full_name": "acme/app" });
        match hook {
            TrackerHook::InvalidSignature => {
                let body = b"not-json".to_vec();
                let headers = vec![
                    ("X-GitHub-Event".to_string(), "issues".to_string()),
                    ("X-GitHub-Delivery".to_string(), "9f1c-delivery".to_string()),
                    ("X-Hub-Signature-256".to_string(), "sha256=00".to_string()),
                ];
                return (headers, body);
            }
            TrackerHook::InvalidDeliveryId => {
                let body = serde_json::to_vec(&json!({ "action": "opened" })).unwrap();
                let headers = vec![
                    ("X-GitHub-Event".to_string(), "issues".to_string()),
                    ("X-GitHub-Delivery".to_string(), "bad id".to_string()),
                    (
                        "X-Hub-Signature-256".to_string(),
                        format!("sha256={}", hmac_hex(&body)),
                    ),
                ];
                return (headers, body);
            }
            _ => {}
        }
        let (event, payload) = match hook {
            TrackerHook::ItemEvent => (
                "issues",
                json!({ "action": "opened", "issue": { "number": 6 }, "repository": repository }),
            ),
            TrackerHook::CommentOnItem => (
                "issue_comment",
                json!({ "action": "created", "issue": { "number": 6 }, "repository": repository }),
            ),
            TrackerHook::IgnoredEvent => (
                "issue_comment",
                json!({ "action": "created", "issue": { "number": 6, "pull_request": { "url": "x" } }, "repository": repository }),
            ),
            TrackerHook::InvalidSignature | TrackerHook::InvalidDeliveryId => unreachable!(),
        };
        let body = serde_json::to_vec(&payload).unwrap();
        let headers = vec![
            ("X-GitHub-Event".to_string(), event.to_string()),
            ("X-GitHub-Delivery".to_string(), "9f1c-delivery".to_string()),
            (
                "X-Hub-Signature-256".to_string(),
                format!("sha256={}", hmac_hex(&body)),
            ),
        ];
        (headers, body)
    }
}

struct GitLabHarness {
    w: GitLabWorld,
}

impl GitLabHarness {
    async fn new() -> GitLabHarness {
        let mut w = GitLabWorld::new().await;
        w.gl = saka_scm::GitLab::new(w.client.clone(), std::sync::Arc::new(support::NoRepos))
            .with_webhook_secret(SECRET.to_vec());
        GitLabHarness { w }
    }

    fn item(listed: &ListedItem) -> Value {
        let number: u64 = listed.external_id.parse().unwrap();
        json!({
            "iid": number, "title": listed.title, "state": if listed.closed { "closed" } else { "opened" },
            "web_url": format!("https://gitlab.example/acme/app/-/issues/{number}"),
            "created_at": rfc3339(listed.updated - 1000), "updated_at": rfc3339(listed.updated), "author": { "username": listed.author },
            "labels": listed.labels, "confidential": listed.confidential,
        })
    }

    async fn serve(&self, tail: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(format!("/projects/acme%2Fapp/{tail}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.w.server)
            .await;
    }
}

#[async_trait]
impl TrackerHarness for GitLabHarness {
    fn tracker(&self) -> &dyn WorkTracker {
        &self.w.gl
    }

    fn integration_id(&self) -> &str {
        "gitlab"
    }

    fn container_id(&self) -> &str {
        "acme/app"
    }

    fn expected_capabilities(&self) -> TrackerCapabilities {
        GITLAB_TRACKER_CAPABILITIES
    }

    async fn mount_listing(&self, items: &[ListedItem]) {
        let raw: Vec<Value> = items.iter().map(Self::item).collect();
        Mock::given(method("GET"))
            .and(path("/projects/acme%2Fapp/issues"))
            .and(query_param("scope", "all"))
            .and(query_param("order_by", "updated_at"))
            .and(query_param("sort", "asc"))
            .and(query_param("updated_after", Timestamp(SINCE).to_rfc3339()))
            .and(query_param("labels", "bug,saka:intake"))
            .respond_with(ResponseTemplate::new(200).set_body_json(raw))
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_paginated_listing(&self, page1: &[ListedItem], page2: &[ListedItem]) {
        let p1: Vec<Value> = page1.iter().map(Self::item).collect();
        let p2: Vec<Value> = page2.iter().map(Self::item).collect();
        Mock::given(method("GET"))
            .and(path("/projects/acme%2Fapp/issues"))
            .and(query_param_is_missing("page"))
            .and(query_param("labels", "bug,saka:intake"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-next-page", "2")
                    .set_body_json(p1),
            )
            .expect(1)
            .mount(&self.w.server)
            .await;
        Mock::given(method("GET"))
            .and(path("/projects/acme%2Fapp/issues"))
            .and(query_param("page", "2"))
            .and(query_param("labels", "bug,saka:intake"))
            .respond_with(ResponseTemplate::new(200).set_body_json(p2))
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_item(&self, listed: &ListedItem, body: &str) {
        let mut item = Self::item(listed);
        item["description"] = json!(body);
        self.serve(&format!("issues/{}", listed.external_id), item)
            .await;
    }

    async fn mount_missing_item(&self, external_id: &str) {
        Mock::given(method("GET"))
            .and(path(
                format!("/projects/acme%2Fapp/issues/{external_id}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({ "message": "404 Not found" })),
            )
            .mount(&self.w.server)
            .await;
    }

    async fn mount_activity(&self, external_id: &str, activity: &[TrackerActivity]) {
        let mut notes = vec![json!({ "id": 98, "body": "assigned to zed", "system": true,
            "created_at": rfc3339(NOW_MS), "author": { "username": "zed" } })];
        let mut labels = vec![
            json!({ "id": 99, "action": "remove", "created_at": rfc3339(NOW_MS),
            "user": { "username": "zed" }, "label": { "name": "saka:intake" } }),
        ];
        let mut states = Vec::new();
        for a in activity {
            match a {
                TrackerActivity::Comment {
                    id,
                    actor,
                    body,
                    at,
                } => notes.push(json!({
                    "id": id, "body": body, "system": false, "created_at": rfc3339(*at),
                    "author": { "username": actor } })),
                TrackerActivity::Label {
                    id,
                    actor,
                    label,
                    at,
                } => labels.push(json!({
                    "id": id, "action": "add", "created_at": rfc3339(*at),
                    "user": { "username": actor }, "label": { "name": label } })),
                TrackerActivity::Closed { id, actor, at } => states.push(json!({
                    "id": id, "state": "closed", "created_at": rfc3339(*at), "user": { "username": actor } })),
                TrackerActivity::Reopened { id, actor, at } => states.push(json!({
                    "id": id, "state": "reopened", "created_at": rfc3339(*at), "user": { "username": actor } })),
                TrackerActivity::StateChanged { .. } => {}
            }
        }
        self.serve(&format!("issues/{external_id}/notes"), json!(notes))
            .await;
        self.serve(
            &format!("issues/{external_id}/resource_label_events"),
            json!(labels),
        )
        .await;
        self.serve(
            &format!("issues/{external_id}/resource_state_events"),
            json!(states),
        )
        .await;
    }

    async fn mount_write_access(&self, actor: &str, access: TrackerAccess) {
        let id = if matches!(access, TrackerAccess::Write) {
            5
        } else {
            6
        };
        let users = match access {
            TrackerAccess::Stranger => json!([]),
            _ => json!([{ "id": id, "username": actor }]),
        };
        Mock::given(method("GET"))
            .and(path("/users"))
            .and(query_param("username", actor))
            .respond_with(ResponseTemplate::new(200).set_body_json(users))
            .mount(&self.w.server)
            .await;
        let level = if matches!(access, TrackerAccess::Write) {
            30
        } else {
            20
        };
        Mock::given(method("GET"))
            .and(path(
                format!("/projects/acme%2Fapp/members/all/{id}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "id": id, "access_level": level })),
            )
            .mount(&self.w.server)
            .await;
    }

    async fn mount_comment_accepted(&self, external_id: &str, body: &str) {
        Mock::given(method("POST"))
            .and(path(
                format!("/projects/acme%2Fapp/issues/{external_id}/notes").as_str(),
            ))
            .and(body_json(json!({ "body": body })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 9 })))
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_comment_refused(&self, external_id: &str, status: u16) {
        Mock::given(method("POST"))
            .and(path(
                format!("/projects/acme%2Fapp/issues/{external_id}/notes").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({ "message": "refused" })),
            )
            .expect(1)
            .mount(&self.w.server)
            .await;
    }

    async fn mount_rate_limited(&self) {
        Mock::given(method("GET"))
            .and(path("/projects/acme%2Fapp/issues"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", RETRY_AFTER_SECS.to_string().as_str())
                    .set_body_json(json!({ "message": "Retry later" })),
            )
            .mount(&self.w.server)
            .await;
    }

    async fn mount_close(&self, external_id: &str, status: u16, expected_calls: u64) {
        Mock::given(method("PUT"))
            .and(path(
                format!("/projects/acme%2Fapp/issues/{external_id}").as_str(),
            ))
            .and(body_json(json!({ "state_event": "close" })))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({ "iid": external_id })),
            )
            .expect(expected_calls)
            .mount(&self.w.server)
            .await;
    }

    fn webhook(&self, hook: TrackerHook) -> (Vec<(String, String)>, Vec<u8>) {
        let project = json!({ "path_with_namespace": "acme/app" });
        match hook {
            TrackerHook::InvalidSignature => {
                let headers = vec![
                    ("X-Gitlab-Event".to_string(), "Hook".to_string()),
                    ("X-Gitlab-Token".to_string(), "wrong-token".to_string()),
                ];
                return (headers, b"not-json".to_vec());
            }
            TrackerHook::InvalidDeliveryId => {
                let headers = vec![
                    ("X-Gitlab-Event".to_string(), "Hook".to_string()),
                    ("Idempotency-Key".to_string(), "bad id".to_string()),
                    (
                        "X-Gitlab-Token".to_string(),
                        String::from_utf8(SECRET.to_vec()).unwrap(),
                    ),
                ];
                return (
                    headers,
                    serde_json::to_vec(&json!({ "object_kind": "issue" })).unwrap(),
                );
            }
            _ => {}
        }
        let payload = match hook {
            TrackerHook::ItemEvent => json!({
                "object_kind": "issue", "project": project,
                "object_attributes": { "iid": 6, "action": "open" },
            }),
            TrackerHook::CommentOnItem => json!({
                "object_kind": "note", "project": project,
                "object_attributes": { "noteable_type": "Issue" },
            }),
            TrackerHook::IgnoredEvent => json!({
                "object_kind": "note", "project": project,
                "object_attributes": { "noteable_type": "MergeRequest" },
            }),
            TrackerHook::InvalidSignature | TrackerHook::InvalidDeliveryId => unreachable!(),
        };
        let headers = vec![
            ("X-Gitlab-Event".to_string(), "Hook".to_string()),
            ("Idempotency-Key".to_string(), "9f1c-delivery".to_string()),
            (
                "X-Gitlab-Token".to_string(),
                String::from_utf8(SECRET.to_vec()).unwrap(),
            ),
        ];
        (headers, serde_json::to_vec(&payload).unwrap())
    }
}

saka_testkit::tracker_conformance_suite!(
    github_tracker_conformance,
    GitHubHarness,
    a_change_request_number_is_not_an_issue,
    a_since_cursor_followed_by_next_page_preserves_effective_since_github,
    hitting_raw_item_cap_on_the_final_page_returns_no_next_cursor,
);

saka_testkit::tracker_conformance_suite!(
    gitlab_tracker_conformance,
    GitLabHarness,
    a_since_cursor_followed_by_next_page_preserves_effective_since_gitlab,
);

async fn a_change_request_number_is_not_an_issue(h: &GitHubHarness) {
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 5, "title": "A pull request", "state": "open",
            "pull_request": { "url": "x" }, "user": { "login": "mallory" }, "labels": [],
        })))
        .mount(&h.w.server)
        .await;
    let err = h.tracker().get_item(&item_ref(h, "5")).await.unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        ("issue_is_change_request", false)
    );
}

async fn a_since_cursor_followed_by_next_page_preserves_effective_since_github(h: &GitHubHarness) {
    let mid = Timestamp(T1);
    let p1 = [GitHubHarness::item(&ListedItem::numbered(10, T2))];
    let p2 = [GitHubHarness::item(&ListedItem::numbered(11, T3))];
    let next_link = format!(
        "<{}/repos/acme/app/issues?state=all&since={}&page=2>; rel=\"next\"",
        h.w.server.uri(),
        mid.to_rfc3339()
    );
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues"))
        .and(query_param("since", mid.to_rfc3339()))
        .and(query_param_is_missing("page"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", next_link.as_str())
                .set_body_json(p1),
        )
        .expect(1)
        .mount(&h.w.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues"))
        .and(query_param("since", mid.to_rfc3339()))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(p2))
        .expect(1)
        .mount(&h.w.server)
        .await;

    let first = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: Vec::new(),
                state_names: Vec::new(),
                cursor: Some(format!("since:{T1}")),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        first.next_cursor.as_deref(),
        Some(format!("since:{T1}:page:2").as_str())
    );

    let second = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: Vec::new(),
                state_names: Vec::new(),
                cursor: first.next_cursor,
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].external_id, "11");
    assert_eq!(second.next_cursor, None);
}

async fn a_since_cursor_followed_by_next_page_preserves_effective_since_gitlab(h: &GitLabHarness) {
    let mid = Timestamp(T1);
    let p1 = [GitLabHarness::item(&ListedItem::numbered(10, T2))];
    let p2 = [GitLabHarness::item(&ListedItem::numbered(11, T3))];
    Mock::given(method("GET"))
        .and(path("/projects/acme%2Fapp/issues"))
        .and(query_param("updated_after", mid.to_rfc3339()))
        .and(query_param_is_missing("page"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-next-page", "2")
                .set_body_json(p1),
        )
        .expect(1)
        .mount(&h.w.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/projects/acme%2Fapp/issues"))
        .and(query_param("updated_after", mid.to_rfc3339()))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(p2))
        .expect(1)
        .mount(&h.w.server)
        .await;

    let first = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: Vec::new(),
                state_names: Vec::new(),
                cursor: Some(format!("since:{T1}")),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        first.next_cursor.as_deref(),
        Some(format!("since:{T1}:page:2").as_str())
    );

    let second = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: Vec::new(),
                state_names: Vec::new(),
                cursor: first.next_cursor,
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].external_id, "11");
    assert_eq!(second.next_cursor, None);
}

async fn hitting_raw_item_cap_on_the_final_page_returns_no_next_cursor(h: &GitHubHarness) {
    let prs: Vec<Value> = (1..=(MAX_TRACKER_ITEMS * 5) as u64)
        .map(|n| {
            json!({
                "number": n, "title": "PR", "state": "open", "updated_at": rfc3339(T1 + n as i64),
                "pull_request": { "url": "x" }, "user": { "login": "mallory" }, "labels": [],
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(prs))
        .expect(1)
        .mount(&h.w.server)
        .await;

    let listing = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: Vec::new(),
                state_names: Vec::new(),
                cursor: None,
            },
        )
        .await
        .unwrap();
    assert!(listing.items.is_empty());
    assert_eq!(listing.next_cursor, None);
    assert_eq!(listing.resume_from, None);
}
