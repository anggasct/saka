#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

mod support;

use axum::http::StatusCode;
use saka_core::identity::{Device, FIRST_OWNER_ID, ProjectMember, User, user_owner_key};
use saka_core::ids::{DeviceId, ProjectId, UserId};
use saka_core::vocab::{DeviceKind, InstanceRole, ProjectRole};
use saka_engine::digest;
use saka_ports::Clock;
use saka_store::Batch;
use saka_store::identity::NewDevice;
use saka_testkit::one_step_spec;
use serde_json::json;
use support::{Gate, gate, gate_with, get, post, problem};
use uuid::Uuid;

fn seed_user_token(
    g: &Gate,
    id: UserId,
    handle: &str,
    role: InstanceRole,
    memberships: &[(ProjectId, ProjectRole)],
) -> String {
    let now = g.sim.clock.now();
    let token = format!("sdt_{:064x}", id.0.as_u128());
    let mut batch = Batch::new(now);
    batch.new_users.push(User {
        id,
        handle: handle.into(),
        display_name: handle.into(),
        instance_role: role,
        disabled_at: None,
        created_at: now,
        updated_at: now,
    });
    for &(project_id, proj_role) in memberships {
        batch.project_members.push(ProjectMember {
            project_id,
            user_id: id,
            role: proj_role,
            added_by: user_owner_key(FIRST_OWNER_ID),
            created_at: now,
            updated_at: now,
        });
    }
    batch.new_devices.push(NewDevice {
        device: Device {
            id: DeviceId(Uuid::from_u128(id.0.as_u128() ^ 0xDEAD_BEEF)),
            user_id: id,
            name: format!("{handle}-dev"),
            kind: DeviceKind::Client,
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        },
        token_sha256: digest(&token),
    });
    g.sim.engine().store().commit(&batch).unwrap();
    token
}

#[test]
fn owner_and_architect_assign_inbox_items_and_filter_assignee_me() {
    let g = gate();
    let spec = g
        .sim
        .register("specs/inbox-assign.md", &one_step_spec("Inbox Assign", ""));
    assert!(spec.lint_ok, "{:?}", spec.issues);

    let owner_token = g.cli_token();
    let project_id = g.sim.project_id;
    let arch_id = UserId(Uuid::from_u128(0x1001));
    let dev_id = UserId(Uuid::from_u128(0x1002));
    let viewer_id = UserId(Uuid::from_u128(0x1003));
    let outsider_id = UserId(Uuid::from_u128(0x1004));

    let arch_token = seed_user_token(
        &g,
        arch_id,
        "arch",
        InstanceRole::Member,
        &[(project_id, ProjectRole::Architect)],
    );
    let dev_token = seed_user_token(
        &g,
        dev_id,
        "dev",
        InstanceRole::Member,
        &[(project_id, ProjectRole::Developer)],
    );
    let viewer_token = seed_user_token(
        &g,
        viewer_id,
        "viewer",
        InstanceRole::Member,
        &[(project_id, ProjectRole::Viewer)],
    );
    let outsider_token = seed_user_token(&g, outsider_id, "outsider", InstanceRole::Member, &[]);

    let list = g.send(get("/api/v1/inbox").bearer(&owner_token));
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    let items = list.body["items"].as_array().unwrap();
    assert!(!items.is_empty());
    let inbox_id = items[0]["id"].as_str().unwrap().to_string();
    assert!(items[0]["assignee_user_id"].is_null());

    let assign_path = format!("/api/v1/inbox/{inbox_id}/actions/assign");

    let r = g.send(
        post(&assign_path, json!({ "assignee_user_id": dev_id.0 }))
            .bearer(&viewer_token)
            .key("viewer-assign"),
    );
    problem(&r, StatusCode::FORBIDDEN, "forbidden");

    let r = g.send(
        post(&assign_path, json!({ "assignee_user_id": dev_id.0 }))
            .bearer(&dev_token)
            .key("dev-assign"),
    );
    problem(&r, StatusCode::FORBIDDEN, "forbidden");

    let r = g.send(
        post(&assign_path, json!({ "assignee_user_id": dev_id.0 }))
            .bearer(&outsider_token)
            .key("outsider-assign"),
    );
    problem(&r, StatusCode::NOT_FOUND, "not_found");

    let r = g.send(
        post(&assign_path, json!({ "assignee_user_id": outsider_id.0 }))
            .bearer(&arch_token)
            .key("assign-non-member"),
    );
    problem(&r, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(r.body["params"]["errors"][0]["field"], "assignee_user_id");
    assert_eq!(r.body["params"]["errors"][0]["code"], "not_project_member");

    let r = g.send(
        post(&assign_path, json!({ "assignee_user_id": dev_id.0 }))
            .bearer(&arch_token)
            .key("arch-assign-dev"),
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["assignee_user_id"], dev_id.0.to_string());

    let dev_mine = g.send(get("/api/v1/inbox?assignee=me").bearer(&dev_token));
    assert_eq!(dev_mine.status, StatusCode::OK, "{}", dev_mine.text);
    let dev_items = dev_mine.body["items"].as_array().unwrap();
    assert_eq!(dev_items.len(), 1);
    assert_eq!(dev_items[0]["id"], inbox_id);

    let arch_mine = g.send(get("/api/v1/inbox?assignee=me").bearer(&arch_token));
    assert_eq!(arch_mine.status, StatusCode::OK, "{}", arch_mine.text);
    assert!(arch_mine.body["items"].as_array().unwrap().is_empty());

    let outsider_list = g.send(get("/api/v1/inbox").bearer(&outsider_token));
    assert_eq!(outsider_list.status, StatusCode::OK);
    assert!(outsider_list.body["items"].as_array().unwrap().is_empty());

    let outsider_summary = g.send(get("/api/v1/inbox/summary").bearer(&outsider_token));
    assert_eq!(outsider_summary.status, StatusCode::OK);
    assert_eq!(outsider_summary.body["open"], 0);

    let dev_summary = g.send(get("/api/v1/inbox/summary").bearer(&dev_token));
    assert_eq!(dev_summary.status, StatusCode::OK);
    assert!(dev_summary.body["open"].as_i64().unwrap() >= 1);

    let r = g.send(
        post(&assign_path, json!({ "assignee_user_id": null }))
            .bearer(&owner_token)
            .key("owner-unassign"),
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.body["assignee_user_id"].is_null());

    let dev_mine_after = g.send(get("/api/v1/inbox?assignee=me").bearer(&dev_token));
    assert_eq!(dev_mine_after.status, StatusCode::OK);
    assert!(dev_mine_after.body["items"].as_array().unwrap().is_empty());
}

#[test]
fn loopback_solo_mode_assigns_and_filters_assignee_me_without_auth() {
    let g = gate_with(false, |_| {});
    let spec = g
        .sim
        .register("specs/solo-inbox.md", &one_step_spec("Solo Inbox", ""));
    assert!(spec.lint_ok, "{:?}", spec.issues);

    let list = g.send(get("/api/v1/inbox").host("127.0.0.1:7420"));
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    let inbox_id = list.body["items"][0]["id"].as_str().unwrap().to_string();

    let assigned = g.send(
        post(
            &format!("/api/v1/inbox/{inbox_id}/actions/assign"),
            json!({ "assignee_user_id": FIRST_OWNER_ID.0 }),
        )
        .host("127.0.0.1:7420")
        .key("solo-assign"),
    );
    assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.text);
    assert_eq!(
        assigned.body["assignee_user_id"],
        FIRST_OWNER_ID.0.to_string()
    );

    let mine = g.send(get("/api/v1/inbox?assignee=me").host("127.0.0.1:7420"));
    assert_eq!(mine.status, StatusCode::OK, "{}", mine.text);
    let items = mine.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], inbox_id);
}
