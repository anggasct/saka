#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use rusqlite::{Connection, params};
use saka_core::time::Timestamp;
use saka_store::Store;
use sha2::{Digest, Sha256};

const BEFORE: [&str; 24] = [
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_spec_model.sql"),
    include_str!("../migrations/0003_spec_approval.sql"),
    include_str!("../migrations/0004_environment_teardown_failed.sql"),
    include_str!("../migrations/0005_agent_runtime.sql"),
    include_str!("../migrations/0006_task_environment.sql"),
    include_str!("../migrations/0007_toolchain_blockers.sql"),
    include_str!("../migrations/0008_secrets.sql"),
    include_str!("../migrations/0009_spec_context.sql"),
    include_str!("../migrations/0010_webhook_delivery.sql"),
    include_str!("../migrations/0011_run_owner_and_spec_drafts.sql"),
    include_str!("../migrations/0012_multi_repo_bindings.sql"),
    include_str!("../migrations/0013_path_scope.sql"),
    include_str!("../migrations/0014_user_link.sql"),
    include_str!("../migrations/0015_project_authorship.sql"),
    include_str!("../migrations/0016_user_token_blocker.sql"),
    include_str!("../migrations/0017_environment_docs.sql"),
    include_str!("../migrations/0018_docs_change_requests.sql"),
    include_str!("../migrations/0019_project_workflow.sql"),
    include_str!("../migrations/0020_hook_run.sql"),
    include_str!("../migrations/0021_external_changes.sql"),
    include_str!("../migrations/0022_taken_over_resolution.sql"),
    include_str!("../migrations/0023_review.sql"),
    include_str!("../migrations/0024_branch_moved_blocker.sql"),
];

const ROWS: &str = "
    INSERT INTO repo (id, integration_id, provider, full_name, url, default_branch, created_at, updated_at)
      VALUES ('r1', 'github', 'github', 'acme/app', 'https://github.com/acme/app', 'main', 1, 1);
    INSERT INTO project (id, name, workspace_repo_id, project_path, base_branch, config_commit, created_at, updated_at)
      VALUES ('p1', 'app', 'r1', 'docs', 'main', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1);
    INSERT INTO work_item (id, project_id, origin, task_key, work, repo_id, branch, state, stage, stage_phase, version,
      created_at, updated_at)
      VALUES ('w1', 'p1', 'external_change', 'app#1', 'x', 'r1', 'feature/old', 'in_stage', 'merge',
              'awaiting_merge', 1, 1, 1);
    INSERT INTO stage_run (id, work_item_id, project_id, stage, attempt, state, trigger, entry_phase, created_at, updated_at)
      VALUES ('run1', 'w1', 'p1', 'merge', 1, 'running', 'auto', 'awaiting_ci', 1, 1);
";

fn checksum(sql: &str) -> String {
    let hex: String = Sha256::digest(sql.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn phase(conn: &Connection, id: &str, phase: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO work_item (id, project_id, origin, task_key, work, repo_id, branch, state, stage, stage_phase,
           version, created_at, updated_at)
         VALUES (?1, 'p1', 'external_change', ?1, 'w', 'r1', ?1, 'in_stage', 'merge', ?2, 1, 1, 1)",
        params![id, phase],
    )
}

#[test]
fn the_merge_queue_migration_keeps_rows_and_opens_the_queue_phases_and_the_queued_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saka.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migration (version INTEGER PRIMARY KEY, checksum TEXT NOT NULL,
               applied_at INTEGER NOT NULL) STRICT;",
        )
        .unwrap();
        for (i, sql) in BEFORE.iter().enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migration (version, checksum, applied_at) VALUES (?1, ?2, 1)",
                params![i64::try_from(i + 1).unwrap(), checksum(sql)],
            )
            .unwrap();
        }
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        conn.execute_batch(ROWS).unwrap();
        assert!(phase(&conn, "w0", "queued").is_err());
    }
    let store = Store::open(&path, &dir.path().join("backups"), Timestamp(10)).unwrap();
    assert_eq!(
        store.migration().applied,
        vec![
            25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46,
            47, 48, 49, 50, 51, 52, 53, 54, 55
        ]
    );
    drop(store);

    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    let (stage_phase, queued_at): (String, Option<i64>) = conn
        .query_row(
            "SELECT w.stage_phase, r.queued_at FROM work_item w JOIN stage_run r ON r.work_item_id = w.id
             WHERE w.id = 'w1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((stage_phase.as_str(), queued_at), ("awaiting_merge", None));

    phase(&conn, "w2", "queued").unwrap();
    phase(&conn, "w3", "integrating").unwrap();
    assert!(phase(&conn, "w4", "rebasing").is_err());
    conn.execute("UPDATE stage_run SET queued_at = 42 WHERE id = 'run1'", [])
        .unwrap();
    let at: i64 = conn
        .query_row(
            "SELECT queued_at FROM stage_run WHERE id = 'run1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(at, 42);

    let native: i64 = conn
        .query_row(
            "SELECT queue_native FROM stage_run WHERE id = 'run1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        native, 0,
        "existing runs are not handed to a provider queue"
    );
    conn.execute(
        "UPDATE stage_run SET queue_native = 1 WHERE id = 'run1'",
        [],
    )
    .unwrap();
    assert!(
        conn.execute(
            "UPDATE stage_run SET queue_native = 2 WHERE id = 'run1'",
            []
        )
        .is_err()
    );
}
