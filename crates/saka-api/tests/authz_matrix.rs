#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests fail loudly on a broken setup"
)]

mod support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use saka_core::decision::DecisionOption;
use saka_core::deploy::Deployment;
use saka_core::hook::{HookContext, HookRun, NamedRef};
use saka_core::identity::{
    Credential, Device, FIRST_OWNER_ID, ProjectMember, User, user_owner_key,
};
use saka_core::ids::{
    CredentialId, DecisionRequestId, DeploymentId, DeviceId, EnvironmentId, HookRunId, IncidentId,
    IssueIntakeId, LoginSessionId, PermissionRequestId, PermissionRuleId, ProjectId, SessionId,
    SpecDraftId, StageRunId, UsageRecordId, UserId, WorkItemId,
};
use saka_core::incident::Incident;
use saka_core::model::{
    Coded, DecisionRequest, Draft, Environment, PermissionRequest, PermissionRule, RunOwner,
    Session, SessionActivity, SpecDraft, StageRun, Usage, UsageRecord,
};
use saka_core::time::Timestamp;
use saka_core::tracker_intake::TrackerIntake;
use saka_core::vocab::{
    DecisionState, DeployActionKind, DeployCause, DeploymentState, DeviceKind, DraftLocale,
    DraftMode, Effect, EnvironmentState, HookActionKind, HookEvent, HookMode, HookRunState,
    IncidentSeverity, IncidentState, InstanceRole, IssueLane, MatchKind, OnFailure,
    PermissionState, ProjectRole, SessionState, SignalStatus, SpecDraftState, Stage, StagePhase,
    StageRunState, TargetKind, TrackerCause, TrackerIntakeState, Trigger, WorkKind,
};
use saka_engine::{NewBinding, NewProject, OPERATOR, digest};
use saka_ports::Clock;
use saka_store::identity::{NewCredential, NewDevice, NewSession};
use saka_store::{Batch, EventRecord};
use saka_testkit::{HOME_REPO, ZERO_SHA256, one_step_spec};
use serde_json::{Value, json};
use support::{Call, Gate, HOST, ORIGIN, PEER, gate, get, post, problem};
use tower::ServiceExt;
use uuid::Uuid;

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

fn put<'a>(path: &'a str, body: Value) -> Call<'a> {
    req_with_method(Method::PUT, path, Some(body))
}

fn delete<'a>(path: &'a str) -> Call<'a> {
    req_with_method(Method::DELETE, path, None)
}

struct SeededUser {
    id: UserId,
    token: String,
    device_id: DeviceId,
    cred_id: CredentialId,
    cookie: String,
}

fn seed_user(
    g: &Gate,
    id: UserId,
    handle: &str,
    role: InstanceRole,
    memberships: &[(ProjectId, ProjectRole)],
) -> SeededUser {
    let now = g.sim.clock.now();
    let token = format!("sdt_{:064x}", id.0.as_u128());
    let session_secret = format!("sst_{:064x}", id.0.as_u128());
    let cookie = format!("saka_session={session_secret}");
    let device_id = DeviceId(Uuid::from_u128(id.0.as_u128() | 0x1000_0000));
    let cred_id = CredentialId(Uuid::from_u128(id.0.as_u128() | 0x2000_0000));
    let session_id = LoginSessionId(Uuid::from_u128(id.0.as_u128() | 0x3000_0000));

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
            id: device_id,
            user_id: id,
            name: format!("{handle}-device"),
            kind: DeviceKind::Client,
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        },
        token_sha256: digest(&token),
    });
    batch.new_credentials.push(NewCredential {
        credential: Credential {
            id: cred_id,
            user_id: id,
            name: format!("{handle}-key"),
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        },
        passkey: "{}".into(),
    });
    batch.new_sessions.push(NewSession {
        id: session_id,
        credential_id: cred_id,
        token_sha256: digest(&session_secret),
        created_at: now,
        expires_at: Timestamp(now.0 + 3_600_000),
    });
    g.sim.engine().store().commit(&batch).unwrap();

    SeededUser {
        id,
        token,
        device_id,
        cred_id,
        cookie,
    }
}

struct ClientResources {
    spec_id: Uuid,
    work_item_id: WorkItemId,
    draft_id: SpecDraftId,
    session_id: SessionId,
    stage_run_id: StageRunId,
    deployment_id: DeploymentId,
    incident_id: IncidentId,
    intake_id: IssueIntakeId,
    hook_run_id: HookRunId,
    perm_id: PermissionRequestId,
    decision_id: DecisionRequestId,
    rule_id: PermissionRuleId,
}

fn seed_project_resources(g: &Gate, project_id: ProjectId, tag: u128) -> ClientResources {
    let engine = g.sim.engine();
    let now = g.sim.clock.now();
    let cause = engine.cause(OPERATOR);

    let project = engine.project(project_id).unwrap().unwrap();
    let repo_id = project.project.repos[0].repo_id;

    let head_sha = g.sim.world.base_head();
    let spec_path = format!("specs/matrix-{tag}.md");
    let spec_text = one_step_spec(&format!("Spec {tag}"), "");
    let reg = g
        .sim
        .block_on(engine.register_spec(
            project_id,
            &spec_path,
            &head_sha,
            spec_text.as_bytes(),
            &cause,
        ))
        .unwrap();
    engine
        .approve_spec_with(reg.spec_id, reg.revision_id, None, &cause, None)
        .unwrap();
    let tasks = engine
        .work_items(
            &saka_engine::WorkItemFilter {
                project: Some(project_id),
                spec: Some(reg.spec_id),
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
    let work_item_id = tasks[0].task.item.id;
    let mut task = engine.work_item(work_item_id).unwrap().unwrap().task;

    let draft_id = SpecDraftId(Uuid::from_u128(0xD000 + tag));
    let env_id = EnvironmentId(Uuid::from_u128(0xD800 + tag));
    let session_id = SessionId(Uuid::from_u128(0xE000 + tag));
    let stage_run_id = StageRunId(Uuid::from_u128(0xF000 + tag));
    let deployment_id = DeploymentId(Uuid::from_u128(0x1_0000 + tag));
    let incident_id = IncidentId(Uuid::from_u128(0x2_0000 + tag));
    let intake_id = IssueIntakeId(Uuid::from_u128(0x3_0000 + tag));
    let hook_run_id = HookRunId(Uuid::from_u128(0x4_0000 + tag));
    let perm_id = PermissionRequestId(Uuid::from_u128(0x5_0000 + tag));
    let decision_id = DecisionRequestId(Uuid::from_u128(0x6_0000 + tag));
    let rule_id = PermissionRuleId(Uuid::from_u128(0x7_0000 + tag));
    let usage_id = UsageRecordId(Uuid::from_u128(0x8_0000 + tag));

    let owner = RunOwner::StageRun {
        work_item_id,
        stage_run_id,
    };
    task.stage_run = Some(StageRun {
        id: stage_run_id,
        work_item_id,
        stage: Stage::Dev,
        attempt: 1,
        state: StageRunState::Running,
        trigger: Trigger::Auto,
        reason: None,
        entry_phase: StagePhase::RunningSession,
        head_sha: None,
        docs_head_sha: None,
        queued_at: Some(now),
        queue_native: false,
        branch_reset_from: None,
        fix: None,
        failure: None,
        budget: None,
        budget_warnings: Vec::new(),
        resumed_lost: false,
        started_at: Some(now),
        ended_at: None,
        created_at: now,
        updated_at: now,
    });
    task.environment = Some(Environment {
        id: env_id,
        owner,
        repo_id,
        root_path: "/tmp/root".into(),
        worktree_path: "/tmp/wt".into(),
        branch: Some(task.item.branch.clone()),
        base_sha: Some(head_sha.clone()),
        state: EnvironmentState::Ready,
        created_at: now,
        updated_at: now,
        port_start: None,
        port_count: None,
        recipe: None,
        recipe_sha256: None,
        toolchains: Vec::new(),
        path_scope: Vec::new(),
        docs: None,
    });
    task.session = Some(Session {
        id: session_id,
        owner,
        environment_id: env_id,
        cli: "claude".into(),
        cli_version: None,
        cli_session_id: None,
        model: Some("sonnet".into()),
        account: "claude:default".into(),
        state: SessionState::Running,
        runner_unit: format!("saka-test-{tag}"),
        socket_path: format!("/tmp/saka-test-{tag}.sock"),
        log_path: format!("/tmp/saka-test-{tag}.log"),
        turns: 1,
        followups: 0,
        running_ms: 100,
        running_since: Some(now),
        cost_usd_micros: Some(100),
        input_tokens: Some(10),
        output_tokens: Some(5),
        end_reason: None,
        resumed_from_session_id: None,
        resume_cause: None,
        idle_since: None,
        interrupt_requested: None,
        steers: 0,
        last_offset: 0,
        recorded_turn: 0,
        recorded_running_ms: 0,
        started_at: Some(now),
        ended_at: None,
        created_at: now,
        updated_at: now,
    });
    task.permissions.push(PermissionRequest {
        id: perm_id,
        owner,
        session_id,
        cli_request_id: format!("req-{tag}"),
        tool: "Bash".into(),
        input: json!({ "command": "echo hi" }),
        summary: "echo hi".into(),
        state: PermissionState::Pending,
        answer_source: None,
        message: None,
        requested_at: now,
        answered_at: None,
        delivered_at: None,
    });
    task.decisions.push(DecisionRequest {
        id: decision_id,
        owner,
        session_id,
        state: DecisionState::Asked,
        question: format!("Question {tag}?"),
        context: None,
        options: vec![
            DecisionOption {
                label: "Yes".into(),
                detail: None,
            },
            DecisionOption {
                label: "No".into(),
                detail: None,
            },
        ],
        answer: None,
        asked_at: now,
        answered_at: None,
        delivered_at: None,
        expires_at: Timestamp(now.0 + 600_000),
    });
    task.usage_records.push(UsageRecord {
        id: usage_id,
        owner,
        session_id,
        account: "claude:default".into(),
        turn: 1,
        status: "ok".into(),
        input_tokens: Some(10),
        output_tokens: Some(5),
        cost_usd_micros: Some(100),
        running_ms: 50,
        ended_at: now,
    });

    let mut batch = Batch::new(now);
    batch.tasks.push(task);
    batch.drafts.push(Draft {
        draft: SpecDraft {
            id: draft_id,
            project_id,
            path: Some(format!("specs/draft-{tag}.md")),
            slug: Some(format!("draft-{tag}")),
            idea: "draft idea".into(),
            locale: DraftLocale::En,
            mode: DraftMode::Draft,
            target_kind: TargetKind::New,
            kind: WorkKind::Feature,
            context_paths: Vec::new(),
            deployment_id: None,
            incident_id: None,
            state: SpecDraftState::Queued,
            attempt: 0,
            current_attempt_id: None,
            retries: 0,
            queued_at: now,
            awaiting_since: None,
            failure: None,
            spec_id: None,
            commit_sha: None,
            registered_specs: Vec::new(),
            version: 1,
            created_by: user_owner_key(FIRST_OWNER_ID),
            created_at: now,
            updated_at: now,
            finished_at: None,
        },
        attempt: None,
        environment: None,
        retired_environments: Vec::new(),
        session: None,
        retired_sessions: Vec::new(),
        permissions: Vec::new(),
        decisions: Vec::new(),
        prior_usage: Usage::default(),
        usage_records: Vec::new(),
        quota_observations: Vec::new(),
        last_round: None,
        has_content: false,
        retry_request: None,
    });
    batch.deployments.push(Deployment {
        id: deployment_id,
        project_id,
        repo_id,
        environment: "staging".into(),
        branch: "main".into(),
        sha: Some(head_sha),
        previous_sha: None,
        cause: DeployCause::Redeploy,
        state: DeploymentState::Deploying,
        phase: None,
        error: None,
        action: DeployActionKind::Webhook,
        target_url: None,
        on_failure: OnFailure::Fix,
        verification: None,
        actor: Some(user_owner_key(FIRST_OWNER_ID)),
        reason: Some("test".into()),
        merges: Vec::new(),
        queued_at: now,
        started_at: Some(now),
        finished_at: None,
        updated_at: now,
    });
    batch.incidents.push(Incident {
        id: incident_id,
        project_id,
        source: "sentry".into(),
        fingerprint: format!("fp-{tag}"),
        state: IncidentState::Open,
        resolution: None,
        signal_status: SignalStatus::Firing,
        severity: IncidentSeverity::High,
        title: format!("Incident {tag}"),
        summary: "summary".into(),
        environment: Some("prod".into()),
        url: None,
        labels: BTreeMap::new(),
        occurrences: 1,
        started_at: Some(now),
        first_seen: now,
        last_seen: now,
        deployment_id: None,
        draft_id: None,
        revert_id: None,
        released: None,
        dismiss_reason: None,
        actor: None,
        resolved_at: None,
        created_at: now,
        updated_at: now,
    });
    batch.tracker_intakes.push(TrackerIntake {
        id: intake_id,
        project_id,
        integration_id: "plane".into(),
        provider: "plane".into(),
        container_id: "proj".into(),
        external_id: format!("ISS-{tag}"),
        display_key: format!("ISS-{tag}"),
        repo_id: Some(repo_id),
        url: format!("https://tracker.invalid/ISS-{tag}"),
        title: format!("Issue {tag}"),
        author: "alice".into(),
        state: TrackerIntakeState::Accepted,
        lane: IssueLane::Draft,
        kind: WorkKind::Feature,
        cause: TrackerCause::Operator,
        actor: user_owner_key(FIRST_OWNER_ID),
        spec_id: None,
        draft_id: None,
        synced_state: None,
        failure: None,
        retries: 0,
        created_at: now,
        updated_at: now,
    });
    batch.hook_runs.push(HookRun {
        id: hook_run_id,
        project_id,
        hook: "notify".into(),
        action: HookActionKind::Webhook,
        mode: HookMode::After,
        trigger: HookEvent::TaskDone,
        state: HookRunState::Failed,
        work_item_id: Some(work_item_id),
        spec_id: Some(reg.spec_id),
        repo_id: Some(repo_id),
        sha: None,
        context: HookContext {
            event: HookEvent::TaskDone,
            occurred_at: "2026-01-01T00:00:00Z".into(),
            project: NamedRef {
                id: project_id.0,
                name: project.project.name.clone(),
            },
            repo: None,
            task: None,
            revert_of: None,
            spec: None,
            change: None,
            branch: None,
            sha: None,
            blocker: None,
            review: None,
            inbox: None,
            deployment: None,
        },
        source_event_id: Uuid::from_u128(0x9_0000 + tag),
        rerun_of: None,
        attempts: 1,
        result: None,
        error: Some(Coded {
            code: "failed".into(),
            params: json!({}),
        }),
        queued_at: now,
        finished_at: Some(now),
        duration_ms: Some(10),
    });
    batch.permission_rules.push(PermissionRule {
        id: rule_id,
        project_id,
        effect: Effect::Allow,
        tool: "Read".into(),
        match_kind: MatchKind::Exact,
        command: None,
        path: Some("**".into()),
        note: None,
        permission_request_id: None,
        created_by: user_owner_key(FIRST_OWNER_ID),
        created_at: now,
        revoked_at: None,
        revoke_reason: None,
    });
    engine.store().commit(&batch).unwrap();

    ClientResources {
        spec_id: reg.spec_id.0,
        work_item_id,
        draft_id,
        session_id,
        stage_run_id,
        deployment_id,
        incident_id,
        intake_id,
        hook_run_id,
        perm_id,
        decision_id,
        rule_id,
    }
}

fn add_second_project(g: &Gate) -> ProjectId {
    let engine = g.sim.engine();
    let cause = engine.cause(OPERATOR);
    let repo = g
        .sim
        .engine()
        .project(g.sim.project_id)
        .unwrap()
        .unwrap()
        .repos[0]
        .clone();
    let new_repo = saka_engine::NewRepo {
        repo_id: None,
        integration_id: repo.integration_id,
        provider: repo.provider,
        full_name: format!("{HOME_REPO}-b"),
        url: repo.url,
        default_branch: repo.default_branch,
    };
    let (project_b, _) = engine
        .register_project(
            &NewProject {
                name: "client-b".into(),
                workspace: new_repo.clone(),
                project_path: "client-b".into(),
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
fn full_five_column_permission_matrix_and_client_isolation() {
    let g = gate();
    let owner_token = g.cli_token();
    let project_a = g.sim.project_id;
    let project_b = add_second_project(&g);

    let res_a = seed_project_resources(&g, project_a, 1);
    let res_b = seed_project_resources(&g, project_b, 2);

    let arch = seed_user(
        &g,
        UserId(Uuid::from_u128(0xA1)),
        "arch-a",
        InstanceRole::Member,
        &[(project_a, ProjectRole::Architect)],
    );
    let dev = seed_user(
        &g,
        UserId(Uuid::from_u128(0xA2)),
        "dev-a",
        InstanceRole::Member,
        &[(project_a, ProjectRole::Developer)],
    );
    let viewer = seed_user(
        &g,
        UserId(Uuid::from_u128(0xA3)),
        "viewer-a",
        InstanceRole::Member,
        &[(project_a, ProjectRole::Viewer)],
    );
    let non_member = seed_user(
        &g,
        UserId(Uuid::from_u128(0xB1)),
        "arch-b",
        InstanceRole::Member,
        &[(project_b, ProjectRole::Architect)],
    );

    let non_owners = [&arch.token, &dev.token, &viewer.token, &non_member.token];

    for (idx, tok) in non_owners.iter().enumerate() {
        let k = |name: &str| format!("{name}-{idx}");
        problem(
            &g.send(post("/api/v1/projects", json!({})).bearer(tok).key(&k("p"))),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                post("/api/v1/projects/actions/check-config", json!({}))
                    .bearer(tok)
                    .key(&k("cc")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                post(
                    &format!("/api/v1/projects/{project_a}/actions/reload"),
                    json!({}),
                )
                .bearer(tok)
                .key(&k("rl")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                post(
                    &format!("/api/v1/projects/{project_a}/actions/remove"),
                    json!({ "reason": "x" }),
                )
                .bearer(tok)
                .key(&k("rm")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                put(
                    &format!("/api/v1/projects/{project_a}/secrets/FOO"),
                    json!({ "value": "bar" }),
                )
                .bearer(tok)
                .key(&k("ss")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                delete(&format!("/api/v1/projects/{project_a}/secrets/FOO"))
                    .bearer(tok)
                    .key(&k("ds")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                put(
                    &format!("/api/v1/projects/{project_a}/authorship"),
                    json!({ "mode": "user" }),
                )
                .bearer(tok)
                .key(&k("sa")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                put(
                    &format!("/api/v1/projects/{project_a}/authorship/user-token"),
                    json!({ "value": "tok" }),
                )
                .bearer(tok)
                .key(&k("sut")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                delete(&format!(
                    "/api/v1/projects/{project_a}/authorship/user-token"
                ))
                .bearer(tok)
                .key(&k("dut")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                post(
                    &format!("/api/v1/projects/{project_a}/permission-rules"),
                    json!({ "tool": "Bash", "pattern": "*", "effect": "allow" }),
                )
                .bearer(tok)
                .key(&k("pr")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(
                post(
                    &format!("/api/v1/permission-rules/{}/revoke", res_a.rule_id),
                    json!({ "reason": "no" }),
                )
                .bearer(tok)
                .key(&k("rr")),
            ),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(get("/api/v1/diagnostics").bearer(tok)),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(get("/metrics").bearer(tok)),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        problem(
            &g.send(get("/api/v1/agent-accounts").bearer(tok)),
            StatusCode::FORBIDDEN,
            "forbidden",
        );
    }

    assert_eq!(
        g.send(get("/metrics").bearer(&owner_token)).status,
        StatusCode::OK
    );
    assert_eq!(
        g.send(get("/api/v1/agent-accounts").bearer(&owner_token))
            .status,
        StatusCode::OK
    );

    let read_paths_a = [
        format!("/api/v1/projects/{project_a}"),
        format!("/api/v1/projects/{project_a}/specs"),
        format!("/api/v1/specs/{}", res_a.spec_id),
        format!("/api/v1/projects/{project_a}/files"),
        format!("/api/v1/projects/{project_a}/spec-drafts"),
        format!("/api/v1/spec-drafts/{}", res_a.draft_id),
        format!("/api/v1/spec-drafts/{}/lint-rounds", res_a.draft_id),
        format!("/api/v1/work-items/{}", res_a.work_item_id),
        format!("/api/v1/sessions/{}", res_a.session_id),
        format!("/api/v1/sessions/{}/timeline", res_a.session_id),
        format!("/api/v1/projects/{project_a}/environments"),
        format!("/api/v1/projects/{project_a}/deployments"),
        format!("/api/v1/deployments/{}", res_a.deployment_id),
        format!("/api/v1/projects/{project_a}/incident-sources"),
        format!("/api/v1/projects/{project_a}/incidents"),
        format!("/api/v1/incidents/{}", res_a.incident_id),
        format!("/api/v1/projects/{project_a}/tracker-intakes"),
        format!("/api/v1/tracker-intakes/{}", res_a.intake_id),
        format!("/api/v1/projects/{project_a}/secrets"),
        format!("/api/v1/projects/{project_a}/authorship"),
        format!("/api/v1/projects/{project_a}/permission-rules"),
        format!("/api/v1/projects/{project_a}/hooks"),
        format!("/api/v1/hook-runs?project_id={project_a}"),
        format!("/api/v1/hook-runs/{}", res_a.hook_run_id),
        format!("/api/v1/decision-requests/{}", res_a.decision_id),
        format!("/api/v1/usage-records?work_item_id={}", res_a.work_item_id),
        format!("/api/v1/diagnostics?project_id={project_a}"),
    ];

    for path in &read_paths_a {
        for tok in [&owner_token, &arch.token, &dev.token, &viewer.token] {
            let r = g.send(get(path).bearer(tok));
            assert_eq!(
                r.status,
                StatusCode::OK,
                "expected 200 for {path}: {}",
                r.text
            );
        }
        problem(
            &g.send(get(path).bearer(&non_member.token)),
            StatusCode::NOT_FOUND,
            "not_found",
        );
    }

    let viewer_diag =
        g.send(get(&format!("/api/v1/diagnostics?project_id={project_a}")).bearer(&viewer.token));
    assert_eq!(viewer_diag.status, StatusCode::OK, "{}", viewer_diag.text);
    let viewer_checks = viewer_diag.body["checks"].as_array().unwrap();
    assert!(!viewer_checks.is_empty(), "{}", viewer_diag.text);
    let forbidden_ids = [
        "server.ready",
        "db.migrations",
        "agent.quota",
        "agent.login",
        "agent.cli",
        "runtime.supervisor",
        "auth.config",
        "toolchain.sources",
        "toolchain.host",
        "scm.credential",
        "scm.webhook",
        "scm.user_link",
        "tracker.credential",
        "incident.source",
    ];
    for check in viewer_checks {
        let id = check["id"].as_str().unwrap();
        assert!(
            !forbidden_ids.contains(&id),
            "viewer diagnostics leaked global/integration check {id}: {}",
            viewer_diag.text
        );
    }
    assert!(
        !viewer_diag.text.contains("client-b")
            && !viewer_diag.text.contains(&project_b.to_string()),
        "viewer diagnostics leaked foreign project: {}",
        viewer_diag.text
    );
    let owner_diag =
        g.send(get(&format!("/api/v1/diagnostics?project_id={project_a}")).bearer(&owner_token));
    assert_eq!(owner_diag.status, StatusCode::OK, "{}", owner_diag.text);
    assert!(
        owner_diag.body["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "server.ready"),
        "owner diagnostics should preserve global checks: {}",
        owner_diag.text
    );

    let owner_projects = g.send(get("/api/v1/projects").bearer(&owner_token));
    assert_eq!(owner_projects.body["items"].as_array().unwrap().len(), 2);
    let viewer_projects = g.send(get("/api/v1/projects").bearer(&viewer.token));
    let v_ids: Vec<&str> = viewer_projects.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(v_ids, vec![project_a.to_string()]);

    let viewer_tasks = g.send(get("/api/v1/work-items").bearer(&viewer.token));
    assert!(
        viewer_tasks.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["project_id"] == project_a.to_string())
    );
    problem(
        &g.send(get(&format!("/api/v1/work-items?project_id={project_b}")).bearer(&viewer.token)),
        StatusCode::NOT_FOUND,
        "not_found",
    );

    let viewer_sessions = g.send(get("/api/v1/sessions?active=true").bearer(&viewer.token));
    assert!(
        viewer_sessions.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["project_id"] == project_a.to_string())
    );

    let viewer_perms = g.send(get("/api/v1/permission-requests").bearer(&viewer.token));
    assert!(
        viewer_perms.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["project_id"] == project_a.to_string())
    );

    let viewer_decisions = g.send(get("/api/v1/decision-requests").bearer(&viewer.token));
    assert!(
        viewer_decisions.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["project_id"] == project_a.to_string())
    );

    let arch_mutations: Vec<(&str, Method, String, Value)> = vec![
        (
            "put_file",
            Method::PUT,
            format!("/api/v1/projects/{project_a}/file?path=specs/x.md"),
            json!({ "content": "# hi" }),
        ),
        (
            "add_spec",
            Method::POST,
            format!("/api/v1/projects/{project_a}/specs"),
            json!({ "path": "specs/x.md" }),
        ),
        (
            "approve_spec",
            Method::POST,
            format!("/api/v1/specs/{}/approve", res_a.spec_id),
            json!({}),
        ),
        (
            "withdraw_spec",
            Method::POST,
            format!("/api/v1/specs/{}/withdraw", res_a.spec_id),
            json!({ "reason": "no" }),
        ),
        (
            "create_draft",
            Method::POST,
            format!("/api/v1/projects/{project_a}/spec-drafts"),
            json!({ "idea": "x" }),
        ),
        (
            "cancel_draft",
            Method::POST,
            format!("/api/v1/spec-drafts/{}/actions/cancel", res_a.draft_id),
            json!({ "reason": "no" }),
        ),
        (
            "answer_decision",
            Method::POST,
            format!("/api/v1/decision-requests/{}/answer", res_a.decision_id),
            json!({ "option": 0 }),
        ),
        (
            "deploy_env",
            Method::POST,
            format!("/api/v1/projects/{project_a}/environments/staging/actions/deploy"),
            json!({ "reason": "go" }),
        ),
        (
            "cancel_deploy",
            Method::POST,
            format!("/api/v1/deployments/{}/actions/cancel", res_a.deployment_id),
            json!({ "reason": "stop" }),
        ),
        (
            "dismiss_incident",
            Method::POST,
            format!("/api/v1/incidents/{}/actions/dismiss", res_a.incident_id),
            json!({ "reason": "dup" }),
        ),
        (
            "create_intake",
            Method::POST,
            format!("/api/v1/projects/{project_a}/tracker-intakes"),
            json!({ "external_id": "X-1" }),
        ),
        (
            "dismiss_intake",
            Method::POST,
            format!(
                "/api/v1/tracker-intakes/{}/actions/dismiss",
                res_a.intake_id
            ),
            json!({ "reason": "dup" }),
        ),
    ];

    for (idx, (label, method, path, payload)) in arch_mutations.iter().enumerate() {
        for (role_name, tok, expected) in [
            ("dev", &dev.token, (StatusCode::FORBIDDEN, "forbidden")),
            (
                "viewer",
                &viewer.token,
                (StatusCode::FORBIDDEN, "forbidden"),
            ),
            (
                "non_member",
                &non_member.token,
                (StatusCode::NOT_FOUND, "not_found"),
            ),
        ] {
            let call = req_with_method(method.clone(), path, Some(payload.clone()))
                .bearer(tok)
                .key(&format!("am-{label}-{role_name}-{idx}"));
            let r = g.send(call);
            problem(&r, expected.0, expected.1);
        }
        let call = req_with_method(method.clone(), path, Some(payload.clone()))
            .bearer(&arch.token)
            .key(&format!("am-{label}-arch-{idx}"));
        let r = g.send(call);
        let authz_denied = (r.status == StatusCode::FORBIDDEN && r.body["code"] == "forbidden")
            || (r.status == StatusCode::NOT_FOUND && r.body["code"] == "not_found");
        assert!(
            !authz_denied,
            "architect should pass authz for {label}, got {} {}",
            r.status, r.text
        );
    }

    let dev_mutations: Vec<(&str, Method, String, Value)> = vec![
        (
            "quick_spec",
            Method::POST,
            format!("/api/v1/projects/{project_a}/quick-specs"),
            json!({
                "kind": "bug",
                "title": "Fix bug",
                "description": "broken",
                "done_when": "fixed"
            }),
        ),
        (
            "takeover",
            Method::POST,
            format!("/api/v1/work-items/{}/actions/takeover", res_a.work_item_id),
            json!({ "reason": "mine" }),
        ),
        (
            "review",
            Method::POST,
            format!("/api/v1/work-items/{}/actions/review", res_a.work_item_id),
            json!({}),
        ),
        (
            "fix",
            Method::POST,
            format!("/api/v1/work-items/{}/actions/fix", res_a.work_item_id),
            json!({}),
        ),
        (
            "link_pr",
            Method::POST,
            format!("/api/v1/projects/{project_a}/external-changes"),
            json!({ "number": 42 }),
        ),
        (
            "steer_session",
            Method::POST,
            format!("/api/v1/sessions/{}/steer", res_a.session_id),
            json!({ "text": "check logs" }),
        ),
        (
            "rerun_hook",
            Method::POST,
            format!("/api/v1/hook-runs/{}/actions/rerun", res_a.hook_run_id),
            json!({ "reason": "retry" }),
        ),
        (
            "answer_perm",
            Method::POST,
            format!("/api/v1/permission-requests/{}/answer", res_a.perm_id),
            json!({ "decision": "allow", "remember": false }),
        ),
    ];

    for (idx, (label, method, path, payload)) in dev_mutations.iter().enumerate() {
        for (role_name, tok, expected) in [
            (
                "viewer",
                &viewer.token,
                (StatusCode::FORBIDDEN, "forbidden"),
            ),
            (
                "non_member",
                &non_member.token,
                (StatusCode::NOT_FOUND, "not_found"),
            ),
        ] {
            let call = req_with_method(method.clone(), path, Some(payload.clone()))
                .bearer(tok)
                .key(&format!("dm-{label}-{role_name}-{idx}"));
            let r = g.send(call);
            problem(&r, expected.0, expected.1);
        }
        let call = req_with_method(method.clone(), path, Some(payload.clone()))
            .bearer(&dev.token)
            .key(&format!("dm-{label}-dev-{idx}"));
        let r = g.send(call);
        let authz_denied = (r.status == StatusCode::FORBIDDEN && r.body["code"] == "forbidden")
            || (r.status == StatusCode::NOT_FOUND && r.body["code"] == "not_found");
        assert!(
            !authz_denied,
            "developer should pass authz for {label}, got {} {}",
            r.status, r.text
        );
    }

    let r = g.send(
        post(
            &format!("/api/v1/permission-requests/{}/answer", res_b.perm_id),
            json!({ "decision": "allow", "remember": true }),
        )
        .bearer(&non_member.token)
        .key("arch-b-remember"),
    );
    problem(&r, StatusCode::FORBIDDEN, "forbidden");

    let dev_devices = g.send(get("/api/v1/auth/devices").bearer(&dev.token));
    assert_eq!(dev_devices.status, StatusCode::OK);
    assert_eq!(dev_devices.body["devices"].as_array().unwrap().len(), 1);
    assert_eq!(
        dev_devices.body["devices"][0]["id"],
        dev.device_id.0.to_string()
    );
    assert_eq!(dev_devices.body["credentials"].as_array().unwrap().len(), 1);
    assert_eq!(
        dev_devices.body["credentials"][0]["id"],
        dev.cred_id.0.to_string()
    );

    let r = g.send(
        post(
            &format!("/api/v1/auth/devices/{}/revoke", arch.device_id),
            json!({}),
        )
        .bearer(&dev.token)
        .key("revoke-other-dev"),
    );
    problem(&r, StatusCode::FORBIDDEN, "forbidden");

    let r = g.send(
        post(
            &format!("/api/v1/auth/credentials/{}/revoke", arch.cred_id),
            json!({}),
        )
        .bearer(&dev.token)
        .key("revoke-other-cred"),
    );
    problem(&r, StatusCode::FORBIDDEN, "forbidden");

    let r = g.send(
        post(
            &format!("/api/v1/auth/credentials/{}/revoke", dev.cred_id),
            json!({}),
        )
        .bearer(&dev.token)
        .key("revoke-own-last-cred"),
    );
    problem(&r, StatusCode::CONFLICT, "last_credential");

    let r = g.send(
        post(
            &format!("/api/v1/auth/credentials/{}/revoke", dev.cred_id),
            json!({}),
        )
        .bearer(&owner_token)
        .key("owner-revoke-member-cred"),
    );
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);

    let owner_link_res = g.send(get("/api/v1/scm/github/user-link").bearer(&owner_token));
    problem(
        &owner_link_res,
        StatusCode::NOT_FOUND,
        "user_link_not_found",
    );
    let dev_link_res = g.send(get("/api/v1/scm/github/user-link").bearer(&dev.token));
    problem(&dev_link_res, StatusCode::NOT_FOUND, "user_link_not_found");

    g.sim
        .world
        .accounts()
        .set_user(99, "dev-gh", Some("Dev GH"));
    let started = g.send(
        post("/api/v1/scm/github/user-link/authorizations", json!({}))
            .bearer(&dev.token)
            .key("dev-link-start"),
    );
    assert_eq!(started.status, StatusCode::ACCEPTED, "{}", started.text);
    let auth_id = started.body["id"].as_str().unwrap().to_string();
    assert_eq!(
        g.send(
            get(&format!(
                "/api/v1/scm/github/user-link/authorizations/{auth_id}"
            ))
            .bearer(&dev.token)
        )
        .status,
        StatusCode::OK
    );
    problem(
        &g.send(
            get(&format!(
                "/api/v1/scm/github/user-link/authorizations/{auth_id}"
            ))
            .bearer(&arch.token),
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    );

    for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        let r = g.send(
            req_with_method(
                method.clone(),
                &format!("/api/v1/projects/{project_a}/secrets/FOO"),
                Some(json!({})),
            )
            .header("cookie", &arch.cookie)
            .header("origin", "https://evil.example.net")
            .key(&format!("csrf-{method}")),
        );
        problem(&r, StatusCode::FORBIDDEN, "origin_not_allowed");
    }

    let preflight = g.send(
        req_with_method(Method::OPTIONS, "/api/v1/projects", None)
            .header("origin", "https://app.example.com")
            .header("access-control-request-method", "PATCH"),
    );
    assert_eq!(preflight.status, StatusCode::NO_CONTENT);
    let allow_methods = preflight
        .headers
        .get("access-control-allow-methods")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(allow_methods.contains("PATCH"), "{allow_methods}");
    let _ = ORIGIN;
}

#[test]
fn sse_isolates_events_and_activities_by_project_and_closes_when_user_disabled() {
    let g = gate();
    let owner_token = g.cli_token();
    let project_a = g.sim.project_id;
    let project_b = add_second_project(&g);
    let res_a = seed_project_resources(&g, project_a, 11);
    let res_b = seed_project_resources(&g, project_b, 22);

    let member_a = seed_user(
        &g,
        UserId(Uuid::from_u128(0xC001)),
        "sse-a",
        InstanceRole::Member,
        &[(project_a, ProjectRole::Viewer)],
    );

    let engine = g.sim.engine();
    let start_seq = engine.last_seq().unwrap();
    let now = g.sim.clock.now();

    let mut batch = Batch::new(now);
    batch.events.push(EventRecord {
        id: Uuid::now_v7(),
        kind: "identity.global.test".into(),
        version: 1,
        stream_type: "identity".into(),
        stream_id: member_a.id.0,
        project_id: None,
        actor: user_owner_key(FIRST_OWNER_ID),
        causation_id: None,
        correlation_id: Uuid::now_v7(),
        occurred_at: now,
        payload: json!({ "secret": "global-only" }),
    });
    batch.events.push(EventRecord {
        id: Uuid::now_v7(),
        kind: "delivery.test.b".into(),
        version: 1,
        stream_type: "work_item".into(),
        stream_id: res_b.work_item_id.0,
        project_id: Some(project_b),
        actor: user_owner_key(FIRST_OWNER_ID),
        causation_id: None,
        correlation_id: Uuid::now_v7(),
        occurred_at: now,
        payload: json!({ "client": "b" }),
    });
    batch.events.push(EventRecord {
        id: Uuid::now_v7(),
        kind: "delivery.test.a".into(),
        version: 1,
        stream_type: "work_item".into(),
        stream_id: res_a.work_item_id.0,
        project_id: Some(project_a),
        actor: user_owner_key(FIRST_OWNER_ID),
        causation_id: None,
        correlation_id: Uuid::now_v7(),
        occurred_at: now,
        payload: json!({ "client": "a" }),
    });
    engine.store().commit(&batch).unwrap();

    let open_sse = |token: &str, after: i64| {
        let mut req = Request::get(format!("/api/v1/events?after={after}"))
            .header("host", HOST)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(PEER.parse::<SocketAddr>().unwrap()));
        req
    };

    let member_text = g.sim.block_on(async {
        let resp = g
            .app
            .clone()
            .oneshot(open_sse(&member_a.token, start_seq))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut out = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
        while !out.contains("delivery.test.a.v1") {
            let Ok(Some(Ok(frame))) = tokio::time::timeout_at(deadline, body.frame()).await else {
                break;
            };
            if let Some(bytes) = frame.data_ref() {
                out.push_str(std::str::from_utf8(bytes).unwrap());
            }
        }
        out
    });
    assert!(member_text.contains("delivery.test.a.v1"), "{member_text}");
    assert!(!member_text.contains("delivery.test.b.v1"), "{member_text}");
    assert!(
        !member_text.contains("identity.global.test.v1"),
        "{member_text}"
    );

    let owner_text = g.sim.block_on(async {
        let resp = g
            .app
            .clone()
            .oneshot(open_sse(&owner_token, start_seq))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut out = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
        while !(out.contains("identity.global.test.v1")
            && out.contains("delivery.test.b.v1")
            && out.contains("delivery.test.a.v1"))
        {
            let Ok(Some(Ok(frame))) = tokio::time::timeout_at(deadline, body.frame()).await else {
                break;
            };
            if let Some(bytes) = frame.data_ref() {
                out.push_str(std::str::from_utf8(bytes).unwrap());
            }
        }
        out
    });
    assert!(
        owner_text.contains("identity.global.test.v1"),
        "{owner_text}"
    );
    assert!(owner_text.contains("delivery.test.b.v1"), "{owner_text}");
    assert!(owner_text.contains("delivery.test.a.v1"), "{owner_text}");

    let live_seq = engine.last_seq().unwrap();
    let (activity_text, stream_closed) = g.sim.block_on(async {
        let resp = g
            .app
            .clone()
            .oneshot(open_sse(&member_a.token, live_seq))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();

        let act_now = g.sim.clock.now();
        let mut act_batch = Batch::new(act_now);
        act_batch.activities.push((
            project_b,
            SessionActivity {
                session_id: res_b.session_id,
                offset: 1,
                project_id: Some(project_b),
                owner: RunOwner::StageRun {
                    work_item_id: res_b.work_item_id,
                    stage_run_id: res_b.stage_run_id,
                },
                at: act_now,
                kind: "thought".into(),
                summary: "b".into(),
                data: json!({}),
            },
        ));
        act_batch.activities.push((
            project_a,
            SessionActivity {
                session_id: res_a.session_id,
                offset: 1,
                project_id: Some(project_a),
                owner: RunOwner::StageRun {
                    work_item_id: res_a.work_item_id,
                    stage_run_id: res_a.stage_run_id,
                },
                at: act_now,
                kind: "output".into(),
                summary: "a".into(),
                data: json!({}),
            },
        ));
        engine.store().commit(&act_batch).unwrap();

        let sid_a = res_a.session_id.to_string();
        let mut out = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !out.contains(&sid_a) {
            let Ok(Some(Ok(frame))) = tokio::time::timeout_at(deadline, body.frame()).await else {
                break;
            };
            if let Some(bytes) = frame.data_ref() {
                out.push_str(std::str::from_utf8(bytes).unwrap());
            }
        }

        let mut disable = Batch::new(g.sim.clock.now());
        disable.disabled_users.push(member_a.id);
        engine.store().commit(&disable).unwrap();

        let close_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut closed = false;
        loop {
            match tokio::time::timeout_at(close_deadline, body.frame()).await {
                Ok(None) => {
                    closed = true;
                    break;
                }
                Ok(Some(Ok(_))) => continue,
                Ok(Some(Err(_))) | Err(_) => break,
            }
        }
        (out, closed)
    });
    assert!(
        activity_text.contains(&res_a.session_id.to_string()),
        "{activity_text}"
    );
    assert!(
        !activity_text.contains(&res_b.session_id.to_string()),
        "{activity_text}"
    );
    assert!(stream_closed, "SSE stream must close when user is disabled");

    let member_revoke = seed_user(
        &g,
        UserId(Uuid::from_u128(0xC002)),
        "sse-revoke",
        InstanceRole::Member,
        &[(project_a, ProjectRole::Viewer)],
    );
    let revoke_start = engine.last_seq().unwrap();
    let mut queued = Batch::new(g.sim.clock.now());
    for i in 1..=3 {
        queued.events.push(EventRecord {
            id: Uuid::now_v7(),
            kind: format!("delivery.buffered.{i}"),
            version: 1,
            stream_type: "work_item".into(),
            stream_id: res_a.work_item_id.0,
            project_id: Some(project_a),
            actor: user_owner_key(FIRST_OWNER_ID),
            causation_id: None,
            correlation_id: Uuid::now_v7(),
            occurred_at: g.sim.clock.now(),
            payload: json!({ "n": i }),
        });
    }
    engine.store().commit(&queued).unwrap();

    let after_revoke_text = g.sim.block_on(async {
        let resp = g
            .app
            .clone()
            .oneshot(open_sse(&member_revoke.token, revoke_start))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut first = String::new();
        let first_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !first.contains("delivery.buffered.1.v1") {
            let Ok(Some(Ok(frame))) = tokio::time::timeout_at(first_deadline, body.frame()).await
            else {
                break;
            };
            if let Some(bytes) = frame.data_ref() {
                first.push_str(std::str::from_utf8(bytes).unwrap());
            }
        }
        assert!(first.contains("delivery.buffered.1.v1"), "{first}");

        let mut revoke_batch = Batch::new(g.sim.clock.now());
        revoke_batch
            .removed_project_members
            .push((project_a, member_revoke.id));
        engine.store().commit(&revoke_batch).unwrap();

        let mut rest = String::new();
        let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(600);
        while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(drain_deadline, body.frame()).await
        {
            if let Some(bytes) = frame.data_ref() {
                rest.push_str(std::str::from_utf8(bytes).unwrap());
            }
        }
        rest
    });
    assert!(
        !after_revoke_text.contains("delivery.buffered.2.v1")
            && !after_revoke_text.contains("delivery.buffered.3.v1"),
        "buffered project events leaked after membership revocation: {after_revoke_text}"
    );
}
