use std::collections::{BTreeMap, BTreeSet};

use saka_core::decision_mirror::parse_decision_reply;
use saka_core::external;
use saka_core::ids::{IssueIntakeId, ProjectId};
use saka_core::job::{Job, JobKind};
use saka_core::rejection::Rejection;
use saka_core::time::Timestamp;
use saka_core::tracker_intake::{TrackerInput, TrackerIntake};
use saka_core::tracker_text::clean_reply_note;
use saka_core::vocab::{
    DecisionState, SpecDraftState, SpecState, Stage, TrackerCause, TrackerIntakeState,
    TrackerTrigger, WorkItemState,
};
use saka_core::workflow::{IssueCandidate, TrackerEntry};
use saka_ports::{
    ERR_TRACKER_ITEM_NOT_FOUND, TrackerItemRef, TrackerItemSummary, TrackerListQuery,
    TrackerSignal, TrackerSignalKind,
};
use saka_store::issue_intake as legacy_rows;
use saka_store::tracker_intake as rows;
use saka_store::{Batch, TaskSet, TrackerScanCursorRow, TrackerSignalCursorRow, read};
use serde_json::json;

use crate::tracker_intake::{IncomingTrackerItem, item_ref_of};
use crate::worker::{Effect, Execution, internal};
use crate::{Cause, Engine, EngineError, Result};

const SCAN_ACTOR: &str = "system:tracker_scan";
const OVERLAP_MS: i64 = 60_000;
const RECHECK_PER_SCAN: usize = 3;
const MAX_LIST_PAGES: usize = 10;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackerScanReport {
    pub listed: usize,
    pub accepted: usize,
    pub denied: usize,
    pub closed: usize,
    pub decisions_answered: usize,
}

fn is_new(signal: &TrackerSignal, cursor: Option<&TrackerSignalCursorRow>) -> bool {
    match cursor {
        None => true,
        Some(c) => {
            signal.at > c.through || (signal.at == c.through && !c.seen_ids.contains(&signal.id))
        }
    }
}

enum TriggerResult {
    Asked { cause: TrackerCause, actor: String },
    Denied,
    Nothing,
}

impl Engine {
    fn tracker_provider(&self, integration_id: &str) -> String {
        self.cfg
            .trackers
            .iter()
            .find(|t| t.id == integration_id)
            .map(|t| t.provider.clone())
            .or_else(|| {
                self.cfg
                    .integrations
                    .iter()
                    .find(|i| i.id == integration_id)
                    .map(|i| i.provider.clone())
            })
            .unwrap_or_else(|| integration_id.to_string())
    }

    fn tracker_poll_period_ms(&self, integration_id: &str) -> i64 {
        self.cfg
            .trackers
            .iter()
            .find(|t| t.id == integration_id)
            .map(|t| t.poll_interval_ms)
            .filter(|ms| *ms > 0)
            .unwrap_or(self.cfg.loop_cfg.poll_interval_ms)
    }

    fn integration_allowed_actors(&self, integration_id: &str) -> &[String] {
        self.cfg
            .trackers
            .iter()
            .find(|t| t.id == integration_id)
            .map(|t| t.allowed_actors.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn tracker_scan_jobs(&self, now: Timestamp) -> Result<Vec<(ProjectId, Job)>> {
        let projects = self.store.read(|c| {
            let ids = saka_store::list::active_project_ids(c)?;
            ids.into_iter()
                .filter_map(|id| read::load_project(c, id).transpose())
                .collect::<std::result::Result<Vec<_>, _>>()
        })?;
        let mut jobs = Vec::new();
        for p in projects {
            let Some(entry) = p.workflow.tracker.as_ref() else {
                continue;
            };
            let period = self.tracker_poll_period_ms(&entry.integration_id).max(1);
            let job = Job::new(
                JobKind::TrackerScan,
                format!(
                    "{}:{}:{}:{}",
                    p.id,
                    entry.integration_id,
                    entry.container_id,
                    now.0.div_euclid(period)
                ),
                json!({ "project_id": p.id }),
                now,
            );
            jobs.push((p.id, job));
        }
        Ok(jobs)
    }

    pub(crate) fn schedule_tracker_scans(
        &self,
        batch: &mut Batch,
        integration_id: &str,
        container_id: Option<&str>,
        row_id: uuid::Uuid,
        cause: &Cause,
    ) -> Result<u32> {
        let now = self.now();
        let projects = self.store.read(|c| {
            let ids = saka_store::list::active_project_ids(c)?;
            ids.into_iter()
                .filter_map(|id| read::load_project(c, id).transpose())
                .collect::<std::result::Result<Vec<_>, _>>()
        })?;
        let mut scheduled = 0;
        for p in projects {
            let Some(entry) = p.workflow.tracker.as_ref() else {
                continue;
            };
            if entry.integration_id != integration_id {
                continue;
            }
            if let Some(cid) = container_id
                && entry.container_id != cid
            {
                continue;
            }
            let job = Job::new(
                JobKind::TrackerScan,
                format!("{}:{integration_id}:hook:{row_id}", p.id),
                json!({ "project_id": p.id }),
                now,
            );
            self.push_job(batch, job, Some(p.id), cause);
            scheduled += 1;
        }
        Ok(scheduled)
    }

    pub(crate) async fn tracker_scan_job(&self, job: &saka_store::ClaimedJob) -> Execution {
        let project: ProjectId = crate::worker::field(&job.payload, "project_id")?;
        match self.scan_tracker(project).await {
            Ok(_) | Err(EngineError::Rejected(_)) => Ok(Effect::Nothing),
            Err(EngineError::Port(e)) => Err(e),
            Err(e) => Err(internal(e)),
        }
    }

    async fn tracker_actor_authorized(
        &self,
        integration_id: &str,
        container_id: &str,
        project_allowed: &[String],
        actor: &str,
        writers: &mut BTreeMap<String, bool>,
    ) -> Result<bool> {
        if actor.is_empty() {
            return Ok(false);
        }
        let integration_allowed = self.integration_allowed_actors(integration_id);
        if !integration_allowed.is_empty()
            && !integration_allowed
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(actor))
        {
            return Ok(false);
        }
        if !project_allowed.is_empty()
            && !project_allowed
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(actor))
        {
            return Ok(false);
        }
        if let Some(known) = writers.get(actor) {
            return Ok(*known);
        }
        let writes = self
            .ports
            .tracker
            .can_write(integration_id, container_id, actor)
            .await?;
        writers.insert(actor.to_string(), writes);
        Ok(writes)
    }

    fn log_tracker_denied(
        &self,
        integration_id: &str,
        container_id: &str,
        external_id: &str,
        actor: &str,
    ) {
        self.counters.issue_denied();
        tracing::info!(
            integration_id,
            container_id,
            external_id,
            actor,
            "intake.tracker.denied"
        );
    }

    async fn tracker_trigger_of(
        &self,
        entry: &TrackerEntry,
        summary: &TrackerItemSummary,
        fresh: &[&TrackerSignal],
        first_sight: bool,
        writers: &mut BTreeMap<String, bool>,
    ) -> Result<TriggerResult> {
        let mut denied = false;
        for signal in fresh {
            let matched = match (entry.trigger, &signal.kind) {
                (TrackerTrigger::State, TrackerSignalKind::StateChanged { to, .. })
                    if entry.is_trigger_state(to) =>
                {
                    Some(TrackerCause::State)
                }
                (TrackerTrigger::Label, TrackerSignalKind::Labeled { name })
                    if entry.is_trigger_label(name) =>
                {
                    Some(TrackerCause::Label)
                }
                (
                    TrackerTrigger::Label | TrackerTrigger::Comment,
                    TrackerSignalKind::Comment { body },
                ) if external::asks_intake(body) => Some(TrackerCause::Comment),
                _ => None,
            };
            let Some(cause) = matched else {
                continue;
            };
            if self
                .tracker_actor_authorized(
                    &entry.integration_id,
                    &entry.container_id,
                    &entry.allowed_actors,
                    &signal.actor,
                    writers,
                )
                .await?
            {
                return Ok(TriggerResult::Asked {
                    cause,
                    actor: signal.actor.clone(),
                });
            }
            denied = true;
            self.log_tracker_denied(
                &entry.integration_id,
                &entry.container_id,
                &summary.external_id,
                &signal.actor,
            );
        }
        if entry.trigger == TrackerTrigger::State
            && first_sight
            && entry.is_trigger_state(&summary.state_name)
        {
            if self
                .tracker_actor_authorized(
                    &entry.integration_id,
                    &entry.container_id,
                    &entry.allowed_actors,
                    &summary.author,
                    writers,
                )
                .await?
            {
                return Ok(TriggerResult::Asked {
                    cause: TrackerCause::State,
                    actor: summary.author.clone(),
                });
            }
            denied = true;
            self.log_tracker_denied(
                &entry.integration_id,
                &entry.container_id,
                &summary.external_id,
                &summary.author,
            );
        }
        Ok(if denied {
            TriggerResult::Denied
        } else {
            TriggerResult::Nothing
        })
    }

    pub async fn scan_tracker(&self, project_id: ProjectId) -> Result<TrackerScanReport> {
        let started = self.now();
        let project = self.require_active_project(project_id)?;
        let Some(entry) = project.workflow.tracker.clone() else {
            return Ok(TrackerScanReport::default());
        };
        let (cursor, signal_cursors, live, open_count) = self.store.read(|c| {
            Ok((
                rows::scan_cursor(c, project_id, &entry.integration_id, &entry.container_id)?,
                legacy_rows::tracker_signal_cursors(c, &entry.integration_id, &entry.container_id)?,
                rows::live_of_container(c, project_id, &entry.integration_id, &entry.container_id)?,
                rows::open_count(c, project_id)?,
            ))
        })?;
        let floor = cursor.unwrap_or_else(|| started.plus_ms(-OVERLAP_MS));
        let since = floor.plus_ms(-OVERLAP_MS);
        let state_names = if entry.trigger == TrackerTrigger::State {
            entry.trigger_state.clone().into_iter().collect()
        } else {
            Vec::new()
        };
        let mut all_listed = Vec::new();
        let mut next_cursor: Option<String> = None;
        let mut resume_from: Option<Timestamp> = None;
        for _ in 0..MAX_LIST_PAGES {
            let query = TrackerListQuery {
                updated_since: since,
                labels: entry.labels.clone(),
                state_names: state_names.clone(),
                cursor: next_cursor.clone(),
            };
            let listing = self
                .ports
                .tracker
                .list_items(&entry.integration_id, &entry.container_id, &query)
                .await?;
            all_listed.extend(listing.items);
            resume_from = listing.resume_from;
            if listing.next_cursor.is_none() || listing.next_cursor == next_cursor {
                break;
            }
            next_cursor = listing.next_cursor;
        }
        let cause = self.cause(SCAN_ACTOR);
        let provider = self.tracker_provider(&entry.integration_id);
        let mut report = TrackerScanReport {
            listed: all_listed.len(),
            ..TrackerScanReport::default()
        };
        let mut batch = Batch::new(started);
        let mut writers: BTreeMap<String, bool> = BTreeMap::new();
        let mut open = open_count;
        let mut to_close: Vec<IssueIntakeId> = Vec::new();
        let repo_id = self
            .store
            .read(|c| read::repo_by_name(c, &entry.integration_id, &entry.container_id))?
            .map(|r| r.id);

        for summary in &all_listed {
            if let Some(intake) = live.iter().find(|i| i.external_id == summary.external_id) {
                if summary.state_closed && intake.is_before_approval() {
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
                tracing::debug!(
                    integration_id = %entry.integration_id,
                    external_id = %summary.external_id,
                    reason = skip.as_str(),
                    "intake.tracker.skipped"
                );
                continue;
            }
            let known = signal_cursors
                .iter()
                .find(|c| c.external_id == summary.external_id);
            if known.is_some_and(|c| c.updated_at >= summary.updated_at) {
                continue;
            }
            let item_ref = TrackerItemRef {
                integration_id: entry.integration_id.clone(),
                container_id: entry.container_id.clone(),
                external_id: summary.external_id.clone(),
            };
            let signals = self
                .ports
                .tracker
                .item_signals(&item_ref, known.map_or(since, |c| c.through))
                .await?;
            let fresh: Vec<&TrackerSignal> = signals.iter().filter(|s| is_new(s, known)).collect();
            let trigger = self
                .tracker_trigger_of(&entry, summary, &fresh, known.is_none(), &mut writers)
                .await?;
            batch.tracker_signal_cursors.push(next_signal_cursor(
                &entry.integration_id,
                &entry.container_id,
                &summary.external_id,
                summary.updated_at,
                &fresh,
                known,
                since,
            ));
            match trigger {
                TriggerResult::Denied => report.denied += 1,
                TriggerResult::Nothing => {}
                TriggerResult::Asked { cause: why, actor } => {
                    if open >= entry.max_open {
                        self.push_tracker_limit_comment(
                            &mut batch,
                            &project,
                            &item_ref,
                            entry.max_open,
                            &cause,
                        );
                        tracing::info!(
                            integration_id = %entry.integration_id,
                            external_id = %summary.external_id,
                            "intake.tracker.limit_reached"
                        );
                        continue;
                    }
                    self.accept_tracker_item(
                        &mut batch,
                        &entry,
                        &project,
                        IncomingTrackerItem {
                            integration_id: &entry.integration_id,
                            provider: &provider,
                            container_id: &entry.container_id,
                            repo_id,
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
            self.unlisted_closed_tracker(&live, &all_listed, started)
                .await?,
        );
        batch.tracker_scan_cursors.push(TrackerScanCursorRow {
            project_id,
            integration_id: entry.integration_id.clone(),
            container_id: entry.container_id.clone(),
            through: resume_from.unwrap_or(started),
        });
        self.commit(&batch)?;

        let (answered, mirror_denied) = self
            .poll_open_decision_mirrors(
                project_id,
                &entry.integration_id,
                &entry.container_id,
                &entry.allowed_actors,
                &mut writers,
                &cause,
            )
            .await?;
        report.decisions_answered += answered;
        report.denied += mirror_denied;

        let seen: BTreeSet<IssueIntakeId> = to_close.into_iter().collect();
        for id in seen {
            match self
                .retire_tracker_intake(id, TrackerInput::ItemClosed, "tracker item closed", &cause)
                .await
            {
                Ok(()) => report.closed += 1,
                Err(EngineError::Rejected(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }

    pub(crate) async fn poll_open_decision_mirrors(
        &self,
        project_id: ProjectId,
        integration_id: &str,
        container_id: &str,
        project_allowed: &[String],
        writers: &mut BTreeMap<String, bool>,
        cause: &Cause,
    ) -> Result<(usize, usize)> {
        let with_mirrors = self.store.read(|c| {
            rows::live_intakes_with_open_mirrors(c, project_id, integration_id, container_id)
        })?;
        if with_mirrors.is_empty() {
            return Ok((0, 0));
        }
        let redactor = self.project_redactor(project_id)?;
        let mut answered = 0usize;
        let mut denied = 0usize;
        let mut cursor_batch = Batch::new(self.now());

        for intake in with_mirrors {
            let (mirrors, known) = self.store.read(|c| {
                Ok((
                    rows::open_decision_mirrors(c, intake.id)?,
                    rows::signal_cursor(
                        c,
                        &intake.integration_id,
                        &intake.container_id,
                        &intake.external_id,
                    )?,
                ))
            })?;
            if mirrors.is_empty() {
                continue;
            }
            let posted_ids: BTreeSet<&str> = mirrors
                .iter()
                .filter_map(|m| m.posted_comment_id.as_deref())
                .collect();
            let earliest_since = known
                .as_ref()
                .map(|c| c.through)
                .or_else(|| mirrors.iter().filter_map(|m| m.posted_at).min())
                .unwrap_or(intake.created_at);
            let item_ref = item_ref_of(&intake);
            let signals = self
                .ports
                .tracker
                .item_signals(&item_ref, earliest_since)
                .await?;
            let fresh: Vec<&TrackerSignal> = signals
                .iter()
                .filter(|s| is_new(s, known.as_ref()))
                .collect();
            let mut answered_tokens: BTreeSet<String> = BTreeSet::new();

            for signal in &fresh {
                let TrackerSignalKind::Comment { body } = &signal.kind else {
                    continue;
                };
                if posted_ids.contains(signal.id.as_str()) {
                    continue;
                }
                let Some(parsed) = parse_decision_reply(body) else {
                    continue;
                };
                if answered_tokens.contains(&parsed.token) {
                    continue;
                }
                let Some(mirror) = mirrors.iter().find(|m| m.token == parsed.token) else {
                    continue;
                };
                if !self
                    .tracker_actor_authorized(
                        integration_id,
                        container_id,
                        project_allowed,
                        &signal.actor,
                        writers,
                    )
                    .await?
                {
                    denied += 1;
                    self.log_tracker_denied(
                        integration_id,
                        container_id,
                        &intake.external_id,
                        &signal.actor,
                    );
                    continue;
                }
                let decision = self
                    .store
                    .read(|c| saka_store::list::load_decision(c, mirror.decision_id))?
                    .map(|(d, _)| d);
                let Some(decision) = decision else {
                    continue;
                };
                if decision.state != DecisionState::Asked {
                    answered_tokens.insert(parsed.token);
                    continue;
                }
                let option_index = parsed.option_index();
                if (option_index as usize) >= decision.options.len() {
                    continue;
                }
                let cleaned_note = parsed
                    .note
                    .as_deref()
                    .and_then(|raw| clean_reply_note(raw, &redactor));
                let tracker_actor = format!("tracker:{integration_id}:{}", signal.actor);
                match self.answer_decision_from_tracker(
                    mirror.decision_id,
                    Some(option_index),
                    cleaned_note,
                    &tracker_actor,
                    signal.id.clone(),
                    cause,
                ) {
                    Ok(_) => {
                        answered += 1;
                        answered_tokens.insert(parsed.token);
                    }
                    Err(EngineError::Rejected(Rejection::DecisionAlreadyAnswered)) => {
                        answered_tokens.insert(parsed.token);
                    }
                    Err(e) => return Err(e),
                }
            }

            if !fresh.is_empty() {
                let updated_at = fresh
                    .iter()
                    .map(|s| s.at)
                    .max()
                    .unwrap_or_else(|| self.now());
                cursor_batch.tracker_signal_cursors.push(next_signal_cursor(
                    &intake.integration_id,
                    &intake.container_id,
                    &intake.external_id,
                    updated_at,
                    &fresh,
                    known.as_ref(),
                    earliest_since,
                ));
            }
        }

        if !cursor_batch.tracker_signal_cursors.is_empty() {
            self.commit(&cursor_batch)?;
        }
        Ok((answered, denied))
    }

    async fn unlisted_closed_tracker(
        &self,
        live: &[TrackerIntake],
        listed: &[TrackerItemSummary],
        now: Timestamp,
    ) -> Result<Vec<IssueIntakeId>> {
        let pending: Vec<&TrackerIntake> = live
            .iter()
            .filter(|i| {
                i.is_before_approval() && !listed.iter().any(|s| s.external_id == i.external_id)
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
            let item = item_ref_of(intake);
            match self.ports.tracker.get_item(&item).await {
                Ok(found) if found.summary.state_closed => closed.push(intake.id),
                Ok(_) => {}
                Err(e) if e.code == ERR_TRACKER_ITEM_NOT_FOUND => closed.push(intake.id),
                Err(e) if e.retryable => return Err(e.into()),
                Err(_) => {}
            }
        }
        Ok(closed)
    }

    pub(crate) fn reconcile_tracker_intakes(&self, cause: &Cause) -> Result<usize> {
        let live = self.store.read(rows::live_all)?;
        let mut changed = 0;
        for intake in live {
            let is_tracker_managed = intake.repo_id.is_none()
                || self
                    .store
                    .read(|c| read::load_project(c, intake.project_id))?
                    .is_some_and(|p| p.workflow.tracker.is_some());
            if !is_tracker_managed && intake.state != TrackerIntakeState::AwaitingDecision {
                continue;
            }
            changed += self.reconcile_tracker_intake(&intake, cause)?;
        }
        Ok(changed)
    }

    fn reconcile_tracker_intake(&self, intake: &TrackerIntake, cause: &Cause) -> Result<usize> {
        let input = match intake.state {
            TrackerIntakeState::Drafting => self.tracker_drafting_input(intake)?,
            TrackerIntakeState::AwaitingDecision => self.tracker_decision_input(intake)?,
            TrackerIntakeState::AwaitingApproval => self.tracker_approval_input(intake)?,
            TrackerIntakeState::Approved
            | TrackerIntakeState::InProgress
            | TrackerIntakeState::InReview => self.tracker_progress_input(intake, cause)?,
            _ => None,
        };
        let Some(input) = input else {
            return Ok(0);
        };
        let _guard = self.locked()?;
        let Some(fresh) = self.store.read(|c| rows::load(c, intake.id))? else {
            return Ok(0);
        };
        if fresh.state != intake.state {
            return Ok(0);
        }
        let linked_spec = match &input {
            TrackerInput::SpecReady { spec_id } => Some(*spec_id),
            _ => None,
        };
        let mut batch = Batch::new(self.now());
        match self.tracker_step(&mut batch, Some(&fresh), input, cause) {
            Ok(_) => {}
            Err(EngineError::Rejected(_)) => return Ok(0),
            Err(e) => return Err(e),
        }
        if let Some(spec_id) = linked_spec
            && let Some(spec) = self.store.read(|c| read::load_spec(c, spec_id))?
        {
            batch.specs.push(spec);
        }
        self.commit(&batch)?;
        Ok(1)
    }

    fn tracker_drafting_input(&self, intake: &TrackerIntake) -> Result<Option<TrackerInput>> {
        let Some(draft_id) = intake.draft_id else {
            return Ok(None);
        };
        let Some(outcome) = self
            .store
            .read(|c| legacy_rows::draft_outcome(c, draft_id))?
        else {
            return Ok(None);
        };
        Ok(match (outcome.state, outcome.spec_id) {
            (SpecDraftState::Succeeded, Some(spec_id)) => {
                let ready = self
                    .store
                    .read(|c| read::load_spec(c, spec_id))?
                    .is_some_and(|s| matches!(s.state, SpecState::Ready | SpecState::Approved));
                ready.then_some(TrackerInput::SpecReady { spec_id })
            }
            (SpecDraftState::Failed, _) => Some(TrackerInput::Fail {
                code: "draft_failed".into(),
                params: json!({ "draft_failure": outcome.failure.map(|f| f.code) }),
            }),
            (SpecDraftState::Cancelled, _) => Some(TrackerInput::Fail {
                code: "draft_cancelled".into(),
                params: json!({}),
            }),
            _ => None,
        })
    }

    fn tracker_decision_input(&self, intake: &TrackerIntake) -> Result<Option<TrackerInput>> {
        let open_mirrors = self
            .store
            .read(|c| rows::open_decision_mirrors(c, intake.id))?;
        let mut still_asked = false;
        let now = self.now();
        let mut closed_mirrors = Vec::new();
        for mut mirror in open_mirrors {
            let state = self
                .store
                .read(|c| saka_store::list::load_decision(c, mirror.decision_id))?
                .map(|(d, _)| d.state);
            match state {
                Some(DecisionState::Asked) => still_asked = true,
                Some(DecisionState::Expired) => {
                    mirror.answered_at = Some(now);
                    mirror.reply_actor = Some("system:expired".into());
                    closed_mirrors.push(mirror);
                }
                _ => {
                    mirror.answered_at = Some(now);
                    closed_mirrors.push(mirror);
                }
            }
        }
        if !closed_mirrors.is_empty() {
            let mut batch = Batch::new(now);
            batch.tracker_decision_mirrors = closed_mirrors;
            self.commit(&batch)?;
        }
        if still_asked {
            return Ok(None);
        }
        let spec_approved = match intake.spec_id {
            Some(spec_id) => self
                .store
                .read(|c| read::load_spec(c, spec_id))?
                .is_some_and(|s| matches!(s.state, SpecState::Approved | SpecState::Shipped)),
            None => false,
        };
        Ok(Some(TrackerInput::DecisionResolved { spec_approved }))
    }

    fn tracker_approval_input(&self, intake: &TrackerIntake) -> Result<Option<TrackerInput>> {
        let Some(spec_id) = intake.spec_id else {
            return Ok(None);
        };
        let state = self
            .store
            .read(|c| read::load_spec(c, spec_id))?
            .map(|s| s.state);
        Ok(match state {
            Some(SpecState::Approved | SpecState::Shipped) => Some(TrackerInput::Approved),
            Some(SpecState::Withdrawn) => Some(TrackerInput::Dismiss {
                reason: Some("spec withdrawn".into()),
            }),
            _ => None,
        })
    }

    fn tracker_progress_input(
        &self,
        intake: &TrackerIntake,
        cause: &Cause,
    ) -> Result<Option<TrackerInput>> {
        let Some(spec_id) = intake.spec_id else {
            return Ok(None);
        };
        let (spec, tasks) = self.store.read(|c| {
            Ok((
                read::load_spec(c, spec_id)?,
                read::load_tasks(c, TaskSet::Spec(spec_id), &self.cfg.workflow_policy)?,
            ))
        })?;
        let caps = self.ports.tracker.capabilities(&intake.integration_id);
        let can_attach_link = caps.is_some_and(|c| c.external_links);
        for task in tasks
            .iter()
            .filter(|t| t.item.state != WorkItemState::Superseded)
        {
            if let Some(cr) = task.change_request.as_ref() {
                if can_attach_link {
                    let probe = Job::new(
                        JobKind::TrackerAttachLink,
                        format!("{}:{}", intake.id, cr.url),
                        json!({}),
                        self.now(),
                    );
                    let exists = self
                        .store
                        .read(|c| legacy_rows::job_exists(c, &probe.idempotency_key))?;
                    if !exists {
                        let mut batch = Batch::new(self.now());
                        self.push_tracker_attach_link(
                            &mut batch,
                            intake,
                            &format!("PR #{} ({})", cr.number, task.item.task_key),
                            &cr.url,
                            cause,
                        );
                        self.commit(&batch)?;
                    }
                }
                if !self.tracker_comment_job_exists(intake, "pull_request_opened")? {
                    let mut batch = Batch::new(self.now());
                    self.push_tracker_status_comment(
                        &mut batch,
                        intake,
                        saka_core::issue_text::CommentEvent::PullRequestOpened,
                        "pull_request_opened",
                        Some(saka_core::issue_text::CommentFacts {
                            pull_request_url: Some(cr.url.clone()),
                            ..saka_core::issue_text::CommentFacts::default()
                        }),
                        cause,
                    )?;
                    self.commit(&batch)?;
                }
            }
        }
        if spec.as_ref().is_some_and(|s| s.state == SpecState::Shipped) {
            return Ok(Some(TrackerInput::Shipped));
        }
        let started = tasks.iter().any(|t| {
            !matches!(
                t.item.state,
                WorkItemState::Queued | WorkItemState::AwaitingStart | WorkItemState::Superseded
            )
        });
        if intake.state == TrackerIntakeState::Approved && started {
            return Ok(Some(TrackerInput::TaskStarted));
        }
        let live_tasks: Vec<_> = tasks
            .iter()
            .filter(|t| !t.item.state.is_terminal())
            .collect();
        let any_fix = live_tasks
            .iter()
            .any(|t| t.stage_run.as_ref().is_some_and(|r| r.stage == Stage::Fix));
        let any_review = live_tasks.iter().any(|t| {
            t.stage_run
                .as_ref()
                .is_some_and(|r| r.stage == Stage::Review)
        });
        if intake.state == TrackerIntakeState::InReview && any_fix {
            return Ok(Some(TrackerInput::FixStarted));
        }
        if intake.state == TrackerIntakeState::InProgress && any_review && !any_fix {
            return Ok(Some(TrackerInput::ReviewStarted));
        }
        Ok(None)
    }
}

fn next_signal_cursor(
    integration_id: &str,
    container_id: &str,
    external_id: &str,
    updated_at: Timestamp,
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
        external_id: external_id.to_string(),
        updated_at,
        through,
        seen_ids: seen_ids.into_iter().collect(),
    }
}
