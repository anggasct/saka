#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use saka_core::identity::{Device, FIRST_OWNER_ID, InvitePayload, Pairing, ProjectMember, User};
use saka_core::ids::{DeviceId, PairingId, ProjectId, UserId};
use saka_core::time::Timestamp;
use saka_core::vocab::{DeviceKind, InstanceRole, PairingPurpose, ProjectRole};
use saka_store::identity::{self, NewDevice, NewPairing};
use saka_store::{Batch, Store};
use uuid::Uuid;

const NOW: Timestamp = Timestamp(1_000_000);

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("saka.db"),
        &dir.path().join("backups"),
        NOW,
    )
    .unwrap();
    (dir, store)
}

fn device(n: u128, kind: DeviceKind, hash: &str) -> NewDevice {
    NewDevice {
        device: Device {
            id: DeviceId(Uuid::from_u128(n)),
            user_id: FIRST_OWNER_ID,
            name: format!("device {n}"),
            kind,
            created_at: NOW,
            last_used_at: None,
            revoked_at: None,
        },
        token_sha256: hash.to_string(),
    }
}

fn pairing(n: u128, purpose: PairingPurpose, hash: &str, ttl: i64) -> NewPairing {
    NewPairing {
        pairing: Pairing {
            id: PairingId(Uuid::from_u128(n)),
            purpose,
            target_user_id: (purpose != PairingPurpose::Invite).then_some(FIRST_OWNER_ID),
            invite_payload: (purpose == PairingPurpose::Invite).then(|| InvitePayload {
                handle: format!("user-{n}"),
                display_name: format!("User {n}"),
                instance_role: InstanceRole::Member,
                projects: vec![],
            }),
            created_by: "operator:local".into(),
            created_at: NOW,
            expires_at: Timestamp(NOW.0 + ttl),
        },
        code_sha256: hash.to_string(),
    }
}

fn commit(store: &Store, f: impl FnOnce(&mut Batch)) {
    let mut batch = Batch::new(NOW);
    f(&mut batch);
    store.commit(&batch).unwrap();
}

#[test]
fn a_device_is_found_by_its_token_hash_until_it_is_revoked() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_devices.push(device(1, DeviceKind::Client, "h1"));
        b.new_devices.push(device(2, DeviceKind::LocalCli, "h2"));
    });
    let found = store.read(|c| identity::device_by_token(c, "h1")).unwrap();
    assert_eq!(found.unwrap().id, DeviceId(Uuid::from_u128(1)));
    assert!(
        store
            .read(|c| identity::device_by_token(c, "nope"))
            .unwrap()
            .is_none()
    );

    commit(&store, |b| {
        b.revoked_devices.push(DeviceId(Uuid::from_u128(1)));
        b.revoked_devices.push(DeviceId(Uuid::from_u128(2)));
    });
    assert!(
        store
            .read(|c| identity::device_by_token(c, "h1"))
            .unwrap()
            .is_none()
    );
    let local = store.read(|c| identity::device_by_token(c, "h2")).unwrap();
    assert!(local.is_some(), "the local CLI device is never revoked");
    let active = store.read(identity::active_devices).unwrap();
    assert_eq!(active.len(), 1);
}

#[test]
fn the_database_refuses_a_second_local_cli_device_and_a_duplicate_token() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_devices.push(device(1, DeviceKind::LocalCli, "h1"))
    });
    for bad in [
        device(2, DeviceKind::LocalCli, "h2"),
        device(3, DeviceKind::Client, "h1"),
    ] {
        let mut batch = Batch::new(NOW);
        batch.new_devices.push(bad);
        assert!(store.commit(&batch).is_err());
    }
}

#[test]
fn reissuing_the_local_cli_token_keeps_the_device_and_drops_the_old_hash() {
    let (_dir, store) = store();
    assert!(
        store
            .transact(|tx| identity::reissue_local_cli(tx, FIRST_OWNER_ID, "h2", NOW))
            .unwrap()
            .is_none()
    );
    commit(&store, |b| {
        b.new_devices.push(device(1, DeviceKind::LocalCli, "h1"))
    });
    let id = store
        .transact(|tx| identity::reissue_local_cli(tx, FIRST_OWNER_ID, "h2", NOW))
        .unwrap();
    assert_eq!(id, Some(DeviceId(Uuid::from_u128(1))));
    assert!(
        store
            .read(|c| identity::device_by_token(c, "h1"))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .read(|c| identity::device_by_token(c, "h2"))
            .unwrap()
            .is_some()
    );
}

#[test]
fn touching_a_device_writes_at_most_once_a_minute() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_devices.push(device(1, DeviceKind::Client, "h1"))
    });
    let id = DeviceId(Uuid::from_u128(1));
    let used = |store: &Store| {
        store
            .read(|c| identity::device(c, id))
            .unwrap()
            .unwrap()
            .last_used_at
    };
    store
        .transact(|tx| identity::touch_device(tx, id, Timestamp(10_000)))
        .unwrap();
    store
        .transact(|tx| identity::touch_device(tx, id, Timestamp(20_000)))
        .unwrap();
    assert_eq!(used(&store), Some(Timestamp(10_000)));
    store
        .transact(|tx| identity::touch_device(tx, id, Timestamp(70_000)))
        .unwrap();
    assert_eq!(used(&store), Some(Timestamp(70_000)));
}

#[test]
fn a_code_is_claimed_once_for_its_purpose_while_it_lives() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_pairings
            .push(pairing(1, PairingPurpose::Token, "c1", 300_000));
        b.new_pairings
            .push(pairing(2, PairingPurpose::Setup, "c2", 900_000));
    });
    let claim = |hash: &str, purposes: &[PairingPurpose], at: i64| {
        store
            .transact(|tx| identity::claim_pairing(tx, hash, purposes, Timestamp(at)))
            .unwrap()
    };
    assert!(
        claim(
            "c1",
            &[PairingPurpose::Setup, PairingPurpose::Passkey],
            NOW.0
        )
        .is_none()
    );
    let got = claim("c1", &[PairingPurpose::Token], NOW.0 + 1).unwrap();
    assert_eq!(
        (got.id, got.purpose),
        (PairingId(Uuid::from_u128(1)), PairingPurpose::Token)
    );
    assert!(
        claim("c1", &[PairingPurpose::Token], NOW.0 + 2).is_none(),
        "used"
    );
    assert!(claim("c2", &[PairingPurpose::Setup], NOW.0 + 899_999).is_some());
}

#[test]
fn an_expired_code_cannot_be_claimed_and_the_boundary_is_exclusive() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_pairings
            .push(pairing(1, PairingPurpose::Token, "c1", 300_000));
        b.new_pairings
            .push(pairing(2, PairingPurpose::Token, "c2", 300_000));
    });
    let claim = |hash: &str, at: i64| {
        store
            .transact(|tx| {
                identity::claim_pairing(tx, hash, &[PairingPurpose::Token], Timestamp(at))
            })
            .unwrap()
    };
    assert!(claim("c1", NOW.0 + 300_000).is_none());
    assert!(claim("c2", NOW.0 + 299_999).is_some());
}

#[test]
fn five_wrong_guesses_void_every_live_code_of_that_purpose_only() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_pairings
            .push(pairing(1, PairingPurpose::Token, "c1", 300_000));
        b.new_pairings
            .push(pairing(2, PairingPurpose::Setup, "c2", 900_000));
    });
    let claim = |hash: &str, purpose: PairingPurpose| {
        store
            .transact(|tx| identity::claim_pairing(tx, hash, &[purpose], Timestamp(NOW.0 + 1)))
            .unwrap()
    };
    for _ in 0..5 {
        assert!(claim("wrong", PairingPurpose::Token).is_none());
    }
    assert!(claim("c1", PairingPurpose::Token).is_none());
    assert!(
        claim("c2", PairingPurpose::Setup).is_some(),
        "other purposes keep their attempts"
    );
}

#[test]
fn old_codes_are_pruned_when_a_new_one_is_stored() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_pairings
            .push(pairing(1, PairingPurpose::Token, "old", 1_000))
    });
    let later = Timestamp(NOW.0 + 2 * 24 * 60 * 60 * 1000);
    let mut batch = Batch::new(later);
    batch.new_pairings.push(NewPairing {
        pairing: Pairing {
            created_at: later,
            expires_at: Timestamp(later.0 + 300_000),
            ..pairing(2, PairingPurpose::Token, "new", 0).pairing
        },
        code_sha256: "new".into(),
    });
    store.commit(&batch).unwrap();
    let rows: i64 = store
        .read(|c| Ok(c.query_row("SELECT count(*) FROM pairing_code", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn setup_is_required_until_a_passkey_exists() {
    let (_dir, store) = store();
    assert_eq!(store.read(identity::active_credentials).unwrap(), 0);
    store
        .transact(|tx| {
            tx.execute(
                "INSERT INTO credential (id, user_id, name, passkey, created_at)
                 VALUES ('00000000-0000-0000-0000-00000000000c', ?1, 'Laptop', '{}', 1)",
                [FIRST_OWNER_ID.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.read(identity::active_credentials).unwrap(), 1);
    assert_eq!(
        store.read(identity::active_credential_list).unwrap().len(),
        1
    );
}

fn credential(n: u128) -> identity::NewCredential {
    identity::NewCredential {
        credential: saka_core::identity::Credential {
            id: saka_core::ids::CredentialId(Uuid::from_u128(n)),
            user_id: FIRST_OWNER_ID,
            name: format!("key {n}"),
            created_at: NOW,
            last_used_at: None,
            revoked_at: None,
        },
        passkey: "{}".into(),
    }
}

fn session(n: u128, credential: u128, hash: &str, ttl: i64) -> identity::NewSession {
    identity::NewSession {
        id: saka_core::ids::LoginSessionId(Uuid::from_u128(n)),
        credential_id: saka_core::ids::CredentialId(Uuid::from_u128(credential)),
        token_sha256: hash.into(),
        created_at: NOW,
        expires_at: Timestamp(NOW.0 + ttl),
    }
}

#[test]
fn a_session_is_found_until_it_expires_is_revoked_or_its_passkey_is_revoked() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_credentials.push(credential(1));
        b.new_credentials.push(credential(2));
        b.new_sessions.push(session(10, 1, "s1", 1_000));
        b.new_sessions.push(session(11, 1, "s2", 1_000));
        b.new_sessions.push(session(12, 2, "s3", 1_000));
    });
    let find = |hash: &str, at: i64| {
        store
            .read(|c| identity::session_by_token(c, hash, Timestamp(at)))
            .unwrap()
    };
    assert!(find("s1", NOW.0 + 999).is_some());
    assert!(
        find("s1", NOW.0 + 1_000).is_none(),
        "the expiry instant is exclusive"
    );
    assert!(find("unknown", NOW.0).is_none());

    commit(&store, |b| {
        b.revoked_sessions
            .push(saka_core::ids::LoginSessionId(Uuid::from_u128(11)))
    });
    assert!(find("s2", NOW.0).is_none());
    assert!(find("s1", NOW.0).is_some());

    commit(&store, |b| {
        b.revoked_credentials
            .push(saka_core::ids::CredentialId(Uuid::from_u128(1)))
    });
    assert!(
        find("s1", NOW.0).is_none(),
        "revoking a passkey ends its sessions"
    );
    assert!(find("s3", NOW.0).is_some());
    assert_eq!(store.read(identity::active_credentials).unwrap(), 1);
}

#[test]
fn a_login_stamps_the_passkey_and_keeps_the_stored_key_unless_it_changed() {
    let (_dir, store) = store();
    commit(&store, |b| b.new_credentials.push(credential(1)));
    let id = saka_core::ids::CredentialId(Uuid::from_u128(1));
    let stored = |store: &Store| store.read(identity::active_passkeys).unwrap().remove(0).1;
    commit(&store, |b| {
        b.credential_logins.push(identity::CredentialLogin {
            id,
            at: Timestamp(50),
            passkey: None,
        });
    });
    assert_eq!(stored(&store), "{}");
    commit(&store, |b| {
        b.credential_logins.push(identity::CredentialLogin {
            id,
            at: Timestamp(60),
            passkey: Some("{\"counter\":2}".into()),
        });
    });
    assert_eq!(stored(&store), "{\"counter\":2}");
    let found = store
        .read(|c| identity::credential(c, id))
        .unwrap()
        .unwrap();
    assert_eq!(found.last_used_at, Some(Timestamp(60)));
}

#[test]
fn peeking_a_code_does_not_spend_it_but_a_miss_still_counts() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_pairings
            .push(pairing(1, PairingPurpose::Setup, "c1", 900_000))
    });
    let peek = |hash: &str| {
        store
            .transact(|tx| {
                identity::peek_pairing(tx, hash, &[PairingPurpose::Setup], Timestamp(NOW.0 + 1))
            })
            .unwrap()
    };
    assert!(peek("c1").is_some());
    assert!(peek("c1").is_some());
    let claim = |hash: &str| {
        store
            .transact(|tx| {
                identity::claim_pairing(tx, hash, &[PairingPurpose::Setup], Timestamp(NOW.0 + 1))
            })
            .unwrap()
    };
    assert!(claim("c1").is_some());
    assert!(peek("c1").is_none());
    commit(&store, |b| {
        b.new_pairings
            .push(pairing(2, PairingPurpose::Setup, "c2", 900_000))
    });
    for _ in 0..5 {
        assert!(peek("wrong").is_none());
    }
    assert!(peek("c2").is_none(), "five misses void the live codes");
}

#[test]
fn wrong_guesses_do_not_burn_other_live_invites_while_per_code_failures_do() {
    let (_dir, store) = store();
    commit(&store, |b| {
        b.new_pairings
            .push(pairing(10, PairingPurpose::Invite, "inv1", 300_000));
        b.new_pairings
            .push(pairing(11, PairingPurpose::Invite, "inv2", 300_000));
    });
    let claim = |hash: &str| {
        store
            .transact(|tx| {
                identity::claim_pairing(tx, hash, &[PairingPurpose::Invite], Timestamp(NOW.0 + 1))
            })
            .unwrap()
    };
    for _ in 0..5 {
        assert!(claim("wrong-guess").is_none());
    }
    assert!(claim("inv1").is_some());
    for _ in 0..5 {
        store
            .transact(|tx| identity::record_pairing_failure(tx, PairingId(Uuid::from_u128(11))))
            .unwrap();
    }
    assert!(claim("inv2").is_none());
}

#[test]
fn disabling_a_user_revokes_sessions_devices_and_live_pairings_and_hides_passkeys() {
    let (_dir, store) = store();
    let alice = UserId(Uuid::from_u128(50));
    let mut alice_cred = credential(51);
    alice_cred.credential.user_id = alice;
    let mut alice_dev = device(52, DeviceKind::Client, "alice-dev-hash");
    alice_dev.device.user_id = alice;
    let mut alice_pairing = pairing(53, PairingPurpose::Token, "alice-pair-hash", 300_000);
    alice_pairing.pairing.target_user_id = Some(alice);

    commit(&store, |b| {
        b.new_users.push(User {
            id: alice,
            handle: "alice".into(),
            display_name: "Alice".into(),
            instance_role: InstanceRole::Member,
            disabled_at: None,
            created_at: NOW,
            updated_at: NOW,
        });
        b.new_credentials.push(alice_cred);
        b.new_sessions.push(session(54, 51, "alice-sess", 10_000));
        b.new_devices.push(alice_dev);
        b.new_pairings.push(alice_pairing);
    });

    assert_eq!(store.read(identity::active_passkeys).unwrap().len(), 1);
    assert!(
        store
            .read(|c| identity::session_by_token(c, "alice-sess", NOW))
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .read(|c| identity::device_by_token(c, "alice-dev-hash"))
            .unwrap()
            .is_some()
    );

    commit(&store, |b| {
        b.disabled_users.push(alice);
    });

    assert_eq!(store.read(identity::active_passkeys).unwrap().len(), 0);
    assert!(
        store
            .read(|c| identity::session_by_token(c, "alice-sess", NOW))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .read(|c| identity::device_by_token(c, "alice-dev-hash"))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .transact(|tx| identity::claim_pairing(
                tx,
                "alice-pair-hash",
                &[PairingPurpose::Token],
                Timestamp(NOW.0 + 1)
            ))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .read(|c| identity::user(c, alice))
            .unwrap()
            .unwrap()
            .disabled_at
            .is_some()
    );

    commit(&store, |b| {
        b.enabled_users.push(alice);
    });
    assert!(
        store
            .read(|c| identity::user(c, alice))
            .unwrap()
            .unwrap()
            .disabled_at
            .is_none()
    );
}

#[test]
fn project_memberships_and_handle_uniqueness_round_trip() {
    let (_dir, store) = store();
    let project_id = ProjectId(Uuid::from_u128(70));
    let bob = UserId(Uuid::from_u128(71));
    store
        .transact(|tx| {
            tx.execute(
                "INSERT INTO repo (id, integration_id, provider, full_name, url, default_branch, created_at, updated_at)
                 VALUES ('00000000-0000-0000-0000-000000000069', 'github', 'github', 'acme/app', 'https://github.com/acme/app', 'main', 1, 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO project (id, name, workspace_repo_id, project_path, base_branch, config_commit, created_at, updated_at)
                 VALUES (?1, 'app', '00000000-0000-0000-0000-000000000069', 'docs', 'main', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1)",
                [project_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

    commit(&store, |b| {
        b.new_users.push(User {
            id: bob,
            handle: "bob".into(),
            display_name: "Bob".into(),
            instance_role: InstanceRole::Member,
            disabled_at: None,
            created_at: NOW,
            updated_at: NOW,
        });
        b.new_pairings
            .push(pairing(72, PairingPurpose::Invite, "inv-carol", 300_000));
        b.project_members.push(ProjectMember {
            project_id,
            user_id: bob,
            role: ProjectRole::Developer,
            added_by: "operator:local".into(),
            created_at: NOW,
            updated_at: NOW,
        });
    });

    assert_eq!(
        store
            .read(|c| identity::project_role(c, project_id, bob))
            .unwrap(),
        Some(ProjectRole::Developer)
    );
    assert_eq!(
        store
            .read(|c| identity::user_memberships(c, bob))
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .read(|c| identity::user_handle_taken(c, "bob", NOW))
            .unwrap()
    );
    assert!(
        store
            .read(|c| identity::user_handle_taken(c, "user-72", NOW))
            .unwrap()
    );
    assert!(
        !store
            .read(|c| identity::user_handle_taken(c, "free-handle", NOW))
            .unwrap()
    );

    commit(&store, |b| {
        b.project_members.push(ProjectMember {
            project_id,
            user_id: bob,
            role: ProjectRole::Architect,
            added_by: "operator:local".into(),
            created_at: NOW,
            updated_at: Timestamp(NOW.0 + 10),
        });
    });
    assert_eq!(
        store
            .read(|c| identity::project_role(c, project_id, bob))
            .unwrap(),
        Some(ProjectRole::Architect)
    );

    commit(&store, |b| {
        b.removed_project_members.push((project_id, bob));
    });
    assert_eq!(
        store
            .read(|c| identity::project_role(c, project_id, bob))
            .unwrap(),
        None
    );
}
