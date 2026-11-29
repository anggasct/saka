use async_trait::async_trait;
use saka_core::time::Timestamp;
use saka_ports::{
    Clock, MAX_SIGNALS, MAX_TRACKER_ITEMS, PortError, PortResult, PostedTrackerComment, Scm,
    TrackerCapabilities, TrackerCloseOutcome, TrackerItem, TrackerItemListing, TrackerItemRef,
    TrackerItemSummary, TrackerListQuery, TrackerSignal, TrackerSignalKind, TrackerWebhookDelivery,
    WebhookTarget, WorkTracker, check_comment_body, clip_tracker_body,
};
use serde_json::json;

use super::{FakeWorld, PostedComment};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueSpec {
    pub title: String,
    pub body: String,
    pub author: String,
    pub labels: Vec<String>,
    pub confidential: bool,
}

impl IssueSpec {
    pub fn new(title: &str, author: &str) -> IssueSpec {
        IssueSpec {
            title: title.to_string(),
            body: String::new(),
            author: author.to_string(),
            labels: Vec::new(),
            confidential: false,
        }
    }

    #[must_use]
    pub fn body(mut self, body: &str) -> IssueSpec {
        self.body = body.to_string();
        self
    }

    #[must_use]
    pub fn labels(mut self, labels: &[&str]) -> IssueSpec {
        self.labels = labels.iter().map(|l| (*l).to_string()).collect();
        self
    }

    #[must_use]
    pub fn confidential(mut self) -> IssueSpec {
        self.confidential = true;
        self
    }
}

#[derive(Debug, Clone)]
pub(super) struct StoredIssue {
    repo: String,
    number: u64,
    spec: IssueSpec,
    closed: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
    change_request: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Issues {
    all: Vec<StoredIssue>,
    signals: Vec<(String, u64, TrackerSignal)>,
    next_signal: u64,
    comments: Vec<PostedComment>,
    closes: Vec<(String, u64)>,
    reads_fail: bool,
    limited_until: Option<Timestamp>,
    comments_refused: bool,
    closes_refused: bool,
    confidential_items: bool,
    listings: u32,
}

impl Default for Issues {
    fn default() -> Issues {
        Issues {
            all: Vec::new(),
            signals: Vec::new(),
            next_signal: 0,
            comments: Vec::new(),
            closes: Vec::new(),
            reads_fail: false,
            limited_until: None,
            comments_refused: false,
            closes_refused: false,
            confidential_items: true,
            listings: 0,
        }
    }
}

impl Issues {
    fn issue_mut(&mut self, repo: &str, number: u64) -> Option<&mut StoredIssue> {
        self.all
            .iter_mut()
            .find(|i| i.repo == repo && i.number == number)
    }

    fn signal(
        &mut self,
        repo: &str,
        number: u64,
        at: Timestamp,
        actor: &str,
        kind: TrackerSignalKind,
    ) {
        self.next_signal += 1;
        let prefix = match kind {
            TrackerSignalKind::Comment { .. } => "comment",
            TrackerSignalKind::Labeled { .. } => "label",
            TrackerSignalKind::StateChanged { .. }
            | TrackerSignalKind::Closed
            | TrackerSignalKind::Reopened => "state",
        };
        let id = format!("{prefix}:{}", self.next_signal);
        self.signals.push((
            repo.to_string(),
            number,
            TrackerSignal {
                id,
                at,
                actor: actor.to_string(),
                kind,
            },
        ));
        if let Some(issue) = self.issue_mut(repo, number) {
            issue.updated_at = at;
        }
    }

    fn gate(&self, now: Timestamp) -> PortResult<()> {
        if let Some(until) = self.limited_until.filter(|until| now < *until) {
            return Err(PortError::tracker_rate_limited(until));
        }
        if self.reads_fail {
            return Err(PortError::retryable("scm_unavailable", json!({})));
        }
        Ok(())
    }
}

impl StoredIssue {
    fn summary(&self) -> TrackerItemSummary {
        TrackerItemSummary {
            external_id: self.number.to_string(),
            display_key: format!("#{}", self.number),
            title: self.spec.title.clone(),
            url: format!("https://scm.test/{}/issues/{}", self.repo, self.number),
            author: self.spec.author.clone(),
            state_name: if self.closed {
                "closed".to_string()
            } else {
                "open".to_string()
            },
            state_closed: self.closed,
            labels: self.spec.labels.clone(),
            confidential: self.spec.confidential,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

fn parse_number(external_id: &str) -> PortResult<u64> {
    external_id
        .parse::<u64>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| PortError::tracker_item_invalid(external_id))
}

impl FakeWorld {
    pub fn open_issue(&self, repo: &str, spec: IssueSpec) -> u64 {
        let now = self.clock.now();
        let mut s = self.state();
        let number = s.issues.all.iter().filter(|i| i.repo == repo).count() as u64 + 1;
        s.issues.all.push(StoredIssue {
            repo: repo.to_string(),
            number,
            spec,
            closed: false,
            created_at: now,
            updated_at: now,
            change_request: false,
        });
        number
    }

    pub fn comment_on_issue(&self, repo: &str, number: u64, author: &str, body: &str) {
        let now = self.clock.now();
        let kind = TrackerSignalKind::Comment {
            body: body.to_string(),
        };
        self.state().issues.signal(repo, number, now, author, kind);
    }

    pub fn label_issue(&self, repo: &str, number: u64, actor: &str, label: &str) {
        let now = self.clock.now();
        let mut s = self.state();
        if let Some(issue) = s.issues.issue_mut(repo, number)
            && !issue.spec.labels.iter().any(|l| l == label)
        {
            issue.spec.labels.push(label.to_string());
        }
        let kind = TrackerSignalKind::Labeled {
            name: label.to_string(),
        };
        s.issues.signal(repo, number, now, actor, kind);
    }

    pub fn close_issue(&self, repo: &str, number: u64, actor: &str) {
        let now = self.clock.now();
        let mut s = self.state();
        if let Some(issue) = s.issues.issue_mut(repo, number) {
            issue.closed = true;
        }
        s.issues
            .signal(repo, number, now, actor, TrackerSignalKind::Closed);
    }

    pub fn reopen_issue(&self, repo: &str, number: u64, actor: &str) {
        let now = self.clock.now();
        let mut s = self.state();
        if let Some(issue) = s.issues.issue_mut(repo, number) {
            issue.closed = false;
        }
        s.issues
            .signal(repo, number, now, actor, TrackerSignalKind::Reopened);
    }

    pub fn mark_issue_as_change_request(&self, repo: &str, number: u64) {
        if let Some(issue) = self.state().issues.issue_mut(repo, number) {
            issue.change_request = true;
        }
    }

    pub fn delete_issue(&self, repo: &str, number: u64) {
        self.state()
            .issues
            .all
            .retain(|i| !(i.repo == repo && i.number == number));
    }

    pub fn issue_comments(&self) -> Vec<PostedComment> {
        self.state().issues.comments.clone()
    }

    pub fn issue_closes(&self) -> Vec<(String, u64)> {
        self.state().issues.closes.clone()
    }

    pub fn issue_is_closed(&self, repo: &str, number: u64) -> bool {
        self.state()
            .issues
            .issue_mut(repo, number)
            .is_some_and(|i| i.closed)
    }

    pub fn refuse_issue_closes(&self, refuse: bool) {
        self.state().issues.closes_refused = refuse;
    }

    pub fn issue_listings(&self) -> u32 {
        self.state().issues.listings
    }

    pub fn fail_issue_reads(&self, fail: bool) {
        self.state().issues.reads_fail = fail;
    }

    pub fn rate_limit_issues(&self, until: Option<Timestamp>) {
        self.state().issues.limited_until = until;
    }

    pub fn refuse_issue_comments(&self, refuse: bool) {
        self.state().issues.comments_refused = refuse;
    }

    pub fn set_confidential_issues(&self, supported: bool) {
        self.state().issues.confidential_items = supported;
    }
}

#[async_trait]
impl WorkTracker for FakeWorld {
    fn capabilities(&self, _integration_id: &str) -> Option<TrackerCapabilities> {
        Some(TrackerCapabilities {
            state_trigger: false,
            state_sync: false,
            external_links: false,
            decision_replies: true,
            webhooks: true,
            confidential_items: self.state().issues.confidential_items,
        })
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
        let now = self.clock.now();
        let mut s = self.state();
        s.call("list_issues");
        s.issues.listings += 1;
        s.issues.gate(now)?;
        let mut found: Vec<TrackerItemSummary> = s
            .issues
            .all
            .iter()
            .filter(|i| i.repo == container_id && i.updated_at >= query.updated_since)
            .filter(|i| query.labels.iter().all(|l| i.spec.labels.contains(l)))
            .map(StoredIssue::summary)
            .collect();
        found.sort_by(|a, b| {
            let a_num = a.external_id.parse::<u64>().unwrap_or(0);
            let b_num = b.external_id.parse::<u64>().unwrap_or(0);
            a.updated_at.cmp(&b.updated_at).then(a_num.cmp(&b_num))
        });
        let more = found.len() > MAX_TRACKER_ITEMS;
        found.truncate(MAX_TRACKER_ITEMS);
        let resume_from = found.last().map(|i| i.updated_at).filter(|_| more);
        let next_cursor = resume_from.map(|t| format!("since:{}", t.0));
        Ok(TrackerItemListing {
            items: found,
            next_cursor,
            resume_from,
        })
    }

    async fn get_item(&self, item: &TrackerItemRef) -> PortResult<TrackerItem> {
        let number = parse_number(&item.external_id)?;
        let now = self.clock.now();
        let mut s = self.state();
        s.call("issue");
        s.issues.gate(now)?;
        let stored = s
            .issues
            .all
            .iter()
            .find(|i| i.repo == item.container_id && i.number == number)
            .ok_or_else(|| PortError::tracker_item_not_found(&item.external_id))?;
        if stored.change_request {
            return Err(PortError::permanent(
                "issue_is_change_request",
                json!({ "external_id": item.external_id, "number": number }),
            ));
        }
        Ok(TrackerItem {
            summary: stored.summary(),
            body: clip_tracker_body(&stored.spec.body),
        })
    }

    async fn item_signals(
        &self,
        item: &TrackerItemRef,
        since: Timestamp,
    ) -> PortResult<Vec<TrackerSignal>> {
        let number = parse_number(&item.external_id)?;
        let now = self.clock.now();
        let mut s = self.state();
        s.call("issue_signals");
        s.issues.gate(now)?;
        let mut found: Vec<TrackerSignal> = s
            .issues
            .signals
            .iter()
            .filter(|(r, n, sig)| *r == item.container_id && *n == number && sig.at >= since)
            .map(|(_, _, sig)| sig.clone())
            .collect();
        found.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));
        let excess = found.len().saturating_sub(MAX_SIGNALS);
        found.drain(..excess);
        Ok(found)
    }

    async fn can_write(
        &self,
        _integration_id: &str,
        _container_id: &str,
        actor: &str,
    ) -> PortResult<bool> {
        self.writes(actor)
    }

    async fn post_comment(
        &self,
        item: &TrackerItemRef,
        body: &str,
    ) -> PortResult<PostedTrackerComment> {
        check_comment_body(body)?;
        let number = parse_number(&item.external_id)?;
        let mut s = self.state();
        s.call("post_issue_comment");
        let known = s
            .issues
            .all
            .iter()
            .any(|i| i.repo == item.container_id && i.number == number);
        if s.issues.comments_refused || !known {
            return Err(PortError::permanent(
                "comment_refused",
                json!({ "status": 403 }),
            ));
        }
        s.issues.comments.push(PostedComment {
            repo: item.container_id.clone(),
            number,
            body: body.to_string(),
        });
        let id = format!("comment:{}", s.issues.comments.len());
        Ok(PostedTrackerComment {
            id: Some(id),
            url: None,
        })
    }

    async fn close_item(&self, item: &TrackerItemRef) -> PortResult<TrackerCloseOutcome> {
        let number = parse_number(&item.external_id)?;
        let now = self.clock.now();
        let mut s = self.state();
        s.call("close_issue");
        if s.issues.closes_refused {
            return Err(PortError::permanent("forbidden", json!({ "status": 403 })));
        }
        let repo = item.container_id.as_str();
        let Some(stored) = s.issues.issue_mut(repo, number) else {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        };
        if stored.closed {
            return Ok(TrackerCloseOutcome::AlreadyClosed);
        }
        stored.closed = true;
        s.issues.closes.push((repo.to_string(), number));
        s.issues
            .signal(repo, number, now, "saka", TrackerSignalKind::Closed);
        Ok(TrackerCloseOutcome::Closed)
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
