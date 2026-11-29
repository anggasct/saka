#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

use std::process::{Command, Output};

use saka_api::{ApiConfig, AppState};
use saka_core::identity::User;
use saka_core::ids::UserId;
use saka_core::vocab::InstanceRole;
use saka_ports::Clock;
use saka_store::Batch;
use saka_testkit::{Sim, SimConfig};
use serde_json::Value;
use uuid::Uuid;

const SAKA: &str = env!("CARGO_BIN_EXE_saka");

fn serve(sim: &Sim) -> String {
    let state = AppState::new(ApiConfig::new("0.1.0-test"));
    state.set_engine(sim.engine());
    let app = saka_api::router(state);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    format!("http://{}", rx.recv().unwrap())
}

fn saka(server: &str, args: &[&str]) -> Output {
    Command::new(SAKA)
        .arg("--server")
        .arg(server)
        .args(args)
        .env_remove("SAKA_CONFIG")
        .output()
        .unwrap()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|_| panic!("not JSON: {}", stdout(o)))
}

#[test]
fn user_invite_list_disable_enable_and_member_commands_work() {
    let sim = Sim::new(SimConfig::default());
    let now = sim.clock.now();
    let bob_id = UserId(Uuid::from_u128(0xB0B));
    let mut batch = Batch::new(now);
    batch.new_users.push(User {
        id: bob_id,
        handle: "bob".into(),
        display_name: "Bob Dev".into(),
        instance_role: InstanceRole::Member,
        disabled_at: None,
        created_at: now,
        updated_at: now,
    });
    sim.engine().store().commit(&batch).unwrap();
    let project_name = sim
        .engine()
        .project(sim.project_id)
        .unwrap()
        .unwrap()
        .project
        .name;
    let server = serve(&sim);

    let list = saka(&server, &["user", "list"]);
    assert_eq!(code(&list), 0, "{}", String::from_utf8_lossy(&list.stderr));
    let out = stdout(&list);
    assert!(out.contains("owner\towner\tactive"), "{out}");
    assert!(out.contains("bob\tmember\tactive\tBob Dev"), "{out}");

    let invite = saka(
        &server,
        &[
            "--json",
            "user",
            "invite",
            "alice",
            "--name",
            "Alice Arch",
            "--role",
            "member",
            "--project",
            &format!("{project_name}:architect"),
        ],
    );
    assert_eq!(
        code(&invite),
        0,
        "{}",
        String::from_utf8_lossy(&invite.stderr)
    );
    let inv = json(&invite);
    assert_eq!(inv["handle"], "alice");
    assert_eq!(inv["display_name"], "Alice Arch");
    assert_eq!(inv["instance_role"], "member");
    assert_eq!(inv["code"].as_str().unwrap().len(), 10);
    assert_eq!(inv["projects"][0]["role"], "architect");

    let dup = saka(&server, &["user", "invite", "alice"]);
    assert_eq!(code(&dup), 4);

    let bad_proj = saka(
        &server,
        &["user", "invite", "carol", "--project", "invalid"],
    );
    assert_eq!(code(&bad_proj), 2);

    let disable_owner = saka(&server, &["user", "disable", "owner"]);
    assert_eq!(code(&disable_owner), 4);

    let disable_bob = saka(&server, &["user", "disable", "bob"]);
    assert_eq!(
        code(&disable_bob),
        0,
        "{}",
        String::from_utf8_lossy(&disable_bob.stderr)
    );
    assert!(stdout(&disable_bob).contains("bob disabled"));

    let enable_bob = saka(&server, &["user", "enable", "bob"]);
    assert_eq!(
        code(&enable_bob),
        0,
        "{}",
        String::from_utf8_lossy(&enable_bob.stderr)
    );
    assert!(stdout(&enable_bob).contains("bob enabled"));

    let add_member = saka(
        &server,
        &[
            "user",
            "member",
            "add",
            &project_name,
            "bob",
            "--role",
            "developer",
        ],
    );
    assert_eq!(
        code(&add_member),
        0,
        "{}",
        String::from_utf8_lossy(&add_member.stderr)
    );
    assert!(stdout(&add_member).contains("member bob developer"));

    let list_members = saka(&server, &["user", "member", "list", &project_name]);
    assert_eq!(code(&list_members), 0);
    assert!(
        stdout(&list_members).contains("bob\tdeveloper\tBob Dev"),
        "{}",
        stdout(&list_members)
    );

    let rm_member = saka(&server, &["user", "member", "rm", &project_name, "bob"]);
    assert_eq!(
        code(&rm_member),
        0,
        "{}",
        String::from_utf8_lossy(&rm_member.stderr)
    );
    assert!(stdout(&rm_member).contains("member bob removed"));

    let list_after = saka(
        &server,
        &["--json", "user", "member", "list", &project_name],
    );
    assert_eq!(code(&list_after), 0);
    assert!(json(&list_after)["items"].as_array().unwrap().is_empty());
}
