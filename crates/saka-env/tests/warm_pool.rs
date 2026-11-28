#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use async_trait::async_trait;
use saka_core::ids::{EnvironmentId, RepoId};
use saka_env::{DirectSupervisor, Git, GitRepos, RecipeRunner, ReposConfig, WarmPoolConfig};
use saka_ports::{
    Checkout, EnvRef, Environments, GitAccess, GitRemote, PortResult, PrepareRequest,
    RecipeCommand, RecipePhase, RepoRef, UnitLimits,
};
use uuid::Uuid;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@saka.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@saka.invalid")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct LocalAccess(String);

#[async_trait]
impl GitAccess for LocalAccess {
    async fn remote(&self, _repo: &RepoRef) -> PortResult<GitRemote> {
        Ok(GitRemote {
            url: self.0.clone(),
            config: Vec::new(),
        })
    }

    async fn refused(&self, _repo: &RepoRef) {}
}

struct PoolWorld {
    _dir: tempfile::TempDir,
    root: PathBuf,
    remote: PathBuf,
    repo: RepoRef,
    repos: GitRepos,
}

impl PoolWorld {
    fn new(warm_pool: WarmPoolConfig) -> PoolWorld {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let remote = root.join("remote.git");
        let seed = root.join("seed");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare", "-b", "main"]);
        git(&root, &["clone", "-q", remote.to_str().unwrap(), "seed"]);
        git(&seed, &["checkout", "-q", "-b", "main"]);
        std::fs::write(
            seed.join(".gitignore"),
            "node_modules/\ntarget/\n.env*\n!.env.example\n",
        )
        .unwrap();
        std::fs::write(seed.join(".env.example"), "PORT=3000\n").unwrap();
        std::fs::write(seed.join("README.md"), "base\n").unwrap();
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-q", "-m", "seed"]);
        git(&seed, &["push", "-q", "origin", "main"]);

        let repos = Self::make_repos(&root, &remote, warm_pool);
        let repo = RepoRef {
            repo_id: RepoId(Uuid::from_u128(10)),
            integration_id: "github".into(),
            full_name: "acme/app".into(),
            url: "https://scm.invalid/acme/app".into(),
        };
        PoolWorld {
            _dir: dir,
            root,
            remote,
            repo,
            repos,
        }
    }

    fn make_repos(root: &Path, remote: &Path, warm_pool: WarmPoolConfig) -> GitRepos {
        GitRepos::new(
            ReposConfig {
                repos_dir: root.join("data/repos"),
                envs_dir: root.join("data/envs"),
                git: Git::new("git", "/usr/local/bin:/usr/bin:/bin"),
                recipe: RecipeRunner {
                    supervisor: Arc::new(DirectSupervisor::new(root.join("data/units"))),
                    limits: UnitLimits {
                        memory_max: "1G".into(),
                        cpu_quota: "100%".into(),
                        tasks_max: 64,
                    },
                    timeout: std::time::Duration::from_secs(5),
                    logs_dir: root.join("data/logs/environments"),
                    path: vec!["/usr/local/bin".into(), "/usr/bin".into(), "/bin".into()],
                },
                warm_pool,
            },
            Arc::new(LocalAccess(remote.to_string_lossy().into_owned())),
        )
    }

    fn envs_dir(&self) -> PathBuf {
        self.root.join("data/envs")
    }

    fn warm_repo_dir(&self) -> PathBuf {
        self.envs_dir()
            .join(".warm")
            .join(self.repo.repo_id.to_string())
    }

    async fn prepare(&self, n: u128, branch: &str) -> EnvRef {
        Self::prepare_on(&self.repos, &self.repo, n, branch).await
    }

    async fn prepare_on(repos: &GitRepos, repo: &RepoRef, n: u128, branch: &str) -> EnvRef {
        let id = EnvironmentId(Uuid::from_u128(n));
        let prepared = repos
            .prepare(&PrepareRequest {
                environment_id: id,
                repo: repo.clone(),
                checkout: Checkout::Branch(branch.into()),
                base_branch: "main".into(),
            })
            .await
            .unwrap();
        EnvRef {
            environment_id: id,
            repo: repo.clone(),
            branch: Some(branch.into()),
            root_path: prepared.root_path,
            worktree_path: prepared.worktree_path,
            vars: BTreeMap::new(),
            path_prefix: Vec::new(),
            secrets: Vec::new(),
            extra_dirs: Vec::new(),
        }
    }
}

mod warm_pool_tests {
    use super::*;

    #[tokio::test]
    async fn warm_pool_recycles_gitignored_artifacts_and_purges_env_home_tmp_and_untracked_files() {
        let w = PoolWorld::new(WarmPoolConfig {
            per_repo: 2,
            min_free_bytes: 0,
        });
        let env1 = w.prepare(1, "saka/t1/s1").await;
        let wt1 = PathBuf::from(&env1.worktree_path);
        let root1 = PathBuf::from(&env1.root_path);

        std::fs::create_dir_all(wt1.join("node_modules")).unwrap();
        std::fs::write(wt1.join("node_modules/marker"), "warm-deps").unwrap();
        std::fs::create_dir_all(wt1.join("target")).unwrap();
        std::fs::write(wt1.join("target/artifact.o"), "warm-cargo").unwrap();
        std::fs::write(wt1.join(".env"), "SECRET=1").unwrap();
        std::fs::write(wt1.join(".env.local"), "TOKEN=top-secret").unwrap();
        std::fs::create_dir_all(wt1.join("apps/web")).unwrap();
        std::fs::write(wt1.join("apps/web/.env.production"), "API_KEY=leak").unwrap();
        std::fs::write(wt1.join("stray.txt"), "untracked").unwrap();
        std::fs::write(wt1.join("README.md"), "dirty-change\n").unwrap();
        std::fs::create_dir_all(root1.join("home")).unwrap();
        std::fs::write(root1.join("home/credentials"), "leaked-home").unwrap();
        std::fs::create_dir_all(root1.join("tmp")).unwrap();
        std::fs::write(root1.join("tmp/scratch"), "leaked-tmp").unwrap();

        w.repos.teardown(&env1).await.unwrap();
        assert!(!root1.exists());
        let slot0 = w.warm_repo_dir().join("slot-0");
        assert!(slot0.join(".git").exists());
        assert!(slot0.join("node_modules/marker").is_file());
        assert!(slot0.join("target/artifact.o").is_file());
        assert!(!slot0.join(".env").exists());
        assert!(!slot0.join(".env.local").exists());
        assert!(!slot0.join("apps/web/.env.production").exists());
        assert!(!slot0.join(".env.example").exists());
        assert!(!slot0.join("stray.txt").exists());

        let env2 = w.prepare(2, "saka/t2/s1").await;
        let wt2 = PathBuf::from(&env2.worktree_path);
        let root2 = PathBuf::from(&env2.root_path);
        let metrics = w.repos.worktree_pool_metrics();
        assert_eq!(metrics.hits, [("acme/app".to_string(), 1)]);
        assert_eq!(
            metrics.misses,
            [("acme/app".to_string(), "empty".to_string(), 1)]
        );
        assert_eq!(
            std::fs::read_to_string(wt2.join("node_modules/marker")).unwrap(),
            "warm-deps"
        );
        assert_eq!(
            std::fs::read_to_string(wt2.join("target/artifact.o")).unwrap(),
            "warm-cargo"
        );
        assert!(!wt2.join(".env").exists());
        assert!(!wt2.join(".env.local").exists());
        assert!(!wt2.join("apps/web/.env.production").exists());
        assert!(!wt2.join("stray.txt").exists());
        assert!(!root2.join("home").exists());
        assert!(!root2.join("tmp").exists());
        assert_eq!(
            std::fs::read_to_string(wt2.join("README.md")).unwrap(),
            "base\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt2.join(".env.example")).unwrap(),
            "PORT=3000\n"
        );
        assert_eq!(git(&wt2, &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn warm_pool_respects_per_repo_capacity_cap() {
        let w = PoolWorld::new(WarmPoolConfig {
            per_repo: 2,
            min_free_bytes: 0,
        });
        let env1 = w.prepare(1, "saka/cap/1").await;
        let env2 = w.prepare(2, "saka/cap/2").await;
        let env3 = w.prepare(3, "saka/cap/3").await;
        w.repos.teardown(&env1).await.unwrap();
        w.repos.teardown(&env2).await.unwrap();
        w.repos.teardown(&env3).await.unwrap();

        let count = std::fs::read_dir(w.warm_repo_dir())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("slot-"))
            })
            .count();
        assert_eq!(count, 2);
    }

    #[tokio::test]
    async fn low_disk_guard_prunes_idle_slots_skips_parking_and_falls_back_to_fresh() {
        let w = PoolWorld::new(WarmPoolConfig {
            per_repo: 2,
            min_free_bytes: 0,
        });
        let env1 = w.prepare(1, "saka/disk/1").await;
        w.repos.teardown(&env1).await.unwrap();
        assert!(w.warm_repo_dir().join("slot-0").exists());

        let tight = PoolWorld::make_repos(
            &w.root,
            &w.remote,
            WarmPoolConfig {
                per_repo: 2,
                min_free_bytes: u64::MAX,
            },
        );
        let env2 = PoolWorld::prepare_on(&tight, &w.repo, 2, "saka/disk/2").await;
        assert!(!w.warm_repo_dir().join("slot-0").exists());
        assert_eq!(
            tight.worktree_pool_metrics().misses,
            [("acme/app".to_string(), "low_disk".to_string(), 1)]
        );
        assert!(tight.worktree_pool_metrics().hits.is_empty());
        assert_eq!(
            git(Path::new(&env2.worktree_path), &["status", "--porcelain"]),
            ""
        );

        tight.teardown(&env2).await.unwrap();
        assert!(!Path::new(&env2.root_path).exists());
        assert!(!w.warm_repo_dir().join("slot-0").exists());
    }

    #[tokio::test]
    async fn corrupt_warm_slot_is_cleaned_and_falls_back_to_fresh_worktree() {
        let w = PoolWorld::new(WarmPoolConfig {
            per_repo: 2,
            min_free_bytes: 0,
        });
        let env1 = w.prepare(1, "saka/corrupt/1").await;
        w.repos.teardown(&env1).await.unwrap();
        let slot0 = w.warm_repo_dir().join("slot-0");
        assert!(slot0.join(".git").exists());
        std::fs::write(slot0.join(".git"), "gitdir: /nonexistent/corrupt/path\n").unwrap();

        let env2 = w.prepare(2, "saka/corrupt/2").await;
        assert!(!slot0.exists());
        assert_eq!(
            w.repos.worktree_pool_metrics().misses,
            [
                ("acme/app".to_string(), "corrupt".to_string(), 1),
                ("acme/app".to_string(), "empty".to_string(), 1),
            ]
        );
        assert!(w.repos.worktree_pool_metrics().hits.is_empty());
        assert_eq!(
            git(Path::new(&env2.worktree_path), &["status", "--porcelain"]),
            ""
        );
    }

    #[tokio::test]
    async fn disabled_warm_pool_never_creates_warm_directory() {
        let w = PoolWorld::new(WarmPoolConfig {
            per_repo: 0,
            min_free_bytes: 0,
        });
        let env1 = w.prepare(1, "saka/off/1").await;
        w.repos.teardown(&env1).await.unwrap();
        let env2 = w.prepare(2, "saka/off/2").await;
        w.repos.teardown(&env2).await.unwrap();

        assert!(!w.envs_dir().join(".warm").exists());
        assert!(w.repos.worktree_pool_metrics().hits.is_empty());
        assert_eq!(
            w.repos.worktree_pool_metrics().misses,
            [("acme/app".to_string(), "disabled".to_string(), 2)]
        );
    }

    #[tokio::test]
    async fn recipe_command_receives_per_slot_cargo_target_dir_when_cargo_home_is_set() {
        let w = PoolWorld::new(WarmPoolConfig {
            per_repo: 0,
            min_free_bytes: 0,
        });
        let mut env = w.prepare(1, "saka/cargo/1").await;
        env.vars.insert(
            "CARGO_HOME".into(),
            w.root.join("caches/cargo").to_string_lossy().into_owned(),
        );
        let outcome = w
            .repos
            .run_recipe_command(
                &env,
                &RecipeCommand {
                    phase: RecipePhase::Setup,
                    index: 0,
                    command: "printf '%s' \"$CARGO_TARGET_DIR\" > cargo-target.txt".into(),
                    run: None,
                    timeout_ms: None,
                },
            )
            .await
            .unwrap();
        assert!(outcome.succeeded(), "{outcome:?}");
        let got = std::fs::read_to_string(Path::new(&env.worktree_path).join("cargo-target.txt"))
            .unwrap();
        assert_eq!(
            got,
            Path::new(&env.worktree_path)
                .join("target")
                .to_string_lossy()
        );
    }
}
