use saka_core::Ctx;
use saka_core::decision::{DecisionOption, Question};
use saka_core::decision_mirror::format_decision_comment;
use saka_core::event::Event;
use saka_core::ids::{DecisionRequestId, IssueIntakeId, ProjectId, RepoId, SpecId};
use saka_core::issue_text::{CommentEvent, CommentFacts};
use saka_core::job::{Job, JobKind};
use saka_core::model::Project;
use saka_core::rejection::Rejection;
use saka_core::tracker_intake::{
    self, NewTrackerIntake, TrackerDecisionMirror, TrackerInput, TrackerIntake,
};
use saka_core::tracker_text::{
    TrackerItemFacts, architect_idea, clean_body, clean_title, quick_description,
};
use saka_core::vocab::{
    IssueClosedBy, IssueLane, SpecOrigin, SpecState, TrackerCause, TrackerIntakeState,
    WorkItemState, WorkKind,
};
use saka_core::workflow::TrackerEntry;
use saka_ports::{
    ERR_TRACKER_ITEM_NOT_FOUND, ExternalLink, IdsSource, TrackerCloseOutcome, TrackerItem,
    TrackerItemRef, TrackerItemSummary,
};
use saka_spec::{Locale, QuickSpec, quick_slug};
use saka_store::list::Page;
use saka_store::tracker_intake as rows;
use saka_store::{Batch, ClaimedJob, TaskSet, read};
use serde_json::{Value, json};

use crate::action::{Action, Produced};
use crate::issue_intake::{Incoming, IssueDraftView, IssueRepoView, IssueSpecView, failure_of};
use crate::quick::QuickRequest;
use crate::views::{Paged, paged, probe};
use crate::worker::{Effect, Execution, field, internal};
use crate::{Cause, Engine, EngineError, NewSpecDraft, Result};

const TRACKER_CLOSE_DELAY_MS: i64 = 60_000;
const SYSTEM_ACTOR: &str = "system:tracker_intake";
const UNTITLED: &str = "(untitled)";
const URL_MAX: usize = 2048;
const AUTHOR_MAX: usize = 255;
const SLUG_MAX: usize = 63;
const EXTERNAL_ID_MAX: usize = 128;
const DISMISS_SPEC: &str = "tracker intake dismissed";
const CLOSED_SPEC: &str = "tracker item closed";

fn tracker_spec_path(project: &Project, kind: WorkKind, title: &str, display_key: &str) -> String {
    let key_slug: String = display_key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .map(|c| c.to_ascii_lowercase())
        .take(20)
        .collect();
    let key_slug = key_slug.trim_matches('-');
    let suffix = if key_slug.is_empty() {
        "-item".to_string()
    } else {
        format!("-{key_slug}")
    };
    let base = quick_slug(kind, title).unwrap_or_else(|| match kind {
        WorkKind::Feature => "item".to_string(),
        other => format!("{}-item", other.as_str().replace('_', "-")),
    });
    let room = SLUG_MAX.saturating_sub(suffix.len());
    let kept: String = base.chars().take(room).collect();
    let slug = format!("{}{suffix}", kept.trim_end_matches('-'));
    match project.project_path.as_str() {
        "." => format!("specs/{slug}.md"),
        folder => format!("{folder}/specs/{slug}.md"),
    }
}

fn spec_slug_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name).to_string()
}

pub(crate) fn item_ref_of(intake: &TrackerIntake) -> TrackerItemRef {
    TrackerItemRef {
        integration_id: intake.integration_id.clone(),
        container_id: intake.container_id.clone(),
        external_id: intake.external_id.clone(),
    }
}

pub(crate) struct IncomingTrackerItem<'a> {
    pub integration_id: &'a str,
    pub provider: &'a str,
    pub container_id: &'a str,
    pub repo_id: Option<RepoId>,
    pub summary: &'a TrackerItemSummary,
    pub cause: TrackerCause,
    pub actor: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackerIntakeView {
    pub intake: TrackerIntake,
    pub repo: Option<IssueRepoView>,
    pub spec: Option<IssueSpecView>,
    pub draft: Option<IssueDraftView>,
    pub decision_mirrors: Vec<TrackerDecisionMirror>,
}

#[derive(Debug, Clone, Copy)]
pub struct CreateTrackerIntake<'a> {
    pub integration_id: Option<&'a str>,
    pub container_id: Option<&'a str>,
    pub external_id: &'a str,
}

fn tracker_view_of(
    project: &Project,
    intake: TrackerIntake,
    links: rows::TrackerIntakeLinks,
) -> TrackerIntakeView {
    let repo = links.repo.map(|repo| IssueRepoView {
        id: repo.id,
        name: project
            .repos
            .iter()
            .find(|r| r.repo_id == repo.id)
            .map_or_else(|| repo.full_name.clone(), |r| r.name.clone()),
        full_name: repo.full_name,
    });
    let spec = links.spec.map(|s| IssueSpecView {
        id: s.id,
        path: s.path,
        state: s.state,
    });
    let draft = intake
        .draft_id
        .zip(links.draft)
        .map(|(id, state)| IssueDraftView { id, state });
    TrackerIntakeView {
        intake,
        repo,
        spec,
        draft,
        decision_mirrors: links.decision_mirrors,
    }
}

impl Engine {
    pub fn tracker_intakes_of_project(&self, project_id: ProjectId) -> Result<Vec<TrackerIntake>> {
        Ok(self.store.read(|c| rows::of_project(c, project_id))?)
    }

    pub fn tracker_intake(&self, id: IssueIntakeId) -> Result<Option<TrackerIntake>> {
        Ok(self.store.read(|c| rows::load(c, id))?)
    }

    pub fn tracker_intakes(
        &self,
        project: ProjectId,
        states: &[String],
        integration_id: Option<&str>,
        page: &Page,
    ) -> Result<Paged<TrackerIntakeView>> {
        let (project, found) = self.store.read(|c| {
            let Some(project) = read::load_project(c, project)? else {
                return Ok((None, Vec::new()));
            };
            let found = rows::tracker_intakes(c, project.id, states, integration_id, &probe(page))?;
            Ok((Some(project), found))
        })?;
        let project = project.ok_or(Rejection::NotFound)?;
        let found = paged(found, page, |(_, key)| *key);
        let next = found.next;
        let items = self.store.read(|c| {
            found
                .items
                .into_iter()
                .map(|(intake, _)| {
                    let links = rows::tracker_intake_links(c, &intake)?;
                    Ok(tracker_view_of(&project, intake, links))
                })
                .collect::<saka_store::Result<Vec<_>>>()
        })?;
        Ok(Paged { items, next })
    }

    pub fn tracker_intake_view(&self, id: IssueIntakeId) -> Result<TrackerIntakeView> {
        self.store
            .read(|c| {
                let Some(intake) = rows::load(c, id)? else {
                    return Ok(None);
                };
                let Some(project) = read::load_project(c, intake.project_id)? else {
                    return Ok(None);
                };
                let links = rows::tracker_intake_links(c, &intake)?;
                Ok(Some(tracker_view_of(&project, intake, links)))
            })?
            .ok_or(EngineError::Rejected(Rejection::NotFound))
    }

    fn finish_tracker_action(
        &self,
        id: IssueIntakeId,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<TrackerIntakeView> {
        let view = self.tracker_intake_view(id)?;
        if let Some(action) = action {
            let reply = (action.respond)(Produced::TrackerIntake(&view));
            let mut batch = Batch::new(self.now());
            batch.action =
                Some(action.record(self, cause, Some(view.intake.project_id), Some(id.0), reply));
            self.commit(&batch)?;
        }
        Ok(view)
    }

    fn tracker_provider_name(&self, integration_id: &str) -> String {
        if let Some(t) = self.cfg.trackers.iter().find(|t| t.id == integration_id) {
            return t.provider.clone();
        }
        if let Some(i) = self
            .cfg
            .integrations
            .iter()
            .find(|i| i.id == integration_id)
        {
            return i.provider.clone();
        }
        "tracker".into()
    }

    fn check_tracker_dismiss(&self, intake: &TrackerIntake) -> Result<()> {
        let mut ids = IdsSource(&*self.ports.ids);
        let mut ctx = Ctx {
            now: self.now(),
            ids: &mut ids,
        };
        tracker_intake::decide(
            Some(intake),
            TrackerInput::Dismiss { reason: None },
            &mut ctx,
        )?;
        Ok(())
    }

    pub async fn create_tracker_intake_with(
        &self,
        project_id: ProjectId,
        req: CreateTrackerIntake<'_>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<TrackerIntakeView> {
        let external_id = req.external_id.trim();
        if external_id.is_empty()
            || external_id.chars().count() > EXTERNAL_ID_MAX
            || external_id.chars().any(char::is_control)
        {
            return Err(crate::register::invalid("external_id", "invalid"));
        }
        let project = self.require_active_project(project_id)?;
        if let Some(entry) = project.workflow.tracker.clone() {
            if let Some(given) = req.integration_id
                && given != entry.integration_id
            {
                return Err(crate::register::invalid("integration_id", "unknown"));
            }
            if let Some(given) = req.container_id
                && given != entry.container_id
            {
                return Err(crate::register::invalid("container_id", "unknown"));
            }
            let item_ref = TrackerItemRef {
                integration_id: entry.integration_id.clone(),
                container_id: entry.container_id.clone(),
                external_id: external_id.to_string(),
            };
            let item = self.ports.tracker.get_item(&item_ref).await.map_err(|e| {
                match e.code.as_str() {
                    ERR_TRACKER_ITEM_NOT_FOUND | "issue_not_found" => {
                        EngineError::Rejected(Rejection::IssueNotFound)
                    }
                    "issue_is_change_request" => {
                        crate::register::invalid("external_id", "is_change_request")
                    }
                    _ => EngineError::Port(e),
                }
            })?;
            if item.summary.state_closed {
                return Err(crate::register::invalid("external_id", "closed"));
            }
            let provider = self.tracker_provider_name(&entry.integration_id);
            let repo_id = self
                .store
                .read(|c| read::repo_by_name(c, &entry.integration_id, &entry.container_id))?
                .map(|r| r.id);
            let id = {
                let _guard = self.locked()?;
                if let Some(live) = self.store.read(|c| {
                    rows::live_for_item(c, &entry.integration_id, &entry.container_id, external_id)
                })? {
                    return Err(Rejection::IntakeActive { intake_id: live.id }.into());
                }
                let mut batch = Batch::new(self.now());
                let created = self.accept_tracker_item(
                    &mut batch,
                    &entry,
                    &project,
                    IncomingTrackerItem {
                        integration_id: &entry.integration_id,
                        provider: &provider,
                        container_id: &entry.container_id,
                        repo_id,
                        summary: &item.summary,
                        cause: TrackerCause::Operator,
                        actor: cause.actor.clone(),
                    },
                    cause,
                )?;
                self.commit(&batch)?;
                created.id
            };
            return self.finish_tracker_action(id, cause, action);
        }

        let Some(entry) = project.workflow.issue.clone() else {
            return Err(Rejection::EntryPointDisabled { entry: "tracker" }.into());
        };
        let number: u64 = external_id
            .strip_prefix('#')
            .unwrap_or(external_id)
            .parse()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or_else(|| crate::register::invalid("external_id", "invalid"))?;
        let binding = match (req.container_id, project.repos.as_slice()) {
            (Some(name), repos) => {
                let mut matched = repos.iter().find(|r| r.name == name);
                if matched.is_none() {
                    for binding in repos {
                        if let Ok(repo) = self.repo_ref_stored(binding.repo_id)
                            && repo.full_name == name
                        {
                            matched = Some(binding);
                            break;
                        }
                    }
                }
                matched.ok_or_else(|| crate::register::invalid("container_id", "unknown"))?
            }
            (None, [only]) => only,
            (None, _) => return Err(crate::register::invalid("container_id", "required")),
        };
        let repo = self.repo_ref_stored(binding.repo_id)?;
        if let Some(given) = req.integration_id
            && given != repo.integration_id
        {
            return Err(crate::register::invalid("integration_id", "unknown"));
        }
        let item_ref = TrackerItemRef {
            integration_id: repo.integration_id.clone(),
            container_id: repo.full_name.clone(),
            external_id: number.to_string(),
        };
        let issue =
            self.ports
                .tracker
                .get_item(&item_ref)
                .await
                .map_err(|e| match e.code.as_str() {
                    ERR_TRACKER_ITEM_NOT_FOUND | "issue_not_found" => {
                        EngineError::Rejected(Rejection::IssueNotFound)
                    }
                    "issue_is_change_request" => {
                        crate::register::invalid("external_id", "is_change_request")
                    }
                    _ => EngineError::Port(e),
                })?;
        if issue.summary.state_closed {
            return Err(crate::register::invalid("external_id", "closed"));
        }
        let id = {
            let _guard = self.locked()?;
            if let Some(live) = self.store.read(|c| {
                rows::live_for_item(
                    c,
                    &repo.integration_id,
                    &repo.full_name,
                    &number.to_string(),
                )
            })? {
                return Err(Rejection::IntakeActive { intake_id: live.id }.into());
            }
            let mut batch = Batch::new(self.now());
            let created = self.accept_issue(
                &mut batch,
                &entry,
                &project,
                Incoming {
                    repo_id: binding.repo_id,
                    number,
                    summary: &issue.summary,
                    cause: saka_core::vocab::IssueCause::Operator,
                    actor: cause.actor.clone(),
                },
                cause,
            )?;
            self.commit(&batch)?;
            created.id
        };
        self.finish_tracker_action(id, cause, action)
    }

    pub async fn dismiss_tracker_intake_with(
        &self,
        id: IssueIntakeId,
        reason: Option<String>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<TrackerIntakeView> {
        let reason = match reason.map(|r| r.trim().to_string()) {
            Some(r) if r.is_empty() => None,
            Some(r) if r.chars().count() > saka_core::issue_text::MAX_REASON_CHARS => {
                return Err(crate::register::invalid("reason", "too_long"));
            }
            other => other,
        };
        let intake = self
            .store
            .read(|c| rows::load(c, id))?
            .ok_or(Rejection::NotFound)?;
        let project = self.require_active_project(intake.project_id)?;
        if intake.repo_id.is_some() && project.workflow.tracker.is_none() {
            self.dismiss_issue_intake_with(id, reason, cause, None)
                .await?;
            return self.finish_tracker_action(id, cause, action);
        }
        self.check_tracker_dismiss(&intake)?;
        self.retire_tracker_intake(id, TrackerInput::Dismiss { reason }, DISMISS_SPEC, cause)
            .await?;
        self.finish_tracker_action(id, cause, action)
    }

    pub fn retry_tracker_intake_with(
        &self,
        id: IssueIntakeId,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<TrackerIntakeView> {
        let before = self
            .store
            .read(|c| rows::load(c, id))?
            .ok_or(Rejection::NotFound)?;
        let project = self.require_active_project(before.project_id)?;
        if before.repo_id.is_some() && project.workflow.tracker.is_none() {
            self.retry_issue_intake_with(id, cause, None)?;
            return self.finish_tracker_action(id, cause, action);
        }
        if let Some(draft_id) = before.draft_id.filter(|_| {
            before.state == TrackerIntakeState::Failed
                && before.retries < saka_core::tracker_intake::MANUAL_RETRY_LIMIT
        }) {
            match self.cancel_spec_draft(draft_id, "tracker intake retried", cause, None) {
                Ok(_) | Err(EngineError::Rejected(_)) => {}
                Err(e) => return Err(e),
            }
        }
        let _guard = self.locked()?;
        let intake = self
            .store
            .read(|c| rows::load(c, id))?
            .ok_or(Rejection::NotFound)?;
        let mut batch = Batch::new(self.now());
        self.tracker_step(&mut batch, Some(&intake), TrackerInput::Retry, cause)?;
        self.commit(&batch)?;
        drop(_guard);
        self.finish_tracker_action(id, cause, action)
    }

    pub(crate) fn sync_tracker_for_task_events(
        &self,
        batch: &mut Batch,
        task: &saka_core::model::Task,
        events: &[Event],
        cause: &Cause,
    ) -> Result<()> {
        let Some(spec_id) = task.item.spec_id else {
            return Ok(());
        };
        let Some(mut intake) = self.store.read(|c| rows::of_spec(c, spec_id))? else {
            return Ok(());
        };
        if !intake.is_live() {
            return Ok(());
        }
        let managed = intake.repo_id.is_none()
            || self
                .store
                .read(|c| read::load_project(c, intake.project_id))?
                .is_some_and(|p| p.workflow.tracker.is_some());
        if !managed {
            return Ok(());
        }
        for event in events {
            let inputs: &[TrackerInput] = match event {
                Event::WorkItemAdmitted { .. }
                | Event::StageRunCreated {
                    stage: saka_core::vocab::Stage::Dev,
                    ..
                } => match intake.state {
                    TrackerIntakeState::AwaitingApproval => {
                        &[TrackerInput::Approved, TrackerInput::TaskStarted]
                    }
                    TrackerIntakeState::Approved => &[TrackerInput::TaskStarted],
                    _ => &[],
                },
                Event::StageRunCreated {
                    stage: saka_core::vocab::Stage::Review,
                    ..
                } if intake.state == TrackerIntakeState::InProgress => {
                    &[TrackerInput::ReviewStarted]
                }
                Event::StageRunCreated {
                    stage: saka_core::vocab::Stage::Fix,
                    ..
                } if intake.state == TrackerIntakeState::InReview => &[TrackerInput::FixStarted],
                _ => &[],
            };
            for input in inputs {
                if let Ok(updated) = self.tracker_step(batch, Some(&intake), input.clone(), cause) {
                    intake = updated;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn tracker_step(
        &self,
        batch: &mut Batch,
        current: Option<&TrackerIntake>,
        input: TrackerInput,
        cause: &Cause,
    ) -> Result<TrackerIntake> {
        let now = self.now();
        let mut ids = IdsSource(&*self.ports.ids);
        let mut ctx = Ctx { now, ids: &mut ids };
        let events = tracker_intake::decide(current, input, &mut ctx)?;
        let after = tracker_intake::evolve_all(current.cloned(), &events, now)
            .ok_or_else(|| EngineError::Internal("tracker intake dropped by its events".into()))?;
        let mut recorded_ids = Vec::with_capacity(events.len());
        for event in &events {
            let event_id = self.push_event(batch, event, Some(after.project_id), cause, now);
            recorded_ids.push(event_id);
            tracing::info!(
                intake_id = %after.id,
                state = after.state.as_str(),
                event = %event.kind(),
                "intake.tracker.step"
            );
        }
        self.tracker_effects(batch, &after, &events, &recorded_ids, cause)?;
        batch.tracker_intakes.retain(|i| i.id != after.id);
        batch.tracker_intakes.push(after.clone());
        Ok(after)
    }

    fn tracker_effects(
        &self,
        batch: &mut Batch,
        after: &TrackerIntake,
        events: &[Event],
        event_ids: &[uuid::Uuid],
        cause: &Cause,
    ) -> Result<()> {
        for (event, event_id) in events.iter().zip(event_ids.iter()) {
            match event {
                Event::TrackerIntakeAccepted {
                    lane,
                    kind,
                    cause: why,
                    ..
                } => {
                    self.counters
                        .issue_intake(lane.as_str(), kind.as_str(), why.as_str());
                    self.push_tracker_status_comment(
                        batch,
                        after,
                        CommentEvent::Accepted,
                        "accepted",
                        None,
                        cause,
                    )?;
                    self.push_tracker_render(batch, after, 0, cause);
                }
                Event::TrackerIntakeRetried { retries, .. } => {
                    self.push_tracker_render(batch, after, *retries, cause);
                }
                Event::TrackerIntakeStateChanged { to, .. } => {
                    self.maybe_push_tracker_state_sync(batch, after, *to, *event_id, cause)?;
                    let (comment, key) = match to {
                        TrackerIntakeState::AwaitingApproval => {
                            (CommentEvent::AwaitingApproval, "awaiting_approval")
                        }
                        TrackerIntakeState::Approved => (CommentEvent::Approved, "approved"),
                        TrackerIntakeState::Done => {
                            let facts = CommentFacts {
                                base_branch: self.tracker_delivery_branch(after)?,
                                ..CommentFacts::default()
                            };
                            self.push_tracker_status_comment(
                                batch,
                                after,
                                CommentEvent::Done,
                                "done",
                                Some(facts),
                                cause,
                            )?;
                            self.push_tracker_close(batch, after, cause);
                            continue;
                        }
                        _ => continue,
                    };
                    self.push_tracker_status_comment(batch, after, comment, key, None, cause)?;
                }
                Event::TrackerIntakeDismissed { reason, .. } => {
                    self.push_tracker_status_comment(
                        batch,
                        after,
                        CommentEvent::Dismissed,
                        "dismissed",
                        Some(CommentFacts {
                            reason: reason.clone(),
                            ..CommentFacts::default()
                        }),
                        cause,
                    )?;
                }
                Event::TrackerIntakeFailed { code, .. } => {
                    let key = format!("failed:{}", after.retries);
                    self.push_tracker_status_comment(
                        batch,
                        after,
                        CommentEvent::Failed,
                        &key,
                        Some(CommentFacts {
                            failure_code: Some(code.clone()),
                            ..CommentFacts::default()
                        }),
                        cause,
                    )?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn maybe_push_tracker_state_sync(
        &self,
        batch: &mut Batch,
        intake: &TrackerIntake,
        to: TrackerIntakeState,
        event_id: uuid::Uuid,
        cause: &Cause,
    ) -> Result<()> {
        let caps = self.ports.tracker.capabilities(&intake.integration_id);
        if !caps.is_some_and(|c| c.state_sync) {
            return Ok(());
        }
        let Some(project) = self
            .store
            .read(|c| read::load_project(c, intake.project_id))?
        else {
            return Ok(());
        };
        let Some(entry) = project.workflow.tracker.as_ref() else {
            return Ok(());
        };
        let Some(target_state) = entry.mapped_state(to) else {
            return Ok(());
        };
        let base_key = format!("{}:{}", intake.id, to.as_str());
        let probe = Job::new(JobKind::TrackerSyncState, &base_key, json!({}), self.now());
        let already_exists = batch
            .jobs
            .iter()
            .any(|j| j.job.idempotency_key == probe.idempotency_key)
            || self
                .store
                .read(|c| saka_store::issue_intake::job_exists(c, &probe.idempotency_key))?;
        let key = if already_exists {
            format!("{base_key}:{event_id}")
        } else {
            base_key
        };
        let job = Job::new(
            JobKind::TrackerSyncState,
            key,
            json!({
                "intake_id": intake.id,
                "saka_state": to,
                "target_state": target_state,
            }),
            self.now(),
        );
        self.push_job(batch, job, Some(intake.project_id), cause);
        Ok(())
    }

    fn tracker_delivery_branch(&self, intake: &TrackerIntake) -> Result<Option<String>> {
        let project = self
            .store
            .read(|c| read::load_project(c, intake.project_id))?;
        Ok(project.map(|p| {
            intake
                .repo_id
                .and_then(|repo_id| p.repos.iter().find(|r| r.repo_id == repo_id))
                .map_or(p.base_branch.clone(), |r| r.base_branch.clone())
        }))
    }

    fn push_tracker_close(&self, batch: &mut Batch, intake: &TrackerIntake, cause: &Cause) {
        let job = Job::new(
            JobKind::TrackerClose,
            format!("{}:close", intake.id),
            json!({ "intake_id": intake.id }),
            self.now().plus_ms(TRACKER_CLOSE_DELAY_MS),
        );
        self.push_job(batch, job, Some(intake.project_id), cause);
    }

    fn push_tracker_render(
        &self,
        batch: &mut Batch,
        intake: &TrackerIntake,
        attempt: u32,
        cause: &Cause,
    ) {
        let job = Job::new(
            JobKind::TrackerRender,
            format!("{}:{attempt}", intake.id),
            json!({ "intake_id": intake.id }),
            self.now(),
        );
        self.push_job(batch, job, Some(intake.project_id), cause);
    }

    fn tracker_comment_facts(
        &self,
        intake: &TrackerIntake,
        extra: Option<CommentFacts>,
    ) -> Result<CommentFacts> {
        let mut facts = extra.unwrap_or_default();
        facts.lane = Some(intake.lane);
        facts.kind = Some(intake.kind);
        if let Some(spec_id) = intake.spec_id {
            let (spec, tasks) = self.store.read(|c| {
                Ok((
                    read::load_spec(c, spec_id)?,
                    read::load_tasks(c, TaskSet::Spec(spec_id), &self.cfg.workflow_policy)?,
                ))
            })?;
            facts.spec_path = spec.map(|s| s.path);
            facts.task_key = tasks
                .iter()
                .filter(|t| t.item.state != WorkItemState::Superseded)
                .min_by_key(|t| t.item.step_index)
                .map(|t| t.item.task_key.clone());
        }
        Ok(facts)
    }

    pub(crate) fn tracker_comment_job_exists(
        &self,
        intake: &TrackerIntake,
        key: &str,
    ) -> Result<bool> {
        let probe = Job::new(
            JobKind::TrackerComment,
            format!("{}:{key}", intake.id),
            json!({}),
            self.now(),
        );
        Ok(self
            .store
            .read(|c| saka_store::issue_intake::job_exists(c, &probe.idempotency_key))?)
    }

    pub(crate) fn push_tracker_status_comment(
        &self,
        batch: &mut Batch,
        intake: &TrackerIntake,
        event: CommentEvent,
        key: &str,
        extra: Option<CommentFacts>,
        cause: &Cause,
    ) -> Result<()> {
        let facts = self.tracker_comment_facts(intake, extra)?;
        let job = Job::new(
            JobKind::TrackerComment,
            format!("{}:{key}", intake.id),
            json!({
                "comment_kind": "status",
                "intake_id": intake.id,
                "integration_id": intake.integration_id,
                "container_id": intake.container_id,
                "external_id": intake.external_id,
                "event": event,
                "key": key,
                "facts": facts,
            }),
            self.now(),
        );
        self.push_job(batch, job, Some(intake.project_id), cause);
        Ok(())
    }

    pub(crate) fn push_tracker_limit_comment(
        &self,
        batch: &mut Batch,
        project: &Project,
        item: &TrackerItemRef,
        max_open: u32,
        cause: &Cause,
    ) {
        let facts = CommentFacts {
            max_open: Some(max_open),
            ..CommentFacts::default()
        };
        let job = Job::new(
            JobKind::TrackerComment,
            format!(
                "limit:{}:{}:{}",
                item.integration_id, item.container_id, item.external_id
            ),
            json!({
                "comment_kind": "status",
                "integration_id": item.integration_id,
                "container_id": item.container_id,
                "external_id": item.external_id,
                "event": CommentEvent::LimitReached,
                "key": "limit_reached",
                "facts": facts,
            }),
            self.now(),
        );
        self.push_job(batch, job, Some(project.id), cause);
    }

    pub(crate) fn push_tracker_decision_comment(
        &self,
        batch: &mut Batch,
        intake: &TrackerIntake,
        decision_id: DecisionRequestId,
        token: &str,
        question: &Question,
        cause: &Cause,
    ) {
        let job = Job::new(
            JobKind::TrackerComment,
            format!("decision:{decision_id}"),
            json!({
                "comment_kind": "decision_ask",
                "intake_id": intake.id,
                "decision_id": decision_id,
                "integration_id": intake.integration_id,
                "container_id": intake.container_id,
                "external_id": intake.external_id,
                "token": token,
                "question": question.question,
                "options": question.options,
                "context": question.context,
            }),
            self.now(),
        );
        self.push_job(batch, job, Some(intake.project_id), cause);
    }

    pub(crate) fn push_tracker_inbox_confirmation(
        &self,
        batch: &mut Batch,
        intake: &TrackerIntake,
        decision_id: DecisionRequestId,
        body: &str,
        cause: &Cause,
    ) {
        let job = Job::new(
            JobKind::TrackerComment,
            format!("decision_confirm:{decision_id}"),
            json!({
                "comment_kind": "decision_confirm",
                "intake_id": intake.id,
                "integration_id": intake.integration_id,
                "container_id": intake.container_id,
                "external_id": intake.external_id,
                "key": format!("decision_confirm:{decision_id}"),
                "body": body,
            }),
            self.now(),
        );
        self.push_job(batch, job, Some(intake.project_id), cause);
    }

    pub(crate) fn push_tracker_attach_link(
        &self,
        batch: &mut Batch,
        intake: &TrackerIntake,
        title: &str,
        url: &str,
        cause: &Cause,
    ) {
        let job = Job::new(
            JobKind::TrackerAttachLink,
            format!("{}:{url}", intake.id),
            json!({
                "intake_id": intake.id,
                "title": title,
                "url": url,
            }),
            self.now(),
        );
        self.push_job(batch, job, Some(intake.project_id), cause);
    }

    fn project_is_removed(&self, project_id: ProjectId) -> Result<bool> {
        Ok(self
            .store
            .read(|c| read::load_project(c, project_id))?
            .is_none_or(|p| p.is_removed()))
    }

    pub(crate) fn accept_tracker_item(
        &self,
        batch: &mut Batch,
        entry: &TrackerEntry,
        project: &Project,
        incoming: IncomingTrackerItem<'_>,
        cause: &Cause,
    ) -> Result<TrackerIntake> {
        let summary = incoming.summary;
        let kind = entry.kind_for(&summary.labels);
        let lane = entry.lane_for(kind);
        let redactor = self.project_redactor(project.id)?;
        let title = clean_title(&redactor.text(&summary.title));
        let author: String = if summary.author.is_empty() {
            "unknown".into()
        } else {
            summary.author.chars().take(AUTHOR_MAX).collect()
        };
        let new = NewTrackerIntake {
            project_id: project.id,
            integration_id: incoming.integration_id.to_string(),
            provider: incoming.provider.to_string(),
            container_id: incoming.container_id.to_string(),
            external_id: summary.external_id.clone(),
            display_key: summary.display_key.clone(),
            repo_id: incoming.repo_id,
            url: summary.url.chars().take(URL_MAX).collect(),
            title: title.clone().unwrap_or_else(|| UNTITLED.to_string()),
            author,
            lane,
            kind,
            cause: incoming.cause,
            actor: incoming.actor,
        };
        let accepted = self.tracker_step(batch, None, TrackerInput::Accept(new), cause)?;
        if title.is_none() {
            return self.tracker_step(
                batch,
                Some(&accepted),
                TrackerInput::Fail {
                    code: "issue_title_empty".into(),
                    params: json!({}),
                },
                cause,
            );
        }
        Ok(accepted)
    }

    pub(crate) async fn retire_tracker_intake(
        &self,
        id: IssueIntakeId,
        input: TrackerInput,
        why: &str,
        cause: &Cause,
    ) -> Result<()> {
        let Some(intake) = self.store.read(|c| rows::load(c, id))? else {
            return Err(Rejection::NotFound.into());
        };
        if let Some(spec_id) = intake.spec_id {
            match self.withdraw_spec(spec_id, why, cause) {
                Ok(_) => {}
                Err(EngineError::Rejected(
                    Rejection::SpecAlreadyApproved | Rejection::InvalidState { .. },
                )) => {
                    let current = self.store.read(|c| read::load_spec(c, spec_id))?;
                    if current.is_some_and(|s| {
                        matches!(s.state, SpecState::Approved | SpecState::Shipped)
                    }) {
                        return Err(Rejection::IntakeAlreadyApproved.into());
                    }
                }
                Err(e) => return Err(e),
            }
        }
        if let Some(draft_id) = intake.draft_id {
            match self.cancel_spec_draft(draft_id, why, cause, None) {
                Ok(_) | Err(EngineError::Rejected(_)) => {}
                Err(e) => return Err(e),
            }
        }
        let _guard = self.locked()?;
        let Some(fresh) = self.store.read(|c| rows::load(c, id))? else {
            return Err(Rejection::NotFound.into());
        };
        let mut batch = Batch::new(self.now());
        self.tracker_step(&mut batch, Some(&fresh), input, cause)?;
        self.commit(&batch)?;
        Ok(())
    }

    fn tracker_render_failure(
        &self,
        intake: &TrackerIntake,
        code: String,
        params: Value,
    ) -> Result<Effect> {
        let _guard = self.locked()?;
        let Some(fresh) = self.store.read(|c| rows::load(c, intake.id))? else {
            return Ok(Effect::Skipped);
        };
        let cause = self.cause(SYSTEM_ACTOR);
        let mut batch = Batch::new(self.now());
        match self.tracker_step(
            &mut batch,
            Some(&fresh),
            TrackerInput::Fail { code, params },
            &cause,
        ) {
            Ok(_) => {
                self.commit(&batch)?;
                Ok(Effect::Nothing)
            }
            Err(EngineError::Rejected(_)) => Ok(Effect::Skipped),
            Err(e) => Err(e),
        }
    }

    pub(crate) async fn tracker_render_job(&self, job: &ClaimedJob) -> Execution {
        let id: IssueIntakeId = field(&job.payload, "intake_id")?;
        let Some(intake) = self
            .store
            .read(|c| rows::load(c, id))
            .map_err(|e| internal(e.into()))?
        else {
            return Ok(Effect::Skipped);
        };
        if intake.state != TrackerIntakeState::Accepted {
            return Ok(Effect::Skipped);
        }
        match self.render_tracker_intake(&intake).await {
            Ok(effect) => Ok(effect),
            Err(error) => match failure_of(&error) {
                Some((code, params)) => self
                    .tracker_render_failure(&intake, code, params)
                    .map_err(internal),
                None => match error {
                    EngineError::Port(e) if job.attempts >= job.max_attempts => self
                        .tracker_render_failure(&intake, e.code, e.params)
                        .map_err(internal),
                    EngineError::Port(e) => Err(e),
                    other => Err(internal(other)),
                },
            },
        }
    }

    async fn render_tracker_intake(&self, intake: &TrackerIntake) -> Result<Effect> {
        let project = self
            .store
            .read(|c| read::load_project(c, intake.project_id))?
            .ok_or(Rejection::NotFound)?;
        if project.is_removed() {
            return Ok(Effect::Skipped);
        }
        let entry = project
            .workflow
            .tracker
            .clone()
            .ok_or(Rejection::EntryPointDisabled { entry: "tracker" })?;
        let item_ref = item_ref_of(intake);
        let item = match self.ports.tracker.get_item(&item_ref).await {
            Ok(item) => item,
            Err(e) if e.code == ERR_TRACKER_ITEM_NOT_FOUND => {
                return self.close_tracker_from_job(intake).await;
            }
            Err(e) => return Err(e.into()),
        };
        if item.summary.state_closed {
            return self.close_tracker_from_job(intake).await;
        }
        let redactor = self.project_redactor(project.id)?;
        let Some(title) = clean_title(&redactor.text(&item.summary.title)) else {
            return Err(crate::register::invalid("title", "issue_title_empty"));
        };
        let body = clean_body(&item.body, &redactor);
        let labels: Vec<String> = item
            .summary
            .labels
            .iter()
            .map(|l| redactor.text(l).into_owned())
            .collect();
        match intake.lane {
            IssueLane::Bugfix => {
                self.render_tracker_bugfix(intake, &project, &entry, &item, &title, &body)
                    .await
            }
            IssueLane::Draft => {
                self.render_tracker_draft(intake, &project, &item, &title, &labels, &body)
                    .await
            }
        }
    }

    async fn close_tracker_from_job(&self, intake: &TrackerIntake) -> Result<Effect> {
        let cause = self.cause(SYSTEM_ACTOR);
        self.retire_tracker_intake(intake.id, TrackerInput::ItemClosed, CLOSED_SPEC, &cause)
            .await?;
        Ok(Effect::Nothing)
    }

    async fn render_tracker_bugfix(
        &self,
        intake: &TrackerIntake,
        project: &Project,
        entry: &TrackerEntry,
        item: &TrackerItem,
        title: &str,
        body: &str,
    ) -> Result<Effect> {
        let Some(commands) = &entry.bugfix else {
            return Err(crate::register::invalid("bugfix", "commands_missing"));
        };
        let path = tracker_spec_path(project, intake.kind, title, &intake.display_key);
        let request = QuickRequest {
            spec: QuickSpec {
                kind: intake.kind,
                title: title.to_string(),
                description: quick_description(
                    &item.summary.display_key,
                    &item.summary.url,
                    &item.summary.author,
                    body,
                ),
                done_when: commands.done_when.clone(),
                regression: commands.regression.clone(),
                criteria: Vec::new(),
                locale: Locale::En,
                repo: None,
            },
            path: Some(path.clone()),
            approve: false,
            origin: SpecOrigin::Intake,
        };
        let cause = self.cause(SYSTEM_ACTOR);
        let spec_id = match self
            .quick_spec_with(project.id, request, &cause, None)
            .await
        {
            Ok(view) => view.spec.spec.id,
            Err(EngineError::Rejected(
                Rejection::SpecSlugConflict { .. } | Rejection::FilePathConflict { .. },
            )) => self.existing_tracker_spec(project.id, &path)?,
            Err(e) => return Err(e),
        };
        self.link_ready_tracker_spec(intake.id, spec_id, &cause)?;
        Ok(Effect::Nothing)
    }

    fn existing_tracker_spec(&self, project_id: ProjectId, path: &str) -> Result<SpecId> {
        let slug = spec_slug_of(path);
        let found = self
            .store
            .read(|c| saka_store::list::spec_by_slug(c, project_id, &slug))?;
        match found {
            Some(spec)
                if spec.origin == SpecOrigin::Intake && spec.state != SpecState::Withdrawn =>
            {
                Ok(spec.id)
            }
            _ => Err(Rejection::FilePathConflict {
                path: path.to_string(),
            }
            .into()),
        }
    }

    fn link_ready_tracker_spec(
        &self,
        id: IssueIntakeId,
        spec_id: SpecId,
        cause: &Cause,
    ) -> Result<()> {
        let _guard = self.locked()?;
        let Some(fresh) = self.store.read(|c| rows::load(c, id))? else {
            return Ok(());
        };
        let mut batch = Batch::new(self.now());
        match self.tracker_step(
            &mut batch,
            Some(&fresh),
            TrackerInput::SpecReady { spec_id },
            cause,
        ) {
            Ok(_) => {}
            Err(EngineError::Rejected(_)) => return Ok(()),
            Err(e) => return Err(e),
        }
        if let Some(spec) = self.store.read(|c| read::load_spec(c, spec_id))? {
            batch.specs.push(spec);
        }
        self.commit(&batch)?;
        Ok(())
    }

    async fn render_tracker_draft(
        &self,
        intake: &TrackerIntake,
        project: &Project,
        item: &TrackerItem,
        title: &str,
        labels: &[String],
        body: &str,
    ) -> Result<Effect> {
        let path = tracker_spec_path(project, intake.kind, title, &intake.display_key);
        let idea = architect_idea(
            intake.kind,
            &TrackerItemFacts {
                display_key: &item.summary.display_key,
                title,
                url: &item.summary.url,
                author: &item.summary.author,
                labels,
                body,
            },
        );
        let cause = self.cause(SYSTEM_ACTOR);
        let draft = self
            .create_spec_draft(
                project.id,
                NewSpecDraft {
                    path: Some(path),
                    idea,
                    locale: saka_core::vocab::DraftLocale::En,
                    mode: saka_core::vocab::DraftMode::Draft,
                    target_kind: saka_core::vocab::TargetKind::New,
                    kind: Some(intake.kind),
                    context_paths: Vec::new(),
                    deployment_id: None,
                    incident_id: None,
                },
                &cause,
                None,
            )
            .await?;
        let _guard = self.locked()?;
        let Some(fresh) = self.store.read(|c| rows::load(c, intake.id))? else {
            return Ok(Effect::Skipped);
        };
        let mut batch = Batch::new(self.now());
        match self.tracker_step(
            &mut batch,
            Some(&fresh),
            TrackerInput::DraftStarted {
                draft_id: draft.draft.id,
            },
            &cause,
        ) {
            Ok(_) => self.commit(&batch).map(|_| ())?,
            Err(EngineError::Rejected(_)) => {}
            Err(e) => return Err(e),
        }
        Ok(Effect::Nothing)
    }

    pub(crate) async fn tracker_comment_job(&self, job: &ClaimedJob) -> Execution {
        let p = &job.payload;
        let kind = p
            .get("comment_kind")
            .and_then(Value::as_str)
            .unwrap_or("status");
        let integration_id: String = field(p, "integration_id")?;
        let container_id: String = field(p, "container_id")?;
        let external_id: String = field(p, "external_id")?;
        let item_ref = TrackerItemRef {
            integration_id,
            container_id,
            external_id,
        };
        let intake_id: Option<IssueIntakeId> = p
            .get("intake_id")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        match kind {
            "decision_ask" => self.post_decision_ask_comment(job, &item_ref).await,
            "decision_confirm" => {
                let key: String = field(p, "key")?;
                let body: String = field(p, "body")?;
                self.post_generic_tracker_comment(job, intake_id, &item_ref, &key, &body)
                    .await
            }
            _ => {
                let event: CommentEvent = field(p, "event")?;
                let key: String = field(p, "key")?;
                let mut facts: CommentFacts = field(p, "facts")?;
                facts.public_url = self.cfg.public_url.clone();
                let body = saka_core::issue_text::status_comment(event, &facts);
                self.post_generic_tracker_comment(job, intake_id, &item_ref, &key, &body)
                    .await
            }
        }
    }

    async fn post_decision_ask_comment(
        &self,
        job: &ClaimedJob,
        item_ref: &TrackerItemRef,
    ) -> Execution {
        let p = &job.payload;
        let decision_id: DecisionRequestId = field(p, "decision_id")?;
        let token: String = field(p, "token")?;
        let question: String = field(p, "question")?;
        let options: Vec<DecisionOption> = field(p, "options")?;
        let context: Option<String> = p
            .get("context")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .flatten();
        let Some(mut mirror) = self
            .store
            .read(|c| rows::load_decision_mirror(c, decision_id))
            .map_err(|e| internal(e.into()))?
        else {
            return Ok(Effect::Skipped);
        };
        if mirror.posted_at.is_some() || mirror.answered_at.is_some() {
            return Ok(Effect::Skipped);
        }
        let Some(intake) = self
            .store
            .read(|c| rows::load(c, mirror.intake_id))
            .map_err(|e| internal(e.into()))?
        else {
            return Ok(Effect::Skipped);
        };
        if self
            .project_is_removed(intake.project_id)
            .map_err(internal)?
        {
            return Ok(Effect::Skipped);
        }
        let body = format_decision_comment(
            &token,
            &question,
            &options,
            context.as_deref(),
            self.cfg.public_url.as_deref(),
        );
        match self.ports.tracker.post_comment(item_ref, &body).await {
            Ok(posted) => {
                self.counters.issue_comment("posted");
                let now = self.now();
                let mut batch = Batch::new(now);
                mirror.posted_comment_id = posted.id;
                mirror.posted_at = Some(now);
                batch.tracker_decision_mirrors.push(mirror);
                self.commit(&batch).map_err(internal)?;
                Ok(Effect::Nothing)
            }
            Err(e) if e.retryable && job.attempts < job.max_attempts => Err(e),
            Err(e) => {
                self.counters.issue_comment("failed");
                tracing::warn!(
                    code = %e.code,
                    decision_id = %decision_id,
                    "intake.tracker.decision_comment_failed"
                );
                Ok(Effect::Nothing)
            }
        }
    }

    async fn post_generic_tracker_comment(
        &self,
        job: &ClaimedJob,
        intake_id: Option<IssueIntakeId>,
        item_ref: &TrackerItemRef,
        key: &str,
        body: &str,
    ) -> Execution {
        if let Some(project_id) = job.project_id
            && self.project_is_removed(project_id).map_err(internal)?
        {
            return Ok(Effect::Skipped);
        }
        if let Some(id) = intake_id {
            let Some(intake) = self
                .store
                .read(|c| rows::load(c, id))
                .map_err(|e| internal(e.into()))?
            else {
                return Ok(Effect::Skipped);
            };
            if self
                .project_is_removed(intake.project_id)
                .map_err(internal)?
            {
                return Ok(Effect::Skipped);
            }
            if self
                .store
                .read(|c| rows::comment_posted(c, id, key))
                .map_err(|e| internal(e.into()))?
            {
                return Ok(Effect::Skipped);
            }
        }
        match self.ports.tracker.post_comment(item_ref, body).await {
            Ok(_) => {
                self.counters.issue_comment("posted");
                if let Some(id) = intake_id {
                    let cause = self.cause(SYSTEM_ACTOR);
                    let mut batch = Batch::new(self.now());
                    let recorded = Event::TrackerIntakeCommentPosted {
                        intake_id: id,
                        event: key.to_string(),
                    };
                    let project = self
                        .store
                        .read(|c| rows::load(c, id))
                        .map_err(|e| internal(e.into()))?
                        .map(|i| i.project_id);
                    self.push_event(&mut batch, &recorded, project, &cause, self.now());
                    self.commit(&batch).map_err(internal)?;
                }
                Ok(Effect::Nothing)
            }
            Err(e) if e.retryable && job.attempts < job.max_attempts => Err(e),
            Err(e) => {
                self.counters.issue_comment("failed");
                tracing::warn!(
                    code = %e.code,
                    external_id = %item_ref.external_id,
                    "intake.tracker.comment_failed"
                );
                Ok(Effect::Nothing)
            }
        }
    }

    pub(crate) async fn tracker_sync_state_job(&self, job: &ClaimedJob) -> Execution {
        let p = &job.payload;
        let intake_id: IssueIntakeId = field(p, "intake_id")?;
        let expected_state: TrackerIntakeState = field(p, "saka_state")?;
        let target_state: String = field(p, "target_state")?;
        let Some(intake) = self
            .store
            .read(|c| rows::load(c, intake_id))
            .map_err(|e| internal(e.into()))?
        else {
            return Ok(Effect::Skipped);
        };
        if self
            .project_is_removed(intake.project_id)
            .map_err(internal)?
        {
            return Ok(Effect::Skipped);
        }
        if intake.state != expected_state {
            return Ok(Effect::Skipped);
        }
        if intake.synced_state.as_deref() == Some(target_state.as_str()) {
            return Ok(Effect::Skipped);
        }
        let item_ref = item_ref_of(&intake);
        match self
            .ports
            .tracker
            .transition_state(&item_ref, &target_state)
            .await
        {
            Ok(()) => {
                let _guard = self.locked().map_err(internal)?;
                let Some(fresh) = self
                    .store
                    .read(|c| rows::load(c, intake_id))
                    .map_err(|e| internal(e.into()))?
                else {
                    return Ok(Effect::Skipped);
                };
                if fresh.state != expected_state {
                    return Ok(Effect::Skipped);
                }
                let cause = self.cause(SYSTEM_ACTOR);
                let mut batch = Batch::new(self.now());
                self.tracker_step(
                    &mut batch,
                    Some(&fresh),
                    TrackerInput::StateSynced {
                        synced_state: target_state,
                    },
                    &cause,
                )
                .map_err(internal)?;
                self.commit(&batch).map_err(internal)?;
                Ok(Effect::Nothing)
            }
            Err(e) if e.retryable && job.attempts < job.max_attempts => Err(e),
            Err(e) => {
                tracing::warn!(
                    code = %e.code,
                    intake_id = %intake_id,
                    target_state = %target_state,
                    "intake.tracker.sync_state_failed"
                );
                Ok(Effect::Nothing)
            }
        }
    }

    pub(crate) async fn tracker_attach_link_job(&self, job: &ClaimedJob) -> Execution {
        let p = &job.payload;
        let intake_id: IssueIntakeId = field(p, "intake_id")?;
        let title: String = field(p, "title")?;
        let url: String = field(p, "url")?;
        if self
            .store
            .read(|c| rows::link_attached(c, intake_id, &url))
            .map_err(|e| internal(e.into()))?
        {
            return Ok(Effect::Skipped);
        }
        let Some(intake) = self
            .store
            .read(|c| rows::load(c, intake_id))
            .map_err(|e| internal(e.into()))?
        else {
            return Ok(Effect::Skipped);
        };
        if self
            .project_is_removed(intake.project_id)
            .map_err(internal)?
        {
            return Ok(Effect::Skipped);
        }
        let item_ref = item_ref_of(&intake);
        let link = ExternalLink {
            title,
            url: url.clone(),
        };
        match self.ports.tracker.attach_link(&item_ref, &link).await {
            Ok(()) => {
                let cause = self.cause(SYSTEM_ACTOR);
                let mut batch = Batch::new(self.now());
                let recorded = Event::TrackerIntakeLinkAttached { intake_id, url };
                self.push_event(
                    &mut batch,
                    &recorded,
                    Some(intake.project_id),
                    &cause,
                    self.now(),
                );
                self.commit(&batch).map_err(internal)?;
                Ok(Effect::Nothing)
            }
            Err(e) if e.retryable && job.attempts < job.max_attempts => Err(e),
            Err(e) => {
                tracing::warn!(
                    code = %e.code,
                    intake_id = %intake_id,
                    url = %url,
                    "intake.tracker.attach_link_failed"
                );
                Ok(Effect::Nothing)
            }
        }
    }

    pub(crate) async fn tracker_close_job(&self, job: &ClaimedJob) -> Execution {
        let intake_id: IssueIntakeId = field(&job.payload, "intake_id")?;
        if self
            .store
            .read(|c| rows::item_closed(c, intake_id))
            .map_err(|e| internal(e.into()))?
        {
            return Ok(Effect::Skipped);
        }
        let Some(intake) = self
            .store
            .read(|c| rows::load(c, intake_id))
            .map_err(|e| internal(e.into()))?
        else {
            return Ok(Effect::Skipped);
        };
        if self
            .project_is_removed(intake.project_id)
            .map_err(internal)?
        {
            return Ok(Effect::Skipped);
        }
        let item_ref = item_ref_of(&intake);
        match self.ports.tracker.close_item(&item_ref).await {
            Ok(outcome) => {
                let (by, label) = match outcome {
                    TrackerCloseOutcome::Closed => (IssueClosedBy::Saka, "closed"),
                    TrackerCloseOutcome::AlreadyClosed => {
                        (IssueClosedBy::Provider, "already_closed")
                    }
                };
                self.counters.issue_close(label);
                let cause = self.cause(SYSTEM_ACTOR);
                let mut batch = Batch::new(self.now());
                let recorded = Event::TrackerIntakeItemClosed { intake_id, by };
                self.push_event(
                    &mut batch,
                    &recorded,
                    Some(intake.project_id),
                    &cause,
                    self.now(),
                );
                self.commit(&batch).map_err(internal)?;
                Ok(Effect::Nothing)
            }
            Err(e) if e.retryable && job.attempts < job.max_attempts => Err(e),
            Err(e) => {
                self.counters.issue_close("failed");
                tracing::warn!(
                    code = %e.code,
                    intake_id = %intake_id,
                    "intake.tracker.close_failed"
                );
                Ok(Effect::Nothing)
            }
        }
    }
}
