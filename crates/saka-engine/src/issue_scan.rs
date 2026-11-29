use std::collections::{BTreeMap, BTreeSet};

use saka_core::external;
use saka_core::ids::{IssueIntakeId, ProjectId, RepoId};
use saka_core::issue_intake::{Input, IssueIntake};
use saka_core::job::{Job, JobKind};
use saka_core::time::Timestamp;
use saka_core::vocab::{IssueCause, IssueIntakeState, IssueTrigger, SpecState, WorkItemState};
use saka_core::workflow::{IssueCandidate, IssueEntry};
use saka_ports::{
    ERR_TRACKER_ITEM_NOT_FOUND, RepoRef, TrackerItemRef, TrackerItemSummary, TrackerListQuery,
    TrackerSignal, TrackerSignalKind,
};
use saka_store::issue_intake as rows;
use saka_store::{Batch, TaskSet, TrackerScanCursorRow, TrackerSignalCursorRow, read};
use serde_json::json;

use crate::issue_intake::Incoming;
use crate::worker::{Effect, Execution, internal};
use crate::{Cause, Engine, EngineError, Result};

const SCAN_ACTOR: &str = "system:issue_scan";
const OVERLAP_MS: i64 = 60_000;
const RECHECK_PER_SCAN: usize = 3;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueScanReport {
    pub listed: usize,
    pub accepted: usize,
    pub denied: usize,
    pub closed: usize,
}

pub(crate) fn issue_scan_job(
    project: ProjectId,
    repo: RepoId,
    now: Timestamp,
    period_ms: i64,
) -> Job {
    Job::new(
        JobKind::ScmScanIssues,
        format!("{project}:{repo}:{}", now.0.div_euclid(period_ms.max(1))),
        json!({ "project_id": project, "repo_id": repo }),
        now,
    )
}

fn is_new(signal: &TrackerSignal, cursor: Option<&TrackerSignalCursorRow>) -> bool {
    match cursor {
        None => true,
        Some(c) => {
            signal.at > c.through || (signal.at == c.through && !c.seen_ids.contains(&signal.id))
        }
    }
}

#[derive(Clone, Copy)]
struct Sighting<'a> {
    entry: &'a IssueEntry,
    repo: &'a RepoRef,
    number: u64,
    summary: &'a TrackerItemSummary,
    since: Timestamp,
    first_sight: bool,
}

enum Trigger {
    Asked { cause: IssueCause, actor: String },
    Denied,
    Nothing,
}

impl Engine {
    pub(crate) fn issue_scan_jobs(&self, now: Timestamp) -> Result<Vec<(ProjectId, Job)>> {
        let period = self.cfg.loop_cfg.poll_interval_ms;
        let projects = self.store.read(|c| {
            let ids = saka_store::list::active_project_ids(c)?;
            ids.into_iter()
                .filter_map(|id| read::load_project(c, id).transpose())
                .collect::<std::result::Result<Vec<_>, _>>()
        })?;
        let mut jobs = Vec::new();
        for p in projects.iter().filter(|p| p.workflow.issue.is_some()) {
            for r in &p.repos {
                jobs.push((p.id, issue_scan_job(p.id, r.repo_id, now, period)));
            }
        }
        Ok(jobs)
    }

    pub(crate) fn schedule_issue_scans(
        &self,
        batch: &mut Batch,
        repo_id: RepoId,
        row_id: uuid::Uuid,
        cause: &Cause,
    ) -> Result<u32> {
        let now = self.now();
        let projects = self.store.read(|c| {
            saka_store::list::projects_bound_to(c, &[repo_id], ProjectId(uuid::Uuid::nil()))
        })?;
        let mut scheduled = 0;
        for p in projects.iter().filter(|p| p.workflow.issue.is_some()) {
            let job = Job::new(
                JobKind::ScmScanIssues,
                format!("{}:{repo_id}:hook:{row_id}", p.id),
                json!({ "project_id": p.id, "repo_id": repo_id }),
                now,
            );
            self.push_job(batch, job, Some(p.id), cause);
            scheduled += 1;
        }
        Ok(scheduled)
    }

    pub(crate) async fn issue_scan_job(&self, job: &saka_store::ClaimedJob) -> Execution {
        let project: ProjectId = crate::worker::field(&job.payload, "project_id")?;
        let repo: RepoId = crate::worker::field(&job.payload, "repo_id")?;
        match self.scan_issues(project, repo).await {
            Ok(_) | Err(EngineError::Rejected(_)) => Ok(Effect::Nothing),
            Err(EngineError::Port(e)) => Err(e),
            Err(e) => Err(internal(e)),
        }
    }

    async fn trigger_of(
        &self,
        sighting: &Sighting<'_>,
        fresh: &[&TrackerSignal],
        writers: &mut BTreeMap<String, bool>,
    ) -> Result<Trigger> {
        let Sighting {
            entry,
            repo,
            number,
            summary,
            since,
            first_sight,
        } = *sighting;
        let mut denied = false;
        for signal in fresh {
            let cause = match &signal.kind {
                TrackerSignalKind::Labeled { name } if entry.is_trigger_label(name) => {
                    IssueCause::Label
                }
                TrackerSignalKind::Comment { body } if external::asks_intake(body) => {
                    IssueCause::Comment
                }
                _ => continue,
            };
            if self.is_writer(repo, &signal.actor, writers).await? {
                return Ok(Trigger::Asked {
                    cause,
                    actor: signal.actor.clone(),
                });
            }
            denied = true;
            self.log_denied(repo, number, &signal.actor);
        }
        if entry.trigger == IssueTrigger::Auto && first_sight && summary.created_at >= since {
            if self.is_writer(repo, &summary.author, writers).await? {
                return Ok(Trigger::Asked {
                    cause: IssueCause::Author,
                    actor: summary.author.clone(),
                });
            }
            denied = true;
            self.log_denied(repo, number, &summary.author);
        }
        Ok(if denied {
            Trigger::Denied
        } else {
            Trigger::Nothing
        })
    }

    fn log_denied(&self, repo: &RepoRef, number: u64, actor: &str) {
        self.counters.issue_denied();
        tracing::info!(repo = %repo.full_name, number, actor, "intake.issue.denied");
    }

    async fn is_writer(
        &self,
        repo: &RepoRef,
        login: &str,
        writers: &mut BTreeMap<String, bool>,
    ) -> Result<bool> {
        if let Some(known) = writers.get(login) {
            return Ok(*known);
        }
        let writes = self
            .ports
            .tracker
            .can_write(&repo.integration_id, &repo.full_name, login)
            .await?;
        writers.insert(login.to_string(), writes);
        Ok(writes)
    }

    pub async fn scan_issues(
        &self,
        project_id: ProjectId,
        repo_id: RepoId,
    ) -> Result<IssueScanReport> {
        let started = self.now();
        let project = self.require_active_project(project_id)?;
        let Some(entry) = project.workflow.issue.clone() else {
            return Ok(IssueScanReport::default());
        };
        if !project.repos.iter().any(|r| r.repo_id == repo_id) {
            return Ok(IssueScanReport::default());
        }
        let repo = self.repo_ref_stored(repo_id)?;
        let (cursor, signal_cursors, live, open_count) = self.store.read(|c| {
            Ok((
                rows::tracker_scan_cursor(c, project_id, &repo.integration_id, &repo.full_name)?,
                rows::tracker_signal_cursors(c, &repo.integration_id, &repo.full_name)?,
                rows::live_intakes_of_repo(c, project_id, repo_id)?,
                rows::open_issue_intakes(c, project_id)?,
            ))
        })?;
        let floor = cursor.unwrap_or_else(|| started.plus_ms(-OVERLAP_MS));
        let since = floor.plus_ms(-OVERLAP_MS);
        let query = TrackerListQuery {
            updated_since: since,
            labels: entry.labels.clone(),
            state_names: Vec::new(),
            cursor: None,
        };
        let listing = self
            .ports
            .tracker
            .list_items(&repo.integration_id, &repo.full_name, &query)
            .await?;
        let cause = self.cause(SCAN_ACTOR);
        let mut report = IssueScanReport {
            listed: listing.items.len(),
            ..IssueScanReport::default()
        };
        let mut batch = Batch::new(started);
        let mut writers: BTreeMap<String, bool> = BTreeMap::new();
        let mut open = open_count;
        let mut to_close: Vec<IssueIntakeId> = Vec::new();
        for summary in &listing.items {
            let Ok(number) = summary.external_id.parse::<u64>() else {
                continue;
            };
            if let Some(intake) = live.iter().find(|i| i.number == number) {
                if summary.state_closed && is_before_approval(intake) {
                    to_close.push(intake.id);
                }
                continue;
            }
            let candidate = IssueCandidate {
                labels: &summary.labels,
                open: !summary.state_closed,
                confidential: summary.confidential,
            };
            if let Err(skip) = entry.screen(&candidate) {
                tracing::debug!(repo = %repo.full_name, number, reason = skip.as_str(), "intake.issue.skipped");
                continue;
            }
            let known = signal_cursors
                .iter()
                .find(|c| c.external_id == summary.external_id);
            if known.is_some_and(|c| c.updated_at >= summary.updated_at) {
                continue;
            }
            let item_ref = TrackerItemRef {
                integration_id: repo.integration_id.clone(),
                container_id: repo.full_name.clone(),
                external_id: summary.external_id.clone(),
            };
            let signals = self
                .ports
                .tracker
                .item_signals(&item_ref, known.map_or(since, |c| c.through))
                .await?;
            let fresh: Vec<&TrackerSignal> = signals.iter().filter(|s| is_new(s, known)).collect();
            let trigger = self
                .trigger_of(
                    &Sighting {
                        entry: &entry,
                        repo: &repo,
                        number,
                        summary,
                        since,
                        first_sight: known.is_none(),
                    },
                    &fresh,
                    &mut writers,
                )
                .await?;
            batch.tracker_signal_cursors.push(next_cursor(
                &repo.integration_id,
                &repo.full_name,
                summary,
                &fresh,
                known,
                since,
            ));
            match trigger {
                Trigger::Denied => report.denied += 1,
                Trigger::Nothing => {}
                Trigger::Asked { cause: why, actor } => {
                    if open >= entry.max_open {
                        self.push_limit_comment(
                            &mut batch,
                            &project,
                            repo_id,
                            number,
                            entry.max_open,
                            &cause,
                        );
                        tracing::info!(repo = %repo.full_name, number, "intake.issue.limit_reached");
                        continue;
                    }
                    self.accept_issue(
                        &mut batch,
                        &entry,
                        &project,
                        Incoming {
                            repo_id,
                            number,
                            summary,
                            cause: why,
                            actor,
                        },
                        &cause,
                    )?;
                    open += 1;
                    report.accepted += 1;
                }
            }
        }
        to_close.extend(
            self.unlisted_closed(&repo, &live, &listing.items, started)
                .await?,
        );
        batch.tracker_scan_cursors.push(TrackerScanCursorRow {
            project_id,
            integration_id: repo.integration_id.clone(),
            container_id: repo.full_name.clone(),
            through: listing.resume_from.unwrap_or(started),
        });
        self.commit(&batch)?;
        let (_, mirror_denied) = self
            .poll_open_decision_mirrors(
                project_id,
                &repo.integration_id,
                &repo.full_name,
                &[],
                &mut writers,
                &cause,
            )
            .await?;
        report.denied += mirror_denied;
        let seen: BTreeSet<IssueIntakeId> = to_close.into_iter().collect();
        for id in seen {
            match self
                .retire_issue_intake(id, Input::IssueClosed, "issue closed", &cause)
                .await
            {
                Ok(()) => report.closed += 1,
                Err(EngineError::Rejected(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }

    async fn unlisted_closed(
        &self,
        repo: &RepoRef,
        live: &[IssueIntake],
        listed: &[TrackerItemSummary],
        now: Timestamp,
    ) -> Result<Vec<IssueIntakeId>> {
        let pending: Vec<&IssueIntake> = live
            .iter()
            .filter(|i| {
                let external_id = i.number.to_string();
                is_before_approval(i) && !listed.iter().any(|s| s.external_id == external_id)
            })
            .collect();
        if pending.is_empty() {
            return Ok(Vec::new());
        }
        let bucket = usize::try_from(now.0.div_euclid(self.cfg.loop_cfg.poll_interval_ms.max(1)))
            .unwrap_or(0);
        let mut closed = Vec::new();
        for offset in 0..RECHECK_PER_SCAN.min(pending.len()) {
            let intake = pending[(bucket + offset) % pending.len()];
            let item = TrackerItemRef {
                integration_id: repo.integration_id.clone(),
                container_id: repo.full_name.clone(),
                external_id: intake.number.to_string(),
            };
            match self.ports.tracker.get_item(&item).await {
                Ok(found) if found.summary.state_closed => closed.push(intake.id),
                Ok(_) => {}
                Err(e) if e.code == ERR_TRACKER_ITEM_NOT_FOUND || e.code == "issue_not_found" => {
                    closed.push(intake.id);
                }
                Err(e) if e.retryable => return Err(e.into()),
                Err(_) => {}
            }
        }
        Ok(closed)
    }

    pub(crate) fn reconcile_issue_intakes(&self, cause: &Cause) -> Result<usize> {
        let live = self.store.read(rows::live_issue_intakes)?;
        let mut changed = 0;
        for intake in live {
            changed += self.reconcile_intake(&intake, cause)?;
        }
        Ok(changed)
    }

    fn reconcile_intake(&self, intake: &IssueIntake, cause: &Cause) -> Result<usize> {
        let input = match intake.state {
            IssueIntakeState::Drafting => self.drafting_input(intake)?,
            IssueIntakeState::AwaitingApproval => self.approval_input(intake)?,
            IssueIntakeState::Approved | IssueIntakeState::InProgress => {
                self.progress_input(intake, cause)?
            }
            _ => None,
        };
        let Some(input) = input else {
            return Ok(0);
        };
        let _guard = self.locked()?;
        let Some(fresh) = self.store.read(|c| rows::load_issue_intake(c, intake.id))? else {
            return Ok(0);
        };
        if fresh.state != intake.state {
            return Ok(0);
        }
        let mut batch = Batch::new(self.now());
        match self.issue_step(&mut batch, Some(&fresh), input, cause) {
            Ok(_) => {}
            Err(EngineError::Rejected(_)) => return Ok(0),
            Err(e) => return Err(e),
        }
        self.commit(&batch)?;
        Ok(1)
    }

    fn drafting_input(&self, intake: &IssueIntake) -> Result<Option<Input>> {
        let Some(draft_id) = intake.draft_id else {
            return Ok(None);
        };
        let Some(outcome) = self.store.read(|c| rows::draft_outcome(c, draft_id))? else {
            return Ok(None);
        };
        use saka_core::vocab::SpecDraftState as D;
        Ok(match (outcome.state, outcome.spec_id) {
            (D::Succeeded, Some(spec_id)) => {
                let ready = self
                    .store
                    .read(|c| read::load_spec(c, spec_id))?
                    .is_some_and(|s| matches!(s.state, SpecState::Ready | SpecState::Approved));
                ready.then_some(Input::SpecReady { spec_id })
            }
            (D::Failed, _) => Some(Input::Fail {
                code: "draft_failed".into(),
                params: json!({ "draft_failure": outcome.failure.map(|f| f.code) }),
            }),
            (D::Cancelled, _) => Some(Input::Fail {
                code: "draft_cancelled".into(),
                params: json!({}),
            }),
            _ => None,
        })
    }

    fn approval_input(&self, intake: &IssueIntake) -> Result<Option<Input>> {
        let Some(spec_id) = intake.spec_id else {
            return Ok(None);
        };
        let state = self
            .store
            .read(|c| read::load_spec(c, spec_id))?
            .map(|s| s.state);
        Ok(match state {
            Some(SpecState::Approved | SpecState::Shipped) => Some(Input::Approved),
            Some(SpecState::Withdrawn) => Some(Input::Dismiss {
                reason: Some("spec withdrawn".into()),
            }),
            _ => None,
        })
    }

    fn progress_input(&self, intake: &IssueIntake, cause: &Cause) -> Result<Option<Input>> {
        let Some(spec_id) = intake.spec_id else {
            return Ok(None);
        };
        let (spec, tasks) = self.store.read(|c| {
            Ok((
                read::load_spec(c, spec_id)?,
                read::load_tasks(c, TaskSet::Spec(spec_id), &self.cfg.workflow_policy)?,
            ))
        })?;
        if let Some(url) = tasks
            .iter()
            .filter(|t| t.item.state != WorkItemState::Superseded)
            .filter_map(|t| {
                t.change_request
                    .as_ref()
                    .map(|cr| (t.item.step_index, cr.url.clone()))
            })
            .min_by_key(|(step, _)| *step)
            .map(|(_, url)| url)
            && !self.comment_job_exists(intake, "pull_request_opened")?
        {
            let mut batch = Batch::new(self.now());
            self.push_comment(
                &mut batch,
                intake,
                saka_core::issue_text::CommentEvent::PullRequestOpened,
                "pull_request_opened",
                Some(saka_core::issue_text::CommentFacts {
                    pull_request_url: Some(url),
                    ..saka_core::issue_text::CommentFacts::default()
                }),
                cause,
            )?;
            self.commit(&batch)?;
        }
        if spec.as_ref().is_some_and(|s| s.state == SpecState::Shipped) {
            return Ok(Some(Input::Shipped));
        }
        let started = tasks.iter().any(|t| {
            !matches!(
                t.item.state,
                WorkItemState::Queued | WorkItemState::AwaitingStart | WorkItemState::Superseded
            )
        });
        Ok((intake.state == IssueIntakeState::Approved && started).then_some(Input::TaskStarted))
    }
}

fn is_before_approval(intake: &IssueIntake) -> bool {
    matches!(
        intake.state,
        IssueIntakeState::Accepted
            | IssueIntakeState::Drafting
            | IssueIntakeState::AwaitingApproval
            | IssueIntakeState::Failed
    )
}

fn next_cursor(
    integration_id: &str,
    container_id: &str,
    summary: &TrackerItemSummary,
    fresh: &[&TrackerSignal],
    known: Option<&TrackerSignalCursorRow>,
    since: Timestamp,
) -> TrackerSignalCursorRow {
    let through = fresh
        .iter()
        .map(|s| s.at)
        .max()
        .into_iter()
        .chain(known.map(|c| c.through))
        .max()
        .unwrap_or(since);
    let mut seen_ids: BTreeSet<String> = fresh
        .iter()
        .filter(|s| s.at == through)
        .map(|s| s.id.clone())
        .collect();
    if let Some(c) = known.filter(|c| c.through == through) {
        seen_ids.extend(c.seen_ids.iter().cloned());
    }
    TrackerSignalCursorRow {
        integration_id: integration_id.to_string(),
        container_id: container_id.to_string(),
        external_id: summary.external_id.clone(),
        updated_at: summary.updated_at,
        through,
        seen_ids: seen_ids.into_iter().collect(),
    }
}
