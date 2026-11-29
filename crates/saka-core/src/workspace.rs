use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::environment::VerifySpec;
use crate::event::Event;
use crate::ids::{ProjectId, RepoId, WorkItemId};
use crate::model::{ConfigError, Project, ProjectRepo, Repo};
use crate::rejection::Rejection;
use crate::time::Timestamp;
use crate::vocab::{ReloadTrigger, WorkItemState};
use crate::workflow::Workflow;

pub const MAX_BINDINGS: usize = 16;

pub fn branch_ok(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 255
        && !branch.starts_with('-')
        && !branch.contains("..")
        && branch
            .split('/')
            .all(|s| !s.is_empty() && !s.ends_with(".lock"))
        && branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

pub fn bindings_hold(repos: &[ProjectRepo]) -> bool {
    let names: BTreeSet<&str> = repos.iter().map(|r| r.name.as_str()).collect();
    let ids: BTreeSet<RepoId> = repos.iter().map(|r| r.repo_id).collect();
    (1..=MAX_BINDINGS).contains(&repos.len())
        && repos.iter().filter(|r| r.is_default).count() == 1
        && names.len() == repos.len()
        && ids.len() == repos.len()
}

pub fn holds_repo(state: WorkItemState) -> bool {
    matches!(
        state,
        WorkItemState::Queued
            | WorkItemState::AwaitingStart
            | WorkItemState::Admitted
            | WorkItemState::InStage
            | WorkItemState::Blocked
            | WorkItemState::TakenOver
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoTask {
    pub work_item_id: WorkItemId,
    pub task_key: String,
    pub state: WorkItemState,
    pub repo_id: RepoId,
}

pub fn removed_in_use(
    project: &Project,
    next: &[ProjectRepo],
    tasks: &[RepoTask],
) -> Option<Rejection> {
    let repos: Vec<_> = project
        .repos
        .iter()
        .filter(|old| !next.iter().any(|n| n.repo_id == old.repo_id))
        .filter_map(|old| {
            let held: Vec<_> = tasks
                .iter()
                .filter(|t| t.repo_id == old.repo_id && holds_repo(t.state))
                .map(|t| {
                    json!({
                        "work_item_id": t.work_item_id,
                        "task_key": t.task_key,
                        "state": t.state,
                    })
                })
                .collect();
            (!held.is_empty())
                .then(|| json!({ "name": old.name, "repo_id": old.repo_id, "tasks": held }))
        })
        .collect();
    (!repos.is_empty()).then_some(Rejection::ProjectRepoInUse {
        repos: serde_json::Value::Array(repos),
    })
}

pub fn config_unchanged(project: &Project, commit: &str) -> Vec<Event> {
    match project.config_error {
        Some(_) => vec![Event::ProjectConfigErrorCleared {
            project_id: project.id,
            commit: commit.to_string(),
        }],
        None => Vec::new(),
    }
}

pub fn config_rejected(
    project: &Project,
    commit: &str,
    rejection: &Rejection,
    trigger: ReloadTrigger,
) -> Vec<Event> {
    let code = rejection.code();
    let recorded = project
        .config_error
        .as_ref()
        .is_some_and(|e| e.commit == commit && e.code == code);
    if recorded {
        return Vec::new();
    }
    vec![Event::ProjectConfigRejected {
        project_id: project.id,
        commit: commit.to_string(),
        code: code.to_string(),
        params: rejection.params(),
        trigger,
    }]
}

pub struct NewConfig<'a> {
    pub name: &'a str,
    pub commit: &'a str,
    pub sha256: &'a str,
    pub workflow: Workflow,
    pub hook_skip: Vec<String>,
    pub verify: BTreeMap<String, VerifySpec>,
    pub repos: Vec<ProjectRepo>,
    pub trigger: ReloadTrigger,
}

pub fn config_changed(project_id: ProjectId, config: NewConfig<'_>) -> Option<Event> {
    bindings_hold(&config.repos).then(|| Event::ProjectConfigChanged {
        project_id,
        name: config.name.to_string(),
        config_commit: config.commit.to_string(),
        config_sha256: config.sha256.to_string(),
        workflow: config.workflow,
        hook_skip: config.hook_skip,
        verify: config.verify,
        repos: config.repos,
        trigger: config.trigger,
    })
}

pub fn evolve_repo(repo: Option<Repo>, event: &Event, now: Timestamp) -> Option<Repo> {
    match event {
        Event::RepoRegistered {
            repo_id,
            integration_id,
            provider,
            full_name,
            url,
            default_branch,
        } => Some(Repo {
            id: *repo_id,
            integration_id: integration_id.clone(),
            provider: provider.clone(),
            full_name: full_name.clone(),
            url: url.clone(),
            default_branch: default_branch.clone(),
            created_at: repo.as_ref().map_or(now, |r| r.created_at),
            updated_at: now,
        }),
        _ => repo,
    }
}

pub fn evolve_project(project: Option<Project>, event: &Event, now: Timestamp) -> Option<Project> {
    match event {
        Event::ProjectRegistered {
            project_id,
            name,
            workspace_repo_id,
            project_path,
            base_branch,
            config_commit,
            config_sha256,
            workflow,
            hook_skip,
            verify,
            repos,
        } => Some(Project {
            id: *project_id,
            name: name.clone(),
            workspace_repo_id: *workspace_repo_id,
            project_path: project_path.clone(),
            base_branch: base_branch.clone(),
            config_commit: config_commit.clone(),
            config_sha256: config_sha256.clone(),
            config_error: None,
            workflow: workflow.clone(),
            hook_skip: hook_skip.clone(),
            verify: verify.clone(),
            repos: sorted(repos),
            removed_at: None,
            removed_reason: None,
            removed_by: None,
            created_at: project.as_ref().map_or(now, |p| p.created_at),
            updated_at: now,
        }),
        Event::ProjectRemoved { reason, actor, .. } => project.map(|p| Project {
            removed_at: Some(now),
            removed_reason: Some(reason.clone()),
            removed_by: Some(actor.clone()),
            updated_at: now,
            ..p
        }),
        Event::ProjectRestored {
            name,
            base_branch,
            config_commit,
            config_sha256,
            workflow,
            hook_skip,
            verify,
            repos,
            ..
        } => project.map(|p| Project {
            name: name.clone(),
            base_branch: base_branch.clone(),
            config_commit: config_commit.clone(),
            config_sha256: config_sha256.clone(),
            config_error: None,
            workflow: workflow.clone(),
            hook_skip: hook_skip.clone(),
            verify: verify.clone(),
            repos: sorted(repos),
            removed_at: None,
            removed_reason: None,
            removed_by: None,
            updated_at: now,
            ..p
        }),
        Event::ProjectConfigChanged {
            name,
            config_commit,
            config_sha256,
            workflow,
            hook_skip,
            verify,
            repos,
            ..
        } => project.map(|p| Project {
            name: name.clone(),
            config_commit: config_commit.clone(),
            config_sha256: config_sha256.clone(),
            workflow: workflow.clone(),
            hook_skip: hook_skip.clone(),
            verify: verify.clone(),
            config_error: None,
            repos: sorted(repos),
            updated_at: now,
            ..p
        }),
        Event::ProjectConfigRejected {
            commit,
            code,
            params,
            ..
        } => project.map(|p| Project {
            config_error: Some(ConfigError {
                commit: commit.clone(),
                code: code.clone(),
                params: params.clone(),
                observed_at: now,
            }),
            updated_at: now,
            ..p
        }),
        Event::ProjectConfigErrorCleared { .. } => project.map(|p| Project {
            config_error: None,
            updated_at: now,
            ..p
        }),
        _ => project,
    }
}

fn sorted(repos: &[ProjectRepo]) -> Vec<ProjectRepo> {
    let mut out = repos.to_vec();
    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uuid::Uuid;

    use super::{branch_ok, evolve_project};
    use crate::event::Event;
    use crate::ids::{ProjectId, RepoId};
    use crate::model::ProjectRepo;
    use crate::time::Timestamp;
    use crate::workflow::Workflow;

    #[test]
    fn branch_names_follow_the_git_ref_rules_saka_relies_on() {
        assert!(branch_ok("release/1.2"));
        for bad in ["", "-x", "a..b", "a b", "a/", "x.lock"] {
            assert!(!branch_ok(bad), "{bad}");
        }
    }

    #[test]
    fn evolve_project_marks_removed_and_clears_on_restore() {
        let project_id = ProjectId(Uuid::nil());
        let repo_id = RepoId(Uuid::nil());
        let binding = ProjectRepo {
            repo_id,
            name: "app".into(),
            is_default: true,
            base_branch: "main".into(),
            path_scope: vec!["**".into()],
            autonomy: None,
        };
        let registered = Event::ProjectRegistered {
            project_id,
            name: "shop".into(),
            workspace_repo_id: repo_id,
            project_path: "docs".into(),
            base_branch: "main".into(),
            config_commit: "a".repeat(40),
            config_sha256: format!("sha256:{}", "1".repeat(64)),
            workflow: Workflow::default(),
            hook_skip: Vec::new(),
            verify: BTreeMap::new(),
            repos: vec![binding.clone()],
        };
        let p = evolve_project(None, &registered, Timestamp(10)).unwrap();
        assert!(!p.is_removed());
        let removed = Event::ProjectRemoved {
            project_id,
            reason: "client finished".into(),
            actor: "operator:local".into(),
        };
        let p = evolve_project(Some(p), &removed, Timestamp(20)).unwrap();
        assert!(p.is_removed());
        assert_eq!(p.removed_at, Some(Timestamp(20)));
        assert_eq!(p.removed_reason.as_deref(), Some("client finished"));
        assert_eq!(p.removed_by.as_deref(), Some("operator:local"));
        let restored = Event::ProjectRestored {
            project_id,
            name: "shop-v2".into(),
            base_branch: "main".into(),
            config_commit: "b".repeat(40),
            config_sha256: format!("sha256:{}", "2".repeat(64)),
            workflow: Workflow::default(),
            hook_skip: Vec::new(),
            verify: BTreeMap::new(),
            repos: vec![binding],
        };
        let p = evolve_project(Some(p), &restored, Timestamp(30)).unwrap();
        assert!(!p.is_removed());
        assert_eq!(p.name, "shop-v2");
        assert_eq!(p.removed_at, None);
        assert_eq!(p.removed_reason, None);
        assert_eq!(p.removed_by, None);
        assert_eq!(p.created_at, Timestamp(10));
        assert_eq!(p.updated_at, Timestamp(30));
    }
}
