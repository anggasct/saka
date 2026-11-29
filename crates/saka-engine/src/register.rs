use saka_core::Ctx;
use saka_core::draft::{self, DraftInput};
use saka_core::event::Event;
use saka_core::ids::{ProjectId, RepoId};
use saka_core::model::Project;
use saka_core::paths::{self, PathIssue};
use saka_core::rejection::Rejection;
use saka_core::spec;
use saka_core::task::{self, TaskInput};
use saka_core::vocab::SpecState;
use saka_ports::{Blob, RepoRef};
use saka_store::draft::{self as draft_rows, DraftSet};
use saka_store::inbox::{self as inbox_rows, InboxDismissal};
use saka_store::{Batch, TaskSet, list, read};
use serde_json::{Value, json};

use crate::action::{Action, Produced};
use crate::commands::{NewBinding, NewProject, NewRepo, SpecFile, reason};
use crate::project_config;
use crate::views::{ProjectView, SpecView};
use crate::{Cause, Engine, EngineError, IdsSource, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Integration {
    pub id: String,
    pub provider: String,
    pub web_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddProject {
    pub workspace_url: String,
    pub project_path: String,
    pub base_branch: Option<String>,
}

pub fn parse_repo_url(url: &str) -> Option<(String, String, String)> {
    let rest = url.strip_prefix("https://")?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let (host, owner, name) = (parts.next()?, parts.next()?, parts.next()?);
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    let host_ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
    (parts.next().is_none() && host_ok && plain(owner) && plain(name)).then(|| {
        (
            host.to_ascii_lowercase(),
            owner.to_string(),
            name.to_string(),
        )
    })
}

fn web_host(web_url: &str) -> Option<String> {
    let rest = web_url.strip_prefix("https://")?;
    Some(rest.trim_end_matches('/').to_ascii_lowercase())
}

pub use saka_core::workspace::branch_ok;

pub(crate) fn invalid(field: &'static str, code: &str) -> EngineError {
    EngineError::Invalid {
        field,
        code: code.to_string(),
    }
}

pub(crate) fn path_code(issue: PathIssue) -> &'static str {
    match issue {
        PathIssue::Invalid => "invalid",
        PathIssue::OutsideProject => "outside_project",
        PathIssue::NotMarkdown => "not_markdown",
    }
}

fn base_branch_error(e: saka_ports::PortError) -> EngineError {
    if e.code == "base_branch_missing" {
        invalid("base_branch", "not_found")
    } else {
        EngineError::Port(e)
    }
}

pub(crate) fn config_invalid(issues: &[project_config::Issue]) -> Rejection {
    Rejection::ProjectConfigInvalid {
        issues: project_config::issues_json(issues),
    }
}

pub const MAX_CONFIG_BYTES: u64 = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigContent {
    Missing,
    TooLarge,
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfigFile {
    pub commit: String,
    pub content: ConfigContent,
}

impl ConfigFile {
    pub(crate) fn bytes(self) -> std::result::Result<Vec<u8>, Rejection> {
        match self.content {
            ConfigContent::Bytes(b) => Ok(b),
            ConfigContent::Missing => Err(config_invalid(&[project_config::Issue::file_missing()])),
            ConfigContent::TooLarge => Err(config_invalid(&[project_config::Issue {
                code: "toml_invalid",
                field: None,
                line: None,
            }])),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BranchLookup {
    Mirror,
    Provider,
}

pub(crate) struct WorkspaceRepo<'a> {
    pub repo: &'a RepoRef,
    pub host: &'a str,
    pub default_branch: &'a str,
    pub provider: &'a str,
    pub base_branch: &'a str,
}

impl Engine {
    pub(crate) fn integration_for(&self, host: &str) -> Option<Integration> {
        self.cfg
            .integrations
            .iter()
            .find(|i| web_host(&i.web_url).as_deref() == Some(host))
            .cloned()
    }

    pub(crate) async fn read_config(
        &self,
        workspace: &RepoRef,
        base_branch: &str,
        project_path: &str,
    ) -> Result<ConfigFile> {
        let commit = self
            .ports
            .docs
            .branch_tip(workspace, base_branch)
            .await?
            .ok_or_else(|| {
                saka_ports::PortError::permanent(
                    "base_branch_missing",
                    serde_json::json!({ "base_branch": base_branch }),
                )
            })?;
        let path = paths::project_config_path(project_path);
        let blob = self
            .ports
            .docs
            .read_at(workspace, &commit, &path, MAX_CONFIG_BYTES)
            .await?;
        let content = match blob {
            Blob::Missing => ConfigContent::Missing,
            Blob::Bytes(b) => ConfigContent::Bytes(b),
            Blob::TooLarge { .. } => ConfigContent::TooLarge,
        };
        Ok(ConfigFile { commit, content })
    }

    pub(crate) async fn resolve_binding(
        &self,
        entry: &project_config::RepoEntry,
        workspace: Option<&WorkspaceRepo<'_>>,
    ) -> Result<std::result::Result<NewBinding, Rejection>> {
        let Some(integration) = self.integration_for(&entry.host) else {
            return Ok(Err(Rejection::ScmIntegrationUnknown {
                host: entry.host.clone(),
                repo: Some(entry.name.clone()),
            }));
        };
        let workspace = workspace.filter(|w| {
            integration.id == w.repo.integration_id && entry.same_repo(w.host, &w.repo.full_name)
        });
        let repo = if let Some(workspace) = workspace {
            NewRepo {
                repo_id: Some(workspace.repo.repo_id),
                integration_id: integration.id.clone(),
                provider: workspace.provider.to_string(),
                full_name: workspace.repo.full_name.clone(),
                url: workspace.repo.url.clone(),
                default_branch: workspace.default_branch.to_string(),
            }
        } else {
            let info = match self
                .ports
                .scm
                .repository(&integration.id, &entry.full_name)
                .await
            {
                Ok(info) => info,
                Err(e) if e.code == "scm_repo_inaccessible" => {
                    return Ok(Err(Rejection::ScmRepoInaccessible {
                        repo: Some(entry.name.clone()),
                    }));
                }
                Err(e) => return Err(EngineError::Port(e)),
            };
            let known = self
                .store
                .read(|c| read::repo_by_name(c, &integration.id, &info.full_name))?;
            NewRepo {
                repo_id: Some(known.map_or_else(|| RepoId(self.new_id()), |r| r.id)),
                integration_id: integration.id.clone(),
                provider: integration.provider.clone(),
                full_name: info.full_name,
                url: info.url,
                default_branch: info.default_branch,
            }
        };
        let base_branch = match (&entry.base_branch, workspace) {
            (Some(b), _) => b.clone(),
            (None, Some(w)) => w.base_branch.to_string(),
            (None, None) => repo.default_branch.clone(),
        };
        Ok(Ok(NewBinding {
            repo,
            name: entry.name.clone(),
            is_default: entry.is_default,
            base_branch,
            path_scope: entry.path_scope.clone(),
            autonomy: entry.autonomy,
        }))
    }

    pub(crate) async fn branch_exists(
        &self,
        lookup: BranchLookup,
        repo: &NewRepo,
        branch: &str,
    ) -> Result<bool> {
        let head = match lookup {
            BranchLookup::Mirror => self.ports.docs.branch_tip(&repo.repo_ref(), branch).await?,
            BranchLookup::Provider => {
                self.ports
                    .scm
                    .branch_head(&repo.integration_id, &repo.full_name, branch)
                    .await?
            }
        };
        Ok(head.is_some())
    }

    pub(crate) async fn missing_base_branches(
        &self,
        resolved: &[(&project_config::RepoEntry, &NewBinding)],
        workspace: Option<&WorkspaceRepo<'_>>,
        lookup: BranchLookup,
    ) -> Result<Vec<project_config::Issue>> {
        let mut missing = Vec::new();
        for (entry, binding) in resolved {
            let known_tip = workspace.is_some_and(|w| {
                binding.repo.repo_id == Some(w.repo.repo_id) && binding.base_branch == w.base_branch
            });
            if known_tip {
                continue;
            }
            if !self
                .branch_exists(lookup, &binding.repo, &binding.base_branch)
                .await?
            {
                missing.push(project_config::Issue {
                    code: "base_branch_not_found",
                    field: Some(format!("repo[{}].base_branch", entry.index)),
                    line: entry.base_branch_line.or(Some(entry.line)),
                });
            }
        }
        Ok(missing)
    }

    pub(crate) async fn resolve_bindings(
        &self,
        config: &project_config::ProjectConfig,
        workspace: &WorkspaceRepo<'_>,
    ) -> Result<Vec<NewBinding>> {
        let mut out = Vec::with_capacity(config.repos.len());
        for entry in &config.repos {
            out.push(self.resolve_binding(entry, Some(workspace)).await??);
        }
        let resolved: Vec<_> = config.repos.iter().zip(&out).collect();
        let missing = self
            .missing_base_branches(&resolved, Some(workspace), BranchLookup::Mirror)
            .await?;
        if !missing.is_empty() {
            return Err(config_invalid(&missing).into());
        }
        Ok(out)
    }

    pub async fn add_project(
        &self,
        req: &AddProject,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<ProjectView> {
        paths::check_project_path(&req.project_path)
            .map_err(|_| invalid("project_path", "invalid"))?;
        let (host, owner, name) = parse_repo_url(&req.workspace_url)
            .ok_or_else(|| invalid("workspace_url", "invalid"))?;
        let integration =
            self.integration_for(&host)
                .ok_or_else(|| Rejection::ScmIntegrationUnknown {
                    host: host.clone(),
                    repo: None,
                })?;
        if let Some(b) = &req.base_branch
            && !branch_ok(b)
        {
            return Err(invalid("base_branch", "invalid"));
        }
        let info = self
            .ports
            .scm
            .repository(&integration.id, &format!("{owner}/{name}"))
            .await?;
        let base_branch = req
            .base_branch
            .clone()
            .unwrap_or_else(|| info.default_branch.clone());
        let existing = self
            .store
            .read(|c| read::repo_by_name(c, &integration.id, &info.full_name))?;
        let repo_id = existing
            .as_ref()
            .map_or_else(|| RepoId(self.new_id()), |r| r.id);
        self.refuse_existing_project(repo_id, &req.project_path)?;
        let repo = RepoRef {
            repo_id,
            integration_id: integration.id.clone(),
            full_name: info.full_name.clone(),
            url: info.url.clone(),
        };
        let file = self
            .read_config(&repo, &base_branch, &req.project_path)
            .await
            .map_err(|e| match e {
                EngineError::Port(p) => base_branch_error(p),
                other => other,
            })?;
        let commit = file.commit.clone();
        let bytes = file.bytes()?;
        let config = project_config::parse(&bytes).map_err(|issues| config_invalid(&issues))?;
        let hook_names = self
            .checked_hook_skip(None, &config)
            .map_err(|issues| config_invalid(&issues))?;
        self.checked_kinds(&config)
            .map_err(|issues| config_invalid(&issues))?;
        self.checked_tracker(&config)
            .map_err(|issues| config_invalid(&issues))?;
        let workspace = WorkspaceRepo {
            repo: &repo,
            host: &host,
            default_branch: &info.default_branch,
            provider: &integration.provider,
            base_branch: &base_branch,
        };
        let bindings = self.resolve_bindings(&config, &workspace).await?;
        let new = NewProject {
            name: config.name,
            workflow: config.workflow,
            hook_skip: hook_names,
            verify: config.verify,
            workspace: NewRepo {
                repo_id: Some(repo_id),
                integration_id: integration.id.clone(),
                provider: integration.provider.clone(),
                full_name: info.full_name.clone(),
                url: info.url.clone(),
                default_branch: info.default_branch.clone(),
            },
            project_path: req.project_path.clone(),
            base_branch,
            config_commit: commit,
            config_sha256: project_config::sha256(&bytes),
            bindings,
        };
        self.register_project_with(&new, cause, action)
    }

    pub(crate) fn refuse_existing_project(&self, repo: RepoId, project_path: &str) -> Result<()> {
        let found = self.store.read(|c| {
            let Some(id) = list::project_at(c, repo, project_path)? else {
                return Ok(None);
            };
            read::load_project(c, id)
        })?;
        if let Some(p) = found.filter(|p| !p.is_removed()) {
            return Err(Rejection::ProjectExists {
                project_id: p.id.0.to_string(),
            }
            .into());
        }
        Ok(())
    }

    pub(crate) fn require_active_project(&self, project_id: ProjectId) -> Result<Project> {
        let project = self
            .store
            .read(|c| read::load_project(c, project_id))?
            .ok_or(Rejection::NotFound)?;
        if project.is_removed() {
            return Err(Rejection::ProjectRemoved.into());
        }
        Ok(project)
    }

    pub(crate) fn active_workspace_of(&self, project_id: ProjectId) -> Result<(Project, RepoRef)> {
        let (project, repo_ref) = self.workspace_of(project_id)?;
        if project.is_removed() {
            return Err(Rejection::ProjectRemoved.into());
        }
        Ok((project, repo_ref))
    }

    pub fn remove_project(
        &self,
        project_id: ProjectId,
        why: &str,
        cancel_tasks: bool,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<ProjectView> {
        let reason = reason(why)?;
        let _guard = self.locked()?;
        let now = self.now();
        let (project, active_tasks, active_drafts, specs, open_inbox) = self.store.read(|c| {
            let Some(project) = read::load_project(c, project_id)? else {
                return Ok((None, Vec::new(), Vec::new(), Vec::new(), Vec::new()));
            };
            let task_ids = read::active_work_item_ids(c, project_id)?;
            let tasks = if task_ids.is_empty() {
                Vec::new()
            } else {
                read::load_tasks(c, TaskSet::Ids(&task_ids), &self.cfg.workflow_policy)?
            };
            let drafts: Vec<_> = draft_rows::load_drafts(c, DraftSet::Project(project_id))?
                .into_iter()
                .filter(|d| !d.draft.state.is_terminal())
                .collect();
            let specs = read::project_specs(c, project_id)?;
            let inbox = inbox_rows::open_of_project(c, project_id)?;
            Ok((Some(project), tasks, drafts, specs, inbox))
        })?;
        let project = project.ok_or(Rejection::NotFound)?;
        if project.is_removed() {
            return Err(Rejection::ProjectRemoved.into());
        }
        if !cancel_tasks && (!active_tasks.is_empty() || !active_drafts.is_empty()) {
            let tasks = active_tasks
                .iter()
                .map(|t| {
                    json!({
                        "work_item_id": t.item.id,
                        "task_key": t.item.task_key,
                        "state": t.item.state,
                    })
                })
                .collect();
            let drafts = active_drafts
                .iter()
                .map(|d| {
                    json!({
                        "spec_draft_id": d.draft.id,
                        "path": d.draft.path,
                        "state": d.draft.state,
                    })
                })
                .collect();
            return Err(Rejection::ProjectHasActiveTasks {
                tasks: Value::Array(tasks),
                drafts: Value::Array(drafts),
            }
            .into());
        }
        let mut batch = Batch::new(now);
        if cancel_tasks {
            for task in active_tasks {
                let mut ids = IdsSource(&*self.ports.ids);
                let mut ctx = Ctx { now, ids: &mut ids };
                let events = task::decide(
                    &task,
                    TaskInput::Cancel {
                        reason: reason.clone(),
                    },
                    &self.cfg.loop_cfg,
                    &mut ctx,
                )?;
                let after = self.apply(&mut batch, task, &events, Some(project_id), cause, now)?;
                if !events.is_empty() {
                    batch.tasks.push(after);
                }
            }
            for draft in active_drafts {
                let mut ids = IdsSource(&*self.ports.ids);
                let mut ctx = Ctx { now, ids: &mut ids };
                let events = draft::decide(
                    &draft,
                    DraftInput::Cancel {
                        reason: reason.clone(),
                    },
                    &self.cfg.draft,
                    &mut ctx,
                )?;
                let mut after = draft;
                for e in &events {
                    after = draft::evolve(Some(after), e, now).ok_or_else(|| {
                        EngineError::Internal(format!("evolve dropped the draft on {}", e.kind()))
                    })?;
                    for job in draft::react(&after, e, now) {
                        self.push_job(&mut batch, job, Some(project_id), cause);
                    }
                    crate::log_runtime(e, &cause.actor);
                    self.observe_draft(e, &after);
                    self.push_event(&mut batch, e, Some(project_id), cause, now);
                }
                if !events.is_empty() {
                    batch.drafts.push(after);
                }
            }
            for s in specs
                .into_iter()
                .filter(|s| matches!(s.state, SpecState::Draft | SpecState::Ready))
            {
                let events = spec::withdraw(&s, &[], reason.clone())?;
                let mut after = Some(s);
                for e in &events {
                    after = spec::evolve(after, e, now);
                    self.push_event(&mut batch, e, Some(project_id), cause, now);
                }
                batch.specs.extend(after);
            }
        }
        for item in open_inbox {
            let event = Event::InboxItemDismissed {
                inbox_item_id: item.id,
                project_id,
                subject: item.subject,
                source_id: item.source_id,
                reason: "project_removed".to_string(),
            };
            self.push_event(&mut batch, &event, Some(project_id), cause, now);
            batch.inbox_dismissals.push(InboxDismissal { id: item.id });
        }
        let removed_event = Event::ProjectRemoved {
            project_id,
            reason,
            actor: cause.actor.clone(),
        };
        let after = self
            .evolve_workspace(
                &mut batch,
                Some(project),
                &[removed_event],
                project_id,
                cause,
            )
            .ok_or_else(|| EngineError::Internal("remove dropped the project".into()))?;
        let view = self.project_view_with(after, &[])?;
        if let Some(action) = action {
            let reply = (action.respond)(Produced::Project(&view));
            batch.action =
                Some(action.record(self, cause, Some(project_id), Some(project_id.0), reply));
        }
        self.commit(&batch)?;
        tracing::info!(project_id = %project_id, "workspace.project.removed");
        Ok(view)
    }

    pub(crate) fn workspace_of(&self, project_id: ProjectId) -> Result<(Project, RepoRef)> {
        let project = self
            .store
            .read(|c| read::load_project(c, project_id))?
            .ok_or(Rejection::NotFound)?;
        let repo = self
            .store
            .read(|c| read::load_repo(c, project.workspace_repo_id))?
            .ok_or_else(|| EngineError::Internal("project without its workspace repo".into()))?;
        let repo_ref = RepoRef {
            repo_id: repo.id,
            integration_id: repo.integration_id.clone(),
            full_name: repo.full_name.clone(),
            url: repo.url.clone(),
        };
        Ok((project, repo_ref))
    }

    pub async fn add_spec(
        &self,
        project_id: ProjectId,
        path: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<(SpecView, bool)> {
        let (project, repo_ref) = self.active_workspace_of(project_id)?;
        paths::check_spec_path(&project.project_path, path)
            .map_err(|issue| invalid("path", path_code(issue)))?;
        let file = self
            .ports
            .docs
            .read_at_tip(&repo_ref, &project.base_branch, path)
            .await
            .map_err(|e| {
                if e.code == "base_branch_missing" {
                    EngineError::Rejected(Rejection::SpecFileNotFound {
                        path: path.to_string(),
                        base_branch: project.base_branch.clone(),
                    })
                } else {
                    EngineError::Port(e)
                }
            })?
            .ok_or_else(|| Rejection::SpecFileNotFound {
                path: path.to_string(),
                base_branch: project.base_branch.clone(),
            })?;
        let spec_file = SpecFile {
            path,
            source_commit: &file.commit,
            bytes: &file.bytes,
            origin: saka_core::vocab::SpecOrigin::Manual,
        };
        self.register_at(&project, &repo_ref, spec_file, cause, action)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_urls_are_https_with_owner_and_name() {
        assert_eq!(
            parse_repo_url("https://GitHub.com/acme/app.git"),
            Some(("github.com".into(), "acme".into(), "app".into()))
        );
        assert!(parse_repo_url("https://github.com/acme/app/").is_some());
        for bad in [
            "http://github.com/acme/app",
            "https://github.com/acme",
            "https://github.com/acme/app/tree",
            "https://github.com/../app",
            "https://user@github.com/acme/app",
        ] {
            assert_eq!(parse_repo_url(bad), None, "{bad}");
        }
    }
}
