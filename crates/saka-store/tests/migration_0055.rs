#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use std::fs;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use saka_core::identity::{FIRST_OWNER_ID, user_owner_key};
use saka_core::ids::{CredentialId, DeviceId, UserId};
use saka_core::time::Timestamp;
use saka_core::vocab::{DeviceKind, InstanceRole};
use saka_store::{Store, identity};
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn checksum(sql: &str) -> String {
    let hex: String = Sha256::digest(sql.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn migrations_before_55() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n[..4] < *"0055")
        })
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect()
}

fn names(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(sql).unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[test]
fn fresh_database_seeds_first_owner_user_and_enforces_schema_constraints() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("saka.db"),
        &dir.path().join("backups"),
        Timestamp(5_000),
    )
    .unwrap();

    assert_eq!(store.schema_version().unwrap(), Some(55));
    let owner_id = store.read(identity::first_owner_id).unwrap();
    assert_eq!(owner_id, Some(FIRST_OWNER_ID));
    let owner = store
        .read(|c| identity::user(c, FIRST_OWNER_ID))
        .unwrap()
        .unwrap();
    assert_eq!(owner.handle, "owner");
    assert_eq!(owner.display_name, "Owner");
    assert_eq!(owner.instance_role, InstanceRole::Owner);
    assert_eq!(owner.disabled_at, None);

    store
        .read(|c| {
            let broken: Option<String> = c
                .query_row("PRAGMA foreign_key_check", [], |r| r.get(0))
                .optional()?;
            assert_eq!(broken, None);
            let indexes = names(
                c,
                "SELECT name FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL
                   AND tbl_name IN ('project_member', 'credential', 'device', 'pairing_code', 'inbox_item')
                 ORDER BY name",
            );
            for expected in [
                "credential_user_idx",
                "device_one_local_cli",
                "device_user_idx",
                "inbox_item_assignee_idx",
                "pairing_code_live",
                "pairing_code_target_user_idx",
                "project_member_user_idx",
            ] {
                assert!(
                    indexes.iter().any(|name| name == expected),
                    "{expected} missing in {indexes:?}"
                );
            }
            Ok(())
        })
        .unwrap();

    let refused = [
        "INSERT INTO user (id, handle, display_name, instance_role, created_at, updated_at)
         VALUES ('00000000-0000-4000-8000-000000000002', 'a', 'Short', 'member', 1, 1)",
        "INSERT INTO user (id, handle, display_name, instance_role, created_at, updated_at)
         VALUES ('00000000-0000-4000-8000-000000000002', 'owner', 'Dup', 'member', 1, 1)",
        "INSERT INTO user (id, handle, display_name, instance_role, created_at, updated_at)
         VALUES ('00000000-0000-4000-8000-000000000002', 'valid', 'Bad Role', 'admin', 1, 1)",
        "INSERT INTO credential (id, user_id, name, passkey, created_at)
         VALUES ('00000000-0000-4000-8000-000000000009', '00000000-0000-4000-8000-999999999999', 'Key', '{}', 1)",
        "INSERT INTO device (id, user_id, name, kind, token_sha256, created_at)
         VALUES ('00000000-0000-4000-8000-000000000009', '00000000-0000-4000-8000-999999999999', 'Dev', 'client', 'tok', 1)",
        "INSERT INTO pairing_code (id, purpose, code_sha256, invite_payload, created_by, created_at, expires_at)
         VALUES ('00000000-0000-4000-8000-000000000009', 'invite', 'c1', NULL, 'owner', 1, 2)",
        "INSERT INTO pairing_code (id, purpose, code_sha256, invite_payload, created_by, created_at, expires_at)
         VALUES ('00000000-0000-4000-8000-000000000009', 'token', 'c2', '{}', 'owner', 1, 2)",
        "INSERT INTO pairing_code (id, purpose, code_sha256, invite_payload, created_by, created_at, expires_at)
         VALUES ('00000000-0000-4000-8000-000000000009', 'invite', 'c3', 'not-json', 'owner', 1, 2)",
    ];
    for sql in refused {
        let res = store.transact(|tx| {
            tx.execute(sql, [])?;
            Ok(())
        });
        assert!(res.is_err(), "{sql}");
    }
}

#[test]
fn legacy_database_migrates_credentials_devices_pairings_and_user_links_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saka.db");
    let cred_id = CredentialId(Uuid::from_u128(101));
    let session_id = Uuid::from_u128(102);
    let cli_device_id = DeviceId(Uuid::from_u128(103));
    let client_device_id = DeviceId(Uuid::from_u128(104));
    let pairing_id = Uuid::from_u128(105);
    let repo_id = Uuid::from_u128(106);
    let project_id = Uuid::from_u128(107);
    let spec_id = Uuid::from_u128(108);
    let rev_id = Uuid::from_u128(109);
    let work_item_id = Uuid::from_u128(110);
    let inbox_id = Uuid::from_u128(111);

    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migration (version INTEGER PRIMARY KEY, checksum TEXT NOT NULL,
               applied_at INTEGER NOT NULL) STRICT;",
        )
        .unwrap();
        for (i, sql) in migrations_before_55().iter().enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migration (version, checksum, applied_at) VALUES (?1, ?2, 10)",
                params![i64::try_from(i + 1).unwrap(), checksum(sql)],
            )
            .unwrap();
        }
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute(
            "INSERT INTO credential (id, name, passkey, created_at, last_used_at, revoked_at)
             VALUES (?1, 'Laptop', '{\"k\":1}', 100, 150, NULL)",
            [cred_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO login_session (id, credential_id, token_sha256, created_at, expires_at, revoked_at)
             VALUES (?1, ?2, 'sess-hash', 150, 999999, NULL)",
            params![session_id.to_string(), cred_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device (id, name, kind, token_sha256, created_at)
             VALUES (?1, 'Local CLI', 'local_cli', 'cli-hash', 90)",
            [cli_device_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device (id, name, kind, token_sha256, created_at)
             VALUES (?1, 'Phone', 'client', 'phone-hash', 120)",
            [client_device_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pairing_code (id, purpose, code_sha256, failed, created_by, created_at, expires_at)
             VALUES (?1, 'token', 'pair-hash', 1, 'operator:local', 200, 500000)",
            [pairing_id.to_string()],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO user_link (id, owner, integration_id, provider_user_id, login, display_name, email,
               state, relink_cause, access_nonce, access_ciphertext, access_expires_at, refresh_nonce,
               refresh_ciphertext, refresh_expires_at, linked_at, refreshed_at, created_at, updated_at)
             VALUES
               ('00000000-0000-4000-8000-000000000201', 'operator:local', 'github', 1, 'octo', 'Octo', 'a@example.com',
                'active', NULL, X'0102030405060708090a0b0c0d0e0f101112131415161718', X'aa', 900,
                X'0102030405060708090a0b0c0d0e0f101112131415161718', X'bb', 9000, 100, NULL, 100, 200),
               ('00000000-0000-4000-8000-000000000202', 'operator:local', 'gitlab', 2, 'old', 'Old', 'old@example.com',
                'active', NULL, X'0102030405060708090a0b0c0d0e0f101112131415161718', X'aa', 900,
                X'0102030405060708090a0b0c0d0e0f101112131415161718', X'bb', 9000, 100, NULL, 100, 150),
               ('00000000-0000-4000-8000-000000000203', 'operator:device:123', 'gitlab', 3, 'new', 'New', 'new@example.com',
                'active', NULL, X'0102030405060708090a0b0c0d0e0f101112131415161718', X'aa', 900,
                X'0102030405060708090a0b0c0d0e0f101112131415161718', X'bb', 9000, 100, NULL, 100, 250);
             INSERT INTO user_link_authorization (id, owner, integration_id, state, device_nonce, device_ciphertext,
               user_code, verification_uri, interval_secs, expires_at, failure, link_id, created_at, updated_at)
             VALUES
               ('00000000-0000-4000-8000-000000000211', 'operator:local', 'github', 'pending',
                X'0102030405060708090a0b0c0d0e0f101112131415161718', X'cc', 'ABCD-1234', 'https://gh/dev', 5, 900, NULL, NULL, 100, 100),
               ('00000000-0000-4000-8000-000000000212', 'operator:device:123', 'github', 'pending',
                X'0102030405060708090a0b0c0d0e0f101112131415161718', X'dd', 'EFGH-5678', 'https://gh/dev', 5, 900, NULL, NULL, 100, 200);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO repo (id, integration_id, provider, full_name, url, default_branch, created_at, updated_at)
             VALUES (?1, 'github', 'github', 'acme/app', 'https://github.com/acme/app', 'main', 1, 1)",
            [repo_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project (id, name, workspace_repo_id, project_path, base_branch, config_commit, created_at, updated_at)
             VALUES (?1, 'app', ?2, 'docs', 'main', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1)",
            params![project_id.to_string(), repo_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO spec (id, project_id, path, slug, title, state, priority, latest_revision_id, created_at, updated_at)
             VALUES (?1, ?2, 'docs/s.md', 's', 'S', 'ready', 0, ?3, 1, 1)",
            params![spec_id.to_string(), project_id.to_string(), rev_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO spec_revision (id, spec_id, project_id, source_commit, content_hash, context_hash, content, lint_ok, lint_issues, model, parser_version, created_at)
             VALUES (?1, ?2, ?3, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'h1', 'c1', X'00', 1, '[]', '{}', 6, 1)",
            params![rev_id.to_string(), spec_id.to_string(), project_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_item (id, project_id, origin, spec_id, spec_revision_id, step_id, step_index, task_key, work,
               repo_id, branch, state, version, created_at, updated_at)
             VALUES (?1, ?2, 'spec_step', ?3, ?4, 'S1', 1, 's/s1', 'do it', ?5, 'saka/s/s1', 'queued', 1, 1, 1)",
            params![
                work_item_id.to_string(),
                project_id.to_string(),
                spec_id.to_string(),
                rev_id.to_string(),
                repo_id.to_string(),
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO inbox_item (id, project_id, kind, subject, source_id, spec_id, state, params, action, opened_at)
             VALUES (?1, ?2, 'approval', 'spec', 's:1', ?3, 'open', '{}', '{\"kind\":\"approve_spec\",\"params\":{}}', 1)",
            params![inbox_id.to_string(), project_id.to_string(), spec_id.to_string()],
        )
        .unwrap();
    }

    let store = Store::open(&path, &dir.path().join("backups"), Timestamp(500)).unwrap();
    assert_eq!(store.migration().applied, vec![55]);
    assert!(store.migration().backup.is_some());

    let owner_id = store.read(identity::first_owner_id).unwrap().unwrap();
    assert_eq!(owner_id, FIRST_OWNER_ID);
    let owner = store
        .read(|c| identity::user(c, owner_id))
        .unwrap()
        .unwrap();
    assert_eq!(owner.handle, "owner");
    assert_eq!(owner.instance_role, InstanceRole::Owner);
    assert_eq!(owner.created_at, Timestamp(100));

    let session = store
        .read(|c| identity::session_by_token(c, "sess-hash", Timestamp(500)))
        .unwrap()
        .unwrap();
    assert_eq!(session.credential_id, cred_id);
    assert_eq!(session.user_id, owner_id);
    assert_eq!(session.instance_role, InstanceRole::Owner);

    let cli = store
        .read(|c| identity::device_auth_by_token(c, "cli-hash"))
        .unwrap()
        .unwrap();
    assert_eq!(cli.device.id, cli_device_id);
    assert_eq!(cli.device.kind, DeviceKind::LocalCli);
    assert_eq!(cli.device.user_id, owner_id);
    assert_eq!(cli.instance_role, InstanceRole::Owner);

    let client = store
        .read(|c| identity::device_auth_by_token(c, "phone-hash"))
        .unwrap()
        .unwrap();
    assert_eq!(client.device.id, client_device_id);
    assert_eq!(client.device.user_id, owner_id);

    let passkeys = store.read(identity::active_passkeys).unwrap();
    assert_eq!(passkeys.len(), 1);
    assert_eq!(passkeys[0].0, cred_id);

    let expected_owner_key = user_owner_key(owner_id);
    store
        .read(|c| {
            let link_owners = names(c, "SELECT owner || ':' || integration_id || ':' || login FROM user_link ORDER BY integration_id");
            assert_eq!(
                link_owners,
                vec![
                    format!("{expected_owner_key}:github:octo"),
                    format!("{expected_owner_key}:gitlab:new"),
                ]
            );
            let auth_rows = names(
                c,
                "SELECT id || ':' || owner || ':' || state FROM user_link_authorization ORDER BY id",
            );
            assert_eq!(
                auth_rows,
                vec![
                    format!("00000000-0000-4000-8000-000000000211:{expected_owner_key}:expired"),
                    format!("00000000-0000-4000-8000-000000000212:{expected_owner_key}:pending"),
                ]
            );
            let target_user: Option<String> = c.query_row(
                "SELECT target_user_id FROM pairing_code WHERE id = ?1",
                [pairing_id.to_string()],
                |r| r.get(0),
            )?;
            assert_eq!(target_user.as_deref(), Some(owner_id.to_string().as_str()));
            let broken: Option<String> = c
                .query_row("PRAGMA foreign_key_check", [], |r| r.get(0))
                .optional()?;
            assert_eq!(broken, None);
            Ok(())
        })
        .unwrap();

    store
        .transact(|tx| {
            tx.execute(
                "UPDATE inbox_item SET assignee_user_id = ?1 WHERE id = ?2",
                params![owner_id.to_string(), inbox_id.to_string()],
            )?;
            tx.execute(
                "UPDATE work_item SET triggered_by_user_id = ?1 WHERE id = ?2",
                params![owner_id.to_string(), work_item_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO project_member (project_id, user_id, role, added_by, created_at, updated_at)
                 VALUES (?1, ?2, 'architect', 'operator:local', 1, 1)",
                params![project_id.to_string(), owner_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

    let bad_fk = store.transact(|tx| {
        tx.execute(
            "UPDATE work_item SET triggered_by_user_id = ?1 WHERE id = ?2",
            params![
                UserId(Uuid::from_u128(999)).to_string(),
                work_item_id.to_string()
            ],
        )?;
        Ok(())
    });
    assert!(bad_fk.is_err());

    let bad_role = store.transact(|tx| {
        tx.execute(
            "UPDATE project_member SET role = 'owner' WHERE project_id = ?1",
            [project_id.to_string()],
        )?;
        Ok(())
    });
    assert!(bad_role.is_err());
}
