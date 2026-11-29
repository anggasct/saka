#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use saka_core::identity::FIRST_OWNER_ID;
use saka_core::ids::ProjectId;
use saka_core::vocab::PairingPurpose;
use saka_engine::{NewBinding, NewProject};
use saka_testkit::{HOME_REPO, ZERO_SHA256};
use serde_json::{Value, json};
use support::softtoken::SoftToken;
use support::{Call, Gate, HOST, ORIGIN, PEER, Reply, gate, gate_with, get, post, problem};
use tower::ServiceExt;
use uuid::Uuid;

const RP_ID: &str = "example.com";

fn token(seed: u8) -> SoftToken {
    SoftToken::new(seed, RP_ID, ORIGIN)
}

fn cookie_of(r: &Reply) -> String {
    let header = r.headers["set-cookie"].to_str().unwrap();
    header.split(';').next().unwrap().to_string()
}

fn req_with_method<'a>(method: Method, path: &'a str, body: Option<Value>) -> Call<'a> {
    Call {
        method,
        path,
        host: HOST,
        peer: Some(PEER),
        headers: Vec::new(),
        body,
    }
}

fn patch<'a>(path: &'a str, body: Value) -> Call<'a> {
    req_with_method(Method::PATCH, path, Some(body))
}

fn put<'a>(path: &'a str, body: Value) -> Call<'a> {
    req_with_method(Method::PUT, path, Some(body))
}

fn delete<'a>(path: &'a str) -> Call<'a> {
    req_with_method(Method::DELETE, path, None)
}

fn register_passkey(
    g: &Gate,
    tok: &mut SoftToken,
    code: Option<&str>,
    cookie: Option<&str>,
    name: &str,
) -> Reply {
    let mut body = json!({ "name": name });
    if let Some(code) = code {
        body["code"] = json!(code);
    }
    let mut start = post("/api/v1/auth/passkeys/register/start", body).header("origin", ORIGIN);
    if let Some(cookie) = cookie {
        start = start.header("cookie", cookie);
    }
    let started = g.send(start);
    if started.status != StatusCode::OK {
        return started;
    }
    let credential = tok.create(&started.body["options"]);
    let mut finish = post(
        "/api/v1/auth/passkeys/register/finish",
        json!({ "ceremony_id": started.body["ceremony_id"], "credential": credential }),
    )
    .header("origin", ORIGIN);
    if let Some(cookie) = cookie {
        finish = finish.header("cookie", cookie);
    }
    g.send(finish)
}

fn login_start(g: &Gate) -> Value {
    let started = g.send(post("/api/v1/auth/login/start", json!({})).header("origin", ORIGIN));
    assert_eq!(started.status, StatusCode::OK, "{}", started.text);
    started.body
}

fn login_finish(g: &Gate, ceremony_id: &Value, credential: Value) -> Reply {
    g.send(
        post(
            "/api/v1/auth/login/finish",
            json!({ "ceremony_id": ceremony_id, "credential": credential }),
        )
        .header("origin", ORIGIN),
    )
}

fn login(g: &Gate, tok: &mut SoftToken) -> Reply {
    let ceremony = login_start(g);
    let credential = tok.get(&ceremony["options"]);
    login_finish(g, &ceremony["ceremony_id"], credential)
}

fn setup_owner(g: &Gate, tok: &mut SoftToken) -> (String, String) {
    let cli = g.cli_token();
    let code = g.pairing_code(&cli, "setup", "setup-owner");
    let r = register_passkey(g, tok, Some(&code), None, "Owner Laptop");
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    (cli, cookie_of(&r))
}

fn add_second_project(g: &Gate, slug: &str) -> ProjectId {
    let engine = g.sim.engine();
    let cause = engine.cause("operator");
    let existing = engine.project(g.sim.project_id).unwrap().unwrap();
    let repo = existing.repos[0].clone();
    let new_repo = saka_engine::NewRepo {
        repo_id: None,
        integration_id: repo.integration_id,
        provider: repo.provider,
        full_name: format!("{HOME_REPO}-{slug}"),
        url: repo.url,
        default_branch: repo.default_branch,
    };
    let (project_b, _) = engine
        .register_project(
            &NewProject {
                name: format!("client-{slug}"),
                workspace: new_repo.clone(),
                project_path: format!("client-{slug}"),
                base_branch: "main".into(),
                config_commit: g.sim.world.base_head(),
                config_sha256: ZERO_SHA256.into(),
                workflow: g.sim.cfg.workflow.clone(),
                hook_skip: Vec::new(),
                verify: g.sim.cfg.verify.clone(),
                bindings: vec![NewBinding {
                    repo: new_repo,
                    name: "app".into(),
                    is_default: true,
                    base_branch: "main".into(),
                    path_scope: vec!["**".into()],
                    autonomy: g.sim.cfg.autonomy_request,
                }],
            },
            &cause,
        )
        .unwrap();
    project_b
}

#[test]
fn invite_onboarding_scoping_and_membership_management() {
    let g = gate();
    let mut owner_tok = token(1);
    let (cli, owner_cookie) = setup_owner(&g, &mut owner_tok);
    let proj_a = g.sim.project_id;
    let proj_b = add_second_project(&g, "b");

    let invite_body = json!({
        "handle": "alice",
        "display_name": "Alice Dev",
        "instance_role": "member",
        "projects": [{ "project_id": proj_a.0, "role": "developer" }]
    });
    let created = g.send(
        post("/api/v1/users/invites", invite_body.clone())
            .bearer(&cli)
            .key("inv-alice-1"),
    );
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let alice_code = created.body["code"].as_str().unwrap().to_string();
    assert_eq!(alice_code.len(), 10);
    assert_eq!(created.body["handle"], "alice");
    assert_eq!(created.body["display_name"], "Alice Dev");
    assert_eq!(created.body["instance_role"], "member");
    assert_eq!(created.body["projects"][0]["project_id"], json!(proj_a.0));
    assert_eq!(created.body["projects"][0]["role"], "developer");

    let replay = g.send(
        post("/api/v1/users/invites", invite_body.clone())
            .bearer(&cli)
            .key("inv-alice-1"),
    );
    assert_eq!(replay.status, StatusCode::CREATED, "{}", replay.text);
    assert!(replay.body.get("code").is_none());

    let dup_live = g.send(
        post("/api/v1/users/invites", invite_body)
            .bearer(&cli)
            .key("inv-alice-dup"),
    );
    problem(&dup_live, StatusCode::CONFLICT, "user_handle_taken");

    let bob_invite = g.send(
        post(
            "/api/v1/users/invites",
            json!({
                "handle": "bob",
                "display_name": "Bob Viewer",
                "instance_role": "member",
                "projects": [{ "project_id": proj_b.0, "role": "viewer" }]
            }),
        )
        .bearer(&cli)
        .key("inv-bob-1"),
    );
    assert_eq!(
        bob_invite.status,
        StatusCode::CREATED,
        "{}",
        bob_invite.text
    );
    let bob_code = bob_invite.body["code"].as_str().unwrap().to_string();

    for i in 0..6 {
        let wrong = g.send(
            post(
                "/api/v1/auth/passkeys/register/start",
                json!({ "name": format!("Guess {i}"), "code": "ZZZZZZZZZZ" }),
            )
            .header("origin", ORIGIN),
        );
        problem(&wrong, StatusCode::BAD_REQUEST, "pairing_code_invalid");
    }

    let signed_in_reject = g.send(
        post(
            "/api/v1/auth/passkeys/register/start",
            json!({ "name": "Hijack", "code": &alice_code }),
        )
        .header("cookie", &owner_cookie)
        .header("origin", ORIGIN),
    );
    problem(
        &signed_in_reject,
        StatusCode::BAD_REQUEST,
        "pairing_code_invalid",
    );

    let bearer_reject = g.send(
        post(
            "/api/v1/auth/passkeys/register/start",
            json!({ "name": "Bearer Hijack", "code": &alice_code }),
        )
        .bearer(&cli),
    );
    problem(
        &bearer_reject,
        StatusCode::BAD_REQUEST,
        "pairing_code_invalid",
    );

    let mut alice_tok = token(2);
    let alice_reg = register_passkey(&g, &mut alice_tok, Some(&alice_code), None, "Alice Key");
    assert_eq!(alice_reg.status, StatusCode::CREATED, "{}", alice_reg.text);
    let alice_cookie = cookie_of(&alice_reg);

    let reused = register_passkey(&g, &mut token(3), Some(&alice_code), None, "Reuse Key");
    problem(&reused, StatusCode::BAD_REQUEST, "pairing_code_invalid");

    let dup_user = g.send(
        post(
            "/api/v1/users/invites",
            json!({
                "handle": "alice",
                "display_name": "Another Alice",
                "instance_role": "member",
                "projects": []
            }),
        )
        .bearer(&cli)
        .key("inv-alice-taken"),
    );
    problem(&dup_user, StatusCode::CONFLICT, "user_handle_taken");

    let mut bob_tok = token(4);
    let bob_reg = register_passkey(&g, &mut bob_tok, Some(&bob_code), None, "Bob Key");
    assert_eq!(bob_reg.status, StatusCode::CREATED, "{}", bob_reg.text);
    let bob_cookie = cookie_of(&bob_reg);

    let alice_me = g.send(get("/api/v1/auth/me").header("cookie", &alice_cookie));
    assert_eq!(alice_me.status, StatusCode::OK, "{}", alice_me.text);
    let alice_id = alice_me.body["user"]["id"].as_str().unwrap().to_string();
    assert_eq!(alice_me.body["user"]["handle"], "alice");
    assert_eq!(alice_me.body["user"]["display_name"], "Alice Dev");
    assert_eq!(alice_me.body["user"]["instance_role"], "member");
    assert_eq!(alice_me.body["projects"].as_array().unwrap().len(), 1);
    assert_eq!(alice_me.body["projects"][0]["project_id"], json!(proj_a.0));
    assert_eq!(alice_me.body["projects"][0]["role"], "developer");

    let owner_me = g.send(get("/api/v1/auth/me").header("cookie", &owner_cookie));
    assert_eq!(owner_me.status, StatusCode::OK, "{}", owner_me.text);
    assert_eq!(owner_me.body["user"]["id"], json!(FIRST_OWNER_ID.0));
    assert_eq!(owner_me.body["user"]["handle"], "owner");
    assert_eq!(owner_me.body["user"]["instance_role"], "owner");

    let owner_users = g.send(get("/api/v1/users").bearer(&cli));
    assert_eq!(owner_users.status, StatusCode::OK, "{}", owner_users.text);
    assert_eq!(owner_users.body["items"].as_array().unwrap().len(), 3);

    let alice_users = g.send(get("/api/v1/users").header("cookie", &alice_cookie));
    assert_eq!(alice_users.status, StatusCode::OK, "{}", alice_users.text);
    let handles: Vec<&str> = alice_users.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["handle"].as_str().unwrap())
        .collect();
    assert_eq!(handles, vec!["alice"]);

    let bob_me = g.send(get("/api/v1/auth/me").header("cookie", &bob_cookie));
    let bob_id = bob_me.body["user"]["id"].as_str().unwrap().to_string();

    let forbidden_invite = g.send(
        post(
            "/api/v1/users/invites",
            json!({
                "handle": "carol",
                "display_name": "Carol",
                "instance_role": "member",
                "projects": []
            }),
        )
        .header("cookie", &alice_cookie)
        .header("origin", ORIGIN)
        .key("alice-try-invite"),
    );
    problem(&forbidden_invite, StatusCode::FORBIDDEN, "forbidden");

    let forbidden_member = g.send(
        put(
            &format!("/api/v1/projects/{}/members/{bob_id}", proj_a.0),
            json!({ "role": "developer" }),
        )
        .header("cookie", &alice_cookie)
        .header("origin", ORIGIN)
        .key("alice-try-member"),
    );
    problem(&forbidden_member, StatusCode::FORBIDDEN, "forbidden");

    let alice_proj_a_members = g.send(
        get(&format!("/api/v1/projects/{}/members", proj_a.0)).header("cookie", &alice_cookie),
    );
    assert_eq!(alice_proj_a_members.status, StatusCode::OK);
    assert_eq!(
        alice_proj_a_members.body["items"].as_array().unwrap().len(),
        1
    );

    let alice_proj_b_members = g.send(
        get(&format!("/api/v1/projects/{}/members", proj_b.0)).header("cookie", &alice_cookie),
    );
    problem(&alice_proj_b_members, StatusCode::NOT_FOUND, "not_found");

    let add_bob = g.send(
        put(
            &format!("/api/v1/projects/{}/members/{bob_id}", proj_a.0),
            json!({ "role": "viewer" }),
        )
        .bearer(&cli)
        .key("add-bob-a"),
    );
    assert_eq!(add_bob.status, StatusCode::OK, "{}", add_bob.text);
    assert_eq!(add_bob.body["handle"], "bob");
    assert_eq!(add_bob.body["role"], "viewer");

    let alice_teammates = g.send(get("/api/v1/users").header("cookie", &alice_cookie));
    let handles: Vec<&str> = alice_teammates.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["handle"].as_str().unwrap())
        .collect();
    assert_eq!(handles, vec!["alice", "bob"]);

    let promote_alice = g.send(
        put(
            &format!("/api/v1/projects/{}/members/{alice_id}", proj_a.0),
            json!({ "role": "architect" }),
        )
        .bearer(&cli)
        .key("promote-alice-a"),
    );
    assert_eq!(promote_alice.status, StatusCode::OK);
    assert_eq!(promote_alice.body["role"], "architect");

    let update_name = g.send(
        patch(
            &format!("/api/v1/users/{alice_id}"),
            json!({ "display_name": "Alice Lead" }),
        )
        .bearer(&cli)
        .key("rename-alice"),
    );
    assert_eq!(update_name.status, StatusCode::OK, "{}", update_name.text);
    assert_eq!(update_name.body["display_name"], "Alice Lead");

    let remove_alice = g.send(
        delete(&format!("/api/v1/projects/{}/members/{alice_id}", proj_a.0))
            .bearer(&cli)
            .key("rm-alice-a"),
    );
    assert_eq!(remove_alice.status, StatusCode::NO_CONTENT);

    let alice_after_rm = g.send(
        get(&format!("/api/v1/projects/{}/members", proj_a.0)).header("cookie", &alice_cookie),
    );
    problem(&alice_after_rm, StatusCode::NOT_FOUND, "not_found");
}

#[test]
fn disable_user_revokes_credentials_closes_sse_and_blocks_relogin() {
    let g = gate();
    let mut owner_tok = token(10);
    let (cli, _) = setup_owner(&g, &mut owner_tok);
    let proj = g.sim.project_id;

    let invite = g.send(
        post(
            "/api/v1/users/invites",
            json!({
                "handle": "dev",
                "display_name": "Dev User",
                "instance_role": "member",
                "projects": [{ "project_id": proj.0, "role": "developer" }]
            }),
        )
        .bearer(&cli)
        .key("inv-dev"),
    );
    assert_eq!(invite.status, StatusCode::CREATED);
    let invite_code = invite.body["code"].as_str().unwrap().to_string();

    let mut dev_tok = token(11);
    let dev_reg = register_passkey(&g, &mut dev_tok, Some(&invite_code), None, "Dev Key");
    assert_eq!(dev_reg.status, StatusCode::CREATED);
    let dev_cookie = cookie_of(&dev_reg);

    let dev_me = g.send(get("/api/v1/auth/me").header("cookie", &dev_cookie));
    assert_eq!(dev_me.status, StatusCode::OK);
    let dev_id_str = dev_me.body["user"]["id"].as_str().unwrap().to_string();
    let dev_uid = saka_core::ids::UserId(Uuid::parse_str(&dev_id_str).unwrap());

    let p1 = g.send(
        post("/api/v1/auth/pairings", json!({ "purpose": "token" }))
            .header("cookie", &dev_cookie)
            .header("origin", ORIGIN)
            .key("dev-pair-1"),
    );
    assert_eq!(p1.status, StatusCode::CREATED, "{}", p1.text);
    let dev_device = g.send(
        post(
            "/api/v1/auth/pair",
            json!({ "code": p1.body["code"], "name": "Dev CLI" }),
        )
        .header("origin", ORIGIN),
    );
    assert_eq!(
        dev_device.status,
        StatusCode::CREATED,
        "{}",
        dev_device.text
    );
    let dev_bearer = dev_device.body["token"].as_str().unwrap().to_string();

    let p2 = g.send(
        post("/api/v1/auth/pairings", json!({ "purpose": "token" }))
            .header("cookie", &dev_cookie)
            .header("origin", ORIGIN)
            .key("dev-pair-2"),
    );
    assert_eq!(p2.status, StatusCode::CREATED, "{}", p2.text);
    let live_pairing_code = p2.body["code"].as_str().unwrap().to_string();

    let mid_ceremony = login_start(&g);
    let mid_assertion = dev_tok.get(&mid_ceremony["options"]);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut req = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/events")
            .header("host", HOST)
            .header("cookie", &dev_cookie)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(PEER.parse::<SocketAddr>().unwrap()));
        let resp = g.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();

        let disable_path = format!("/api/v1/users/{dev_id_str}/actions/disable");
        let disable_req = post(&disable_path, json!({}))
            .bearer(&cli)
            .key("disable-dev");
        let mut ax_req = Request::builder()
            .method(disable_req.method)
            .uri(disable_req.path)
            .header("host", HOST)
            .header("content-type", "application/json");
        for (k, v) in disable_req.headers {
            ax_req = ax_req.header(k, v);
        }
        let mut ax_req = ax_req
            .body(Body::from(disable_req.body.unwrap().to_string()))
            .unwrap();
        ax_req
            .extensions_mut()
            .insert(ConnectInfo(PEER.parse::<SocketAddr>().unwrap()));
        let disabled = g.app.clone().oneshot(ax_req).await.unwrap();
        assert_eq!(disabled.status(), StatusCode::OK);

        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(frame) = body.frame().await {
                let Ok(frame) = frame else {
                    break;
                };
                if frame.into_data().is_err() {
                    break;
                }
            }
        })
        .await;
        assert!(
            closed.is_ok(),
            "SSE stream did not close when user was disabled"
        );
    });

    let old_cookie = g.send(get("/api/v1/auth/me").header("cookie", &dev_cookie));
    problem(&old_cookie, StatusCode::UNAUTHORIZED, "auth_invalid");

    let old_bearer = g.send(get("/api/v1/auth/me").bearer(&dev_bearer));
    problem(&old_bearer, StatusCode::UNAUTHORIZED, "auth_invalid");

    let live_redeem = g.send(
        post(
            "/api/v1/auth/pair",
            json!({ "code": live_pairing_code, "name": "Too Late" }),
        )
        .header("origin", ORIGIN),
    );
    problem(
        &live_redeem,
        StatusCode::BAD_REQUEST,
        "pairing_code_invalid",
    );

    let mid_finish = login_finish(&g, &mid_ceremony["ceremony_id"], mid_assertion);
    problem(&mid_finish, StatusCode::FORBIDDEN, "user_disabled");

    let fresh_ceremony = login_start(&g);
    let allow = fresh_ceremony["options"]["publicKey"]["allowCredentials"]
        .as_array()
        .unwrap();
    assert_eq!(allow.len(), 1);

    let owner_cause = g.sim.engine().cause("operator");
    let err = g
        .sim
        .engine()
        .create_pairing(PairingPurpose::Token, Some(dev_uid), &owner_cause, None)
        .unwrap_err();
    assert_eq!(format!("{err:?}"), "Rejected(UserDisabled)");

    let enabled = g.send(
        post(
            &format!("/api/v1/users/{dev_id_str}/actions/enable"),
            json!({}),
        )
        .bearer(&cli)
        .key("enable-dev"),
    );
    assert_eq!(enabled.status, StatusCode::OK, "{}", enabled.text);
    assert!(enabled.body["disabled_at"].is_null());

    let still_revoked = g.send(get("/api/v1/auth/me").header("cookie", &dev_cookie));
    problem(&still_revoked, StatusCode::UNAUTHORIZED, "auth_invalid");

    let relogin = login(&g, &mut dev_tok);
    assert_eq!(relogin.status, StatusCode::NO_CONTENT, "{}", relogin.text);
    let new_cookie = cookie_of(&relogin);
    let me_again = g.send(get("/api/v1/auth/me").header("cookie", &new_cookie));
    assert_eq!(me_again.status, StatusCode::OK);
    assert_eq!(me_again.body["user"]["handle"], "dev");
}

#[test]
fn last_owner_cannot_be_disabled_or_downgraded() {
    let g = gate();
    let mut owner_tok = token(20);
    let (cli, _) = setup_owner(&g, &mut owner_tok);
    let owner_id = FIRST_OWNER_ID.0;

    let disable_sole = g.send(
        post(
            &format!("/api/v1/users/{owner_id}/actions/disable"),
            json!({}),
        )
        .bearer(&cli)
        .key("disable-sole-owner"),
    );
    problem(&disable_sole, StatusCode::CONFLICT, "last_owner");

    let downgrade_sole = g.send(
        patch(
            &format!("/api/v1/users/{owner_id}"),
            json!({ "instance_role": "member" }),
        )
        .bearer(&cli)
        .key("downgrade-sole-owner"),
    );
    problem(&downgrade_sole, StatusCode::CONFLICT, "last_owner");

    let inv = g.send(
        post(
            "/api/v1/users/invites",
            json!({
                "handle": "owner2",
                "display_name": "Second Owner",
                "instance_role": "owner",
                "projects": []
            }),
        )
        .bearer(&cli)
        .key("inv-owner2"),
    );
    assert_eq!(inv.status, StatusCode::CREATED);
    let code = inv.body["code"].as_str().unwrap().to_string();
    let mut owner2_tok = token(21);
    let reg = register_passkey(&g, &mut owner2_tok, Some(&code), None, "Owner2 Key");
    assert_eq!(reg.status, StatusCode::CREATED);
    let owner2_cookie = cookie_of(&reg);
    let owner2_id = g
        .send(get("/api/v1/auth/me").header("cookie", &owner2_cookie))
        .body["user"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let downgrade_first = g.send(
        patch(
            &format!("/api/v1/users/{owner_id}"),
            json!({ "instance_role": "member" }),
        )
        .header("cookie", &owner2_cookie)
        .header("origin", ORIGIN)
        .key("downgrade-first-owner"),
    );
    assert_eq!(
        downgrade_first.status,
        StatusCode::OK,
        "{}",
        downgrade_first.text
    );
    assert_eq!(downgrade_first.body["instance_role"], "member");

    let disable_second = g.send(
        post(
            &format!("/api/v1/users/{owner2_id}/actions/disable"),
            json!({}),
        )
        .header("cookie", &owner2_cookie)
        .header("origin", ORIGIN)
        .key("disable-second-sole"),
    );
    problem(&disable_second, StatusCode::CONFLICT, "last_owner");
}

#[test]
fn auth_me_returns_seeded_owner_in_loopback_solo_mode() {
    let g = gate_with(false, |_| {});
    let me = g.send(
        get("/api/v1/auth/me")
            .host("127.0.0.1:4242")
            .peer("127.0.0.1:50000"),
    );
    assert_eq!(me.status, StatusCode::OK, "{}", me.text);
    assert_eq!(me.body["user"]["id"], json!(FIRST_OWNER_ID.0));
    assert_eq!(me.body["user"]["handle"], "owner");
    assert_eq!(me.body["user"]["instance_role"], "owner");
    assert!(me.body["projects"].as_array().unwrap().is_empty());
}
