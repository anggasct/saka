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

use super::GitHub;
use super::app::{parse_time, split_repo};
use super::intake::{incomplete, text};

const MAX_RAW_ISSUES: usize = MAX_TRACKER_ITEMS * 5;

pub const TRACKER_CAPABILITIES: TrackerCapabilities = TrackerCapabilities {
    state_trigger: false,
    state_sync: false,
    external_links: false,
    decision_replies: true,
    webhooks: true,
    confidential_items: false,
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

fn summary(item: &Value) -> PortResult<TrackerItemSummary> {
    let Some(number) = item["number"].as_u64().filter(|n| *n >= 1) else {
        return Err(incomplete("issue_incomplete"));
    };
    let state_name = item["state"].as_str().unwrap_or("open").to_string();
    let state_closed = state_name == "closed";
    Ok(TrackerItemSummary {
        external_id: number.to_string(),
        display_key: format!("#{number}"),
        title: text(&item["title"]),
        url: text(&item["html_url"]),
        author: text(&item["user"]["login"]),
        state_name,
        state_closed,
        labels: item["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str().map(String::from))
            .collect(),
        confidential: false,
        created_at: parse_time(&item["created_at"]).unwrap_or_default(),
        updated_at: parse_time(&item["updated_at"]).unwrap_or_default(),
    })
}

fn comment(item: &Value) -> Option<TrackerSignal> {
    Some(TrackerSignal {
        id: format!("comment:{}", item["id"].as_u64()?),
        at: parse_time(&item["created_at"])?,
        actor: item["user"]["login"].as_str()?.to_string(),
        kind: TrackerSignalKind::Comment {
            body: clip_text(item["body"].as_str().unwrap_or_default()),
        },
    })
}

fn event(item: &Value) -> Option<TrackerSignal> {
    let kind = match item["event"].as_str()? {
        "labeled" => TrackerSignalKind::Labeled {
            name: item["label"]["name"].as_str()?.to_string(),
        },
        "closed" => TrackerSignalKind::Closed,
        "reopened" => TrackerSignalKind::Reopened,
        _ => return None,
    };
    Some(TrackerSignal {
        id: format!("event:{}", item["id"].as_u64()?),
        at: parse_time(&item["created_at"])?,
        actor: item["actor"]["login"].as_str()?.to_string(),
        kind,
    })
}

fn next_page_cursor(url: &reqwest::Url) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == "page")
        .and_then(|(_, v)| v.parse::<u32>().ok())
        .filter(|p| *p >= 1)
        .map(|p| format!("page:{p}"))
}

#[async_trait]
impl WorkTracker for GitHub {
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
            Some(Cursor::Page(p)) => (query.updated_since, Some(p)),
            Some(Cursor::Since(ts)) => (ts, None),
            None => (query.updated_since, None),
        };
        let (owner, name) = split_repo(container_id)?;
        let mut url = self.app.url(&["repos", owner, name, "issues"])?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("state", "all")
                .append_pair("sort", "updated")
                .append_pair("direction", "asc")
                .append_pair("per_page", "100")
                .append_pair("since", &since.to_rfc3339());
            if !query.labels.is_empty() {
                pairs.append_pair("labels", &query.labels.join(","));
            }
            if let Some(p) = page {
                pairs.append_pair("page", &p.to_string());
            }
        }
        let mut items = Vec::new();
        let mut examined = None;
        let mut stopped_early = false;
        let mut raw_seen = 0_usize;
        let mut current = Some(url);
        let mut next_url = None;
        while let Some(target) = current.take() {
            let (raw, next) = self.app.page(container_id, target, None).await?;
            raw_seen += raw.len();
            for item in &raw {
                if items.len() == MAX_TRACKER_ITEMS {
                    stopped_early = true;
                    break;
                }
                examined = parse_time(&item["updated_at"]);
                if item["pull_request"].is_null() {
                    items.push(summary(item)?);
                }
            }
            next_url = next;
            if !stopped_early && items.is_empty() && raw_seen < MAX_RAW_ISSUES {
                current = next_url.take();
            }
        }
        let capped = raw_seen >= MAX_RAW_ISSUES;
        let (next_cursor, resume_from) = if stopped_early || capped {
            (examined.map(|t| format!("since:{}", t.0)), examined)
        } else if let Some(next) = next_url {
            let cursor =
                next_page_cursor(&next).or_else(|| examined.map(|t| format!("since:{}", t.0)));
            (cursor, examined)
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
        let number = parse_issue_number(&item.external_id)?;
        let n = number.to_string();
        let reply = self
            .repo_call(&item.container_id, Method::GET, &["issues", &n], None)
            .await?;
        if matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        }
        if !reply.status.is_success() {
            return Err(self.app.unexpected("issue", &reply));
        }
        if !reply.body["pull_request"].is_null() {
            return Err(PortError::permanent(
                "issue_is_change_request",
                json!({ "external_id": item.external_id, "number": number }),
            ));
        }
        Ok(TrackerItem {
            summary: summary(&reply.body)?,
            body: clip_tracker_body(reply.body["body"].as_str().unwrap_or_default()),
        })
    }

    async fn item_signals(
        &self,
        item: &TrackerItemRef,
        since: Timestamp,
    ) -> PortResult<Vec<TrackerSignal>> {
        let (owner, name) = split_repo(&item.container_id)?;
        let n = parse_issue_number(&item.external_id)?.to_string();
        let mut comments = self
            .app
            .url(&["repos", owner, name, "issues", &n, "comments"])?;
        comments
            .query_pairs_mut()
            .append_pair("per_page", "100")
            .append_pair("since", &since.to_rfc3339());
        let mut events = self
            .app
            .url(&["repos", owner, name, "issues", &n, "events"])?;
        events.query_pairs_mut().append_pair("per_page", "100");
        let comments = self.app.pages(&item.container_id, comments, None).await?;
        let events = self.app.pages(&item.container_id, events, None).await?;
        let mut signals: Vec<TrackerSignal> = comments
            .iter()
            .filter_map(comment)
            .chain(events.iter().filter_map(event))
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
            .repo_call(
                &item.container_id,
                Method::POST,
                &["issues", &n, "comments"],
                Some(&json!({ "body": body })),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(PostedTrackerComment {
                id: reply.body["id"].as_u64().map(|id| format!("comment:{id}")),
                url: reply.body["html_url"].as_str().map(String::from),
            }),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
                Err(PortError::permanent(
                    "comment_refused",
                    json!({ "status": reply.status.as_u16() }),
                ))
            }
            _ => Err(self.app.unexpected("post_comment", &reply)),
        }
    }

    async fn close_item(&self, item: &TrackerItemRef) -> PortResult<TrackerCloseOutcome> {
        let current = WorkTracker::get_item(self, item).await?;
        if current.summary.state_closed {
            return Ok(TrackerCloseOutcome::AlreadyClosed);
        }
        let number = parse_issue_number(&item.external_id)?;
        let n = number.to_string();
        let reply = self
            .repo_call(
                &item.container_id,
                Method::PATCH,
                &["issues", &n],
                Some(&json!({ "state": "closed", "state_reason": "completed" })),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(TrackerCloseOutcome::Closed),
            StatusCode::NOT_FOUND | StatusCode::GONE => {
                Err(PortError::tracker_item_not_found(&item.external_id))
            }
            StatusCode::FORBIDDEN => Err(PortError::permanent(
                "forbidden",
                json!({ "status": 403, "external_id": item.external_id }),
            )),
            _ => Err(self.app.unexpected("close_item", &reply)),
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
            "number": 42, "title": "Crash on start", "html_url": "https://github.com/acme/app/issues/42",
            "state": "open", "created_at": "2026-11-03T10:00:00Z", "updated_at": "2026-11-04T10:00:00Z", "user": { "login": "alice" },
            "labels": [{ "name": "bug" }, { "name": "saka:intake" }],
        })
    }

    #[test]
    fn an_issue_becomes_a_summary_without_provider_words() {
        let s = summary(&item()).unwrap();
        assert_eq!(
            (
                s.external_id.as_str(),
                s.display_key.as_str(),
                s.author.as_str()
            ),
            ("42", "#42", "alice")
        );
        assert_eq!(s.labels, ["bug", "saka:intake"]);
        assert_eq!(s.state_name, "open");
        assert!(!s.state_closed);
        assert!(!s.confidential);
        assert_eq!(s.updated_at, Timestamp(1_793_786_400_000));
        assert_eq!(s.created_at, Timestamp(1_793_700_000_000));
    }

    #[test]
    fn a_closed_issue_has_the_closed_state() {
        let mut closed = item();
        closed["state"] = json!("closed");
        let s = summary(&closed).unwrap();
        assert_eq!(s.state_name, "closed");
        assert!(s.state_closed);
    }

    #[test]
    fn an_issue_without_a_number_is_retried_not_guessed() {
        let mut broken = item();
        broken["number"] = Value::Null;
        assert!(summary(&broken).unwrap_err().retryable);
    }

    #[test]
    fn comments_and_state_events_become_signals_with_their_actor() {
        let c = comment(&json!({
            "id": 11, "created_at": "2026-11-04T10:00:00Z", "user": { "login": "bob" }, "body": "/saka intake",
        }))
        .unwrap();
        assert_eq!((c.id.as_str(), c.actor.as_str()), ("comment:11", "bob"));
        let labeled = event(&json!({
            "id": 12, "event": "labeled", "created_at": "2026-11-04T10:01:00Z",
            "actor": { "login": "carol" }, "label": { "name": "saka:intake" },
        }))
        .unwrap();
        assert_eq!(
            labeled.kind,
            TrackerSignalKind::Labeled {
                name: "saka:intake".into()
            }
        );
        for (name, kind) in [
            ("closed", TrackerSignalKind::Closed),
            ("reopened", TrackerSignalKind::Reopened),
        ] {
            let found = event(&json!({
                "id": 13, "event": name, "created_at": "2026-11-04T10:02:00Z", "actor": { "login": "carol" },
            }))
            .unwrap();
            assert_eq!(found.kind, kind, "{name}");
        }
        assert!(
            event(&json!({
                "id": 14, "event": "unlabeled", "created_at": "2026-11-04T10:03:00Z",
                "actor": { "login": "carol" }, "label": { "name": "x" },
            }))
            .is_none()
        );
    }
}
