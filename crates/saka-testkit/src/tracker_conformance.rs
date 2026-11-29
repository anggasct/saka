use std::collections::BTreeSet;

use async_trait::async_trait;
use saka_core::time::Timestamp;
use saka_ports::{
    ERR_TRACKER_CAPABILITY_UNSUPPORTED, ERR_TRACKER_ITEM_NOT_FOUND, ExternalLink,
    MAX_TRACKER_BODY_BYTES, MAX_TRACKER_ITEMS, TRUNCATION_MARKER, TrackerCapabilities,
    TrackerCloseOutcome, TrackerItemRef, TrackerListQuery, TrackerSignalKind, WorkTracker,
};

pub const NOW_MS: i64 = 1_767_225_600_000;
pub const SINCE: i64 = NOW_MS - 7_200_000;
pub const T1: i64 = NOW_MS - 3_600_000;
pub const T2: i64 = NOW_MS - 1_800_000;
pub const T3: i64 = NOW_MS - 600_000;
pub const RETRY_AFTER_SECS: i64 = 30;

pub struct ListedItem {
    pub external_id: String,
    pub display_key: String,
    pub title: String,
    pub author: &'static str,
    pub labels: &'static [&'static str],
    pub state_name: &'static str,
    pub closed: bool,
    pub confidential: bool,
    pub updated: i64,
}

impl ListedItem {
    pub fn numbered(number: u64, updated: i64) -> ListedItem {
        ListedItem {
            external_id: number.to_string(),
            display_key: format!("#{number}"),
            title: format!("Issue {number}"),
            author: "alice",
            labels: &["bug"],
            state_name: "open",
            closed: false,
            confidential: false,
            updated,
        }
    }
}

pub enum TrackerActivity {
    Comment {
        id: u64,
        actor: &'static str,
        body: &'static str,
        at: i64,
    },
    Label {
        id: u64,
        actor: &'static str,
        label: &'static str,
        at: i64,
    },
    StateChanged {
        id: u64,
        actor: &'static str,
        from: Option<&'static str>,
        to: &'static str,
        at: i64,
    },
    Closed {
        id: u64,
        actor: &'static str,
        at: i64,
    },
    Reopened {
        id: u64,
        actor: &'static str,
        at: i64,
    },
}

pub enum TrackerAccess {
    Write,
    ReadOnly,
    Stranger,
}

pub enum TrackerHook {
    ItemEvent,
    CommentOnItem,
    IgnoredEvent,
    InvalidSignature,
    InvalidDeliveryId,
}

pub fn default_labels() -> Vec<String> {
    vec!["bug".to_string(), "saka:intake".to_string()]
}

#[async_trait]
pub trait TrackerHarness: Sync {
    fn tracker(&self) -> &dyn WorkTracker;
    fn integration_id(&self) -> &str;
    fn container_id(&self) -> &str;
    fn expected_capabilities(&self) -> TrackerCapabilities;

    async fn mount_listing(&self, items: &[ListedItem]);
    async fn mount_paginated_listing(&self, page1: &[ListedItem], page2: &[ListedItem]);
    async fn mount_item(&self, listed: &ListedItem, body: &str);
    async fn mount_missing_item(&self, external_id: &str);
    async fn mount_activity(&self, external_id: &str, activity: &[TrackerActivity]);
    async fn mount_write_access(&self, actor: &str, access: TrackerAccess);
    async fn mount_comment_accepted(&self, external_id: &str, body: &str);
    async fn mount_comment_refused(&self, external_id: &str, status: u16);
    async fn mount_rate_limited(&self);
    async fn mount_close(&self, external_id: &str, status: u16, expected_calls: u64);
    async fn mount_state_sync(&self, _external_id: &str, _target_state: &str) {}
    async fn mount_external_links(&self, _external_id: &str, _link: &ExternalLink) {}

    fn webhook(&self, hook: TrackerHook) -> (Vec<(String, String)>, Vec<u8>);
}

pub fn item_ref(h: &dyn TrackerHarness, external_id: &str) -> TrackerItemRef {
    TrackerItemRef {
        integration_id: h.integration_id().to_string(),
        container_id: h.container_id().to_string(),
        external_id: external_id.to_string(),
    }
}

pub async fn items_are_listed_with_summaries(h: &dyn TrackerHarness) {
    let mut confidential = ListedItem::numbered(3, T3);
    confidential.confidential = true;
    let mut closed = ListedItem::numbered(2, T2);
    closed.closed = true;
    closed.state_name = "closed";
    h.mount_listing(&[ListedItem::numbered(1, T1), closed, confidential])
        .await;
    let listing = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: default_labels(),
                state_names: Vec::new(),
                cursor: None,
            },
        )
        .await
        .unwrap();
    let seen: Vec<(&str, &str, bool, bool)> = listing
        .items
        .iter()
        .map(|i| {
            (
                i.external_id.as_str(),
                i.display_key.as_str(),
                i.state_closed,
                i.confidential,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("1", "#1", false, false),
            ("2", "#2", true, false),
            (
                "3",
                "#3",
                false,
                h.expected_capabilities().confidential_items
            ),
        ],
    );
    assert_eq!(listing.next_cursor, None);
    assert_eq!(listing.resume_from, None);
    let first = &listing.items[0];
    assert_eq!(
        (
            first.title.as_str(),
            first.author.as_str(),
            first.labels.as_slice()
        ),
        ("Issue 1", "alice", ["bug".to_string()].as_slice())
    );
    assert!(!first.state_name.is_empty());
    assert_eq!(first.updated_at, Timestamp(T1));
    assert_eq!(first.created_at, Timestamp(T1 - 1000));
    assert!(!first.url.is_empty());
}

pub async fn listing_cursor_pagination_walks_pages(h: &dyn TrackerHarness) {
    let page1 = [ListedItem::numbered(1, T1), ListedItem::numbered(2, T2)];
    let page2 = [ListedItem::numbered(3, T3)];
    h.mount_paginated_listing(&page1, &page2).await;

    let first = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: default_labels(),
                state_names: Vec::new(),
                cursor: None,
            },
        )
        .await
        .unwrap();
    let ids1: Vec<&str> = first.items.iter().map(|i| i.external_id.as_str()).collect();
    assert_eq!(ids1, ["1", "2"]);
    assert!(first.next_cursor.is_some());

    let second = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: default_labels(),
                state_names: Vec::new(),
                cursor: first.next_cursor,
            },
        )
        .await
        .unwrap();
    let ids2: Vec<&str> = second
        .items
        .iter()
        .map(|i| i.external_id.as_str())
        .collect();
    assert_eq!(ids2, ["3"]);
    assert_eq!(second.next_cursor, None);
}

pub async fn a_listing_over_the_cap_says_where_to_resume(h: &dyn TrackerHarness) {
    let many: Vec<ListedItem> = (1..=MAX_TRACKER_ITEMS as u64 + 1)
        .map(|n| ListedItem::numbered(n, T1 + n as i64))
        .collect();
    h.mount_listing(&many).await;
    let listing = h
        .tracker()
        .list_items(
            h.integration_id(),
            h.container_id(),
            &TrackerListQuery {
                updated_since: Timestamp(SINCE),
                labels: default_labels(),
                state_names: Vec::new(),
                cursor: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(listing.items.len(), MAX_TRACKER_ITEMS);
    assert_eq!(
        listing.resume_from,
        Some(Timestamp(T1 + MAX_TRACKER_ITEMS as i64))
    );
    assert!(listing.next_cursor.is_some());
}

pub async fn an_item_is_read_with_its_body_clipped(h: &dyn TrackerHarness) {
    let listed = ListedItem::numbered(42, T1);
    let body = format!("{}é", "a".repeat(MAX_TRACKER_BODY_BYTES));
    h.mount_item(&listed, &body).await;
    let item = h.tracker().get_item(&item_ref(h, "42")).await.unwrap();
    assert_eq!(item.summary.external_id, "42");
    assert_eq!(item.summary.display_key, "#42");
    assert!(item.body.len() <= MAX_TRACKER_BODY_BYTES);
    assert!(item.body.ends_with(&format!("\n{TRUNCATION_MARKER}")));

    h.mount_item(&ListedItem::numbered(43, T1), "short").await;
    assert_eq!(
        h.tracker().get_item(&item_ref(h, "43")).await.unwrap().body,
        "short"
    );
}

pub async fn a_missing_item_is_not_found(h: &dyn TrackerHarness) {
    h.mount_missing_item("404").await;
    let err = h.tracker().get_item(&item_ref(h, "404")).await.unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        (ERR_TRACKER_ITEM_NOT_FOUND, false)
    );
    assert_eq!(err.params["external_id"], "404");
}

pub async fn signals_merge_comments_labels_and_state_changes_in_time_order(h: &dyn TrackerHarness) {
    let mut activities = vec![
        TrackerActivity::Comment {
            id: 1,
            actor: "bob",
            body: "/saka intake",
            at: T2,
        },
        TrackerActivity::Label {
            id: 3,
            actor: "dave",
            label: "saka:intake",
            at: T1,
        },
        TrackerActivity::Closed {
            id: 4,
            actor: "erin",
            at: T3,
        },
        TrackerActivity::Reopened {
            id: 5,
            actor: "erin",
            at: T3 + 1,
        },
    ];
    if h.expected_capabilities().state_trigger {
        activities.push(TrackerActivity::StateChanged {
            id: 6,
            actor: "frank",
            from: Some("Backlog"),
            to: "Ready for Spec",
            at: T3 + 2,
        });
    }
    h.mount_activity("7", &activities).await;
    let all = h
        .tracker()
        .item_signals(&item_ref(h, "7"), Timestamp(T1))
        .await
        .unwrap();
    let seen: Vec<(&str, i64)> = all.iter().map(|s| (s.actor.as_str(), s.at.0)).collect();
    let mut expected_seen = vec![("dave", T1), ("bob", T2), ("erin", T3), ("erin", T3 + 1)];
    let mut expected_kinds = vec![
        TrackerSignalKind::Labeled {
            name: "saka:intake".into(),
        },
        TrackerSignalKind::Comment {
            body: "/saka intake".into(),
        },
        TrackerSignalKind::Closed,
        TrackerSignalKind::Reopened,
    ];
    if h.expected_capabilities().state_trigger {
        expected_seen.push(("frank", T3 + 2));
        expected_kinds.push(TrackerSignalKind::StateChanged {
            from: Some("Backlog".into()),
            to: "Ready for Spec".into(),
        });
    }
    assert_eq!(seen, expected_seen);
    assert_eq!(
        all.iter().map(|s| s.kind.clone()).collect::<Vec<_>>(),
        expected_kinds
    );
    let ids: BTreeSet<&str> = all.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids.len(), all.len());

    let later = h
        .tracker()
        .item_signals(&item_ref(h, "7"), Timestamp(T3))
        .await
        .unwrap();
    assert_eq!(
        later.len(),
        if h.expected_capabilities().state_trigger {
            3
        } else {
            2
        }
    );
}

pub async fn write_access_is_checked(h: &dyn TrackerHarness) {
    h.mount_write_access("maintainer", TrackerAccess::Write)
        .await;
    h.mount_write_access("reporter", TrackerAccess::ReadOnly)
        .await;
    h.mount_write_access("stranger", TrackerAccess::Stranger)
        .await;
    let can = |actor: &'static str| async move {
        h.tracker()
            .can_write(h.integration_id(), h.container_id(), actor)
            .await
            .unwrap()
    };
    assert!(can("maintainer").await);
    assert!(!can("reporter").await);
    assert!(!can("stranger").await);
}

pub async fn a_comment_is_posted_on_the_item(h: &dyn TrackerHarness) {
    h.mount_comment_accepted("7", "Saka is working on this.")
        .await;
    let posted = h
        .tracker()
        .post_comment(&item_ref(h, "7"), "Saka is working on this.")
        .await
        .unwrap();
    assert!(posted.id.is_some());
}

pub async fn a_refused_comment_is_permanent(h: &dyn TrackerHarness) {
    h.mount_comment_refused("7", 403).await;
    let err = h
        .tracker()
        .post_comment(&item_ref(h, "7"), "Saka is working on this.")
        .await
        .unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        ("comment_refused", false)
    );
}

pub async fn an_oversized_comment_is_refused_before_it_is_sent(h: &dyn TrackerHarness) {
    let err = h
        .tracker()
        .post_comment(&item_ref(h, "7"), &"x".repeat(100_000))
        .await
        .unwrap_err();
    assert_eq!(err.code, "git_argument_invalid");
}

pub async fn an_open_item_is_closed(h: &dyn TrackerHarness) {
    h.mount_item(&ListedItem::numbered(7, T1), "body").await;
    h.mount_close("7", 200, 1).await;
    assert_eq!(
        h.tracker().close_item(&item_ref(h, "7")).await.unwrap(),
        TrackerCloseOutcome::Closed
    );
}

pub async fn a_closed_item_is_left_alone(h: &dyn TrackerHarness) {
    let mut listed = ListedItem::numbered(7, T1);
    listed.closed = true;
    listed.state_name = "closed";
    h.mount_item(&listed, "body").await;
    h.mount_close("7", 200, 0).await;
    assert_eq!(
        h.tracker().close_item(&item_ref(h, "7")).await.unwrap(),
        TrackerCloseOutcome::AlreadyClosed
    );
}

pub async fn closing_a_missing_item_is_permanent(h: &dyn TrackerHarness) {
    h.mount_missing_item("8").await;
    let err = h.tracker().close_item(&item_ref(h, "8")).await.unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        (ERR_TRACKER_ITEM_NOT_FOUND, false)
    );
    h.mount_item(&ListedItem::numbered(9, T1), "body").await;
    h.mount_close("9", 404, 1).await;
    let err = h.tracker().close_item(&item_ref(h, "9")).await.unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        (ERR_TRACKER_ITEM_NOT_FOUND, false)
    );
}

pub async fn a_refused_close_is_permanent(h: &dyn TrackerHarness) {
    h.mount_item(&ListedItem::numbered(7, T1), "body").await;
    h.mount_close("7", 403, 1).await;
    let err = h.tracker().close_item(&item_ref(h, "7")).await.unwrap_err();
    assert_eq!((err.code.as_str(), err.retryable), ("forbidden", false));
}

pub async fn a_failing_provider_makes_the_close_retryable(h: &dyn TrackerHarness) {
    h.mount_item(&ListedItem::numbered(7, T1), "body").await;
    h.mount_close("7", 502, 1).await;
    let err = h.tracker().close_item(&item_ref(h, "7")).await.unwrap_err();
    assert!(err.retryable);
}

pub async fn a_rate_limited_listing_names_when_to_retry(h: &dyn TrackerHarness) {
    h.mount_rate_limited().await;
    let err = h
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
        .unwrap_err();
    assert!(err.retryable);
    assert_eq!(
        err.retry_at,
        Some(Timestamp(NOW_MS + RETRY_AFTER_SECS * 1000))
    );
}

pub async fn capabilities_match_declaration(h: &dyn TrackerHarness) {
    assert_eq!(
        h.tracker().capabilities(h.integration_id()),
        Some(h.expected_capabilities())
    );
}

pub async fn webhooks_are_verified_and_classified(h: &dyn TrackerHarness) {
    if !h.expected_capabilities().webhooks {
        let err = h
            .tracker()
            .verify_webhook(h.integration_id(), &[], b"{}")
            .unwrap_err();
        assert_eq!(err.code, ERR_TRACKER_CAPABILITY_UNSUPPORTED);
        return;
    }
    assert!(h.tracker().webhook_configured(h.integration_id()).unwrap());

    let (headers, body) = h.webhook(TrackerHook::ItemEvent);
    let item_delivery = h
        .tracker()
        .verify_webhook(h.integration_id(), &headers, &body)
        .unwrap();
    assert!(item_delivery.triggers_scan);
    assert_eq!(
        item_delivery.container_id.as_deref(),
        Some(h.container_id())
    );

    let (headers, body) = h.webhook(TrackerHook::CommentOnItem);
    let comment_delivery = h
        .tracker()
        .verify_webhook(h.integration_id(), &headers, &body)
        .unwrap();
    assert!(comment_delivery.triggers_scan);

    let (headers, body) = h.webhook(TrackerHook::IgnoredEvent);
    let ignored_delivery = h
        .tracker()
        .verify_webhook(h.integration_id(), &headers, &body)
        .unwrap();
    assert!(!ignored_delivery.triggers_scan);

    let (headers, body) = h.webhook(TrackerHook::InvalidSignature);
    let bad_sig = h
        .tracker()
        .verify_webhook(h.integration_id(), &headers, &body)
        .unwrap_err();
    assert_eq!(
        (bad_sig.code.as_str(), bad_sig.retryable),
        ("webhook_signature_invalid", false)
    );

    let (headers, body) = h.webhook(TrackerHook::InvalidDeliveryId);
    let bad_id = h
        .tracker()
        .verify_webhook(h.integration_id(), &headers, &body)
        .unwrap_err();
    assert_eq!(
        (bad_id.code.as_str(), bad_id.retryable),
        ("webhook_malformed", false)
    );
}

pub async fn capability_gated_methods_respect_capabilities(h: &dyn TrackerHarness) {
    let caps = h.expected_capabilities();
    let item = item_ref(h, "7");
    let link = ExternalLink {
        title: "PR #12".to_string(),
        url: "https://github.example/acme/app/pull/12".to_string(),
    };

    if caps.state_sync {
        h.mount_state_sync("7", "In Progress").await;
        let states = h
            .tracker()
            .list_states(h.integration_id(), h.container_id())
            .await
            .unwrap();
        assert!(!states.is_empty());
        h.tracker()
            .transition_state(&item, &states[0].id)
            .await
            .unwrap();
    } else {
        let states_err = h
            .tracker()
            .list_states(h.integration_id(), h.container_id())
            .await
            .unwrap_err();
        assert_eq!(
            (states_err.code.as_str(), states_err.retryable),
            (ERR_TRACKER_CAPABILITY_UNSUPPORTED, false)
        );
        let transition_err = h
            .tracker()
            .transition_state(&item, "in_progress")
            .await
            .unwrap_err();
        assert_eq!(
            (transition_err.code.as_str(), transition_err.retryable),
            (ERR_TRACKER_CAPABILITY_UNSUPPORTED, false)
        );
    }

    if caps.external_links {
        h.mount_external_links("7", &link).await;
        h.tracker().attach_link(&item, &link).await.unwrap();
        let links = h.tracker().list_external_links(&item).await.unwrap();
        assert!(links.contains(&link));
    } else {
        let list_err = h.tracker().list_external_links(&item).await.unwrap_err();
        assert_eq!(
            (list_err.code.as_str(), list_err.retryable),
            (ERR_TRACKER_CAPABILITY_UNSUPPORTED, false)
        );
        let attach_err = h.tracker().attach_link(&item, &link).await.unwrap_err();
        assert_eq!(
            (attach_err.code.as_str(), attach_err.retryable),
            (ERR_TRACKER_CAPABILITY_UNSUPPORTED, false)
        );
    }

    if !caps.state_trigger {
        let trigger_err = h
            .tracker()
            .list_items(
                h.integration_id(),
                h.container_id(),
                &TrackerListQuery {
                    updated_since: Timestamp(SINCE),
                    labels: Vec::new(),
                    state_names: vec!["Ready for Spec".to_string()],
                    cursor: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            (trigger_err.code.as_str(), trigger_err.retryable),
            (ERR_TRACKER_CAPABILITY_UNSUPPORTED, false)
        );
    }
}

#[macro_export]
macro_rules! tracker_conformance_suite {
    ($module:ident, $harness:ident $(, $extra:ident)* $(,)?) => {
        mod $module {
            use super::*;
            $crate::tracker_conformance_case!(
                $harness,
                items_are_listed_with_summaries,
                listing_cursor_pagination_walks_pages,
                a_listing_over_the_cap_says_where_to_resume,
                an_item_is_read_with_its_body_clipped,
                a_missing_item_is_not_found,
                signals_merge_comments_labels_and_state_changes_in_time_order,
                write_access_is_checked,
                a_comment_is_posted_on_the_item,
                a_refused_comment_is_permanent,
                an_oversized_comment_is_refused_before_it_is_sent,
                an_open_item_is_closed,
                a_closed_item_is_left_alone,
                closing_a_missing_item_is_permanent,
                a_refused_close_is_permanent,
                a_failing_provider_makes_the_close_retryable,
                a_rate_limited_listing_names_when_to_retry,
                capabilities_match_declaration,
                webhooks_are_verified_and_classified,
                capability_gated_methods_respect_capabilities,
            );
            $(
                #[tokio::test]
                async fn $extra() {
                    let h = $harness::new().await;
                    super::$extra(&h).await;
                }
            )*
        }
    };
}

#[macro_export]
macro_rules! tracker_conformance_case {
    ($harness:ident, $($case:ident),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $case() {
                let h = $harness::new().await;
                $crate::tracker_conformance::$case(&h).await;
            }
        )*
    };
}
