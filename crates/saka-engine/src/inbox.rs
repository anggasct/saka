use saka_core::event::Event;
use saka_core::hook::{self, InboxRef, NamedRef, SpecRef, TaskRef};
use saka_core::ids::{InboxItemId, ProjectId, UserId};
use saka_core::inbox::{self, Source};
use saka_core::rejection::Rejection;
use saka_core::time::Timestamp;
use saka_core::vocab::{HookEvent, InboxState, InstanceRole};
use saka_store::Batch;
use saka_store::inbox::{
    InboxAssignment, InboxDismissal, InboxFilter, InboxItem, InboxSummary, InboxSync, OpenedItem,
};
use saka_store::list::Page;

use crate::action::{Action, Produced};
use crate::commands::reason;
use crate::views::{Paged, paged, probe};
use crate::{Cause, Engine, EngineError, Result};

const DAY_MS: i64 = 86_400_000;

impl Engine {
    pub(crate) fn inbox_syncs(&self, batch: &Batch) -> Vec<InboxSync> {
        let ceilings = &self.cfg.loop_cfg.autonomy;
        let sources = batch
            .tasks
            .iter()
            .map(Source::Task)
            .chain(batch.drafts.iter().map(Source::Draft))
            .chain(batch.specs.iter().map(Source::Spec))
            .chain(batch.issue_intakes.iter().map(Source::Intake))
            .chain(batch.tracker_intakes.iter().map(Source::TrackerIntake));
        let deployments: Vec<(&saka_core::deploy::Deployment, bool)> = batch
            .deployments
            .iter()
            .map(|d| (d, self.holds_tasks(batch, d)))
            .collect();
        let incidents: Vec<(&saka_core::incident::Incident, bool)> = batch
            .incidents
            .iter()
            .map(|i| {
                let listed = self
                    .incident_source_config(&i.source)
                    .is_none_or(|s| s.opens_inbox_item(i.severity));
                (i, listed)
            })
            .collect();
        let sources = sources
            .chain(
                deployments
                    .iter()
                    .map(|(d, gated)| Source::Deployment(d, *gated)),
            )
            .chain(
                incidents
                    .iter()
                    .map(|(i, listed)| Source::Incident(i, *listed)),
            );
        let mut syncs: Vec<InboxSync> = sources
            .map(|source| {
                let mut desired = inbox::desired(source, ceilings);
                if let Source::Spec(spec) = source {
                    let issue = self.issue_link(batch, spec.id);
                    let tracker = self.tracker_link(batch, spec.id);
                    if issue.is_some() || tracker.is_some() {
                        for item in desired
                            .iter_mut()
                            .filter(|d| d.subject == saka_core::vocab::InboxSubject::Spec)
                        {
                            if let Some(issue) = &issue {
                                item.params["issue"] = issue.clone();
                            }
                            if let Some(tracker) = &tracker {
                                item.params["tracker"] = tracker.clone();
                            }
                        }
                    }
                }
                if let Source::Incident(incident, _) = source {
                    let suspects = self.incident_suspect_count(incident);
                    for item in &mut desired {
                        item.params["suspects"] = serde_json::json!(suspects);
                    }
                }
                InboxSync {
                    scope: inbox::scope(source),
                    desired,
                }
            })
            .collect();
        for d in batch
            .deployments
            .iter()
            .filter(|d| d.state == saka_core::vocab::DeploymentState::Succeeded)
        {
            let older = self
                .store
                .read(|c| saka_store::inbox::open_deployment_items(c, d.project_id, &d.environment))
                .unwrap_or_default();
            syncs.extend(older.into_iter().map(|id| InboxSync {
                scope: inbox::Scope::Deployment(id),
                desired: Vec::new(),
            }));
        }
        syncs
    }

    fn holds_tasks(&self, batch: &Batch, d: &saka_core::deploy::Deployment) -> bool {
        let open = |state| {
            matches!(
                state,
                saka_core::vocab::DeployGateState::Pending
                    | saka_core::vocab::DeployGateState::Failed
            )
        };
        batch
            .deploy_gates
            .iter()
            .any(|g| g.deployment_id == Some(d.id) && open(g.state))
            || self
                .store
                .read(|c| saka_store::deployment::gates_of(c, d.id))
                .is_ok_and(|gates| gates.iter().any(|g| open(g.state)))
    }

    fn issue_link(
        &self,
        batch: &Batch,
        spec_id: saka_core::ids::SpecId,
    ) -> Option<serde_json::Value> {
        let intake = match batch
            .issue_intakes
            .iter()
            .find(|i| i.spec_id == Some(spec_id))
        {
            Some(found) => found.clone(),
            None => self
                .store
                .read(|c| saka_store::issue_intake::issue_intake_of_spec(c, spec_id))
                .ok()
                .flatten()?,
        };
        let repo = self
            .store
            .read(|c| saka_store::read::load_repo(c, intake.repo_id))
            .ok()
            .flatten()?;
        Some(serde_json::json!({
            "url": intake.url,
            "number": intake.number,
            "title": intake.title,
            "repo": repo.full_name,
        }))
    }

    fn tracker_link(
        &self,
        batch: &Batch,
        spec_id: saka_core::ids::SpecId,
    ) -> Option<serde_json::Value> {
        let intake = match batch
            .tracker_intakes
            .iter()
            .find(|i| i.spec_id == Some(spec_id))
        {
            Some(found) => found.clone(),
            None => self
                .store
                .read(|c| saka_store::tracker_intake::of_spec(c, spec_id))
                .ok()
                .flatten()?,
        };
        Some(serde_json::json!({
            "integration_id": intake.integration_id,
            "provider": intake.provider,
            "container_id": intake.container_id,
            "external_id": intake.external_id,
            "display_key": intake.display_key,
            "url": intake.url,
            "title": intake.title,
        }))
    }

    fn incident_ref_of(&self, item: &OpenedItem) -> Option<Box<hook::IncidentRef>> {
        if item.subject != saka_core::vocab::InboxSubject::Incident {
            return None;
        }
        let id = saka_core::ids::IncidentId(item.source_id.parse().ok()?);
        let incident = self
            .store
            .read(|c| saka_store::incident::load(c, id))
            .ok()
            .flatten()?;
        Some(Box::new(hook::IncidentRef {
            source: incident.source,
            severity: incident.severity,
            environment: incident.environment,
            title: incident.title,
            occurrences: incident.occurrences,
        }))
    }

    pub(crate) fn plan_inbox_hooks(&self, opened: &[OpenedItem], now: Timestamp) -> Option<Batch> {
        if !self
            .cfg
            .hooks
            .iter()
            .any(|h| h.on == HookEvent::InboxItemOpened)
        {
            return None;
        }
        let mut extra = Batch::new(now);
        let cause = self.cause("system:inbox");
        for item in opened {
            let loaded = self
                .store
                .read(|c| saka_store::read::load_project(c, item.project_id))
                .ok()
                .flatten();
            let Some(project) = loaded else {
                continue;
            };
            let ctx = hook::inbox_context(
                InboxRef {
                    id: item.id,
                    kind: item.kind,
                    subject: item.subject,
                    incident: self.incident_ref_of(item),
                },
                NamedRef {
                    id: project.id.0,
                    name: project.name.clone(),
                },
                item.work_item_id
                    .zip(item.task_key.clone())
                    .map(|(id, key)| TaskRef { id, key }),
                item.spec_id
                    .zip(item.spec_path.clone())
                    .map(|(id, path)| SpecRef { id, path }),
                now,
            );
            self.queue_hooks(&mut extra, &ctx, &project.hook_skip, item.id.0, &cause, now);
        }
        (!extra.events.is_empty()).then_some(extra)
    }

    pub fn inbox(&self, filter: &InboxFilter, page: &Page) -> Result<Paged<InboxItem>> {
        let rows = self
            .store
            .read(|c| saka_store::inbox::list(c, filter, &probe(page)))?;
        let paged = paged(rows, page, |(_, key)| *key);
        Ok(Paged {
            items: paged.items.into_iter().map(|(item, _)| item).collect(),
            next: paged.next,
        })
    }

    pub fn inbox_item(&self, id: InboxItemId) -> Result<Option<InboxItem>> {
        Ok(self.store.read(|c| saka_store::inbox::load(c, id))?)
    }

    pub fn inbox_summary(&self) -> Result<InboxSummary> {
        self.inbox_summary_for(None)
    }

    pub fn inbox_summary_for(
        &self,
        allowed_projects: Option<&[ProjectId]>,
    ) -> Result<InboxSummary> {
        let now = self.now();
        let day_start = Timestamp(now.0 - now.0.rem_euclid(DAY_MS));
        Ok(self
            .store
            .read(|c| saka_store::inbox::summary_scoped(c, day_start, allowed_projects))?)
    }

    pub fn assign_inbox_item_with(
        &self,
        id: InboxItemId,
        assignee_user_id: Option<UserId>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<InboxItem> {
        let _guard = self.locked()?;
        let now = self.now();
        let mut item = self
            .inbox_item(id)?
            .ok_or(EngineError::Rejected(Rejection::InboxItemNotFound))?;
        if item.state != InboxState::Open {
            return Err(Rejection::InboxItemClosed {
                state: item.state.as_str(),
            }
            .into());
        }
        if let Some(uid) = assignee_user_id {
            let valid = self.store.read(|c| {
                let Some(user) = saka_store::identity::user(c, uid)? else {
                    return Ok(false);
                };
                if user.disabled_at.is_some() {
                    return Ok(false);
                }
                if user.instance_role == InstanceRole::Owner {
                    return Ok(true);
                }
                Ok(saka_store::identity::project_role(c, item.project_id, uid)?.is_some())
            })?;
            if !valid {
                return Err(EngineError::Invalid {
                    field: "assignee_user_id",
                    code: "not_project_member".into(),
                });
            }
        }
        let event = Event::InboxItemAssigned {
            inbox_item_id: id,
            project_id: item.project_id,
            assignee_user_id,
        };
        let mut batch = Batch::new(now);
        self.push_event(&mut batch, &event, Some(item.project_id), cause, now);
        item.assignee_user_id = assignee_user_id;
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Inbox(&item));
            batch.action = Some(a.record(self, cause, Some(item.project_id), Some(id.0), reply));
        }
        batch.inbox_assignments.push(InboxAssignment {
            id,
            assignee_user_id,
        });
        self.commit(&batch)?;
        Ok(item)
    }

    pub fn dismiss_inbox_item_with(
        &self,
        id: InboxItemId,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<InboxItem> {
        let why = reason(why)?;
        let _guard = self.locked()?;
        let now = self.now();
        let mut item = self
            .inbox_item(id)?
            .ok_or(EngineError::Rejected(Rejection::InboxItemNotFound))?;
        if !item.dismissible() {
            return Err(Rejection::InboxItemNotDismissible {
                subject: item.subject.as_str(),
            }
            .into());
        }
        if item.state != InboxState::Open {
            return Err(Rejection::InboxItemClosed {
                state: item.state.as_str(),
            }
            .into());
        }
        let event = Event::InboxItemDismissed {
            inbox_item_id: id,
            project_id: item.project_id,
            subject: item.subject,
            source_id: item.source_id.clone(),
            reason: why,
        };
        let mut batch = Batch::new(now);
        self.push_event(&mut batch, &event, Some(item.project_id), cause, now);
        item.state = InboxState::Dismissed;
        item.closed_at = Some(now);
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Inbox(&item));
            batch.action = Some(a.record(self, cause, Some(item.project_id), Some(id.0), reply));
        }
        batch.inbox_dismissals.push(InboxDismissal { id });
        self.commit(&batch)?;
        Ok(item)
    }
}
