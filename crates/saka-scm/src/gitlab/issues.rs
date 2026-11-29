use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use saka_core::time::Timestamp;
use saka_ports::{
    MAX_SIGNALS, MAX_TRACKER_ITEMS, PortError, PortResult, PostedTrackerComment, Scm,
    TrackerCapabilities, TrackerCloseOutcome, TrackerItem, TrackerItemListing, TrackerItemRef,
    TrackerItemSummary, TrackerListQuery, TrackerSignal, TrackerSignalKind, TrackerWebhookDelivery,
    WebhookTarget, WorkTracker, check_comment_body, clip_text, clip_tracker_body,
};
use serde_json::{Value, json};

use super::GitLab;
use super::text;
use crate::github::app::parse_time;

const MAX_STATE_EVENTS: usize = 2000;
const MAX_LABEL_EVENTS: usize = 2000;

pub const TRACKER_CAPABILITIES: TrackerCapabilities = TrackerCapabilities {
    state_trigger: false,
    state_sync: false,
    external_links: false,
    decision_replies: true,
    webhooks: true,
    confidential_items: true,
};

enum Cursor {
    Page(u32),
    Since(Timestamp),
}

fn parse_cursor(raw: &str) -> PortResult<Cursor> {
    if let Some(page) = raw.strip_prefix("page:") {
        return page
            .parse::<u32>()
            .ok()
            .filter(|p| *p >= 1)
            .map(Cursor::Page)
            .ok_or_else(|| PortError::tracker_cursor_invalid(raw));
    }
    if let Some(ms) = raw.strip_prefix("since:") {
        return ms
            .parse::<i64>()
            .ok()
            .map(|ms| Cursor::Since(Timestamp(ms)))
            .ok_or_else(|| PortError::tracker_cursor_invalid(raw));
    }
    Err(PortError::tracker_cursor_invalid(raw))
}

fn parse_issue_number(external_id: &str) -> PortResult<u64> {
    external_id
        .parse::<u64>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| PortError::tracker_item_invalid(external_id))
}

fn incomplete() -> PortError {
    PortError::retryable("scm_unavailable", json!({ "detail": "issue_incomplete" }))
}

fn summary(item: &Value) -> PortResult<TrackerItemSummary> {
    let Some(number) = item["iid"].as_u64().filter(|n| *n >= 1) else {
        return Err(incomplete());
    };
    let state_name = item["state"].as_str().unwrap_or("opened").to_string();
    let state_closed = state_name == "closed";
    Ok(TrackerItemSummary {
        external_id: number.to_string(),
        display_key: format!("#{number}"),
        title: text(&item["title"]).unwrap_or_default(),
        url: text(&item["web_url"]).unwrap_or_default(),
        author: text(&item["author"]["username"]).unwrap_or_default(),
        state_name,
        state_closed,
        labels: item["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(String::from))
            .collect(),
        confidential: item["confidential"] == true,
        created_at: parse_time(&item["created_at"]).unwrap_or_default(),
        updated_at: parse_time(&item["updated_at"]).unwrap_or_default(),
    })
}

fn note(item: &Value) -> Option<TrackerSignal> {
    (item["system"] != true).then_some(())?;
    Some(TrackerSignal {
        id: format!("comment:{}", item["id"].as_u64()?),
        at: parse_time(&item["created_at"])?,
        actor: item["author"]["username"].as_str()?.to_string(),
        kind: TrackerSignalKind::Comment {
            body: clip_text(item["body"].as_str().unwrap_or_default()),
        },
    })
}

fn label_event(item: &Value) -> Option<TrackerSignal> {
    (item["action"] == "add").then_some(())?;
    Some(TrackerSignal {
        id: format!("label:{}", item["id"].as_u64()?),
        at: parse_time(&item["created_at"])?,
        actor: item["user"]["username"].as_str()?.to_string(),
        kind: TrackerSignalKind::Labeled {
            name: item["label"]["name"].as_str()?.to_string(),
        },
    })
}

fn state_event(item: &Value) -> Option<TrackerSignal> {
    let kind = match item["state"].as_str()? {
        "closed" => TrackerSignalKind::Closed,
        "reopened" => TrackerSignalKind::Reopened,
        _ => return None,
    };
    Some(TrackerSignal {
        id: format!("state:{}", item["id"].as_u64()?),
        at: parse_time(&item["created_at"])?,
        actor: item["user"]["username"].as_str()?.to_string(),
        kind,
    })
}

#[async_trait]
impl WorkTracker for GitLab {
    fn capabilities(&self, _integration_id: &str) -> Option<TrackerCapabilities> {
        Some(TRACKER_CAPABILITIES)
    }

    async fn list_items(
        &self,
        _integration_id: &str,
        container_id: &str,
        query: &TrackerListQuery,
    ) -> PortResult<TrackerItemListing> {
        if !query.state_names.is_empty() {
            return Err(PortError::tracker_unsupported("state_trigger"));
        }
        let cursor = query.cursor.as_deref().map(parse_cursor).transpose()?;
        let (since, page) = match cursor {
            Some(Cursor::Page(p)) => (query.updated_since, p),
            Some(Cursor::Since(ts)) => (ts, 1),
            None => (query.updated_since, 1),
        };
        let mut url = self.client.project_url(container_id, &["issues"])?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("scope", "all")
                .append_pair("order_by", "updated_at")
                .append_pair("sort", "asc")
                .append_pair("updated_after", &since.to_rfc3339());
            if !query.labels.is_empty() {
                pairs.append_pair("labels", &query.labels.join(","));
            }
        }
        let (raw, next_page) = self.client.page(container_id, url, page).await?;
        let over_cap = raw.len() > MAX_TRACKER_ITEMS;
        let items = raw
            .iter()
            .take(MAX_TRACKER_ITEMS)
            .map(summary)
            .collect::<PortResult<Vec<_>>>()?;
        let last_updated = items.last().map(|i| i.updated_at);
        let (next_cursor, resume_from) = if over_cap {
            (last_updated.map(|t| format!("since:{}", t.0)), last_updated)
        } else if let Some(next) = next_page {
            (Some(format!("page:{next}")), last_updated)
        } else {
            (None, None)
        };
        Ok(TrackerItemListing {
            items,
            next_cursor,
            resume_from,
        })
    }

    async fn get_item(&self, item: &TrackerItemRef) -> PortResult<TrackerItem> {
        let n = parse_issue_number(&item.external_id)?.to_string();
        let reply = self
            .project_call(&item.container_id, Method::GET, &["issues", &n], None)
            .await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        }
        if !reply.status.is_success() {
            return Err(self.client.unexpected("issue", &reply));
        }
        Ok(TrackerItem {
            summary: summary(&reply.body)?,
            body: clip_tracker_body(reply.body["description"].as_str().unwrap_or_default()),
        })
    }

    async fn item_signals(
        &self,
        item: &TrackerItemRef,
        since: Timestamp,
    ) -> PortResult<Vec<TrackerSignal>> {
        let name = &item.container_id;
        let n = parse_issue_number(&item.external_id)?.to_string();
        let mut notes = self.client.project_url(name, &["issues", &n, "notes"])?;
        notes
            .query_pairs_mut()
            .append_pair("order_by", "created_at")
            .append_pair("sort", "desc");
        let labels = self
            .client
            .project_url(name, &["issues", &n, "resource_label_events"])?;
        let states = self
            .client
            .project_url(name, &["issues", &n, "resource_state_events"])?;
        let notes = self.client.pages_up_to(name, notes, MAX_SIGNALS).await?;
        let labels = self
            .client
            .pages_up_to(name, labels, MAX_LABEL_EVENTS)
            .await?;
        let states = self
            .client
            .pages_up_to(name, states, MAX_STATE_EVENTS)
            .await?;
        let mut signals: Vec<TrackerSignal> = notes
            .iter()
            .filter_map(note)
            .chain(labels.iter().filter_map(label_event))
            .chain(states.iter().filter_map(state_event))
            .filter(|s| s.at >= since)
            .collect();
        signals.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));
        let excess = signals.len().saturating_sub(MAX_SIGNALS);
        signals.drain(..excess);
        Ok(signals)
    }

    async fn can_write(
        &self,
        _integration_id: &str,
        container_id: &str,
        actor: &str,
    ) -> PortResult<bool> {
        self.writer(container_id, actor).await
    }

    async fn post_comment(
        &self,
        item: &TrackerItemRef,
        body: &str,
    ) -> PortResult<PostedTrackerComment> {
        check_comment_body(body)?;
        let n = parse_issue_number(&item.external_id)?.to_string();
        let reply = self
            .project_call(
                &item.container_id,
                Method::POST,
                &["issues", &n, "notes"],
                Some(&json!({ "body": body })),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(PostedTrackerComment {
                id: reply.body["id"].as_u64().map(|id| format!("comment:{id}")),
                url: reply.body["web_url"].as_str().map(String::from),
            }),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED => {
                Err(PortError::permanent(
                    "comment_refused",
                    json!({ "status": reply.status.as_u16() }),
                ))
            }
            _ => Err(self.client.unexpected("post_comment", &reply)),
        }
    }

    async fn close_item(&self, item: &TrackerItemRef) -> PortResult<TrackerCloseOutcome> {
        let current = WorkTracker::get_item(self, item).await?;
        if current.summary.state_closed {
            return Ok(TrackerCloseOutcome::AlreadyClosed);
        }
        let n = parse_issue_number(&item.external_id)?.to_string();
        let reply = self
            .project_call(
                &item.container_id,
                Method::PUT,
                &["issues", &n],
                Some(&json!({ "state_event": "close" })),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(TrackerCloseOutcome::Closed),
            StatusCode::NOT_FOUND | StatusCode::GONE => {
                Err(PortError::tracker_item_not_found(&item.external_id))
            }
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => Err(PortError::permanent(
                "forbidden",
                json!({ "status": reply.status.as_u16(), "external_id": item.external_id }),
            )),
            _ => Err(self.client.unexpected("close_item", &reply)),
        }
    }

    fn webhook_configured(&self, integration_id: &str) -> PortResult<bool> {
        Scm::webhook_configured(self, integration_id)
    }

    fn verify_webhook(
        &self,
        integration_id: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> PortResult<TrackerWebhookDelivery> {
        let delivery = Scm::parse_webhook(self, integration_id, headers, body)?;
        Ok(TrackerWebhookDelivery {
            delivery_id: delivery.delivery_id,
            event: delivery.event,
            action: delivery.action,
            container_id: delivery.repo_full_name,
            external_id: None,
            triggers_scan: delivery.targets.contains(&WebhookTarget::IssueIntake),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Value {
        json!({
            "iid": 7, "title": "Crash on start", "web_url": "https://gitlab.test/acme/app/-/issues/7",
            "state": "opened", "created_at": "2026-11-03T10:00:00Z", "updated_at": "2026-11-04T10:00:00Z", "author": { "username": "alice" },
            "labels": ["bug", "saka:intake"], "confidential": true,
        })
    }

    #[test]
    fn an_issue_becomes_the_same_summary_as_on_the_other_provider() {
        let s = summary(&item()).unwrap();
        assert_eq!(
            (
                s.external_id.as_str(),
                s.display_key.as_str(),
                s.author.as_str()
            ),
            ("7", "#7", "alice")
        );
        assert_eq!(s.labels, ["bug", "saka:intake"]);
        assert_eq!(s.state_name, "opened");
        assert!(!s.state_closed);
        assert!(s.confidential);
        assert_eq!(s.created_at, Timestamp(1_793_700_000_000));
        let mut closed = item();
        closed["state"] = json!("closed");
        let closed_summary = summary(&closed).unwrap();
        assert_eq!(closed_summary.state_name, "closed");
        assert!(closed_summary.state_closed);
    }

    #[test]
    fn system_notes_and_label_removals_are_no_signals() {
        let human = json!({ "id": 1, "system": false, "created_at": "2026-11-04T10:00:00Z",
            "author": { "username": "bob" }, "body": "/saka intake" });
        assert_eq!(note(&human).unwrap().actor, "bob");
        let system = json!({ "id": 2, "system": true, "created_at": "2026-11-04T10:00:00Z",
            "author": { "username": "bob" }, "body": "added ~label" });
        assert!(note(&system).is_none());
        let removed = json!({ "id": 4, "action": "remove", "created_at": "2026-11-04T10:00:00Z",
            "user": { "username": "carol" }, "label": { "name": "saka:intake" } });
        assert!(label_event(&removed).is_none());
    }

    #[test]
    fn state_events_become_closed_and_reopened_signals() {
        for (state, kind) in [
            ("closed", TrackerSignalKind::Closed),
            ("reopened", TrackerSignalKind::Reopened),
        ] {
            let found = state_event(&json!({ "id": 5, "state": state,
                "created_at": "2026-11-04T10:00:00Z", "user": { "username": "carol" } }))
            .unwrap();
            assert_eq!(found.kind, kind, "{state}");
        }
        assert!(
            state_event(&json!({ "id": 6, "state": "merged",
                "created_at": "2026-11-04T10:00:00Z", "user": { "username": "carol" } }))
            .is_none()
        );
    }
}
