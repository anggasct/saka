use std::collections::HashMap;

use async_trait::async_trait;
use saka_core::time::Timestamp;
use saka_ports::{
    Clock, ExternalLink, MAX_SIGNALS, MAX_TRACKER_ITEMS, PortError, PortResult,
    PostedTrackerComment, Scm, TrackerCapabilities, TrackerCloseOutcome, TrackerItem,
    TrackerItemListing, TrackerItemRef, TrackerItemSummary, TrackerListQuery, TrackerSignal,
    TrackerSignalKind, TrackerState, TrackerWebhookDelivery, WebhookTarget, WorkTracker,
    check_comment_body, clip_tracker_body,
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
struct StoredTrackerItem {
    integration_id: String,
    container_id: String,
    external_id: String,
    display_key: String,
    spec: IssueSpec,
    state_name: String,
    closed: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
    links: Vec<ExternalLink>,
    state_history: Vec<String>,
}

impl StoredTrackerItem {
    fn summary(&self) -> TrackerItemSummary {
        TrackerItemSummary {
            external_id: self.external_id.clone(),
            display_key: self.display_key.clone(),
            title: self.spec.title.clone(),
            url: format!(
                "https://tracker.test/{}/{}/{}",
                self.integration_id, self.container_id, self.external_id
            ),
            author: self.spec.author.clone(),
            state_name: self.state_name.clone(),
            state_closed: self.closed,
            labels: self.spec.labels.clone(),
            confidential: self.spec.confidential,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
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
    tracker_caps: HashMap<String, TrackerCapabilities>,
    tracker_items: Vec<StoredTrackerItem>,
    tracker_signals: Vec<(String, String, String, TrackerSignal)>,
    tracker_comments: Vec<(String, String, String, String)>,
    tracker_roles: HashMap<(String, String, String), i64>,
    tracker_sync_down: bool,
    tracker_attach_calls: u32,
    tracker_health: HashMap<String, PortResult<saka_ports::TrackerHealth>>,
    tracker_webhook_secrets: HashMap<String, Vec<u8>>,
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
            tracker_caps: HashMap::new(),
            tracker_items: Vec::new(),
            tracker_signals: Vec::new(),
            tracker_comments: Vec::new(),
            tracker_roles: HashMap::new(),
            tracker_sync_down: false,
            tracker_attach_calls: 0,
            tracker_health: HashMap::new(),
            tracker_webhook_secrets: HashMap::new(),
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

    pub fn register_tracker(&self, integration_id: &str, caps: TrackerCapabilities) {
        self.state()
            .issues
            .tracker_caps
            .insert(integration_id.to_string(), caps);
    }

    pub fn set_tracker_member_role(
        &self,
        integration_id: &str,
        container_id: &str,
        actor: &str,
        role: i64,
    ) {
        self.state().issues.tracker_roles.insert(
            (
                integration_id.to_string(),
                container_id.to_string(),
                actor.to_string(),
            ),
            role,
        );
    }

    pub fn open_tracker_item(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
        display_key: &str,
        state_name: &str,
        spec: IssueSpec,
    ) {
        let now = self.clock.now();
        self.state().issues.tracker_items.push(StoredTrackerItem {
            integration_id: integration_id.to_string(),
            container_id: container_id.to_string(),
            external_id: external_id.to_string(),
            display_key: display_key.to_string(),
            spec,
            state_name: state_name.to_string(),
            closed: false,
            created_at: now,
            updated_at: now,
            links: Vec::new(),
            state_history: vec![state_name.to_string()],
        });
    }

    pub fn move_tracker_item_state(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
        actor: &str,
        to_state: &str,
    ) {
        let now = self.clock.now();
        let mut s = self.state();
        let from = s
            .issues
            .tracker_items
            .iter_mut()
            .find(|i| {
                i.integration_id == integration_id
                    && i.container_id == container_id
                    && i.external_id == external_id
            })
            .map(|item| {
                let prev = item.state_name.clone();
                item.state_name = to_state.to_string();
                item.updated_at = now;
                item.state_history.push(to_state.to_string());
                prev
            });
        s.issues.next_signal += 1;
        let id = format!("activity:{}", s.issues.next_signal);
        s.issues.tracker_signals.push((
            integration_id.to_string(),
            container_id.to_string(),
            external_id.to_string(),
            TrackerSignal {
                id,
                at: now,
                actor: actor.to_string(),
                kind: TrackerSignalKind::StateChanged {
                    from,
                    to: to_state.to_string(),
                },
            },
        ));
    }

    pub fn comment_on_tracker_item(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
        actor: &str,
        body: &str,
    ) {
        let now = self.clock.now();
        let mut s = self.state();
        if let Some(item) = s.issues.tracker_items.iter_mut().find(|i| {
            i.integration_id == integration_id
                && i.container_id == container_id
                && i.external_id == external_id
        }) {
            item.updated_at = now;
        }
        s.issues.next_signal += 1;
        let id = format!("comment:{}", s.issues.next_signal);
        s.issues.tracker_signals.push((
            integration_id.to_string(),
            container_id.to_string(),
            external_id.to_string(),
            TrackerSignal {
                id,
                at: now,
                actor: actor.to_string(),
                kind: TrackerSignalKind::Comment {
                    body: body.to_string(),
                },
            },
        ));
    }

    pub fn tracker_item_state(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
    ) -> Option<String> {
        self.state()
            .issues
            .tracker_items
            .iter()
            .find(|i| {
                i.integration_id == integration_id
                    && i.container_id == container_id
                    && i.external_id == external_id
            })
            .map(|i| i.state_name.clone())
    }

    pub fn tracker_state_history(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
    ) -> Vec<String> {
        self.state()
            .issues
            .tracker_items
            .iter()
            .find(|i| {
                i.integration_id == integration_id
                    && i.container_id == container_id
                    && i.external_id == external_id
            })
            .map(|i| i.state_history.clone())
            .unwrap_or_default()
    }

    pub fn tracker_item_links(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
    ) -> Vec<ExternalLink> {
        self.state()
            .issues
            .tracker_items
            .iter()
            .find(|i| {
                i.integration_id == integration_id
                    && i.container_id == container_id
                    && i.external_id == external_id
            })
            .map(|i| i.links.clone())
            .unwrap_or_default()
    }

    pub fn tracker_item_comments(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
    ) -> Vec<String> {
        self.state()
            .issues
            .tracker_comments
            .iter()
            .filter(|(i, c, e, _)| i == integration_id && c == container_id && e == external_id)
            .map(|(_, _, _, body)| body.clone())
            .collect()
    }

    pub fn set_tracker_sync_unavailable(&self, down: bool) {
        self.state().issues.tracker_sync_down = down;
    }

    pub fn tracker_attach_calls(&self) -> u32 {
        self.state().issues.tracker_attach_calls
    }

    pub fn set_tracker_health(
        &self,
        integration_id: &str,
        result: PortResult<saka_ports::TrackerHealth>,
    ) {
        self.state()
            .issues
            .tracker_health
            .insert(integration_id.to_string(), result);
    }

    pub fn set_tracker_webhook_secret(&self, integration_id: &str, secret: Option<&[u8]>) {
        let mut s = self.state();
        match secret {
            Some(bytes) => {
                s.issues
                    .tracker_webhook_secrets
                    .insert(integration_id.to_string(), bytes.to_vec());
            }
            None => {
                s.issues.tracker_webhook_secrets.remove(integration_id);
            }
        }
    }
}

#[async_trait]
impl WorkTracker for FakeWorld {
    fn capabilities(&self, integration_id: &str) -> Option<TrackerCapabilities> {
        let s = self.state();
        if let Some(caps) = s.issues.tracker_caps.get(integration_id) {
            return Some(*caps);
        }
        Some(TrackerCapabilities {
            state_trigger: false,
            state_sync: false,
            external_links: false,
            decision_replies: true,
            webhooks: true,
            confidential_items: s.issues.confidential_items,
        })
    }

    async fn list_items(
        &self,
        integration_id: &str,
        container_id: &str,
        query: &TrackerListQuery,
    ) -> PortResult<TrackerItemListing> {
        let custom = self
            .state()
            .issues
            .tracker_caps
            .get(integration_id)
            .copied();
        if let Some(caps) = custom {
            if !query.state_names.is_empty() && !caps.state_trigger {
                return Err(PortError::tracker_unsupported("state_trigger"));
            }
            let now = self.clock.now();
            let mut s = self.state();
            s.call("list_tracker_items");
            s.issues.listings += 1;
            s.issues.gate(now)?;
            let mut found: Vec<TrackerItemSummary> = s
                .issues
                .tracker_items
                .iter()
                .filter(|i| {
                    i.integration_id == integration_id
                        && i.container_id == container_id
                        && i.updated_at >= query.updated_since
                })
                .filter(|i| query.labels.iter().all(|l| i.spec.labels.contains(l)))
                .filter(|i| {
                    query.state_names.is_empty()
                        || query
                            .state_names
                            .iter()
                            .any(|wanted| wanted.eq_ignore_ascii_case(&i.state_name))
                })
                .map(StoredTrackerItem::summary)
                .collect();
            found.sort_by(|a, b| {
                a.updated_at
                    .cmp(&b.updated_at)
                    .then_with(|| a.external_id.cmp(&b.external_id))
            });
            let more = found.len() > MAX_TRACKER_ITEMS;
            found.truncate(MAX_TRACKER_ITEMS);
            let resume_from = found.last().map(|i| i.updated_at).filter(|_| more);
            let next_cursor = resume_from.map(|t| format!("since:{}", t.0));
            return Ok(TrackerItemListing {
                items: found,
                next_cursor,
                resume_from,
            });
        }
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
        if self
            .state()
            .issues
            .tracker_caps
            .contains_key(&item.integration_id)
        {
            let now = self.clock.now();
            let mut s = self.state();
            s.call("tracker_item");
            s.issues.gate(now)?;
            let stored = s
                .issues
                .tracker_items
                .iter()
                .find(|i| {
                    i.integration_id == item.integration_id
                        && i.container_id == item.container_id
                        && i.external_id == item.external_id
                })
                .ok_or_else(|| PortError::tracker_item_not_found(&item.external_id))?;
            return Ok(TrackerItem {
                summary: stored.summary(),
                body: clip_tracker_body(&stored.spec.body),
            });
        }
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
        if self
            .state()
            .issues
            .tracker_caps
            .contains_key(&item.integration_id)
        {
            let now = self.clock.now();
            let mut s = self.state();
            s.call("tracker_signals");
            s.issues.gate(now)?;
            let mut found: Vec<TrackerSignal> = s
                .issues
                .tracker_signals
                .iter()
                .filter(|(i, c, e, sig)| {
                    *i == item.integration_id
                        && *c == item.container_id
                        && *e == item.external_id
                        && sig.at >= since
                })
                .map(|(_, _, _, sig)| sig.clone())
                .collect();
            found.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));
            let excess = found.len().saturating_sub(MAX_SIGNALS);
            found.drain(..excess);
            return Ok(found);
        }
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
        integration_id: &str,
        container_id: &str,
        actor: &str,
    ) -> PortResult<bool> {
        let s = self.state();
        if s.issues.tracker_caps.contains_key(integration_id) {
            if let Some(&role) = s.issues.tracker_roles.get(&(
                integration_id.to_string(),
                container_id.to_string(),
                actor.to_string(),
            )) {
                return Ok(role >= 15);
            }
            drop(s);
            return self.writes(actor);
        }
        drop(s);
        self.writes(actor)
    }

    async fn post_comment(
        &self,
        item: &TrackerItemRef,
        body: &str,
    ) -> PortResult<PostedTrackerComment> {
        check_comment_body(body)?;
        if self
            .state()
            .issues
            .tracker_caps
            .contains_key(&item.integration_id)
        {
            let now = self.clock.now();
            let mut s = self.state();
            s.call("post_tracker_comment");
            if s.issues.tracker_sync_down {
                return Err(PortError::tracker_unavailable(Some(503), "tracker down"));
            }
            let known = s.issues.tracker_items.iter().any(|i| {
                i.integration_id == item.integration_id
                    && i.container_id == item.container_id
                    && i.external_id == item.external_id
            });
            if s.issues.comments_refused || !known {
                return Err(PortError::permanent(
                    "comment_refused",
                    json!({ "status": 403 }),
                ));
            }
            s.issues.tracker_comments.push((
                item.integration_id.clone(),
                item.container_id.clone(),
                item.external_id.clone(),
                body.to_string(),
            ));
            s.issues.next_signal += 1;
            let id = format!("comment:{}", s.issues.next_signal);
            s.issues.tracker_signals.push((
                item.integration_id.clone(),
                item.container_id.clone(),
                item.external_id.clone(),
                TrackerSignal {
                    id: id.clone(),
                    at: now,
                    actor: "saka-bot".into(),
                    kind: TrackerSignalKind::Comment {
                        body: body.to_string(),
                    },
                },
            ));
            return Ok(PostedTrackerComment {
                id: Some(id),
                url: None,
            });
        }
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
        if self
            .state()
            .issues
            .tracker_caps
            .contains_key(&item.integration_id)
        {
            let now = self.clock.now();
            let mut s = self.state();
            s.call("close_tracker_item");
            if s.issues.tracker_sync_down {
                return Err(PortError::tracker_unavailable(Some(503), "tracker down"));
            }
            let Some(stored) = s.issues.tracker_items.iter_mut().find(|i| {
                i.integration_id == item.integration_id
                    && i.container_id == item.container_id
                    && i.external_id == item.external_id
            }) else {
                return Err(PortError::tracker_item_not_found(&item.external_id));
            };
            if stored.closed {
                return Ok(TrackerCloseOutcome::AlreadyClosed);
            }
            stored.closed = true;
            stored.updated_at = now;
            return Ok(TrackerCloseOutcome::Closed);
        }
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

    async fn list_states(
        &self,
        integration_id: &str,
        _container_id: &str,
    ) -> PortResult<Vec<TrackerState>> {
        let caps = WorkTracker::capabilities(self, integration_id);
        if !caps.is_some_and(|c| c.state_sync) {
            return Err(PortError::tracker_unsupported("state_sync"));
        }
        Ok(vec![
            TrackerState {
                id: "st-backlog".into(),
                name: "Backlog".into(),
                closed: false,
            },
            TrackerState {
                id: "st-ready".into(),
                name: "Ready for Spec".into(),
                closed: false,
            },
            TrackerState {
                id: "st-drafting".into(),
                name: "Spec Drafting".into(),
                closed: false,
            },
            TrackerState {
                id: "st-decision".into(),
                name: "Needs Input".into(),
                closed: false,
            },
            TrackerState {
                id: "st-approval".into(),
                name: "Ready for Approval".into(),
                closed: false,
            },
            TrackerState {
                id: "st-progress".into(),
                name: "In Progress".into(),
                closed: false,
            },
            TrackerState {
                id: "st-review".into(),
                name: "In Review".into(),
                closed: false,
            },
            TrackerState {
                id: "st-done".into(),
                name: "Done".into(),
                closed: true,
            },
            TrackerState {
                id: "st-cancelled".into(),
                name: "Cancelled".into(),
                closed: true,
            },
        ])
    }

    async fn transition_state(&self, item: &TrackerItemRef, state_id: &str) -> PortResult<()> {
        let caps = WorkTracker::capabilities(self, &item.integration_id);
        if !caps.is_some_and(|c| c.state_sync) {
            return Err(PortError::tracker_unsupported("state_sync"));
        }
        let now = self.clock.now();
        let mut s = self.state();
        s.call("transition_tracker_state");
        if s.issues.tracker_sync_down {
            return Err(PortError::tracker_unavailable(Some(503), "tracker down"));
        }
        let Some(stored) = s.issues.tracker_items.iter_mut().find(|i| {
            i.integration_id == item.integration_id
                && i.container_id == item.container_id
                && i.external_id == item.external_id
        }) else {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        };
        stored.state_name = state_id.to_string();
        if state_id.eq_ignore_ascii_case("done") || state_id.eq_ignore_ascii_case("cancelled") {
            stored.closed = true;
        }
        stored.updated_at = now;
        stored.state_history.push(state_id.to_string());
        Ok(())
    }

    async fn list_external_links(&self, item: &TrackerItemRef) -> PortResult<Vec<ExternalLink>> {
        let caps = WorkTracker::capabilities(self, &item.integration_id);
        if !caps.is_some_and(|c| c.external_links) {
            return Err(PortError::tracker_unsupported("external_links"));
        }
        let s = self.state();
        let Some(stored) = s.issues.tracker_items.iter().find(|i| {
            i.integration_id == item.integration_id
                && i.container_id == item.container_id
                && i.external_id == item.external_id
        }) else {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        };
        Ok(stored.links.clone())
    }

    async fn attach_link(&self, item: &TrackerItemRef, link: &ExternalLink) -> PortResult<()> {
        let caps = WorkTracker::capabilities(self, &item.integration_id);
        if !caps.is_some_and(|c| c.external_links) {
            return Err(PortError::tracker_unsupported("external_links"));
        }
        let mut s = self.state();
        s.call("attach_tracker_link");
        if s.issues.tracker_sync_down {
            return Err(PortError::tracker_unavailable(Some(503), "tracker down"));
        }
        let Some(stored) = s.issues.tracker_items.iter_mut().find(|i| {
            i.integration_id == item.integration_id
                && i.container_id == item.container_id
                && i.external_id == item.external_id
        }) else {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        };
        if !stored.links.iter().any(|l| l.url == link.url) {
            stored.links.push(link.clone());
            s.issues.tracker_attach_calls += 1;
        }
        Ok(())
    }

    fn webhook_configured(&self, integration_id: &str) -> PortResult<bool> {
        let s = self.state();
        if s.issues
            .tracker_webhook_secrets
            .contains_key(integration_id)
        {
            return Ok(true);
        }
        if s.issues.tracker_caps.contains_key(integration_id) {
            return Ok(false);
        }
        drop(s);
        Scm::webhook_configured(self, integration_id)
    }

    fn verify_webhook(
        &self,
        integration_id: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> PortResult<TrackerWebhookDelivery> {
        let (secret, is_tracker) = {
            let s = self.state();
            (
                s.issues
                    .tracker_webhook_secrets
                    .get(integration_id)
                    .cloned(),
                s.issues.tracker_caps.contains_key(integration_id),
            )
        };
        if let Some(secret) = secret {
            let header = |name: &str| {
                headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.as_str())
            };
            let provided = header("x-plane-signature-256")
                .map(|s| s.strip_prefix("sha256=").unwrap_or(s).trim())
                .unwrap_or("");
            let expected = super::fake_signature(&secret, body);
            if provided != expected {
                return Err(PortError::permanent("webhook_signature_invalid", json!({})));
            }
            let delivery_id = header("x-plane-delivery")
                .filter(|d| {
                    !d.is_empty() && d.len() <= 64 && d.bytes().all(|b| (0x21..=0x7E).contains(&b))
                })
                .ok_or_else(|| {
                    PortError::permanent(
                        "webhook_malformed",
                        json!({ "field": "X-Plane-Delivery" }),
                    )
                })?
                .to_string();
            let payload: serde_json::Value = serde_json::from_slice(body).map_err(|_| {
                PortError::permanent("webhook_malformed", json!({ "field": "body" }))
            })?;
            let event = payload["event"]
                .as_str()
                .ok_or_else(|| {
                    PortError::permanent("webhook_malformed", json!({ "field": "event" }))
                })?
                .to_string();
            let action = payload["action"].as_str().map(String::from);
            let container_id = payload["data"]["project"]
                .as_str()
                .or_else(|| payload["data"]["project_id"].as_str())
                .map(String::from);
            let external_id = payload["data"]["id"].as_str().map(String::from);
            let triggers_scan = matches!(
                event.as_str(),
                "issue" | "issue_comment" | "work_item" | "work_item_comment"
            );
            return Ok(TrackerWebhookDelivery {
                delivery_id,
                event,
                action,
                container_id,
                external_id,
                triggers_scan,
            });
        }
        if is_tracker {
            return Err(PortError::permanent("webhook_not_configured", json!({})));
        }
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

    async fn check_health(&self, integration_id: &str) -> PortResult<saka_ports::TrackerHealth> {
        let s = self.state();
        if let Some(res) = s.issues.tracker_health.get(integration_id) {
            return res.clone();
        }
        Ok(saka_ports::TrackerHealth {
            workspace: Some("acme".into()),
            projects: Some(1),
        })
    }
}
