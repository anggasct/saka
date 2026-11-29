use async_trait::async_trait;
use saka_core::time::Timestamp;
use serde_json::json;

use crate::{PortError, PortResult};

pub const MAX_TRACKER_BODY_BYTES: usize = saka_core::issue_text::MAX_BODY_BYTES;
pub const MAX_TRACKER_ITEMS: usize = 100;
pub const TRUNCATION_MARKER: &str = saka_core::issue_text::TRUNCATION_MARKER;

pub const ERR_TRACKER_ITEM_NOT_FOUND: &str = "tracker_item_not_found";
pub const ERR_TRACKER_CAPABILITY_UNSUPPORTED: &str = "tracker_capability_unsupported";
pub const ERR_TRACKER_RATE_LIMITED: &str = "tracker_rate_limited";
pub const ERR_TRACKER_UNAVAILABLE: &str = "tracker_unavailable";
pub const ERR_TRACKER_ITEM_INVALID: &str = "tracker_item_invalid";
pub const ERR_TRACKER_CURSOR_INVALID: &str = "tracker_cursor_invalid";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrackerItemRef {
    pub integration_id: String,
    pub container_id: String,
    pub external_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerCloseOutcome {
    Closed,
    AlreadyClosed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerItemSummary {
    pub external_id: String,
    pub display_key: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub state_name: String,
    pub state_closed: bool,
    pub labels: Vec<String>,
    pub confidential: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerItem {
    pub summary: TrackerItemSummary,
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackerListQuery {
    pub updated_since: Timestamp,
    pub labels: Vec<String>,
    pub state_names: Vec<String>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerItemListing {
    pub items: Vec<TrackerItemSummary>,
    pub next_cursor: Option<String>,
    pub resume_from: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackerSignalKind {
    Comment { body: String },
    Labeled { name: String },
    StateChanged { from: Option<String>, to: String },
    Closed,
    Reopened,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerSignal {
    pub id: String,
    pub at: Timestamp,
    pub actor: String,
    pub kind: TrackerSignalKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackerCapabilities {
    pub state_trigger: bool,
    pub state_sync: bool,
    pub external_links: bool,
    pub decision_replies: bool,
    pub webhooks: bool,
    pub confidential_items: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerState {
    pub id: String,
    pub name: String,
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalLink {
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedTrackerComment {
    pub id: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackerHealth {
    pub workspace: Option<String>,
    pub projects: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerWebhookDelivery {
    pub delivery_id: String,
    pub event: String,
    pub action: Option<String>,
    pub container_id: Option<String>,
    pub external_id: Option<String>,
    pub triggers_scan: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackerRateLimit {
    pub retry_at: Timestamp,
}

impl From<TrackerRateLimit> for PortError {
    fn from(limit: TrackerRateLimit) -> PortError {
        PortError::tracker_rate_limited(limit.retry_at)
    }
}

impl PortError {
    pub fn tracker_unsupported(capability: &str) -> PortError {
        PortError::permanent(
            ERR_TRACKER_CAPABILITY_UNSUPPORTED,
            json!({ "capability": capability }),
        )
    }

    pub fn tracker_item_not_found(external_id: &str) -> PortError {
        PortError::permanent(
            ERR_TRACKER_ITEM_NOT_FOUND,
            json!({ "external_id": external_id }),
        )
    }

    pub fn tracker_item_invalid(external_id: &str) -> PortError {
        PortError::permanent(
            ERR_TRACKER_ITEM_INVALID,
            json!({ "external_id": external_id }),
        )
    }

    pub fn tracker_cursor_invalid(cursor: &str) -> PortError {
        PortError::permanent(ERR_TRACKER_CURSOR_INVALID, json!({ "cursor": cursor }))
    }

    pub fn tracker_rate_limited(retry_at: Timestamp) -> PortError {
        PortError {
            code: ERR_TRACKER_RATE_LIMITED.into(),
            params: json!({ "retry_at": retry_at.0 }),
            retryable: true,
            retry_at: Some(retry_at),
        }
    }

    pub fn tracker_unavailable(status: Option<u16>, detail: &str) -> PortError {
        let params = match status {
            Some(status) => json!({ "status": status, "detail": detail }),
            None => json!({ "detail": detail }),
        };
        PortError::retryable(ERR_TRACKER_UNAVAILABLE, params)
    }
}

pub fn clip_tracker_body(text: &str) -> String {
    if text.len() <= MAX_TRACKER_BODY_BYTES {
        return text.to_string();
    }
    let room = MAX_TRACKER_BODY_BYTES - TRUNCATION_MARKER.len() - 1;
    let cut = (0..=room)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    format!("{}\n{TRUNCATION_MARKER}", &text[..cut])
}

#[async_trait]
pub trait WorkTracker: Send + Sync {
    fn capabilities(&self, integration_id: &str) -> Option<TrackerCapabilities>;

    async fn list_items(
        &self,
        integration_id: &str,
        container_id: &str,
        query: &TrackerListQuery,
    ) -> PortResult<TrackerItemListing>;

    async fn get_item(&self, item: &TrackerItemRef) -> PortResult<TrackerItem>;

    async fn item_signals(
        &self,
        item: &TrackerItemRef,
        since: Timestamp,
    ) -> PortResult<Vec<TrackerSignal>>;

    async fn can_write(
        &self,
        integration_id: &str,
        container_id: &str,
        actor: &str,
    ) -> PortResult<bool>;

    async fn post_comment(
        &self,
        item: &TrackerItemRef,
        body: &str,
    ) -> PortResult<PostedTrackerComment>;

    async fn close_item(&self, item: &TrackerItemRef) -> PortResult<TrackerCloseOutcome>;

    async fn list_states(
        &self,
        _integration_id: &str,
        _container_id: &str,
    ) -> PortResult<Vec<TrackerState>> {
        Err(PortError::tracker_unsupported("state_sync"))
    }

    async fn transition_state(&self, _item: &TrackerItemRef, _state_id: &str) -> PortResult<()> {
        Err(PortError::tracker_unsupported("state_sync"))
    }

    async fn list_external_links(&self, _item: &TrackerItemRef) -> PortResult<Vec<ExternalLink>> {
        Err(PortError::tracker_unsupported("external_links"))
    }

    async fn attach_link(&self, _item: &TrackerItemRef, _link: &ExternalLink) -> PortResult<()> {
        Err(PortError::tracker_unsupported("external_links"))
    }

    fn webhook_configured(&self, _integration_id: &str) -> PortResult<bool> {
        Err(PortError::tracker_unsupported("webhooks"))
    }

    fn verify_webhook(
        &self,
        _integration_id: &str,
        _headers: &[(String, String)],
        _body: &[u8],
    ) -> PortResult<TrackerWebhookDelivery> {
        Err(PortError::tracker_unsupported("webhooks"))
    }

    async fn check_health(&self, _integration_id: &str) -> PortResult<TrackerHealth> {
        Err(PortError::permanent("unsupported_by_adapter", json!({})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_body_is_kept_as_it_is() {
        assert_eq!(
            clip_tracker_body("steps to reproduce"),
            "steps to reproduce"
        );
    }

    #[test]
    fn a_long_body_is_cut_on_a_character_boundary_and_marked() {
        let body = "é".repeat(MAX_TRACKER_BODY_BYTES);
        let clipped = clip_tracker_body(&body);
        assert!(clipped.len() <= MAX_TRACKER_BODY_BYTES);
        assert!(clipped.ends_with(&format!("\n{TRUNCATION_MARKER}")));
        let kept = clipped.trim_end_matches(&format!("\n{TRUNCATION_MARKER}"));
        assert!(kept.chars().all(|c| c == 'é'));
    }

    #[test]
    fn a_body_of_exactly_the_limit_is_not_marked() {
        let body = "a".repeat(MAX_TRACKER_BODY_BYTES);
        assert_eq!(clip_tracker_body(&body), body);
    }

    #[test]
    fn rate_limit_converts_into_a_retryable_port_error_with_retry_at() {
        let err: PortError = TrackerRateLimit {
            retry_at: Timestamp(42_000),
        }
        .into();
        assert_eq!(err.code, ERR_TRACKER_RATE_LIMITED);
        assert!(err.retryable);
        assert_eq!(err.retry_at, Some(Timestamp(42_000)));
    }
}
