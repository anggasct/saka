use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Client, Method, StatusCode};
use saka_core::secret::SecretText;
use saka_core::time::Timestamp;
use saka_ports::{
    Clock, ExternalLink, MAX_SIGNALS, MAX_TRACKER_ITEMS, PortError, PortResult,
    PostedTrackerComment, TrackerCapabilities, TrackerCloseOutcome, TrackerHealth, TrackerItem,
    TrackerItemListing, TrackerItemRef, TrackerItemSummary, TrackerListQuery, TrackerSignal,
    TrackerSignalKind, TrackerState, TrackerWebhookDelivery, WorkTracker, check_comment_body,
    clip_text, clip_tracker_body,
};
use serde_json::{Value, json};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use url::Url;
use zeroize::Zeroizing;

pub const PLANE_MIN_WRITE_ROLE: i64 = 15;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_RETRY_AFTER_SECS: i64 = 60;
const MAX_RETRY_AFTER_SECS: i64 = 3600;
const MAX_DELIVERY_ID_LEN: usize = 64;
const CURSOR_OVER_CAP_PREFIX: &str = "since:";

pub const PLANE_CAPABILITIES: TrackerCapabilities = TrackerCapabilities {
    state_trigger: true,
    state_sync: true,
    external_links: true,
    decision_replies: true,
    webhooks: true,
    confidential_items: false,
};

#[derive(Debug, Clone)]
pub struct PlaneConfig {
    pub api_url: String,
    pub web_url: String,
    pub workspace_slug: String,
    pub token_file: PathBuf,
    pub webhook_secret: Option<SecretText>,
}

pub struct Plane {
    cfg: PlaneConfig,
    http: Client,
    clock: Arc<dyn Clock>,
    states_cache: Mutex<HashMap<String, Vec<TrackerState>>>,
}

struct Reply {
    status: StatusCode,
    body: Value,
    retry_after: Option<i64>,
}

fn segment_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('?')
        && !value.contains('#')
        && !value.chars().any(char::is_control)
}

fn parse_time(value: &Value) -> Option<Timestamp> {
    let raw = value.as_str()?;
    let parsed: jiff::Timestamp = raw.parse().ok()?;
    Some(Timestamp(parsed.as_millisecond()))
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<i64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|s| s.clamp(1, MAX_RETRY_AFTER_SECS))
}

fn is_closed_group(group: &str) -> bool {
    matches!(
        group.to_ascii_lowercase().as_str(),
        "completed" | "cancelled" | "canceled"
    )
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("<br/>"),
            other => out.push(other),
        }
    }
    out
}

fn results_array(value: &Value) -> &[Value] {
    if let Some(arr) = value.as_array() {
        arr.as_slice()
    } else if let Some(arr) = value.get("results").and_then(Value::as_array) {
        arr.as_slice()
    } else {
        &[]
    }
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (idx, chunk) in pairs.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[idx] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn delivery_id_valid(value: &str) -> bool {
    (1..=MAX_DELIVERY_ID_LEN).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

impl Plane {
    pub fn new(cfg: PlaneConfig, clock: Arc<dyn Clock>) -> PortResult<Plane> {
        let http = Client::builder()
            .timeout(HTTP_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("saka")
            .build()
            .map_err(|e| PortError::tracker_unavailable(None, &e.to_string()))?;
        Ok(Plane {
            cfg,
            http,
            clock,
            states_cache: Mutex::new(HashMap::new()),
        })
    }

    fn read_token(&self) -> PortResult<Zeroizing<String>> {
        let raw = std::fs::read_to_string(&self.cfg.token_file).map_err(|e| {
            PortError::permanent(
                "tracker_token_unreadable",
                json!({ "detail": e.to_string() }),
            )
        })?;
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() {
            return Err(PortError::permanent(
                "tracker_token_unreadable",
                json!({ "detail": "token file is empty" }),
            ));
        }
        Ok(Zeroizing::new(trimmed))
    }

    fn project_url(&self, container_id: &str, segments: &[&str]) -> PortResult<Url> {
        if !segment_ok(&self.cfg.workspace_slug) {
            return Err(PortError::tracker_item_invalid(&self.cfg.workspace_slug));
        }
        if !segment_ok(container_id) {
            return Err(PortError::tracker_item_invalid(container_id));
        }
        for seg in segments {
            if !segment_ok(seg) {
                return Err(PortError::tracker_item_invalid(seg));
            }
        }
        let base = self.cfg.api_url.trim_end_matches('/');
        let mut url = Url::parse(&format!(
            "{base}/workspaces/{}/projects/{container_id}/",
            self.cfg.workspace_slug
        ))
        .map_err(|e| {
            PortError::permanent("tracker_url_invalid", json!({ "detail": e.to_string() }))
        })?;
        if !segments.is_empty() {
            let mut path = url.path().trim_end_matches('/').to_string();
            for seg in segments {
                path.push('/');
                path.push_str(seg);
            }
            path.push('/');
            url.set_path(&path);
        }
        Ok(url)
    }

    async fn send(&self, method: Method, url: Url, body: Option<&Value>) -> PortResult<Reply> {
        let token = self.read_token()?;
        let mut req = self
            .http
            .request(method, url)
            .header("X-API-Key", token.as_str())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(payload) = body {
            req = req.json(payload);
        }
        let response = req
            .send()
            .await
            .map_err(|e| PortError::tracker_unavailable(None, &e.to_string()))?;
        let status = response.status();
        let retry_after = parse_retry_after(response.headers());
        if status == StatusCode::TOO_MANY_REQUESTS {
            let secs = retry_after.unwrap_or(DEFAULT_RETRY_AFTER_SECS);
            let retry_at = Timestamp(self.clock.now().0.saturating_add(secs * 1000));
            return Err(PortError::tracker_rate_limited(retry_at));
        }
        let raw_bytes = response
            .bytes()
            .await
            .map_err(|e| PortError::tracker_unavailable(Some(status.as_u16()), &e.to_string()))?;
        let parsed = if raw_bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&raw_bytes).unwrap_or(Value::Null)
        };
        Ok(Reply {
            status,
            body: parsed,
            retry_after,
        })
    }

    fn unexpected(&self, action: &str, reply: &Reply) -> PortError {
        let code = reply.status.as_u16();
        if reply.status == StatusCode::TOO_MANY_REQUESTS {
            let secs = reply.retry_after.unwrap_or(DEFAULT_RETRY_AFTER_SECS);
            return PortError::tracker_rate_limited(Timestamp(
                self.clock.now().0.saturating_add(secs * 1000),
            ));
        }
        if reply.status.is_server_error() || reply.status == StatusCode::REQUEST_TIMEOUT {
            PortError::tracker_unavailable(Some(code), action)
        } else {
            PortError::permanent(
                "tracker_request_failed",
                json!({ "action": action, "status": code }),
            )
        }
    }

    fn item_url(&self, container_id: &str, external_id: &str, item: &Value) -> String {
        if let Some(url) = item["web_url"].as_str().filter(|s| !s.is_empty()) {
            return url.to_string();
        }
        format!(
            "{}/{}/projects/{container_id}/issues/{external_id}",
            self.cfg.web_url.trim_end_matches('/'),
            self.cfg.workspace_slug
        )
    }

    fn cached_states(&self, container_id: &str) -> Option<Vec<TrackerState>> {
        self.states_cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(container_id).cloned())
    }

    fn store_states(&self, container_id: &str, states: Vec<TrackerState>) {
        if let Ok(mut guard) = self.states_cache.lock() {
            guard.insert(container_id.to_string(), states);
        }
    }

    fn parse_summary(&self, container_id: &str, item: &Value) -> PortResult<TrackerItemSummary> {
        let external_id = item["id"]
            .as_str()
            .map(String::from)
            .or_else(|| item["id"].as_u64().map(|n| n.to_string()))
            .ok_or_else(|| PortError::tracker_unavailable(None, "work_item_missing_id"))?;
        let display_key = item["display_key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                let seq = item["sequence_id"].as_u64()?;
                let ident = item["project_detail"]["identifier"]
                    .as_str()
                    .or_else(|| item["project_identifier"].as_str())
                    .filter(|s| !s.is_empty());
                Some(match ident {
                    Some(prefix) => format!("{prefix}-{seq}"),
                    None => format!("#{seq}"),
                })
            })
            .unwrap_or_else(|| external_id.clone());
        let title = item["name"].as_str().unwrap_or_default().to_string();
        let author = item["created_by_detail"]["id"]
            .as_str()
            .or_else(|| item["created_by"].as_str())
            .unwrap_or_default()
            .to_string();
        let (state_name, state_closed) = self.resolve_item_state(container_id, item);
        let labels = extract_labels(item);
        let created_at = parse_time(&item["created_at"]).unwrap_or_default();
        let updated_at = parse_time(&item["updated_at"]).unwrap_or(created_at);
        let url = self.item_url(container_id, &external_id, item);
        Ok(TrackerItemSummary {
            external_id,
            display_key,
            title,
            url,
            author,
            state_name,
            state_closed,
            labels,
            confidential: false,
            created_at,
            updated_at,
        })
    }

    fn resolve_item_state(&self, container_id: &str, item: &Value) -> (String, bool) {
        let detail = if item["state_detail"].is_object() {
            Some(&item["state_detail"])
        } else if item["state"].is_object() {
            Some(&item["state"])
        } else {
            None
        };
        if let Some(obj) = detail {
            let name = obj["name"].as_str().unwrap_or("Backlog").to_string();
            let closed = obj["group"]
                .as_str()
                .map(is_closed_group)
                .unwrap_or_else(|| is_closed_group(&name) || name.eq_ignore_ascii_case("closed"));
            return (name, closed);
        }
        if let Some(raw) = item["state"].as_str() {
            if let Some(states) = self.cached_states(container_id)
                && let Some(found) = states
                    .iter()
                    .find(|s| s.id == raw || s.name.eq_ignore_ascii_case(raw))
            {
                return (found.name.clone(), found.closed);
            }
            let closed = is_closed_group(raw) || raw.eq_ignore_ascii_case("closed");
            return (raw.to_string(), closed);
        }
        ("Backlog".to_string(), false)
    }

    async fn fetch_states(&self, container_id: &str) -> PortResult<Vec<TrackerState>> {
        let url = self.project_url(container_id, &["states"])?;
        let reply = self.send(Method::GET, url, None).await?;
        if !reply.status.is_success() {
            return Err(self.unexpected("list_states", &reply));
        }
        let states: Vec<TrackerState> = results_array(&reply.body)
            .iter()
            .filter_map(|s| {
                let id = s["id"].as_str()?.to_string();
                let name = s["name"].as_str()?.to_string();
                let group = s["group"].as_str().unwrap_or_default();
                let closed = is_closed_group(group) || name.eq_ignore_ascii_case("closed");
                Some(TrackerState { id, name, closed })
            })
            .collect();
        self.store_states(container_id, states.clone());
        Ok(states)
    }

    async fn resolve_state_id(
        &self,
        container_id: &str,
        state_id_or_name: &str,
        force_refresh: bool,
    ) -> PortResult<String> {
        let states = if force_refresh {
            self.fetch_states(container_id).await?
        } else if let Some(cached) = self.cached_states(container_id) {
            cached
        } else {
            self.fetch_states(container_id).await?
        };
        if let Some(found) = states
            .iter()
            .find(|s| s.id == state_id_or_name || s.name.eq_ignore_ascii_case(state_id_or_name))
        {
            return Ok(found.id.clone());
        }
        if !force_refresh {
            let refreshed = self.fetch_states(container_id).await?;
            if let Some(found) = refreshed
                .iter()
                .find(|s| s.id == state_id_or_name || s.name.eq_ignore_ascii_case(state_id_or_name))
            {
                return Ok(found.id.clone());
            }
        }
        Err(PortError::permanent(
            "tracker_state_not_found",
            json!({ "state": state_id_or_name }),
        ))
    }

    async fn patch_state(&self, item: &TrackerItemRef, state_id: &str) -> PortResult<Reply> {
        let url = self.project_url(&item.container_id, &["work-items", &item.external_id])?;
        self.send(Method::PATCH, url, Some(&json!({ "state": state_id })))
            .await
    }
}

fn extract_labels(item: &Value) -> Vec<String> {
    let source = item["label_details"]
        .as_array()
        .or_else(|| item["labels"].as_array());
    source
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            entry
                .as_str()
                .or_else(|| entry["name"].as_str())
                .map(String::from)
        })
        .collect()
}

fn extract_body(item: &Value) -> &str {
    item["description_stripped"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| item["description"].as_str().filter(|s| !s.is_empty()))
        .or_else(|| item["description_html"].as_str())
        .unwrap_or_default()
}

fn parse_comment_signal(item: &Value) -> Option<TrackerSignal> {
    let id = item["id"]
        .as_str()
        .map(String::from)
        .or_else(|| item["id"].as_u64().map(|n| n.to_string()))?;
    let at = parse_time(&item["created_at"])?;
    let actor = item["actor_detail"]["id"]
        .as_str()
        .or_else(|| item["actor"].as_str())
        .or_else(|| item["created_by"].as_str())?
        .to_string();
    let body = item["comment_stripped"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| item["comment"].as_str().filter(|s| !s.is_empty()))
        .or_else(|| item["comment_html"].as_str())
        .unwrap_or_default();
    Some(TrackerSignal {
        id: format!("comment:{id}"),
        at,
        actor,
        kind: TrackerSignalKind::Comment {
            body: clip_text(body),
        },
    })
}

fn parse_activity_signal(item: &Value, states: &[TrackerState]) -> Option<TrackerSignal> {
    let id = item["id"]
        .as_str()
        .map(String::from)
        .or_else(|| item["id"].as_u64().map(|n| n.to_string()))?;
    let at = parse_time(&item["created_at"])?;
    let actor = item["actor_detail"]["id"]
        .as_str()
        .or_else(|| item["actor"].as_str())
        .or_else(|| item["created_by"].as_str())?
        .to_string();
    let field = item["field"].as_str()?;
    let verb = item["verb"].as_str().unwrap_or_default();
    let old_val = item["old_value"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from);
    let new_val = item["new_value"].as_str().filter(|s| !s.is_empty());
    let is_closed = |name: &str, group_field: &str| -> bool {
        if let Some(group) = item[group_field].as_str() {
            return is_closed_group(group);
        }
        if let Some(found) = states
            .iter()
            .find(|s| s.id == name || s.name.eq_ignore_ascii_case(name))
        {
            return found.closed;
        }
        is_closed_group(name) || name.eq_ignore_ascii_case("closed")
    };
    let kind = match field {
        "labels" if matches!(verb, "created" | "added" | "updated") => {
            let name = new_val?.to_string();
            TrackerSignalKind::Labeled { name }
        }
        "state" => {
            let to = new_val?;
            let new_closed = is_closed(to, "new_state_group");
            let old_closed = old_val
                .as_deref()
                .is_some_and(|old| is_closed(old, "old_state_group"));
            if new_closed && !old_closed {
                TrackerSignalKind::Closed
            } else if !new_closed && old_closed {
                TrackerSignalKind::Reopened
            } else {
                TrackerSignalKind::StateChanged {
                    from: old_val,
                    to: to.to_string(),
                }
            }
        }
        _ => return None,
    };
    Some(TrackerSignal {
        id: format!("activity:{id}"),
        at,
        actor,
        kind,
    })
}

#[async_trait]
impl WorkTracker for Plane {
    fn capabilities(&self, _integration_id: &str) -> Option<TrackerCapabilities> {
        Some(PLANE_CAPABILITIES)
    }

    async fn list_items(
        &self,
        _integration_id: &str,
        container_id: &str,
        query: &TrackerListQuery,
    ) -> PortResult<TrackerItemListing> {
        let mut url = self.project_url(container_id, &["work-items"])?;
        let since = match query
            .cursor
            .as_deref()
            .and_then(|c| c.strip_prefix(CURSOR_OVER_CAP_PREFIX))
        {
            Some(ms) => Timestamp(
                ms.parse::<i64>()
                    .map_err(|_| PortError::tracker_cursor_invalid(ms))?,
            ),
            None => query.updated_since,
        };
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("per_page", &MAX_TRACKER_ITEMS.to_string());
            pairs.append_pair("updated_at__gte", &since.to_rfc3339());
            if let Some(cursor) = query
                .cursor
                .as_deref()
                .filter(|c| !c.starts_with(CURSOR_OVER_CAP_PREFIX))
            {
                pairs.append_pair("cursor", cursor);
            }
            if !query.labels.is_empty() {
                pairs.append_pair("labels", &query.labels.join(","));
            }
            if !query.state_names.is_empty() {
                pairs.append_pair("state", &query.state_names.join(","));
            }
        }
        let reply = self.send(Method::GET, url, None).await?;
        if !reply.status.is_success() {
            return Err(self.unexpected("list_items", &reply));
        }
        let raw = results_array(&reply.body);
        let over_cap = raw.len() > MAX_TRACKER_ITEMS;
        let mut items: Vec<TrackerItemSummary> = raw
            .iter()
            .take(MAX_TRACKER_ITEMS)
            .map(|entry| self.parse_summary(container_id, entry))
            .collect::<PortResult<Vec<_>>>()?;
        let last_updated = items.last().map(|i| i.updated_at);
        if !query.state_names.is_empty() {
            items.retain(|i| {
                query
                    .state_names
                    .iter()
                    .any(|wanted| wanted.eq_ignore_ascii_case(&i.state_name))
            });
        }
        let next_page = reply.body["next_page_results"].as_bool().unwrap_or(false);
        let provider_cursor = reply.body["next_cursor"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from);
        let (next_cursor, resume_from) = if over_cap {
            (
                last_updated.map(|ts| format!("{CURSOR_OVER_CAP_PREFIX}{}", ts.0)),
                last_updated,
            )
        } else if next_page && provider_cursor.is_some() {
            (provider_cursor, last_updated)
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
        let url = self.project_url(&item.container_id, &["work-items", &item.external_id])?;
        let reply = self.send(Method::GET, url, None).await?;
        if reply.status == StatusCode::NOT_FOUND || reply.status == StatusCode::GONE {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        }
        if !reply.status.is_success() {
            return Err(self.unexpected("get_item", &reply));
        }
        let summary = self.parse_summary(&item.container_id, &reply.body)?;
        let body = clip_tracker_body(extract_body(&reply.body));
        Ok(TrackerItem { summary, body })
    }

    async fn item_signals(
        &self,
        item: &TrackerItemRef,
        since: Timestamp,
    ) -> PortResult<Vec<TrackerSignal>> {
        let comments_url = self.project_url(
            &item.container_id,
            &["work-items", &item.external_id, "comments"],
        )?;
        let activities_url = self.project_url(
            &item.container_id,
            &["work-items", &item.external_id, "activities"],
        )?;
        let comments_reply = self.send(Method::GET, comments_url, None).await?;
        if comments_reply.status == StatusCode::NOT_FOUND {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        }
        if !comments_reply.status.is_success() {
            return Err(self.unexpected("item_comments", &comments_reply));
        }
        let activities_reply = self.send(Method::GET, activities_url, None).await?;
        if !activities_reply.status.is_success() {
            return Err(self.unexpected("item_activities", &activities_reply));
        }
        let states = self.cached_states(&item.container_id).unwrap_or_default();
        let mut signals: Vec<TrackerSignal> = results_array(&comments_reply.body)
            .iter()
            .filter_map(parse_comment_signal)
            .chain(
                results_array(&activities_reply.body)
                    .iter()
                    .filter_map(|a| parse_activity_signal(a, &states)),
            )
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
        if actor.is_empty() {
            return Ok(false);
        }
        let url = self.project_url(container_id, &["members"])?;
        let reply = self.send(Method::GET, url, None).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if !reply.status.is_success() {
            return Err(self.unexpected("can_write", &reply));
        }
        let allowed = results_array(&reply.body).iter().any(|entry| {
            let member_id = entry["member_detail"]["id"]
                .as_str()
                .or_else(|| entry["member"].as_str())
                .or_else(|| entry["id"].as_str());
            let role = entry["role"].as_i64().unwrap_or(0);
            member_id == Some(actor) && role >= PLANE_MIN_WRITE_ROLE
        });
        Ok(allowed)
    }

    async fn post_comment(
        &self,
        item: &TrackerItemRef,
        body: &str,
    ) -> PortResult<PostedTrackerComment> {
        check_comment_body(body)?;
        let url = self.project_url(
            &item.container_id,
            &["work-items", &item.external_id, "comments"],
        )?;
        let payload = json!({
            "comment_html": format!("<p>{}</p>", html_escape(body)),
            "comment_stripped": body,
        });
        let reply = self.send(Method::POST, url, Some(&payload)).await?;
        match reply.status {
            s if s.is_success() => {
                let id = reply.body["id"]
                    .as_str()
                    .map(|id| format!("comment:{id}"))
                    .or_else(|| reply.body["id"].as_u64().map(|id| format!("comment:{id}")));
                Ok(PostedTrackerComment { id, url: None })
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                Err(PortError::permanent(
                    "comment_refused",
                    json!({ "status": reply.status.as_u16() }),
                ))
            }
            _ => Err(self.unexpected("post_comment", &reply)),
        }
    }

    async fn close_item(&self, item: &TrackerItemRef) -> PortResult<TrackerCloseOutcome> {
        let current = self.get_item(item).await?;
        if current.summary.state_closed {
            return Ok(TrackerCloseOutcome::AlreadyClosed);
        }
        let states = match self.cached_states(&item.container_id) {
            Some(cached) if cached.iter().any(|s| s.closed) => cached,
            _ => self.fetch_states(&item.container_id).await?,
        };
        let closed_state = states
            .iter()
            .find(|s| s.closed && s.name.eq_ignore_ascii_case("done"))
            .or_else(|| states.iter().find(|s| s.closed))
            .ok_or_else(|| {
                PortError::permanent("tracker_state_not_found", json!({ "state": "completed" }))
            })?;
        let reply = self.patch_state(item, &closed_state.id).await?;
        match reply.status {
            s if s.is_success() => Ok(TrackerCloseOutcome::Closed),
            StatusCode::NOT_FOUND | StatusCode::GONE => {
                Err(PortError::tracker_item_not_found(&item.external_id))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(PortError::permanent(
                "forbidden",
                json!({ "status": reply.status.as_u16(), "external_id": item.external_id }),
            )),
            _ => Err(self.unexpected("close_item", &reply)),
        }
    }

    async fn list_states(
        &self,
        _integration_id: &str,
        container_id: &str,
    ) -> PortResult<Vec<TrackerState>> {
        self.fetch_states(container_id).await
    }

    async fn transition_state(
        &self,
        item: &TrackerItemRef,
        state_id_or_name: &str,
    ) -> PortResult<()> {
        let resolved = self
            .resolve_state_id(&item.container_id, state_id_or_name, false)
            .await?;
        let reply = self.patch_state(item, &resolved).await?;
        if reply.status.is_success() {
            return Ok(());
        }
        if matches!(
            reply.status,
            StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY
        ) {
            let refreshed = self
                .resolve_state_id(&item.container_id, state_id_or_name, true)
                .await?;
            let retry = self.patch_state(item, &refreshed).await?;
            if retry.status.is_success() {
                return Ok(());
            }
            return Err(self.unexpected("transition_state", &retry));
        }
        Err(self.unexpected("transition_state", &reply))
    }

    async fn list_external_links(&self, item: &TrackerItemRef) -> PortResult<Vec<ExternalLink>> {
        let url = self.project_url(
            &item.container_id,
            &["work-items", &item.external_id, "links"],
        )?;
        let reply = self.send(Method::GET, url, None).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Err(PortError::tracker_item_not_found(&item.external_id));
        }
        if !reply.status.is_success() {
            return Err(self.unexpected("list_external_links", &reply));
        }
        Ok(results_array(&reply.body)
            .iter()
            .filter_map(|entry| {
                let url = entry["url"].as_str()?.to_string();
                let title = entry["title"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&url)
                    .to_string();
                Some(ExternalLink { title, url })
            })
            .collect())
    }

    async fn attach_link(&self, item: &TrackerItemRef, link: &ExternalLink) -> PortResult<()> {
        let existing = self.list_external_links(item).await?;
        if existing.iter().any(|found| found.url == link.url) {
            return Ok(());
        }
        let url = self.project_url(
            &item.container_id,
            &["work-items", &item.external_id, "links"],
        )?;
        let payload = json!({
            "title": link.title,
            "url": link.url,
        });
        let reply = self.send(Method::POST, url, Some(&payload)).await?;
        if reply.status.is_success() {
            Ok(())
        } else {
            Err(self.unexpected("attach_link", &reply))
        }
    }

    fn webhook_configured(&self, _integration_id: &str) -> PortResult<bool> {
        Ok(self.cfg.webhook_secret.is_some())
    }

    fn verify_webhook(
        &self,
        _integration_id: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> PortResult<TrackerWebhookDelivery> {
        let Some(secret) = self.cfg.webhook_secret.as_ref() else {
            return Err(PortError::permanent("webhook_not_configured", json!({})));
        };
        let sig_raw = header_value(headers, "x-plane-signature-256")
            .ok_or_else(|| PortError::permanent("webhook_signature_invalid", json!({})))?;
        let sig_hex = sig_raw.strip_prefix("sha256=").unwrap_or(sig_raw).trim();
        let provided = decode_hex_32(sig_hex)
            .ok_or_else(|| PortError::permanent("webhook_signature_invalid", json!({})))?;
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.expose().as_bytes())
            .map_err(|_| PortError::permanent("webhook_signature_invalid", json!({})))?;
        mac.update(body);
        let expected = mac.finalize().into_bytes();
        if expected.as_slice().ct_eq(&provided).unwrap_u8() != 1 {
            return Err(PortError::permanent("webhook_signature_invalid", json!({})));
        }

        let delivery_id = header_value(headers, "x-plane-delivery")
            .filter(|id| delivery_id_valid(id))
            .ok_or_else(|| {
                PortError::permanent("webhook_malformed", json!({ "field": "X-Plane-Delivery" }))
            })?
            .to_string();

        let payload: Value = serde_json::from_slice(body)
            .map_err(|_| PortError::permanent("webhook_malformed", json!({ "field": "body" })))?;
        let event = payload["event"]
            .as_str()
            .or_else(|| header_value(headers, "x-plane-event"))
            .ok_or_else(|| PortError::permanent("webhook_malformed", json!({ "field": "event" })))?
            .to_string();
        let action = payload["action"].as_str().map(String::from);
        let data = &payload["data"];
        let container_id = data["project"]
            .as_str()
            .or_else(|| data["project_id"].as_str())
            .map(String::from);
        let external_id = if event == "issue_comment" || event == "work_item_comment" {
            data["issue"]
                .as_str()
                .or_else(|| data["work_item"].as_str())
                .map(String::from)
        } else {
            data["id"].as_str().map(String::from)
        };
        let triggers_scan = matches!(
            event.as_str(),
            "issue" | "issue_comment" | "work_item" | "work_item_comment"
        );
        Ok(TrackerWebhookDelivery {
            delivery_id,
            event,
            action,
            container_id,
            external_id,
            triggers_scan,
        })
    }

    async fn check_health(&self, _integration_id: &str) -> PortResult<TrackerHealth> {
        if !segment_ok(&self.cfg.workspace_slug) {
            return Err(PortError::permanent(
                "tracker_workspace_not_found",
                json!({ "workspace": self.cfg.workspace_slug }),
            ));
        }
        let base = self.cfg.api_url.trim_end_matches('/');
        let url = Url::parse(&format!(
            "{base}/workspaces/{}/projects/",
            self.cfg.workspace_slug
        ))
        .map_err(|e| {
            PortError::permanent("tracker_url_invalid", json!({ "detail": e.to_string() }))
        })?;
        let reply = self.send(Method::GET, url, None).await?;
        match reply.status {
            StatusCode::OK => {
                let projects = Some(results_array(&reply.body).len());
                Ok(TrackerHealth {
                    workspace: Some(self.cfg.workspace_slug.clone()),
                    projects,
                })
            }
            StatusCode::UNAUTHORIZED => Err(PortError::permanent(
                "tracker_token_invalid",
                json!({ "status": 401 }),
            )),
            StatusCode::FORBIDDEN => Err(PortError::permanent(
                "tracker_token_forbidden",
                json!({ "status": 403 }),
            )),
            StatusCode::NOT_FOUND => Err(PortError::permanent(
                "tracker_workspace_not_found",
                json!({ "workspace": self.cfg.workspace_slug, "status": 404 }),
            )),
            _ => Err(self.unexpected("check_health", &reply)),
        }
    }
}
