pub mod app;
pub mod ci;
mod diagnose;
mod intake;
mod issues;
pub mod manifest;
mod queue;
pub mod requirements;
pub mod user;
mod webhook;

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use saka_core::diagnostics::{CredentialStatus, RepoGrant, RepoHooks, WebhookStatus};
use saka_core::secret::SecretText;
use saka_core::time::Timestamp;
use saka_core::vocab::{ChangeState, CheckKind, MergeMethod, ReviewEvent};
use saka_ports::{
    ChangeCredential, ChangeOpening, ChangeSignal, ChangeSnapshot, ChangeSummary, DeviceCode,
    DevicePoll, EnqueueOutcome, IdentityLookup, MergeOutcome, MergeRequest, OpenChangeRequest,
    OpenedChange, PortError, PortResult, PostedReview, PushOutcome, PushRequest, RepoAccess,
    RepoInfo, RepoRef, Repos, RerunOutcome, ReviewPost, Scm, ScmCapabilities, StatusReport,
    TokenRefresh, UpdateOutcome, WebhookDelivery, WebhookSignature, check_comment_body, check_sha,
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub use app::{API_VERSION, GitHubApp, GitHubConfig};
use app::{As, RAW_MEDIA_TYPE, Reply, inaccessible, parse_time, split_repo};
pub use issues::TRACKER_CAPABILITIES;

pub const CAPABILITIES: ScmCapabilities = ScmCapabilities {
    provider: "github",
    merge_methods: &[MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase],
    webhook_signature: Some(WebhookSignature::HmacSha256),
    check_kinds: &[CheckKind::CheckRun, CheckKind::CommitStatus],
    draft_change_requests: true,
    delete_branch_after_merge: true,
    commit_status: true,
    merge_queue: true,
    update_branch: true,
    user_authorship: true,
    inline_review_comments: true,
    change_head_ref: "refs/pull/{number}/head",
    diagnostics: Some(requirements::APP),
};

pub struct GitHub {
    app: Arc<GitHubApp>,
    repos: Arc<dyn Repos>,
    webhook_secret: Option<Zeroizing<Vec<u8>>>,
}

fn opened(pr: &Value) -> PortResult<OpenedChange> {
    let number = pr["number"].as_u64().filter(|n| *n >= 1);
    let head = pr["head"]["sha"].as_str();
    match (number, head) {
        (Some(number), Some(head)) => Ok(OpenedChange {
            number,
            url: pr["html_url"].as_str().unwrap_or_default().to_string(),
            head_sha: head.to_string(),
        }),
        _ => Err(PortError::retryable(
            "scm_unavailable",
            json!({ "detail": "pull_request_incomplete" }),
        )),
    }
}

impl GitHub {
    pub fn new(app: Arc<GitHubApp>, repos: Arc<dyn Repos>) -> GitHub {
        GitHub {
            app,
            repos,
            webhook_secret: None,
        }
    }

    #[must_use]
    pub fn with_webhook_secret(mut self, secret: Vec<u8>) -> GitHub {
        self.webhook_secret = Some(Zeroizing::new(secret));
        self
    }

    pub fn app(&self) -> &Arc<GitHubApp> {
        &self.app
    }

    async fn repo_call(
        &self,
        full_name: &str,
        method: Method,
        tail: &[&str],
        body: Option<&Value>,
    ) -> PortResult<Reply> {
        let (owner, name) = split_repo(full_name)?;
        let mut segments = vec!["repos", owner, name];
        segments.extend_from_slice(tail);
        let url = self.app.url(&segments)?;
        self.app.call(full_name, method, url, body).await
    }

    async fn merge_commit(&self, full_name: &str, number: u64) -> PortResult<String> {
        let (owner, name) = split_repo(full_name)?;
        let n = number.to_string();
        let mut url = self
            .app
            .url(&["repos", owner, name, "issues", &n, "events"])?;
        url.query_pairs_mut().append_pair("per_page", "100");
        let events = self.app.pages(full_name, url, None).await?;
        events
            .iter()
            .rev()
            .find(|e| e["event"] == "merged")
            .and_then(|e| e["commit_id"].as_str())
            .map(String::from)
            .ok_or_else(|| {
                PortError::retryable(
                    "scm_unavailable",
                    json!({ "detail": "merge_commit_not_yet_listed", "number": number }),
                )
            })
    }

    async fn checks(&self, full_name: &str, head: &str) -> PortResult<Vec<saka_core::gate::Check>> {
        let (owner, name) = split_repo(full_name)?;
        let mut runs_url = self
            .app
            .url(&["repos", owner, name, "commits", head, "check-runs"])?;
        runs_url.query_pairs_mut().append_pair("per_page", "100");
        let runs = self
            .app
            .pages(full_name, runs_url, Some("check_runs"))
            .await?;
        let mut status_url = self
            .app
            .url(&["repos", owner, name, "commits", head, "status"])?;
        status_url.query_pairs_mut().append_pair("per_page", "100");
        let statuses = self
            .app
            .pages(full_name, status_url, Some("statuses"))
            .await?;
        let mut checks = ci::from_check_runs(&runs);
        checks.extend(ci::from_statuses(&statuses));
        Ok(checks)
    }

    async fn rerun_failed(&self, full_name: &str, head: &str) -> PortResult<RerunOutcome> {
        let (owner, name) = split_repo(full_name)?;
        let mut runs_url = self
            .app
            .url(&["repos", owner, name, "commits", head, "check-runs"])?;
        runs_url.query_pairs_mut().append_pair("per_page", "100");
        let runs = self
            .app
            .pages(full_name, runs_url, Some("check_runs"))
            .await?;
        let mut status_url = self
            .app
            .url(&["repos", owner, name, "commits", head, "status"])?;
        status_url.query_pairs_mut().append_pair("per_page", "100");
        let statuses = self
            .app
            .pages(full_name, status_url, Some("statuses"))
            .await?;
        let plan = ci::rerun_plan(&runs, &statuses);
        let mut outcome = RerunOutcome {
            rerun: Vec::new(),
            unsupported: plan.unsupported,
        };
        for (run_id, names) in plan.runs {
            let id = run_id.to_string();
            let reply = self
                .repo_call(
                    full_name,
                    Method::POST,
                    &["actions", "runs", &id, "rerun-failed-jobs"],
                    None,
                )
                .await?;
            match reply.status {
                s if s.is_success() => outcome.rerun.extend(names),
                StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => {
                    outcome.unsupported.extend(names);
                }
                StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                    return Err(PortError::permanent(
                        "scm_rerun_refused",
                        json!({ "status": reply.status.as_u16() }),
                    ));
                }
                _ => return Err(self.app.unexpected("rerun_failed_checks", &reply)),
            }
        }
        Ok(outcome)
    }
}

#[async_trait]
impl Scm for GitHub {
    async fn repository(&self, _integration_id: &str, full_name: &str) -> PortResult<RepoInfo> {
        let reply = self.repo_call(full_name, Method::GET, &[], None).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Err(inaccessible(full_name, 404));
        }
        if !reply.status.is_success() {
            return Err(self.app.unexpected("repository", &reply));
        }
        let text = |key: &str| reply.body[key].as_str().unwrap_or_default().to_string();
        Ok(RepoInfo {
            full_name: text("full_name"),
            url: text("html_url"),
            default_branch: text("default_branch"),
        })
    }

    async fn branch_head(
        &self,
        _integration_id: &str,
        full_name: &str,
        branch: &str,
    ) -> PortResult<Option<String>> {
        let reply = self
            .repo_call(full_name, Method::GET, &["branches", branch], None)
            .await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !reply.status.is_success() {
            return Err(self.app.unexpected("branch_head", &reply));
        }
        reply.body["commit"]["sha"]
            .as_str()
            .map(|sha| Some(sha.to_string()))
            .ok_or_else(|| {
                PortError::retryable("scm_unavailable", json!({ "detail": "branch_incomplete" }))
            })
    }

    async fn file_at(
        &self,
        _integration_id: &str,
        full_name: &str,
        commit: &str,
        path: &str,
        max_bytes: u64,
    ) -> PortResult<Option<Vec<u8>>> {
        let (owner, name) = split_repo(full_name)?;
        let mut segments = vec!["repos", owner, name, "contents"];
        segments.extend(path.split('/'));
        let mut url = self.app.url(&segments)?;
        url.query_pairs_mut().append_pair("ref", commit);
        let reply = self
            .app
            .call_accepting(full_name, Method::GET, url, None, RAW_MEDIA_TYPE)
            .await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !reply.status.is_success() {
            return Err(self.app.unexpected("file_at", &reply));
        }
        if reply.raw.len() as u64 > max_bytes {
            return Err(PortError::permanent(
                "file_too_large",
                json!({ "path": path, "bytes": reply.raw.len(), "max_bytes": max_bytes }),
            ));
        }
        Ok(Some(reply.raw))
    }

    async fn push_branch(&self, request: &PushRequest) -> PortResult<PushOutcome> {
        self.repos.push(request).await
    }

    async fn open_change_request(&self, request: &OpenChangeRequest) -> PortResult<ChangeOpening> {
        let full_name = &request.repo.full_name;
        let body = json!({
            "title": request.title,
            "head": request.head_branch,
            "base": request.base_branch,
            "body": request.body,
            "draft": false,
        });
        let reply = match &request.credential {
            ChangeCredential::App => {
                self.repo_call(full_name, Method::POST, &["pulls"], Some(&body))
                    .await?
            }
            ChangeCredential::User(token) => {
                let (owner, name) = split_repo(full_name)?;
                let url = self.app.url(&["repos", owner, name, "pulls"])?;
                let reply = self
                    .app
                    .send(
                        Method::POST,
                        url,
                        As::User,
                        token.expose().to_string(),
                        Some(&body),
                    )
                    .await?;
                match reply.status {
                    StatusCode::UNAUTHORIZED => return Ok(ChangeOpening::CredentialRejected),
                    StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                        return Ok(ChangeOpening::AccessDenied {
                            status: reply.status.as_u16(),
                        });
                    }
                    _ => reply,
                }
            }
        };
        if reply.status.is_success() {
            return opened(&reply.body).map(ChangeOpening::Opened);
        }
        if reply.status == StatusCode::NOT_FOUND {
            return Err(inaccessible(full_name, 404));
        }
        if reply.status != StatusCode::UNPROCESSABLE_ENTITY {
            return Err(self.app.unexpected("open_change_request", &reply));
        }
        // Usually "a pull request already exists": a repeated job finds the one it opened. The
        // lookup is the App's, whichever credential tried to open it.
        let (owner, name) = split_repo(full_name)?;
        let mut url = self.app.url(&["repos", owner, name, "pulls"])?;
        url.query_pairs_mut()
            .append_pair("head", &format!("{owner}:{}", request.head_branch))
            .append_pair("base", &request.base_branch)
            .append_pair("state", "all")
            .append_pair("per_page", "100");
        let found = self.app.pages(full_name, url, None).await?;
        match found
            .iter()
            .filter(|pr| pr["head"]["ref"] == request.head_branch.as_str())
            .max_by_key(|pr| pr["number"].as_u64().unwrap_or(0))
        {
            Some(pr) => opened(pr).map(ChangeOpening::Opened),
            None => Err(self.app.unexpected("open_change_request", &reply)),
        }
    }

    async fn change_request(&self, repo: &RepoRef, number: u64) -> PortResult<ChangeSnapshot> {
        let full_name = &repo.full_name;
        let n = number.to_string();
        let reply = self
            .repo_call(full_name, Method::GET, &["pulls", &n], None)
            .await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Err(inaccessible(full_name, 404));
        }
        if !reply.status.is_success() {
            return Err(self.app.unexpected("change_request", &reply));
        }
        let pr = &reply.body;
        let head_sha = pr["head"]["sha"].as_str().unwrap_or_default().to_string();
        let merged = pr["merged"].as_bool().unwrap_or(false) || !pr["merged_at"].is_null();
        let state = match (pr["state"].as_str(), merged) {
            (_, true) => ChangeState::Merged,
            (Some("closed"), false) => ChangeState::Closed,
            _ => ChangeState::Open,
        };
        let (merge_commit_sha, checks) = match state {
            ChangeState::Merged => (
                Some(self.merge_commit(full_name, number).await?),
                Vec::new(),
            ),
            ChangeState::Open => (None, self.checks(full_name, &head_sha).await?),
            ChangeState::Closed => (None, Vec::new()),
        };
        Ok(ChangeSnapshot {
            state,
            head_sha,
            merge_commit_sha,
            merged_at: parse_time(&pr["merged_at"]),
            checks,
        })
    }

    async fn commit_checks(
        &self,
        repo: &RepoRef,
        sha: &str,
    ) -> PortResult<Vec<saka_core::gate::Check>> {
        self.checks(&repo.full_name, sha).await
    }

    async fn rerun_failed_checks(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> PortResult<RerunOutcome> {
        check_sha(head_sha, "sha")?;
        self.rerun_failed(&repo.full_name, head_sha).await
    }

    async fn list_open_changes(
        &self,
        repo: &RepoRef,
        max: usize,
    ) -> PortResult<Vec<ChangeSummary>> {
        self.open_changes(repo, max).await
    }

    async fn change_summary(&self, repo: &RepoRef, number: u64) -> PortResult<ChangeSummary> {
        self.summary_of(repo, number).await
    }

    async fn change_files(
        &self,
        repo: &RepoRef,
        number: u64,
        max: usize,
    ) -> PortResult<Vec<String>> {
        self.files_of(repo, number, max).await
    }

    async fn change_signals(
        &self,
        repo: &RepoRef,
        number: u64,
        since: Timestamp,
    ) -> PortResult<Vec<ChangeSignal>> {
        self.signals_of(repo, number, since).await
    }

    async fn can_write(&self, repo: &RepoRef, login: &str) -> PortResult<bool> {
        self.writer(&repo.full_name, login).await
    }

    async fn post_comment(&self, repo: &RepoRef, number: u64, body: &str) -> PortResult<()> {
        check_comment_body(body)?;
        let n = number.to_string();
        let reply = self
            .repo_call(
                &repo.full_name,
                Method::POST,
                &["issues", &n, "comments"],
                Some(&json!({ "body": body })),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(()),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
                Err(PortError::permanent(
                    "comment_refused",
                    json!({ "status": reply.status.as_u16() }),
                ))
            }
            _ => Err(self.app.unexpected("post_comment", &reply)),
        }
    }

    async fn update_change_request(
        &self,
        repo: &RepoRef,
        number: u64,
        body: &str,
    ) -> PortResult<()> {
        check_comment_body(body)?;
        let n = number.to_string();
        let reply = self
            .repo_call(
                &repo.full_name,
                Method::PATCH,
                &["pulls", &n],
                Some(&json!({ "body": body })),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(()),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
                Err(PortError::permanent(
                    "change_update_refused",
                    json!({ "status": reply.status.as_u16() }),
                ))
            }
            _ => Err(self.app.unexpected("update_change_request", &reply)),
        }
    }

    async fn update_branch(
        &self,
        repo: &RepoRef,
        number: u64,
        expected_head_sha: &str,
    ) -> PortResult<UpdateOutcome> {
        check_sha(expected_head_sha, "expected_head_sha")?;
        let n = number.to_string();
        let reply = self
            .repo_call(
                &repo.full_name,
                Method::PUT,
                &["pulls", &n, "update-branch"],
                Some(&json!({ "expected_head_sha": expected_head_sha })),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(UpdateOutcome::Accepted),
            StatusCode::UNPROCESSABLE_ENTITY
                if reply.message().to_lowercase().contains("conflict") =>
            {
                Ok(UpdateOutcome::Conflict)
            }
            StatusCode::UNPROCESSABLE_ENTITY | StatusCode::CONFLICT => {
                Ok(UpdateOutcome::HeadChanged)
            }
            StatusCode::NOT_FOUND => Err(inaccessible(&repo.full_name, 404)),
            _ => Err(self.app.unexpected("update_branch", &reply)),
        }
    }

    async fn merge(&self, request: &MergeRequest) -> PortResult<MergeOutcome> {
        let n = request.number.to_string();
        let body = json!({
            "sha": request.head_sha,
            "merge_method": request.method.as_str(),
            "commit_title": request.commit_title,
        });
        let reply = self
            .repo_call(
                &request.repo.full_name,
                Method::PUT,
                &["pulls", &n, "merge"],
                Some(&body),
            )
            .await?;
        let rejected = |reason: &str| {
            Ok(MergeOutcome::Rejected {
                reason: reason.into(),
            })
        };
        match reply.status {
            s if s.is_success() => match reply.body["sha"].as_str() {
                Some(sha) => Ok(MergeOutcome::Merged {
                    merge_commit_sha: sha.to_string(),
                    merged_at: None,
                }),
                None => Err(PortError::retryable(
                    "scm_unavailable",
                    json!({ "detail": "merge_sha_missing" }),
                )),
            },
            StatusCode::METHOD_NOT_ALLOWED => rejected("not_mergeable"),
            StatusCode::CONFLICT => rejected("head_changed"),
            StatusCode::UNPROCESSABLE_ENTITY => rejected("rejected"),
            StatusCode::NOT_FOUND => Err(inaccessible(&request.repo.full_name, 404)),
            _ => Err(self.app.unexpected("merge", &reply)),
        }
    }

    async fn merge_queue(&self, repo: &RepoRef, base_branch: &str) -> PortResult<bool> {
        self.queue_enabled(repo, base_branch).await
    }

    async fn enqueue(&self, request: &MergeRequest) -> PortResult<EnqueueOutcome> {
        self.enqueue_change(request).await
    }

    async fn in_merge_queue(&self, repo: &RepoRef, number: u64) -> PortResult<bool> {
        self.queue_member(repo, number).await
    }

    async fn delete_branch(&self, repo: &RepoRef, branch: &str) -> PortResult<()> {
        if branch.is_empty()
            || branch
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            return Err(PortError::permanent(
                "git_argument_invalid",
                json!({ "field": "branch" }),
            ));
        }
        let mut tail = vec!["git", "refs", "heads"];
        tail.extend(branch.split('/'));
        let reply = self
            .repo_call(&repo.full_name, Method::DELETE, &tail, None)
            .await?;
        match reply.status {
            s if s.is_success() => Ok(()),
            StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => Ok(()),
            _ => Err(self.app.unexpected("delete_branch", &reply)),
        }
    }

    async fn post_review(&self, post: &ReviewPost) -> PortResult<PostedReview> {
        post.check()?;
        let event = match post.event {
            ReviewEvent::Approve => "APPROVE",
            ReviewEvent::RequestChanges => "REQUEST_CHANGES",
            ReviewEvent::Comment => "COMMENT",
        };
        let number = post.number.to_string();
        let body = if post.comments.is_empty() {
            json!({ "commit_id": post.head_sha, "body": post.body, "event": event })
        } else {
            let comments: Vec<Value> = post
                .comments
                .iter()
                .map(|c| {
                    json!({
                        "path": c.path,
                        "line": c.line,
                        "side": "RIGHT",
                        "body": c.body,
                    })
                })
                .collect();
            json!({
                "commit_id": post.head_sha,
                "body": post.body,
                "event": event,
                "comments": comments,
            })
        };
        let reply = self
            .repo_call(
                &post.repo.full_name,
                Method::POST,
                &["pulls", &number, "reviews"],
                Some(&body),
            )
            .await?;
        let final_reply =
            if reply.status == StatusCode::UNPROCESSABLE_ENTITY && !post.comments.is_empty() {
                tracing::warn!(
                    repo = %post.repo.full_name,
                    number = post.number,
                    inline_count = post.comments.len(),
                    "review.inline_fallback"
                );
                let fallback = json!({
                    "commit_id": post.head_sha,
                    "body": post.fallback_body_or_combined(),
                    "event": event,
                });
                self.repo_call(
                    &post.repo.full_name,
                    Method::POST,
                    &["pulls", &number, "reviews"],
                    Some(&fallback),
                )
                .await?
            } else {
                reply
            };
        match final_reply.status {
            s if s.is_success() => Ok(PostedReview {
                url: final_reply.body["html_url"].as_str().map(String::from),
            }),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
                Err(PortError::permanent(
                    "review_refused",
                    json!({ "status": final_reply.status.as_u16() }),
                ))
            }
            _ => Err(self.app.unexpected("post_review", &final_reply)),
        }
    }

    async fn report_status(
        &self,
        repo: &RepoRef,
        sha: &str,
        report: &StatusReport,
    ) -> PortResult<()> {
        if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PortError::permanent(
                "git_argument_invalid",
                json!({ "field": "sha" }),
            ));
        }
        let body = json!({
            "state": report.state.as_str(),
            "context": report.context,
            "description": report.description,
        });
        let reply = self
            .repo_call(
                &repo.full_name,
                Method::POST,
                &["statuses", sha],
                Some(&body),
            )
            .await?;
        match reply.status {
            s if s.is_success() => Ok(()),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Err(PortError::permanent(
                "scm_status_refused",
                json!({ "status": reply.status.as_u16() }),
            )),
            _ => Err(self.app.unexpected("report_status", &reply)),
        }
    }

    fn capabilities(&self, _integration_id: &str) -> Option<ScmCapabilities> {
        Some(CAPABILITIES)
    }

    async fn credential_status(&self, _integration_id: &str) -> PortResult<CredentialStatus> {
        diagnose::app_status(&self.app)
            .await
            .map(CredentialStatus::App)
    }

    async fn repo_grant(&self, repo: &RepoRef) -> PortResult<RepoGrant> {
        diagnose::installation(&self.app, repo)
            .await
            .map(RepoGrant::Installation)
    }

    async fn repo_webhooks(&self, _repo: &RepoRef) -> PortResult<RepoHooks> {
        Err(PortError::unsupported("repo_webhooks"))
    }

    async fn webhook_status(&self, _integration_id: &str) -> PortResult<WebhookStatus> {
        diagnose::webhook_status(&self.app).await
    }

    fn webhook_configured(&self, _integration_id: &str) -> PortResult<bool> {
        Ok(self.webhook_secret.is_some())
    }

    fn parse_webhook(
        &self,
        _integration_id: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> PortResult<WebhookDelivery> {
        let secret = self
            .webhook_secret
            .as_ref()
            .ok_or_else(|| PortError::permanent("webhook_not_configured", json!({})))?;
        webhook::parse(secret, headers, body)
    }

    fn device_flow_configured(&self, _integration_id: &str) -> PortResult<bool> {
        Ok(self.app.config().client_id.is_some())
    }

    async fn start_device_flow(&self, _integration_id: &str) -> PortResult<DeviceCode> {
        self.app.device_code().await
    }

    async fn poll_device_flow(
        &self,
        _integration_id: &str,
        device_code: &SecretText,
    ) -> PortResult<DevicePoll> {
        self.app.poll_device(device_code).await
    }

    async fn refresh_user_token(
        &self,
        _integration_id: &str,
        refresh_token: &SecretText,
    ) -> PortResult<TokenRefresh> {
        self.app.refresh_user(refresh_token).await
    }

    async fn user_identity(
        &self,
        _integration_id: &str,
        token: &SecretText,
    ) -> PortResult<IdentityLookup> {
        self.app.identity(token).await
    }

    async fn user_repository_access(
        &self,
        _integration_id: &str,
        full_name: &str,
        token: &SecretText,
    ) -> PortResult<RepoAccess> {
        self.app.user_repository(full_name, token).await
    }
}
