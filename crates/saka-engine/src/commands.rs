use std::collections::BTreeMap;

use saka_core::Ctx;
use saka_core::event::Event;
use saka_core::ids::{
    BlockerId, PermissionRequestId, PermissionRuleId, ProjectId, RepoId, SessionId, SpecId,
    SpecRevisionId, WorkItemId,
};
use saka_core::model::{PermissionRule, Project, ProjectRepo, RunOwner, Task};
use saka_core::rejection::Rejection;
use saka_core::session::SessionInput;
use saka_core::spec::{self, NewRevision};
use saka_core::task::{self, TaskInput};
use saka_core::vocab::{Autonomy, BlockerAction, SpecOrigin, Stage, WorkItemState};
use saka_core::workflow::Workflow;
use saka_core::workspace;
use saka_ports::{IdsSource, RepoRef};
use saka_spec::{LintIssue, PARSER_VERSION, Parsed, content_hash};
use saka_store::{Batch, ContextBlobRow, SpecRevisionRow, TaskSet, list, read};
use serde_json::json;

use crate::action::{Action, Produced};
use crate::context::PinnedContext;
use crate::views::{ProjectView, RevisionInfo, SpecView, step_items};
use crate::{Cause, Engine, EngineError, Extra, Mode, Result, Shows};

const REASON_MAX: usize = 500;
const STEER_MAX: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    Steer { text: String },
    Interrupt,
    Stop { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRepo {
    pub repo_id: Option<RepoId>,
    pub integration_id: String,
    pub provider: String,
    pub full_name: String,
    pub url: String,
    pub default_branch: String,
}

impl NewRepo {
    pub(crate) fn repo_ref(&self) -> RepoRef {
        RepoRef {
            repo_id: self.repo_id.unwrap_or(RepoId(uuid::Uuid::nil())),
            integration_id: self.integration_id.clone(),
            full_name: self.full_name.clone(),
            url: self.url.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBinding {
    pub repo: NewRepo,
    pub name: String,
    pub is_default: bool,
    pub base_branch: String,
    pub path_scope: Vec<String>,
    pub autonomy: Option<Autonomy>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProject {
    pub name: String,
    pub workspace: NewRepo,
    pub project_path: String,
    pub base_branch: String,
    pub config_commit: String,
    pub config_sha256: String,
    pub workflow: Workflow,
    pub hook_skip: Vec<String>,
    pub verify: std::collections::BTreeMap<String, saka_core::environment::VerifySpec>,
    pub bindings: Vec<NewBinding>,
}

#[derive(Debug, Clone, Copy)]
pub struct SpecFile<'a> {
    pub path: &'a str,
    pub source_commit: &'a str,
    pub bytes: &'a [u8],
    pub origin: SpecOrigin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredSpec {
    pub spec_id: SpecId,
    pub revision_id: SpecRevisionId,
    pub lint_ok: bool,
    pub issues: Vec<LintIssue>,
}

pub(crate) fn reason(value: &str) -> Result<String> {
    let trimmed = value.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > REASON_MAX {
        return Err(EngineError::Invalid {
            field: "reason",
            code: "length".into(),
        });
    }
    Ok(trimmed.to_string())
}

impl Engine {
    pub fn register_project(&self, p: &NewProject, cause: &Cause) -> Result<(ProjectId, RepoId)> {
        let view = self.register_project_with(p, cause, None)?;
        Ok((view.project.id, view.project.workspace_repo_id))
    }

    pub(crate) fn bind_repos(
        &self,
        bindings: &[NewBinding],
        extra: Option<&NewRepo>,
        events: &mut Vec<Event>,
    ) -> Result<(Vec<ProjectRepo>, Option<RepoId>)> {
        let mut known: Vec<(String, String, RepoId)> = Vec::new();
        let mut resolve = |r: &NewRepo, events: &mut Vec<Event>| -> Result<RepoId> {
            if let Some((_, _, id)) = known
                .iter()
                .find(|(i, n, _)| *i == r.integration_id && *n == r.full_name)
            {
                return Ok(*id);
            }
            let existing = self
                .store
                .read(|c| read::repo_by_name(c, &r.integration_id, &r.full_name))?;
            let id = match existing {
                Some(repo) => repo.id,
                None => {
                    let id = r.repo_id.unwrap_or_else(|| RepoId(self.new_id()));
                    events.push(Event::RepoRegistered {
                        repo_id: id,
                        integration_id: r.integration_id.clone(),
                        provider: r.provider.clone(),
                        full_name: r.full_name.clone(),
                        url: r.url.clone(),
                        default_branch: r.default_branch.clone(),
                    });
                    id
                }
            };
            known.push((r.integration_id.clone(), r.full_name.clone(), id));
            Ok(id)
        };
        let extra = extra.map(|r| resolve(r, events)).transpose()?;
        let mut repos = Vec::with_capacity(bindings.len());
        for b in bindings {
            repos.push(ProjectRepo {
                repo_id: resolve(&b.repo, events)?,
                name: b.name.clone(),
                is_default: b.is_default,
                base_branch: b.base_branch.clone(),
                path_scope: b.path_scope.clone(),
                autonomy: b.autonomy,
            });
        }
        if !workspace::bindings_hold(&repos) {
            return Err(EngineError::Internal(
                "project config with invalid bindings passed parsing".into(),
            ));
        }
        Ok((repos, extra))
    }

    pub(crate) fn evolve_workspace(
        &self,
        batch: &mut Batch,
        project: Option<Project>,
        events: &[Event],
        project_id: ProjectId,
        cause: &Cause,
    ) -> Option<Project> {
        let now = self.now();
        let mut project = project;
        for e in events {
            if let Some(repo) = workspace::evolve_repo(None, e, now) {
                batch.repos.push(repo);
            }
            project = workspace::evolve_project(project, e, now);
            self.push_event(batch, e, Some(project_id), cause, now);
        }
        if let Some(p) = &project {
            batch.projects.push(p.clone());
        }
        project
    }

    pub(crate) fn register_project_with(
        &self,
        p: &NewProject,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<ProjectView> {
        let _guard = self.locked()?;
        let now = self.now();
        let mut events = Vec::new();
        let (repos, workspace_repo) =
            self.bind_repos(&p.bindings, Some(&p.workspace), &mut events)?;
        let workspace_repo_id = workspace_repo
            .ok_or_else(|| EngineError::Internal("project without a workspace repo".into()))?;
        let existing = self.store.read(|c| {
            let Some(id) = list::project_at(c, workspace_repo_id, &p.project_path)? else {
                return Ok(None);
            };
            read::load_project(c, id)
        })?;
        let (project_id, prior, restored) = match existing {
            Some(found) if !found.is_removed() => {
                return Err(Rejection::ProjectExists {
                    project_id: found.id.0.to_string(),
                }
                .into());
            }
            Some(found) => {
                let id = found.id;
                events.push(Event::ProjectRestored {
                    project_id: id,
                    name: p.name.clone(),
                    base_branch: p.base_branch.clone(),
                    config_commit: p.config_commit.clone(),
                    config_sha256: p.config_sha256.clone(),
                    workflow: p.workflow.clone(),
                    hook_skip: p.hook_skip.clone(),
                    verify: p.verify.clone(),
                    repos,
                });
                (id, Some(found), true)
            }
            None => {
                let id = ProjectId(self.new_id());
                events.push(Event::ProjectRegistered {
                    project_id: id,
                    name: p.name.clone(),
                    workspace_repo_id,
                    project_path: p.project_path.clone(),
                    base_branch: p.base_branch.clone(),
                    config_commit: p.config_commit.clone(),
                    config_sha256: p.config_sha256.clone(),
                    workflow: p.workflow.clone(),
                    hook_skip: p.hook_skip.clone(),
                    verify: p.verify.clone(),
                    repos,
                });
                (id, None, false)
            }
        };
        let mut batch = Batch::new(now);
        let project = self
            .evolve_workspace(&mut batch, prior, &events, project_id, cause)
            .ok_or_else(|| EngineError::Internal("project not registered".into()))?;
        let view = self.project_view_with(project, &batch.repos)?;
        if let Some(action) = action {
            let produced = if restored {
                Produced::ProjectRestored(&view)
            } else {
                Produced::Project(&view)
            };
            let reply = (action.respond)(produced);
            batch.action =
                Some(action.record(self, cause, Some(project_id), Some(project_id.0), reply));
        }
        self.commit(&batch)?;
        if restored {
            tracing::info!(project_id = %project_id, "workspace.project.restored");
        }
        Ok(view)
    }

    pub async fn register_spec(
        &self,
        project_id: ProjectId,
        path: &str,
        source_commit: &str,
        bytes: &[u8],
        cause: &Cause,
    ) -> Result<RegisteredSpec> {
        let (project, repo) = self.active_workspace_of(project_id)?;
        let file = SpecFile {
            path,
            source_commit,
            bytes,
            origin: SpecOrigin::Manual,
        };
        let (view, _) = self.register_at(&project, &repo, file, cause, None).await?;
        Ok(RegisteredSpec {
            spec_id: view.spec.id,
            revision_id: view.revision.id,
            lint_ok: view.revision.lint_ok,
            issues: serde_json::from_value(view.revision.issues)
                .map_err(|e| EngineError::Internal(e.to_string()))?,
        })
    }

    pub(crate) async fn register_at(
        &self,
        project: &Project,
        repo: &RepoRef,
        file: SpecFile<'_>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<(SpecView, bool)> {
        let file_name = file.path.rsplit('/').next().unwrap_or(file.path);
        let parsed = saka_spec::parse(file_name, file.bytes);
        let context = self
            .resolve_context(
                repo,
                &project.project_path,
                file.path,
                file.source_commit,
                &parsed,
            )
            .await?;
        let docs = context.refs.len();
        let bytes: u64 = context.refs.iter().map(|r| r.bytes).sum();
        let issues = context.issues.len();
        let registered =
            self.register_spec_with(project.id, file, parsed, context, cause, action)?;
        tracing::info!(
            spec_id = %registered.0.spec.id,
            revision_id = %registered.0.revision.id,
            docs,
            bytes,
            issues,
            "spec.context.resolved"
        );
        Ok(registered)
    }

    fn register_spec_with(
        &self,
        project_id: ProjectId,
        file: SpecFile<'_>,
        parsed: Parsed,
        context: PinnedContext,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<(SpecView, bool)> {
        let SpecFile {
            path,
            source_commit,
            bytes,
            origin,
        } = file;
        let _guard = self.locked()?;
        let now = self.now();
        let file_name = path.rsplit('/').next().unwrap_or(path);
        let stem = file_name.strip_suffix(".md").unwrap_or(file_name);
        let hash = content_hash(bytes);
        let (existing, known) = self.store.read(|c| {
            let existing = read::spec_by_path(c, project_id, path)?;
            let known = match &existing {
                Some(s) => read::revision_by_hash(c, s.id, &hash, &context.hash, PARSER_VERSION)?,
                None => None,
            };
            Ok((existing, known))
        })?;
        let mut issues = parsed.issues.clone();
        issues.extend(context.issues.iter().cloned());
        issues.sort_by_key(|i| i.line);
        let lint_ok = parsed.is_ready() && !context.issues.iter().any(LintIssue::is_error);
        let revision = NewRevision {
            kind: parsed
                .model
                .as_ref()
                .map_or_else(Default::default, |m| m.kind),
            origin,
            source_commit: source_commit.to_string(),
            content_hash: hash.clone(),
            context_hash: context.hash.clone(),
            context: context.refs.clone(),
            lint_ok,
            issue_codes: issues.iter().map(|i| i.code.as_str().to_string()).collect(),
            title: parsed
                .model
                .as_ref()
                .map_or_else(|| stem.to_string(), |m| m.title.clone()),
            parser_version: PARSER_VERSION,
            priority: parsed.model.as_ref().map_or(0, |m| i64::from(m.priority)),
        };
        let slug = parsed
            .model
            .as_ref()
            .map_or_else(|| stem.to_string(), |m| m.slug.clone());
        if existing.is_none()
            && let Some(other) = self
                .store
                .read(|c| list::spec_by_slug(c, project_id, &slug))?
        {
            return Err(Rejection::SpecSlugConflict {
                slug,
                path: other.path,
            }
            .into());
        }
        let mut ids = IdsSource(&*self.ports.ids);
        let mut ctx = Ctx { now, ids: &mut ids };
        let events = spec::record_revision(
            existing.as_ref(),
            project_id,
            path,
            &slug,
            revision,
            known,
            &mut ctx,
        );

        let mut batch = Batch::new(now);
        let mut after = existing.clone();
        let mut revision_id = existing.as_ref().map(|s| s.latest_revision_id);
        for e in &events {
            after = spec::evolve(after, e, now);
            if let Event::SpecRevisionRecorded {
                spec_id,
                revision_id: id,
                reused,
                ..
            } = e
            {
                revision_id = Some(*id);
                if !reused {
                    batch
                        .context_blobs
                        .extend(context.blobs.iter().map(|(hash, content)| ContextBlobRow {
                            project_id,
                            content_hash: hash.clone(),
                            content: content.clone(),
                            created_at: now,
                        }));
                    batch.revisions.push(SpecRevisionRow {
                        id: id.0,
                        spec_id: spec_id.0,
                        project_id,
                        source_commit: source_commit.to_string(),
                        content_hash: hash.clone(),
                        context_hash: context.hash.clone(),
                        context: context.refs.clone(),
                        content: bytes.to_vec(),
                        lint_ok,
                        lint_issues: serde_json::to_value(&issues)
                            .map_err(|e| EngineError::Internal(e.to_string()))?,
                        model: match &parsed.model {
                            Some(m) => serde_json::to_value(m)
                                .map_err(|e| EngineError::Internal(e.to_string()))?,
                            None => json!({}),
                        },
                        parser_version: PARSER_VERSION,
                        created_at: now,
                    });
                }
            }
            self.push_event(&mut batch, e, Some(project_id), cause, now);
        }
        let spec = after.ok_or_else(|| EngineError::Internal("spec not recorded".into()))?;
        let revision_id = revision_id.ok_or_else(|| EngineError::Internal("no revision".into()))?;
        batch.specs.push(spec.clone());
        let revision = match batch.revisions.iter().find(|r| r.id == revision_id.0) {
            Some(row) => RevisionInfo::from(row),
            None => self
                .store
                .read(|c| read::load_revision(c, revision_id))?
                .as_ref()
                .map(RevisionInfo::from)
                .ok_or_else(|| EngineError::Internal("revision not found".into()))?,
        };
        let work_items =
            step_items(&self.store.read(|c| {
                read::load_tasks(c, TaskSet::Spec(spec.id), &self.cfg.workflow_policy)
            })?);
        let created = existing.is_none();
        let view = self.spec_view_with(spec, revision, work_items)?;
        if let Some(action) = action {
            let reply = (action.respond)(Produced::Spec(&view, created));
            batch.action =
                Some(action.record(self, cause, Some(project_id), Some(view.spec.id.0), reply));
        }
        self.commit(&batch)?;
        Ok((view, created))
    }

    pub fn approve_spec(
        &self,
        spec_id: SpecId,
        if_match: SpecRevisionId,
        reason: Option<String>,
        cause: &Cause,
    ) -> Result<Vec<WorkItemId>> {
        self.approve_spec_with(spec_id, if_match, reason, cause, None)
            .map(|view| {
                view.work_items
                    .into_iter()
                    .map(|w| w.work_item_id)
                    .collect()
            })
    }

    pub fn approve_spec_with(
        &self,
        spec_id: SpecId,
        if_match: SpecRevisionId,
        reason: Option<String>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<SpecView> {
        if let Some(r) = &reason {
            self::reason(r)?;
        }
        let _guard = self.locked()?;
        let now = self.now();
        let (spec, view, row) = self.store.read(|c| {
            let spec = read::load_spec(c, spec_id)?;
            let (view, row) = match &spec {
                Some(s) => (
                    read::revision_view(c, s.latest_revision_id)?,
                    read::load_revision(c, s.latest_revision_id)?,
                ),
                None => (None, None),
            };
            Ok((spec, view, row))
        })?;
        let (Some(spec), Some(view), Some(row)) = (spec, view, row) else {
            return Err(Rejection::NotFound.into());
        };
        let (project_specs, project_graph, approved, tasks) = self.store.read(|c| {
            let approved = match spec.approved_revision_id {
                Some(id) => read::revision_view(c, id)?,
                None => None,
            };
            Ok((
                read::project_specs(c, spec.project_id)?,
                read::spec_dependencies(c, Some(spec.project_id))?,
                approved,
                read::load_tasks(c, TaskSet::Spec(spec.id), &self.cfg.workflow_policy)?,
            ))
        })?;
        let items: Vec<_> = tasks.iter().map(|t| t.item.clone()).collect();
        let file_name = spec.path.rsplit('/').next().unwrap_or(&spec.path);
        let depends_on_line = saka_spec::parse(file_name, &row.content)
            .depends_on_line
            .unwrap_or(1);
        let project = self.require_active_project(spec.project_id)?;
        if !project.workflow.spec {
            return Err(Rejection::EntryPointDisabled { entry: "spec" }.into());
        }
        let mut ids = IdsSource(&*self.ports.ids);
        let mut ctx = Ctx { now, ids: &mut ids };
        let approval = spec::Approval {
            if_match,
            reason,
            repos: &project.repos,
            parser_version: PARSER_VERSION,
            depends_on_line,
            project_specs: &project_specs,
            project_graph: &project_graph,
            approved: approved.as_ref(),
            tasks: &items,
        };
        let events = spec::approve(&spec, &view, approval, &mut ctx)?;

        let mut batch = Batch::new(now);
        (batch.spec_dependencies, batch.work_item_dependencies) =
            spec::approval_graph(&spec, &view, &events, &items);
        batch.replaced_spec_dependencies.push(spec.id);
        let triggered_by = self.user_id_for_actor(&cause.actor)?;
        let mut after = Some(spec.clone());
        let mut placed: BTreeMap<RepoId, Vec<String>> = BTreeMap::new();
        let mut current = tasks.clone();
        for e in &events {
            after = spec::evolve(after, e, now);
            match e {
                Event::WorkItemCreated { .. } => {
                    if let Some(mut t) = task::evolve(None, e, now) {
                        t.item.triggered_by_user_id = triggered_by;
                        placed
                            .entry(t.item.repo_id)
                            .or_default()
                            .push(t.item.branch.clone());
                        batch.tasks.push(t.clone());
                        current.push(t);
                    }
                }
                Event::WorkItemRepinned { work_item_id, .. }
                | Event::WorkItemSuperseded { work_item_id, .. } => {
                    if matches!(e, Event::WorkItemRepinned { .. }) {
                        batch.replaced_work_item_dependencies.push(*work_item_id);
                    }
                    if let Some(t) = current.iter_mut().find(|t| t.item.id == *work_item_id)
                        && let Some(next) = task::evolve(Some(t.clone()), e, now)
                    {
                        if next.item.repo_id != t.item.repo_id {
                            placed
                                .entry(next.item.repo_id)
                                .or_default()
                                .push(next.item.branch.clone());
                        }
                        *t = next.clone();
                        batch.tasks.push(next);
                    }
                }
                _ => {}
            }
            self.push_event(&mut batch, e, Some(spec.project_id), cause, now);
        }
        let taken = self.store.read(|c| {
            let mut taken = Vec::new();
            for (repo_id, branches) in &placed {
                taken.extend(list::branches_in_use(
                    c,
                    *repo_id,
                    branches,
                    spec.project_id,
                )?);
            }
            Ok(taken)
        })?;
        if !taken.is_empty() {
            return Err(Rejection::TaskBranchConflict { branches: taken }.into());
        }
        let after = after.ok_or_else(|| EngineError::Internal("spec lost on approve".into()))?;
        batch.specs.push(after.clone());
        let revision = self
            .store
            .read(|c| read::load_revision(c, after.latest_revision_id))?
            .as_ref()
            .map(RevisionInfo::from)
            .ok_or_else(|| EngineError::Internal("revision not found".into()))?;
        let result = self.spec_view_with(after, revision, step_items(&current))?;
        if let Some(action) = action {
            let reply = (action.respond)(Produced::Spec(&result, false));
            batch.action =
                Some(action.record(self, cause, Some(spec.project_id), Some(spec_id.0), reply));
        }
        self.commit(&batch)?;
        if let Some(from) = spec.approved_revision_id {
            let count = |kind: &str| events.iter().filter(|e| e.kind() == kind).count();
            let restored = events
                .iter()
                .filter(|e| matches!(e, Event::WorkItemRepinned { restored: true, .. }))
                .count();
            tracing::info!(
                spec_id = %spec_id.0,
                from_revision_id = %from.0,
                to_revision_id = %view.id.0,
                kept = tasks.iter().filter(|t| t.item.state.has_started()).count(),
                repinned = count("delivery.work_item.repinned") - restored,
                restored,
                added = count("delivery.work_item.created"),
                superseded = count("delivery.work_item.superseded"),
                "spec re-approved"
            );
        }
        Ok(result)
    }

    pub fn withdraw_spec(&self, spec_id: SpecId, why: &str, cause: &Cause) -> Result<SpecView> {
        self.withdraw_spec_with(spec_id, why, cause, None)
    }

    pub fn withdraw_spec_with(
        &self,
        spec_id: SpecId,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<SpecView> {
        let reason = reason(why)?;
        let _guard = self.locked()?;
        let now = self.now();
        let (spec, tasks) = self.store.read(|c| {
            Ok((
                read::load_spec(c, spec_id)?,
                read::load_tasks(c, TaskSet::Spec(spec_id), &self.cfg.workflow_policy)?,
            ))
        })?;
        let spec = spec.ok_or(EngineError::Rejected(Rejection::NotFound))?;
        self.require_active_project(spec.project_id)?;
        let items: Vec<_> = tasks.iter().map(|t| t.item.clone()).collect();
        let events = spec::withdraw(&spec, &items, reason)?;
        let mut batch = Batch::new(now);
        let mut after = Some(spec.clone());
        let mut current = tasks;
        for e in &events {
            after = spec::evolve(after, e, now);
            if let Event::WorkItemSuperseded { work_item_id, .. } = e
                && let Some(t) = current.iter_mut().find(|t| t.item.id == *work_item_id)
                && let Some(next) = task::evolve(Some(t.clone()), e, now)
            {
                *t = next.clone();
                batch.tasks.push(next);
            }
            self.push_event(&mut batch, e, Some(spec.project_id), cause, now);
        }
        let after = after.ok_or_else(|| EngineError::Internal("spec lost on withdraw".into()))?;
        batch.specs.push(after.clone());
        let revision = self
            .store
            .read(|c| read::load_revision(c, after.latest_revision_id))?
            .as_ref()
            .map(RevisionInfo::from)
            .ok_or_else(|| EngineError::Internal("revision not found".into()))?;
        let result = self.spec_view_with(after, revision, step_items(&current))?;
        if let Some(action) = action {
            let reply = (action.respond)(Produced::Spec(&result, false));
            batch.action =
                Some(action.record(self, cause, Some(spec.project_id), Some(spec_id.0), reply));
        }
        self.commit(&batch)?;
        tracing::info!(
            spec_id = %spec_id.0,
            superseded = events.len() - 1,
            "spec withdrawn"
        );
        Ok(result)
    }

    pub fn retry(&self, id: WorkItemId, why: &str, cause: &Cause) -> Result<Vec<Event>> {
        self.retry_with(id, why, cause, None)
    }

    pub fn retry_with(
        &self,
        id: WorkItemId,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let reason = reason(why)?;
        self.decide(
            id,
            Some(TaskInput::Retry { reason }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub fn rerun_checks_with(
        &self,
        id: WorkItemId,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let reason = reason(why)?;
        self.decide(
            id,
            Some(TaskInput::RerunChecks { reason }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub fn cancel(&self, id: WorkItemId, why: &str, cause: &Cause) -> Result<Vec<Event>> {
        self.cancel_with(id, why, cause, None)
    }

    pub fn cancel_with(
        &self,
        id: WorkItemId,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let reason = reason(why)?;
        self.decide(
            id,
            Some(TaskInput::Cancel { reason }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub fn takeover_with(
        &self,
        id: WorkItemId,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let reason = reason(why)?;
        self.decide(
            id,
            Some(TaskInput::Takeover { reason }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub async fn return_with(
        &self,
        id: WorkItemId,
        stage: Option<Stage>,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let reason = reason(why)?;
        let task = self.load_task(id)?;
        let change = match task.change_request.as_ref() {
            Some(cr) if task.item.state == WorkItemState::TakenOver => {
                let repo = self.repo_ref_stored(task.item.repo_id)?;
                let seen = self.ports.scm.change_request(&repo, cr.number).await?;
                Some(task::ObservedChange {
                    state: seen.state,
                    head_sha: seen.head_sha,
                })
            }
            _ => None,
        };
        self.decide(
            id,
            Some(TaskInput::Return {
                stage,
                reason,
                change,
            }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub fn resolve_blocker_with(
        &self,
        id: WorkItemId,
        blocker_id: BlockerId,
        expected: Option<BlockerAction>,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let reason = reason(why)?;
        self.decide(
            id,
            Some(TaskInput::ResolveBlocker {
                blocker_id,
                expected,
                reason,
            }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub fn start_step_with(
        &self,
        id: WorkItemId,
        expected_version: u64,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        self.decide(
            id,
            Some(TaskInput::ApproveStart { expected_version }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub fn request_merge(
        &self,
        id: WorkItemId,
        expected_version: u64,
        why: Option<&str>,
        cause: &Cause,
    ) -> Result<Vec<Event>> {
        self.request_merge_with(id, expected_version, why, cause, None)
    }

    pub fn request_merge_with(
        &self,
        id: WorkItemId,
        expected_version: u64,
        why: Option<&str>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let reason = why.map(reason).transpose()?;
        let task = self
            .store
            .read(|c| read::load_task(c, id, &self.cfg.workflow_policy))?
            .ok_or(Rejection::NotFound)?;
        let project = self
            .store
            .read(|c| read::load_project(c, task.item.project_id))?
            .ok_or(Rejection::NotFound)?;
        if !project.workflow.has_stage(Stage::Merge) {
            return Err(Rejection::StageNotInWorkflow { stage: "merge" }.into());
        }
        self.decide(
            id,
            Some(TaskInput::RequestMerge {
                expected_version,
                reason,
            }),
            Mode::Command,
            cause,
            Extra {
                action: action.map(|a| (a, Shows::Task)),
                ..Extra::default()
            },
        )
    }

    pub fn session_command(
        &self,
        session: SessionId,
        command: SessionCommand,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let owner = self
            .store
            .read(|c| read::session_owner(c, session))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        let steering = matches!(command, SessionCommand::Steer { .. });
        let input = match command {
            SessionCommand::Steer { text } => {
                let len = text.trim().chars().count();
                if len == 0 || len > STEER_MAX {
                    return Err(EngineError::Invalid {
                        field: "text",
                        code: "length".into(),
                    });
                }
                SessionInput::Steer {
                    session_id: session,
                    text,
                }
            }
            SessionCommand::Interrupt => SessionInput::Interrupt {
                session_id: session,
            },
            SessionCommand::Stop { reason: why } => SessionInput::Stop {
                session_id: session,
                reason: reason(&why)?,
            },
        };
        let extra = Extra {
            action: action.map(|a| (a, Shows::Session(session))),
            ..Extra::default()
        };
        let events = self.decide_owner(owner, input, cause, extra)?;
        let steered = events
            .iter()
            .any(|e| matches!(e, Event::SessionSteered { .. }));
        if steering && !steered {
            return Err(EngineError::Rejected(Rejection::InvalidState {
                state: "idle".into(),
            }));
        }
        Ok(events)
    }

    pub(crate) fn decide_owner(
        &self,
        owner: RunOwner,
        input: SessionInput,
        cause: &Cause,
        extra: Extra<'_>,
    ) -> Result<Vec<Event>> {
        match owner {
            RunOwner::StageRun { work_item_id, .. } => self.decide(
                work_item_id,
                Some(TaskInput::Session(input)),
                Mode::Command,
                cause,
                extra,
            ),
            RunOwner::DraftAttempt { spec_draft_id, .. } => self.decide_draft(
                spec_draft_id,
                Some(saka_core::draft::DraftInput::Session(input)),
                Mode::Command,
                cause,
                extra,
            ),
        }
    }

    pub fn add_rule(
        &self,
        project: ProjectId,
        new: saka_core::rule::NewRule,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<PermissionRule> {
        let _guard = self.locked()?;
        let now = self.now();
        self.require_active_project(project)?;
        let active = self
            .store
            .read(|c| read::active_permission_rules(c, project))?;
        let mut ids = IdsSource(&*self.ports.ids);
        let mut ctx = Ctx { now, ids: &mut ids };
        let event = saka_core::rule::add(
            project,
            new,
            &active,
            &format!("human:{}", cause.actor),
            &mut ctx,
        )?;
        let rule = saka_core::rule::evolve(None, &event, now)
            .ok_or_else(|| EngineError::Internal("add dropped the rule".into()))?;
        let mut batch = Batch::new(now);
        self.push_event(&mut batch, &event, Some(project), cause, now);
        crate::log_runtime(&event, &cause.actor);
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Rule(&rule));
            batch.action = Some(a.record(self, cause, Some(project), Some(rule.id.0), reply));
        }
        batch.permission_rules.push(rule.clone());
        self.commit(&batch)?;
        Ok(rule)
    }

    pub fn revoke_rule(
        &self,
        id: PermissionRuleId,
        why: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<PermissionRule> {
        let why = reason(why)?;
        let _guard = self.locked()?;
        let now = self.now();
        let rule = self
            .store
            .read(|c| read::load_permission_rule(c, id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        self.require_active_project(rule.project_id)?;
        let events = saka_core::rule::revoke(&rule, why)?;
        let mut batch = Batch::new(now);
        let mut after = Some(rule.clone());
        for e in &events {
            after = saka_core::rule::evolve(after, e, now);
            self.push_event(&mut batch, e, Some(rule.project_id), cause, now);
            crate::log_runtime(e, &cause.actor);
        }
        let after = after.ok_or_else(|| EngineError::Internal("revoke dropped the rule".into()))?;
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Rule(&after));
            batch.action = Some(a.record(self, cause, Some(rule.project_id), Some(id.0), reply));
        }
        batch.permission_rules.push(after.clone());
        self.commit(&batch)?;
        Ok(after)
    }

    fn allowed_parts(
        &self,
        task: &Task,
        request: PermissionRequestId,
        rules: &[PermissionRule],
    ) -> Vec<String> {
        let command = task
            .permissions
            .iter()
            .find(|p| p.id == request && p.tool == "Bash")
            .and_then(|p| p.input.get("command"))
            .and_then(|c| c.as_str());
        let Some(command) = command else {
            return Vec::new();
        };
        let tool_request = saka_core::policy::ToolRequest {
            tool: "Bash".to_string(),
            command: Some(command.to_string()),
            path: None,
        };
        self.cfg
            .policy
            .evaluate_with(&tool_request, rules)
            .parts
            .into_iter()
            .filter(|p| p.effect == saka_core::policy::Effect::Allow)
            .map(|p| p.command)
            .collect()
    }

    pub fn answer_permission(
        &self,
        request: PermissionRequestId,
        allow: bool,
        message: Option<String>,
        cause: &Cause,
    ) -> Result<Vec<Event>> {
        self.answer_permission_with(request, allow, message, false, cause, None)
    }

    pub fn answer_permission_with(
        &self,
        request: PermissionRequestId,
        allow: bool,
        message: Option<String>,
        remember: bool,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        if let Some(m) = &message {
            self::reason(m).map_err(|_| EngineError::Invalid {
                field: "message",
                code: "length".into(),
            })?;
        }
        let owner = self
            .store
            .read(|c| read::permission_owner(c, request))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        let (active_rules, allowed_parts) = match owner {
            RunOwner::StageRun { work_item_id, .. } if remember => {
                let task = self.load_task(work_item_id)?;
                let rules = self
                    .store
                    .read(|c| read::active_permission_rules(c, task.item.project_id))?;
                let allowed = self.allowed_parts(&task, request, &rules);
                (rules, allowed)
            }
            _ => (Vec::new(), Vec::new()),
        };
        let input = SessionInput::AnswerPermission {
            permission_request_id: request,
            allow,
            message,
            actor: cause.actor.clone(),
            remember,
            active_rules,
            allowed_parts,
        };
        let extra = Extra {
            action: action.map(|a| (a, Shows::Permission(request))),
            ..Extra::default()
        };
        self.decide_owner(owner, input, cause, extra)
    }
}
