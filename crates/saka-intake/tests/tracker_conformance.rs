#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test fixtures unwrap mock setup"
)]

use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use saka_core::secret::SecretText;
use saka_core::time::Timestamp;
use saka_intake::{PLANE_CAPABILITIES, Plane, PlaneConfig};
use saka_ports::{Clock, ExternalLink, TrackerCapabilities, TrackerItemRef, WorkTracker};
use saka_testkit::tracker_conformance::{
    ListedItem, NOW_MS, RETRY_AFTER_SECS, T1, TrackerAccess, TrackerActivity, TrackerHarness,
    TrackerHook,
};
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::NamedTempFile;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const WORKSPACE: &str = "acme";
const PROJECT_ID: &str = "proj-uuid-1";
const API_KEY: &str = "plane_api_test_key_0123456789abcdef";
const WEBHOOK_SECRET: &str = "plane_webhook_secret_0123456789abcdef";

struct FixedClock(Timestamp);
impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

struct PlaneHarness {
    server: MockServer,
    plane: Plane,
    _token_file: NamedTempFile,
    members: Mutex<Vec<Value>>,
}

impl PlaneHarness {
    async fn new() -> PlaneHarness {
        let server = MockServer::start().await;
        let token_file = NamedTempFile::new().unwrap();
        std::fs::write(token_file.path(), format!("{API_KEY}\n")).unwrap();
        let plane = Plane::new(
            PlaneConfig {
                api_url: format!("{}/api/v1", server.uri()),
                web_url: "https://plane.test".into(),
                workspace_slug: WORKSPACE.into(),
                token_file: token_file.path().to_path_buf(),
                webhook_secret: Some(SecretText::new(WEBHOOK_SECRET.to_string())),
            },
            Arc::new(FixedClock(Timestamp(NOW_MS))),
        )
        .unwrap();
        PlaneHarness {
            server,
            plane,
            _token_file: token_file,
            members: Mutex::new(Vec::new()),
        }
    }

    fn base_path(&self, suffix: &str) -> String {
        format!("/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/{suffix}")
    }

    fn item_json(&self, listed: &ListedItem, body: &str) -> Value {
        let group = if listed.closed {
            "completed"
        } else {
            "unstarted"
        };
        let labels: Vec<Value> = listed.labels.iter().map(|l| json!({ "name": l })).collect();
        let seq = listed.external_id.parse::<u64>().ok();
        let mut obj = json!({
            "id": listed.external_id,
            "display_key": listed.display_key,
            "name": listed.title,
            "description_stripped": body,
            "created_by": listed.author,
            "state_detail": {
                "id": if listed.closed { "st-done" } else { "st-open" },
                "name": listed.state_name,
                "group": group,
            },
            "label_details": labels,
            "created_at": Timestamp(listed.updated - 1000).to_rfc3339(),
            "updated_at": Timestamp(listed.updated).to_rfc3339(),
        });
        if let Some(n) = seq {
            obj["sequence_id"] = json!(n);
        }
        obj
    }

    fn sign(&self, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(WEBHOOK_SECRET.as_bytes()).unwrap();
        mac.update(body);
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

#[async_trait]
impl TrackerHarness for PlaneHarness {
    fn tracker(&self) -> &dyn WorkTracker {
        &self.plane
    }

    fn integration_id(&self) -> &str {
        "plane"
    }

    fn container_id(&self) -> &str {
        PROJECT_ID
    }

    fn expected_capabilities(&self) -> TrackerCapabilities {
        PLANE_CAPABILITIES
    }

    async fn mount_listing(&self, items: &[ListedItem]) {
        let results: Vec<Value> = items.iter().map(|i| self.item_json(i, "")).collect();
        Mock::given(method("GET"))
            .and(path(self.base_path("work-items/")))
            .and(header("x-api-key", API_KEY))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": results,
                "next_cursor": null,
                "next_page_results": false,
            })))
            .mount(&self.server)
            .await;
    }

    async fn mount_paginated_listing(&self, page1: &[ListedItem], page2: &[ListedItem]) {
        let r1: Vec<Value> = page1.iter().map(|i| self.item_json(i, "")).collect();
        let r2: Vec<Value> = page2.iter().map(|i| self.item_json(i, "")).collect();
        Mock::given(method("GET"))
            .and(path(self.base_path("work-items/")))
            .and(query_param("cursor", "page-2-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": r2,
                "next_cursor": null,
                "next_page_results": false,
            })))
            .mount(&self.server)
            .await;
        Mock::given(method("GET"))
            .and(path(self.base_path("work-items/")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": r1,
                "next_cursor": "page-2-token",
                "next_page_results": true,
            })))
            .mount(&self.server)
            .await;
    }

    async fn mount_item(&self, listed: &ListedItem, body: &str) {
        Mock::given(method("GET"))
            .and(path(
                self.base_path(&format!("work-items/{}/", listed.external_id)),
            ))
            .and(header("x-api-key", API_KEY))
            .respond_with(ResponseTemplate::new(200).set_body_json(self.item_json(listed, body)))
            .mount(&self.server)
            .await;
    }

    async fn mount_missing_item(&self, external_id: &str) {
        Mock::given(method("GET"))
            .and(path(self.base_path(&format!("work-items/{external_id}/"))))
            .respond_with(ResponseTemplate::new(404))
            .mount(&self.server)
            .await;
    }

    async fn mount_activity(&self, external_id: &str, activity: &[TrackerActivity]) {
        let mut comments = Vec::new();
        let mut activities = Vec::new();
        for item in activity {
            match item {
                TrackerActivity::Comment {
                    id,
                    actor,
                    body,
                    at,
                } => comments.push(json!({
                    "id": id.to_string(),
                    "actor": actor,
                    "comment_stripped": body,
                    "created_at": Timestamp(*at).to_rfc3339(),
                })),
                TrackerActivity::Label {
                    id,
                    actor,
                    label,
                    at,
                } => activities.push(json!({
                    "id": id.to_string(),
                    "actor": actor,
                    "field": "labels",
                    "verb": "created",
                    "new_value": label,
                    "created_at": Timestamp(*at).to_rfc3339(),
                })),
                TrackerActivity::StateChanged {
                    id,
                    actor,
                    from,
                    to,
                    at,
                } => activities.push(json!({
                    "id": id.to_string(),
                    "actor": actor,
                    "field": "state",
                    "verb": "updated",
                    "old_value": from,
                    "new_value": to,
                    "old_state_group": "backlog",
                    "new_state_group": "unstarted",
                    "created_at": Timestamp(*at).to_rfc3339(),
                })),
                TrackerActivity::Closed { id, actor, at } => activities.push(json!({
                    "id": id.to_string(),
                    "actor": actor,
                    "field": "state",
                    "verb": "updated",
                    "old_value": "In Progress",
                    "new_value": "Done",
                    "old_state_group": "started",
                    "new_state_group": "completed",
                    "created_at": Timestamp(*at).to_rfc3339(),
                })),
                TrackerActivity::Reopened { id, actor, at } => activities.push(json!({
                    "id": id.to_string(),
                    "actor": actor,
                    "field": "state",
                    "verb": "updated",
                    "old_value": "Done",
                    "new_value": "In Progress",
                    "old_state_group": "completed",
                    "new_state_group": "started",
                    "created_at": Timestamp(*at).to_rfc3339(),
                })),
            }
        }
        Mock::given(method("GET"))
            .and(path(
                self.base_path(&format!("work-items/{external_id}/comments/")),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": comments })))
            .mount(&self.server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                self.base_path(&format!("work-items/{external_id}/activities/")),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "results": activities })),
            )
            .mount(&self.server)
            .await;
    }

    async fn mount_write_access(&self, actor: &str, access: TrackerAccess) {
        let body = {
            let mut members = self.members.lock().unwrap();
            match access {
                TrackerAccess::Write => members.push(json!({ "member": actor, "role": 15 })),
                TrackerAccess::ReadOnly => members.push(json!({ "member": actor, "role": 10 })),
                TrackerAccess::Stranger => {}
            }
            json!({ "results": members.clone() })
        };
        self.server.reset().await;
        Mock::given(method("GET"))
            .and(path(self.base_path("members/")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }

    async fn mount_comment_accepted(&self, external_id: &str, _body: &str) {
        Mock::given(method("POST"))
            .and(path(
                self.base_path(&format!("work-items/{external_id}/comments/")),
            ))
            .and(header("x-api-key", API_KEY))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "c-101" })))
            .mount(&self.server)
            .await;
    }

    async fn mount_comment_refused(&self, external_id: &str, status: u16) {
        Mock::given(method("POST"))
            .and(path(
                self.base_path(&format!("work-items/{external_id}/comments/")),
            ))
            .respond_with(ResponseTemplate::new(status))
            .mount(&self.server)
            .await;
    }

    async fn mount_rate_limited(&self) {
        Mock::given(method("GET"))
            .and(path(self.base_path("work-items/")))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("Retry-After", RETRY_AFTER_SECS.to_string()),
            )
            .mount(&self.server)
            .await;
    }

    async fn mount_close(&self, external_id: &str, status: u16, expected_calls: u64) {
        Mock::given(method("GET"))
            .and(path(self.base_path("states/")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [
                    { "id": "st-open", "name": "In Progress", "group": "started" },
                    { "id": "st-done", "name": "Done", "group": "completed" }
                ]
            })))
            .mount(&self.server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(self.base_path(&format!("work-items/{external_id}/"))))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({ "id": external_id })))
            .expect(expected_calls)
            .mount(&self.server)
            .await;
    }

    async fn mount_state_sync(&self, external_id: &str, target_state: &str) {
        Mock::given(method("GET"))
            .and(path(self.base_path("states/")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [
                    { "id": "st-in-progress", "name": target_state, "group": "started" },
                    { "id": "st-done", "name": "Done", "group": "completed" }
                ]
            })))
            .mount(&self.server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(self.base_path(&format!("work-items/{external_id}/"))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": external_id })))
            .mount(&self.server)
            .await;
    }

    async fn mount_external_links(&self, external_id: &str, link: &ExternalLink) {
        Mock::given(method("GET"))
            .and(path(
                self.base_path(&format!("work-items/{external_id}/links/")),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": [] })))
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
        Mock::given(method("POST"))
            .and(path(
                self.base_path(&format!("work-items/{external_id}/links/")),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "link-1",
                "title": link.title,
                "url": link.url,
            })))
            .expect(1)
            .mount(&self.server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                self.base_path(&format!("work-items/{external_id}/links/")),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [{ "id": "link-1", "title": link.title, "url": link.url }]
            })))
            .mount(&self.server)
            .await;
    }

    fn webhook(&self, hook: TrackerHook) -> (Vec<(String, String)>, Vec<u8>) {
        match hook {
            TrackerHook::ItemEvent => {
                let body = serde_json::to_vec(&json!({
                    "event": "issue",
                    "action": "updated",
                    "data": { "id": "wi-1", "project": PROJECT_ID }
                }))
                .unwrap();
                let sig = self.sign(&body);
                (
                    vec![
                        ("X-Plane-Signature-256".into(), sig),
                        ("X-Plane-Delivery".into(), "deliv-item-1".into()),
                    ],
                    body,
                )
            }
            TrackerHook::CommentOnItem => {
                let body = serde_json::to_vec(&json!({
                    "event": "issue_comment",
                    "action": "created",
                    "data": { "id": "c-1", "issue": "wi-1", "project": PROJECT_ID }
                }))
                .unwrap();
                let sig = self.sign(&body);
                (
                    vec![
                        ("X-Plane-Signature-256".into(), sig),
                        ("X-Plane-Delivery".into(), "deliv-comment-1".into()),
                    ],
                    body,
                )
            }
            TrackerHook::IgnoredEvent => {
                let body = serde_json::to_vec(&json!({
                    "event": "cycle",
                    "action": "updated",
                    "data": { "id": "cyc-1", "project": PROJECT_ID }
                }))
                .unwrap();
                let sig = self.sign(&body);
                (
                    vec![
                        ("X-Plane-Signature-256".into(), sig),
                        ("X-Plane-Delivery".into(), "deliv-cycle-1".into()),
                    ],
                    body,
                )
            }
            TrackerHook::InvalidSignature => (
                vec![
                    ("X-Plane-Signature-256".into(), "00".repeat(32)),
                    ("X-Plane-Delivery".into(), "deliv-bad-sig".into()),
                ],
                b"not even json".to_vec(),
            ),
            TrackerHook::InvalidDeliveryId => {
                let body = br#"{"event":"issue","action":"updated","data":{"id":"1"}}"#.to_vec();
                let sig = self.sign(&body);
                (
                    vec![
                        ("X-Plane-Signature-256".into(), sig),
                        ("X-Plane-Delivery".into(), "x".repeat(65)),
                    ],
                    body,
                )
            }
        }
    }
}

async fn guest_and_viewer_roles_cannot_write(h: &PlaneHarness) {
    Mock::given(method("GET"))
        .and(path(h.base_path("members/")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                { "member": "guest-uuid", "role": 5 },
                { "member": "viewer-uuid", "role": 10 },
                { "member": "member-uuid", "role": 15 },
                { "member": "admin-uuid", "role": 20 }
            ]
        })))
        .mount(&h.server)
        .await;
    assert!(
        !h.plane
            .can_write("plane", PROJECT_ID, "guest-uuid")
            .await
            .unwrap()
    );
    assert!(
        !h.plane
            .can_write("plane", PROJECT_ID, "viewer-uuid")
            .await
            .unwrap()
    );
    assert!(
        h.plane
            .can_write("plane", PROJECT_ID, "member-uuid")
            .await
            .unwrap()
    );
    assert!(
        h.plane
            .can_write("plane", PROJECT_ID, "admin-uuid")
            .await
            .unwrap()
    );
}

async fn stale_cached_state_refreshes_on_422_and_retries(h: &PlaneHarness) {
    Mock::given(method("GET"))
        .and(path(h.base_path("states/")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{ "id": "st-old", "name": "In Review", "group": "started" }]
        })))
        .up_to_n_times(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path(h.base_path("states/")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{ "id": "st-new", "name": "In Review", "group": "started" }]
        })))
        .mount(&h.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(h.base_path("work-items/wi-9/")))
        .respond_with(ResponseTemplate::new(422))
        .up_to_n_times(1)
        .mount(&h.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(h.base_path("work-items/wi-9/")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "wi-9" })))
        .expect(1)
        .mount(&h.server)
        .await;
    let item = TrackerItemRef {
        integration_id: "plane".into(),
        container_id: PROJECT_ID.into(),
        external_id: "wi-9".into(),
    };
    let _ = h.plane.list_states("plane", PROJECT_ID).await.unwrap();
    h.plane.transition_state(&item, "In Review").await.unwrap();
}

async fn attach_link_deduplicates_existing_url(h: &PlaneHarness) {
    let link = ExternalLink {
        title: "PR #55".into(),
        url: "https://github.example/acme/app/pull/55".into(),
    };
    Mock::given(method("GET"))
        .and(path(h.base_path("work-items/wi-11/links/")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{ "id": "existing", "title": "PR #55", "url": link.url }]
        })))
        .mount(&h.server)
        .await;
    Mock::given(method("POST"))
        .and(path(h.base_path("work-items/wi-11/links/")))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&h.server)
        .await;
    let item = TrackerItemRef {
        integration_id: "plane".into(),
        container_id: PROJECT_ID.into(),
        external_id: "wi-11".into(),
    };
    h.plane.attach_link(&item, &link).await.unwrap();
}

async fn webhook_rejects_missing_delivery_header_and_bad_signature_before_json_parse(
    h: &PlaneHarness,
) {
    let err = h
        .plane
        .verify_webhook(
            "plane",
            &[("X-Plane-Signature-256".into(), "deadbeef".into())],
            b"{invalid json",
        )
        .unwrap_err();
    assert_eq!(err.code, "webhook_signature_invalid");

    let body = br#"{"event":"issue","data":{"id":"1"}}"#;
    let sig = h.sign(body);
    let missing_delivery = h
        .plane
        .verify_webhook("plane", &[("X-Plane-Signature-256".into(), sig)], body)
        .unwrap_err();
    assert_eq!(missing_delivery.code, "webhook_malformed");
    assert_eq!(missing_delivery.params["field"], "X-Plane-Delivery");

    let unconfigured = Plane::new(
        PlaneConfig {
            api_url: format!("{}/api/v1", h.server.uri()),
            web_url: "https://plane.test".into(),
            workspace_slug: WORKSPACE.into(),
            token_file: h._token_file.path().to_path_buf(),
            webhook_secret: None,
        },
        Arc::new(FixedClock(Timestamp(NOW_MS))),
    )
    .unwrap();
    let err = unconfigured.verify_webhook("plane", &[], body).unwrap_err();
    assert_eq!(err.code, "webhook_not_configured");
    let _ = T1;
}

async fn redirects_are_not_followed_to_protect_api_key(h: &PlaneHarness) {
    Mock::given(method("GET"))
        .and(path(h.base_path("work-items/")))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", "https://attacker.invalid/steal"),
        )
        .mount(&h.server)
        .await;
    let err = h
        .plane
        .list_items(
            "plane",
            PROJECT_ID,
            &saka_ports::TrackerListQuery::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "tracker_request_failed");
    assert_eq!(err.params["status"], 302);
}

#[tokio::test]
async fn over_cap_listing_preserves_cursor_when_state_filter_drops_all_items() {
    let h = PlaneHarness::new().await;
    let items: Vec<ListedItem> = (1..=101u64)
        .map(|n| {
            let mut item = ListedItem::numbered(n, T1 + n as i64);
            item.state_name = "Backlog";
            item
        })
        .collect();
    h.mount_listing(&items).await;
    let listing = h
        .plane
        .list_items(
            "plane",
            PROJECT_ID,
            &saka_ports::TrackerListQuery {
                updated_since: Timestamp(T1),
                labels: Vec::new(),
                state_names: vec!["Ready for Spec".into()],
                cursor: None,
            },
        )
        .await
        .unwrap();
    assert!(listing.items.is_empty());
    assert_eq!(listing.resume_from, Some(Timestamp(T1 + 100)));
    assert_eq!(listing.next_cursor.as_deref(), Some("since:1767222000100"));
}

#[tokio::test]
async fn check_health_reports_ok_unauthorized_forbidden_and_missing_workspace() {
    let h = PlaneHarness::new().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/workspaces/{WORKSPACE}/projects/")))
        .and(header("x-api-key", API_KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{ "id": PROJECT_ID, "name": "App" }]
        })))
        .mount(&h.server)
        .await;
    let health = h.plane.check_health("plane").await.unwrap();
    assert_eq!(health.workspace.as_deref(), Some(WORKSPACE));
    assert_eq!(health.projects, Some(1));

    for (status, expected_code) in [
        (401, "tracker_token_invalid"),
        (403, "tracker_token_forbidden"),
        (404, "tracker_workspace_not_found"),
    ] {
        let h2 = PlaneHarness::new().await;
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/workspaces/{WORKSPACE}/projects/")))
            .respond_with(ResponseTemplate::new(status))
            .mount(&h2.server)
            .await;
        let err = h2.plane.check_health("plane").await.unwrap_err();
        assert_eq!(err.code, expected_code);
    }
}

saka_testkit::tracker_conformance_suite!(
    plane,
    PlaneHarness,
    guest_and_viewer_roles_cannot_write,
    stale_cached_state_refreshes_on_422_and_retries,
    attach_link_deduplicates_existing_url,
    webhook_rejects_missing_delivery_header_and_bad_signature_before_json_parse,
    redirects_are_not_followed_to_protect_api_key,
);
