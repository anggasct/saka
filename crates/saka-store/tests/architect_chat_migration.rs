#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use std::fs;
use std::path::Path;

use rusqlite::{Connection, params};
use saka_core::time::Timestamp;
use saka_store::Store;
use sha2::{Digest, Sha256};

const ROWS: &str = "
    INSERT INTO repo (id, integration_id, provider, full_name, url, default_branch, created_at, updated_at)
      VALUES ('r1', 'github', 'github', 'acme/app', 'https://github.com/acme/app', 'main', 1, 1);
    INSERT INTO project (id, name, workspace_repo_id, project_path, base_branch, config_commit, created_at, updated_at)
      VALUES ('p1', 'app', 'r1', 'docs', 'main', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1);
    INSERT INTO spec_draft (id, project_id, path, slug, idea, locale, mode, context_paths, state, attempt,
        current_attempt_id, retries, queued_at, version, created_by, created_at, updated_at, target_kind, kind)
      VALUES ('d1', 'p1', 'docs/specs/old.md', 'old', 'idea', 'en', 'session', '[]', 'drafting', 1,
        'a1', 0, 1, 2, 'operator:local', 1, 2, 'new', 'feature');
    INSERT INTO spec_draft_attempt (id, spec_draft_id, project_id, attempt, trigger, state, budget, started_at)
      VALUES ('a1', 'd1', 'p1', 1, 'auto', 'running', '{}', 1);
    INSERT INTO environment (id, project_id, spec_draft_id, spec_draft_attempt_id, repo_id, root_path, worktree_path,
        base_sha, state, created_at, updated_at)
      VALUES ('e1', 'p1', 'd1', 'a1', 'r1', '/r', '/r/wt', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'ready', 1, 1);
    INSERT INTO session (id, project_id, spec_draft_id, spec_draft_attempt_id, environment_id, cli, account, state,
        runner_unit, socket_path, log_path, created_at, updated_at)
      VALUES ('x1', 'p1', 'd1', 'a1', 'e1', 'claude', 'default', 'running', 'u1', '/s', '/l', 1, 1);
    INSERT INTO spec_draft_lint_round (attempt_id, round, spec_draft_id, project_id, session_id, turn, outcome,
        bytes, content, content_hash, parser_version, issues, decisions_open, created_at)
      VALUES ('a1', 1, 'd1', 'p1', 'x1', 1, 'passed', 3, X'616263',
        'sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 6, '[]', 0, 2);
";

fn checksum(sql: &str) -> String {
    let hex: String = Sha256::digest(sql.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn earlier_migrations() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n[..4] < *"0052")
        })
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect()
}

#[test]
fn architect_chat_migration_keeps_old_rows_and_enforces_checks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saka.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migration (version INTEGER PRIMARY KEY, checksum TEXT NOT NULL,
               applied_at INTEGER NOT NULL) STRICT;",
        )
        .unwrap();
        for (i, sql) in earlier_migrations().iter().enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migration (version, checksum, applied_at) VALUES (?1, ?2, 1)",
                params![i64::try_from(i + 1).unwrap(), checksum(sql)],
            )
            .unwrap();
        }
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        conn.execute_batch(ROWS).unwrap();
    }
    let store = Store::open(&path, &dir.path().join("backups"), Timestamp(10)).unwrap();
    assert_eq!(
        store.migration().applied,
        (52..=saka_store::latest_migration()).collect::<Vec<_>>()
    );
    drop(store);

    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();

    let old_draft: (Option<String>, String, String) = conn
        .query_row(
            "SELECT path, target_kind, registered_specs FROM spec_draft WHERE id = 'd1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        old_draft,
        (
            Some("docs/specs/old.md".to_string()),
            "new".to_string(),
            "[]".to_string()
        )
    );
    let old_round: (String, Option<i64>) = conn
        .query_row(
            "SELECT scope, files FROM spec_draft_lint_round WHERE attempt_id = 'a1' AND round = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(old_round, ("target".to_string(), None));

    conn.execute(
        "INSERT INTO spec_draft (id, project_id, path, slug, idea, locale, mode, context_paths, state, attempt,
           current_attempt_id, retries, queued_at, version, created_by, created_at, updated_at, finished_at,
           target_kind, kind)
         VALUES ('c1', 'p1', NULL, NULL, 'hello', 'en', 'session', '[]', 'succeeded', 1, 'ac1', 0, 1, 2,
           'operator:local', 1, 2, 3, 'none', 'feature')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO spec_draft_attempt (id, spec_draft_id, project_id, attempt, trigger, state, budget, started_at)
         VALUES ('ac1', 'c1', 'p1', 1, 'auto', 'running', '{}', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO spec_draft_lint_round (attempt_id, round, spec_draft_id, project_id, session_id, turn, outcome,
           scope, files, bytes, content, content_hash, parser_version, issues, decisions_open, created_at)
         VALUES ('ac1', 12, 'c1', 'p1', 'xc1', 12, 'passed', 'changes', 0, NULL, NULL, NULL, 6, '[]', 0, 2)",
        [],
    )
    .unwrap();

    let refused = [
        "INSERT INTO spec_draft (id, project_id, path, slug, idea, locale, mode, context_paths, state, attempt,
           retries, queued_at, version, created_by, created_at, updated_at, target_kind)
         VALUES ('bad1', 'p1', 'docs/specs/x.md', 'x', 'hi', 'en', 'session', '[]', 'queued', 0, 0, 1, 1,
           'operator:local', 1, 1, 'none')",
        "INSERT INTO spec_draft (id, project_id, path, slug, idea, locale, mode, context_paths, state, attempt,
           retries, queued_at, version, created_by, created_at, updated_at, target_kind)
         VALUES ('bad2', 'p1', NULL, NULL, 'hi', 'en', 'session', '[]', 'queued', 0, 0, 1, 1,
           'operator:local', 1, 1, 'new')",
        "INSERT INTO spec_draft (id, project_id, path, slug, idea, locale, mode, context_paths, state, attempt,
           retries, queued_at, version, created_by, created_at, updated_at, target_kind)
         VALUES ('bad3', 'p1', NULL, NULL, 'hi', 'en', 'draft', '[]', 'queued', 0, 0, 1, 1,
           'operator:local', 1, 1, 'none')",
        "INSERT INTO spec_draft (id, project_id, path, slug, idea, locale, mode, context_paths, state, attempt,
           current_attempt_id, retries, queued_at, version, created_by, created_at, updated_at, finished_at, target_kind)
         VALUES ('bad4', 'p1', 'docs/specs/y.md', 'y', 'hi', 'en', 'draft', '[]', 'succeeded', 1, 'a2', 0, 1, 2,
           'operator:local', 1, 2, 3, 'new')",
        "INSERT INTO spec_draft (id, project_id, path, slug, idea, locale, mode, context_paths, state, attempt,
           current_attempt_id, retries, queued_at, spec_id, version, created_by, created_at, updated_at, finished_at, target_kind)
         VALUES ('bad5', 'p1', 'docs/specs/z.md', 'z', 'hi', 'en', 'draft', '[]', 'succeeded', 1, 'a3', 0, 1, 's1', 2,
           'operator:local', 1, 2, 3, 'new')",
        "INSERT INTO spec_draft_lint_round (attempt_id, round, spec_draft_id, project_id, session_id, turn, outcome,
           scope, files, bytes, content, content_hash, parser_version, issues, decisions_open, created_at)
         VALUES ('ac1', 2, 'c1', 'p1', 'xc2', 2, 'passed', 'changes', 1, 3, X'616263',
           'sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 6, '[]', 0, 2)",
    ];
    for sql in refused {
        assert!(conn.execute(sql, []).is_err(), "{sql}");
    }
}
