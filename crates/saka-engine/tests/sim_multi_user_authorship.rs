#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use saka_core::authorship::{GitIdentity, UserLink};
use saka_core::identity::{FIRST_OWNER_ID, ProjectMember, User, user_owner_key};
use saka_core::ids::{ProjectId, UserId, WorkItemId};
use saka_core::rejection::Rejection;
use saka_core::secret::SecretScope;
use saka_core::time::Timestamp;
use saka_core::vocab::{
    AuthorizationState, AuthorshipMode, InstanceRole, ProjectRole, UserTokenKind, WorkItemState,
};
use saka_engine::{EngineError, OPERATOR};
use saka_ports::{Clock, Sealed, SecretStore};
use saka_store::Batch;
use saka_testkit::{DeviceAnswer, Operator, Sim, SimConfig, one_step_spec};
use uuid::Uuid;

const GITHUB: &str = "github";
const STEPS: usize = 6_000;

fn sim() -> Sim {
    Sim::new(SimConfig {
        operator: Operator {
            start: true,
            retry: vec![],
            ..Operator::default()
        },
        ..SimConfig::default()
    })
}

fn seed_user(
    sim: &Sim,
    id: UserId,
    handle: &str,
    role: InstanceRole,
    created_at: Timestamp,
    project: Option<(ProjectId, ProjectRole)>,
) {
    let mut batch = Batch::new(created_at);
    batch.new_users.push(User {
        id,
        handle: handle.into(),
        display_name: handle.into(),
        instance_role: role,
        disabled_at: None,
        created_at,
        updated_at: created_at,
    });
    if let Some((project_id, proj_role)) = project {
        batch.project_members.push(ProjectMember {
            project_id,
            user_id: id,
            role: proj_role,
            added_by: user_owner_key(FIRST_OWNER_ID),
            created_at,
            updated_at: created_at,
        });
    }
    sim.engine().store().commit(&batch).unwrap();
}

fn link_as(sim: &mut Sim, user_id: UserId, gh_id: u64, login: &str, name: &str) -> UserLink {
    sim.clock.advance(1);
    sim.world.accounts().set_user(gh_id, login, Some(name));
    let owner = user_owner_key(user_id);
    let engine = sim.engine();
    let cause = engine.cause(&owner);
    let started = sim
        .block_on(engine.start_user_link_for(GITHUB, &owner, &cause, None))
        .unwrap();
    sim.world.accounts().answer(DeviceAnswer::Approve);
    let auth_id = started.authorization.id;
    assert!(sim.run_until(500, |s| {
        s.engine()
            .user_link_authorization(GITHUB, &owner, auth_id)
            .unwrap()
            .authorization
            .state
            == AuthorizationState::Completed
    }));
    sim.engine().user_link(GITHUB, &owner).unwrap()
}

fn access_token_for(sim: &Sim, user_id: UserId) -> String {
    let owner = user_owner_key(user_id);
    let link = sim.engine().user_link(GITHUB, &owner).unwrap();
    let row = sim
        .engine()
        .store()
        .read(|c| saka_store::user_link::user_link_by_id(c, link.id))
        .unwrap()
        .unwrap();
    let sealed = Sealed {
        nonce: row.access.nonce,
        ciphertext: row.access.ciphertext,
    };
    let scope = SecretScope::UserLinkToken {
        link_id: link.id,
        kind: UserTokenKind::Access,
    };
    sim.world
        .open(&scope, &sealed)
        .unwrap()
        .expose()
        .to_string()
}

fn approve_spec_as(sim: &Sim, path: &str, title: &str, actor: &str) -> WorkItemId {
    let view = sim.register(path, &one_step_spec(title, ""));
    assert!(view.lint_ok, "{:?}", view.issues);
    let engine = sim.engine();
    let cause = engine.cause(actor);
    engine
        .approve_spec_with(view.spec_id, view.revision_id, None, &cause, None)
        .unwrap();
    let tasks = engine
        .work_items(
            &saka_engine::WorkItemFilter {
                project: Some(sim.project_id),
                spec: Some(view.spec_id),
                states: Vec::new(),
                allowed_projects: None,
            },
            &saka_engine::Page {
                after: None,
                limit: 10,
            },
        )
        .unwrap()
        .items;
    assert_eq!(tasks.len(), 1);
    tasks[0].task.item.id
}

#[test]
fn two_developers_run_user_mode_tasks_under_their_own_linked_accounts() {
    let mut sim = sim();
    let now = sim.clock.now();
    let dev_a = UserId(Uuid::from_u128(0xA001));
    let dev_b = UserId(Uuid::from_u128(0xB002));
    seed_user(
        &sim,
        dev_a,
        "alice",
        InstanceRole::Member,
        now,
        Some((sim.project_id, ProjectRole::Developer)),
    );
    seed_user(
        &sim,
        dev_b,
        "bob",
        InstanceRole::Member,
        now,
        Some((sim.project_id, ProjectRole::Developer)),
    );

    let owner_link = link_as(&mut sim, FIRST_OWNER_ID, 1, "owner-gh", "Owner One");
    let alice_link = link_as(&mut sim, dev_a, 2, "alice-gh", "Alice Dev");
    let bob_link = link_as(&mut sim, dev_b, 3, "bob-gh", "Bob Dev");
    assert_eq!(owner_link.login, "owner-gh");
    assert_eq!(alice_link.login, "alice-gh");
    assert_eq!(bob_link.login, "bob-gh");

    let cause = sim.engine().cause(OPERATOR);
    sim.engine()
        .set_authorship(sim.project_id, AuthorshipMode::User, &cause, None)
        .unwrap();

    let alice_token = access_token_for(&sim, dev_a);
    let bob_token = access_token_for(&sim, dev_b);
    assert_ne!(alice_token, bob_token);

    let task_a = approve_spec_as(&sim, "specs/alice.md", "Alice Fix", &user_owner_key(dev_a));
    assert_eq!(
        sim.engine()
            .work_item(task_a)
            .unwrap()
            .unwrap()
            .task
            .item
            .triggered_by_user_id,
        Some(dev_a)
    );
    assert!(sim.run_until(STEPS, |s| {
        s.engine()
            .work_item(task_a)
            .unwrap()
            .unwrap()
            .task
            .change_request
            .is_some()
    }));

    let alice_launches = sim.world.launches();
    assert!(!alice_launches.is_empty());
    assert!(alice_launches.iter().all(|l| {
        l.author
            == GitIdentity {
                name: "Alice Dev".into(),
                email: "2+alice-gh@users.noreply.github.com".into(),
            }
    }));
    let open_creds: Vec<String> = sim
        .world
        .scm_calls()
        .into_iter()
        .filter(|c| c.op == "open_change_request")
        .map(|c| c.credential)
        .collect();
    assert_eq!(open_creds, vec![alice_token]);

    sim.engine()
        .cancel_with(
            task_a,
            "done verifying alice",
            &sim.engine().cause(&user_owner_key(dev_a)),
            None,
        )
        .unwrap();
    let launches_before_bob = sim.world.launches().len();
    let task_b = approve_spec_as(&sim, "specs/bob.md", "Bob Fix", &user_owner_key(dev_b));
    assert_eq!(
        sim.engine()
            .work_item(task_b)
            .unwrap()
            .unwrap()
            .task
            .item
            .triggered_by_user_id,
        Some(dev_b)
    );
    assert!(sim.run_until(STEPS, |s| {
        s.engine()
            .work_item(task_b)
            .unwrap()
            .unwrap()
            .task
            .change_request
            .is_some()
    }));

    let all_launches = sim.world.launches();
    let bob_launches = &all_launches[launches_before_bob..];
    assert!(!bob_launches.is_empty());
    assert!(bob_launches.iter().all(|l| {
        l.author
            == GitIdentity {
                name: "Bob Dev".into(),
                email: "3+bob-gh@users.noreply.github.com".into(),
            }
    }));
    let open_creds: Vec<String> = sim
        .world
        .scm_calls()
        .into_iter()
        .filter(|c| c.op == "open_change_request")
        .map(|c| c.credential)
        .collect();
    assert_eq!(
        open_creds.last().map(String::as_str),
        Some(bob_token.as_str())
    );
}

#[test]
fn system_triggered_task_falls_back_to_oldest_active_owner() {
    let mut sim = sim();
    let later = Timestamp(sim.clock.now().0 + 10_000);
    let second_owner = UserId(Uuid::from_u128(0x0002));
    seed_user(
        &sim,
        second_owner,
        "owner-two",
        InstanceRole::Owner,
        later,
        None,
    );

    link_as(&mut sim, FIRST_OWNER_ID, 10, "first-owner", "First Owner");
    link_as(&mut sim, second_owner, 20, "second-owner", "Second Owner");
    let first_token = access_token_for(&sim, FIRST_OWNER_ID);

    let cause = sim.engine().cause(OPERATOR);
    sim.engine()
        .set_authorship(sim.project_id, AuthorshipMode::User, &cause, None)
        .unwrap();

    let task_id = approve_spec_as(&sim, "specs/sys.md", "System Triggered", "system:tracker");
    assert_eq!(
        sim.engine()
            .work_item(task_id)
            .unwrap()
            .unwrap()
            .task
            .item
            .triggered_by_user_id,
        None
    );
    assert!(sim.run_until(STEPS, |s| {
        s.engine()
            .work_item(task_id)
            .unwrap()
            .unwrap()
            .task
            .change_request
            .is_some()
    }));

    let launches = sim.world.launches();
    assert!(!launches.is_empty());
    assert!(launches.iter().all(|l| {
        l.author
            == GitIdentity {
                name: "First Owner".into(),
                email: "10+first-owner@users.noreply.github.com".into(),
            }
    }));
    let open_creds: Vec<String> = sim
        .world
        .scm_calls()
        .into_iter()
        .filter(|c| c.op == "open_change_request")
        .map(|c| c.credential)
        .collect();
    assert_eq!(open_creds, vec![first_token]);
}

#[test]
fn remove_user_link_blocks_only_fallback_owner_or_user_with_live_tasks() {
    let mut sim = sim();
    let now = sim.clock.now();
    let dev_a = UserId(Uuid::from_u128(0xA010));
    let dev_b = UserId(Uuid::from_u128(0xB020));
    seed_user(
        &sim,
        dev_a,
        "alice",
        InstanceRole::Member,
        now,
        Some((sim.project_id, ProjectRole::Developer)),
    );
    seed_user(
        &sim,
        dev_b,
        "bob",
        InstanceRole::Member,
        now,
        Some((sim.project_id, ProjectRole::Developer)),
    );

    link_as(&mut sim, FIRST_OWNER_ID, 1, "owner-gh", "Owner One");
    link_as(&mut sim, dev_a, 2, "alice-gh", "Alice Dev");
    link_as(&mut sim, dev_b, 3, "bob-gh", "Bob Dev");

    let cause = sim.engine().cause(OPERATOR);
    sim.engine()
        .set_authorship(sim.project_id, AuthorshipMode::User, &cause, None)
        .unwrap();

    let owner_key = user_owner_key(FIRST_OWNER_ID);
    let err = sim
        .engine()
        .remove_user_link_for(GITHUB, &owner_key, &sim.engine().cause(&owner_key), None)
        .unwrap_err();
    assert!(matches!(
        err,
        EngineError::Rejected(Rejection::UserLinkInUse { .. })
    ));

    let bob_key = user_owner_key(dev_b);
    sim.engine()
        .remove_user_link_for(GITHUB, &bob_key, &sim.engine().cause(&bob_key), None)
        .unwrap();
    assert!(matches!(
        sim.engine().user_link(GITHUB, &bob_key),
        Err(EngineError::Rejected(Rejection::UserLinkNotFound))
    ));

    let task_a = approve_spec_as(&sim, "specs/live.md", "Live Task", &user_owner_key(dev_a));
    let alice_key = user_owner_key(dev_a);
    let err = sim
        .engine()
        .remove_user_link_for(GITHUB, &alice_key, &sim.engine().cause(&alice_key), None)
        .unwrap_err();
    assert!(matches!(
        err,
        EngineError::Rejected(Rejection::UserLinkInUse { .. })
    ));

    sim.engine()
        .cancel_with(
            task_a,
            "no longer needed",
            &sim.engine().cause(&alice_key),
            None,
        )
        .unwrap();
    assert_eq!(
        sim.engine()
            .work_item(task_a)
            .unwrap()
            .unwrap()
            .task
            .item
            .state,
        WorkItemState::Cancelled
    );

    sim.engine()
        .remove_user_link_for(GITHUB, &alice_key, &sim.engine().cause(&alice_key), None)
        .unwrap();
    assert!(matches!(
        sim.engine().user_link(GITHUB, &alice_key),
        Err(EngineError::Rejected(Rejection::UserLinkNotFound))
    ));
}
