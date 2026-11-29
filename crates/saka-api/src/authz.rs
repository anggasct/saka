use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use saka_core::authz::{AuthzError, InstanceRole, Permission, Principal, UserId, authorize};
use saka_core::ids::ProjectId;
use serde_json::json;

use crate::auth::Caller;
use crate::problem::ApiError;
use crate::state::AppState;

impl From<AuthzError> for ApiError {
    fn from(err: AuthzError) -> ApiError {
        match err {
            AuthzError::NotFound => ApiError::not_found(),
            AuthzError::Forbidden => ApiError::new(StatusCode::FORBIDDEN, "forbidden", json!({})),
        }
    }
}

#[derive(Clone)]
pub struct Authz {
    principal: Principal,
    state: AppState,
}

impl Authz {
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    pub fn user_id(&self) -> UserId {
        self.principal.user_id
    }

    pub fn is_owner(&self) -> bool {
        self.principal.instance_role == InstanceRole::Owner
    }

    pub fn require(
        &self,
        permission: Permission,
        project_id: Option<ProjectId>,
    ) -> Result<(), ApiError> {
        if self.principal.instance_role == InstanceRole::Owner {
            return authorize(&self.principal, None, permission).map_err(ApiError::from);
        }
        let membership = if permission.requires_project_membership() {
            match project_id {
                Some(pid) => {
                    let engine = self.state.engine()?;
                    engine.project_role(pid, self.principal.user_id)?
                }
                None => None,
            }
        } else {
            None
        };
        authorize(&self.principal, membership, permission).map_err(ApiError::from)
    }

    pub fn require_project(
        &self,
        permission: Permission,
        project_id: ProjectId,
    ) -> Result<(), ApiError> {
        self.require(permission, Some(project_id))
    }

    pub fn require_global(&self, permission: Permission) -> Result<(), ApiError> {
        self.require(permission, None)
    }

    pub fn allowed_projects(&self) -> Result<Option<Vec<ProjectId>>, ApiError> {
        if self.is_owner() {
            return Ok(None);
        }
        let engine = self.state.engine()?;
        let memberships = engine.user_memberships(self.principal.user_id)?;
        Ok(Some(
            memberships.into_iter().map(|m| m.project_id).collect(),
        ))
    }
}

impl FromRequestParts<AppState> for Authz {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let principal = parts
            .extensions
            .get::<Caller>()
            .and_then(|c| c.0.clone())
            .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "auth_required", json!({})))?;
        Ok(Authz {
            principal,
            state: state.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "tests fail loudly on a broken setup"
    )]

    use axum::Router;
    use axum::body::Body;
    use axum::extract::Path;
    use axum::http::{Request, StatusCode};
    use axum::middleware::from_fn_with_state;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use http_body_util::BodyExt;
    use saka_core::authz::{InstanceRole, Permission, ProjectRole, UserId};
    use saka_core::identity::{
        Credential, Device, FIRST_OWNER_ID, ProjectMember, User, parse_origin,
    };
    use saka_core::ids::{CredentialId, DeviceId, ProjectId};
    use saka_core::rejection::Rejection;
    use saka_core::vocab::{DeviceKind, PairingPurpose};
    use saka_engine::{EngineError, digest};
    use saka_store::Batch;
    use saka_store::identity::{NewCredential, NewDevice};
    use saka_testkit::{Sim, SimConfig};
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::Authz;
    use crate::auth::{AuthSettings, Authenticator};
    use crate::guard::guard;
    use crate::state::{ApiConfig, AppState};

    fn test_router(state: AppState) -> Router {
        Router::new()
            .route(
                "/admin",
                get(|authz: Authz| async move {
                    match authz.require_global(Permission::ManageUsers) {
                        Ok(()) => (StatusCode::OK, authz.user_id().to_string()).into_response(),
                        Err(e) => e.into_response(),
                    }
                }),
            )
            .route(
                "/projects/{project_id}/read",
                get(|authz: Authz, Path(pid): Path<Uuid>| async move {
                    match authz.require_project(Permission::ReadProject, ProjectId(pid)) {
                        Ok(()) => StatusCode::OK.into_response(),
                        Err(e) => e.into_response(),
                    }
                }),
            )
            .route(
                "/projects/{project_id}/docs",
                get(|authz: Authz, Path(pid): Path<Uuid>| async move {
                    match authz.require_project(Permission::EditDocs, ProjectId(pid)) {
                        Ok(()) => StatusCode::OK.into_response(),
                        Err(e) => e.into_response(),
                    }
                }),
            )
            .route(
                "/projects/{project_id}/takeover",
                get(|authz: Authz, Path(pid): Path<Uuid>| async move {
                    match authz.require_project(Permission::TakeoverTask, ProjectId(pid)) {
                        Ok(()) => StatusCode::OK.into_response(),
                        Err(e) => e.into_response(),
                    }
                }),
            )
            .route(
                "/self/{target_id}",
                get(|authz: Authz, Path(target_id): Path<Uuid>| async move {
                    match authz.require_global(Permission::ManageOwnIdentity {
                        target_user_id: UserId(target_id),
                    }) {
                        Ok(()) => StatusCode::OK.into_response(),
                        Err(e) => e.into_response(),
                    }
                }),
            )
            .route(
                "/allowed",
                get(|authz: Authz| async move {
                    match authz.allowed_projects() {
                        Ok(list) => (StatusCode::OK, json!(list).to_string()).into_response(),
                        Err(e) => e.into_response(),
                    }
                }),
            )
            .layer(from_fn_with_state(state.clone(), guard))
            .with_state(state)
    }

    async fn call(app: &Router, path: &str, bearer: Option<&str>) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .uri(path)
            .header("host", "127.0.0.1:7420");
        if let Some(token) = bearer {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let resp: Response = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    fn seed_project(sim: &Sim, project_id: ProjectId, repo_seed: u128) {
        let repo_id = Uuid::from_u128(repo_seed);
        sim.engine()
            .store()
            .transact(|tx| {
                tx.execute(
                    "INSERT INTO repo (id, integration_id, provider, full_name, url, default_branch, created_at, updated_at)
                     VALUES (?1, 'github', 'github', ?2, 'https://github.com/acme/repo', 'main', 1, 1)",
                    [repo_id.to_string(), format!("acme/r-{repo_seed}")],
                )?;
                tx.execute(
                    "INSERT INTO project (id, name, workspace_repo_id, project_path, base_branch, config_commit, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 'docs', 'main', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1)",
                    [
                        project_id.to_string(),
                        format!("p-{repo_seed}"),
                        repo_id.to_string(),
                    ],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn seed_member(
        sim: &Sim,
        user_id: UserId,
        handle: &str,
        role: Option<(ProjectId, ProjectRole)>,
        token_suffix: &str,
    ) -> String {
        let token = format!("sdt_{:0>64}", token_suffix);
        let now = sim.engine().now();
        let mut batch = Batch::new(now);
        batch.new_users.push(User {
            id: user_id,
            handle: handle.into(),
            display_name: handle.into(),
            instance_role: InstanceRole::Member,
            disabled_at: None,
            created_at: now,
            updated_at: now,
        });
        batch.new_devices.push(NewDevice {
            device: Device {
                id: DeviceId(Uuid::now_v7()),
                user_id,
                name: format!("{handle}-dev"),
                kind: DeviceKind::Client,
                created_at: now,
                last_used_at: None,
                revoked_at: None,
            },
            token_sha256: digest(&token),
        });
        if let Some((project_id, project_role)) = role {
            batch.project_members.push(ProjectMember {
                project_id,
                user_id,
                role: project_role,
                added_by: "operator:local".into(),
                created_at: now,
                updated_at: now,
            });
        }
        sim.engine().store().commit(&batch).unwrap();
        token
    }

    #[test]
    fn local_mode_without_auth_injects_first_owner_principal() {
        let sim = Sim::new(SimConfig::default());
        let state = AppState::new(ApiConfig::new("0.1.0-test"));
        state.set_engine(sim.engine());
        let app = test_router(state);
        sim.block_on(async {
            let (status, _) = call(&app, "/admin", None).await;
            assert_eq!(status, StatusCode::OK);
            let (status, body) = call(&app, "/allowed", None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body, Value::Null);
            let (status, _) = call(&app, &format!("/self/{}", Uuid::from_u128(99)), None).await;
            assert_eq!(status, StatusCode::OK);
        });
    }

    #[test]
    fn authz_enforces_matrix_and_hides_foreign_projects_as_not_found() {
        let sim = Sim::new(SimConfig::default());
        let project_a = ProjectId(Uuid::from_u128(1001));
        let project_b = ProjectId(Uuid::from_u128(1002));
        seed_project(&sim, project_a, 2001);
        seed_project(&sim, project_b, 2002);

        let arch_id = UserId(Uuid::from_u128(3001));
        let dev_id = UserId(Uuid::from_u128(3002));
        let viewer_id = UserId(Uuid::from_u128(3003));
        let outsider_id = UserId(Uuid::from_u128(3004));

        let owner_tok = sim
            .engine()
            .issue_local_cli_token()
            .unwrap()
            .expose()
            .to_string();
        let arch_tok = seed_member(
            &sim,
            arch_id,
            "arch",
            Some((project_a, ProjectRole::Architect)),
            "1111",
        );
        let dev_tok = seed_member(
            &sim,
            dev_id,
            "dev",
            Some((project_a, ProjectRole::Developer)),
            "2222",
        );
        let viewer_tok = seed_member(
            &sim,
            viewer_id,
            "viewer",
            Some((project_a, ProjectRole::Viewer)),
            "3333",
        );
        let outsider_tok = seed_member(&sim, outsider_id, "outsider", None, "4444");

        let mut cfg = ApiConfig::new("0.1.0-test");
        cfg.auth = Some(
            Authenticator::new(AuthSettings {
                origin: parse_origin("https://saka.example.com").unwrap(),
                rp_id: "example.com".into(),
                rp_name: "Saka".into(),
                session_hours: 168,
            })
            .unwrap(),
        );
        let state = AppState::new(cfg);
        state.set_engine(sim.engine());
        let app = test_router(state);

        sim.block_on(async {
            let (status, body) = call(&app, "/admin", None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(body["code"], "auth_required");

            assert_eq!(
                call(&app, "/admin", Some(&owner_tok)).await.0,
                StatusCode::OK
            );
            for tok in [&arch_tok, &dev_tok, &viewer_tok, &outsider_tok] {
                let (status, body) = call(&app, "/admin", Some(tok)).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert_eq!(body["code"], "forbidden");
            }

            let read_a = format!("/projects/{project_a}/read");
            let read_b = format!("/projects/{project_b}/read");
            for tok in [&owner_tok, &arch_tok, &dev_tok, &viewer_tok] {
                assert_eq!(call(&app, &read_a, Some(tok)).await.0, StatusCode::OK);
            }
            assert_eq!(
                call(&app, &read_b, Some(&owner_tok)).await.0,
                StatusCode::OK
            );
            for tok in [&arch_tok, &dev_tok, &viewer_tok, &outsider_tok] {
                let (status, body) = call(&app, &read_b, Some(tok)).await;
                assert_eq!(status, StatusCode::NOT_FOUND);
                assert_eq!(body["code"], "not_found");
            }

            let docs_a = format!("/projects/{project_a}/docs");
            assert_eq!(
                call(&app, &docs_a, Some(&owner_tok)).await.0,
                StatusCode::OK
            );
            assert_eq!(call(&app, &docs_a, Some(&arch_tok)).await.0, StatusCode::OK);
            for tok in [&dev_tok, &viewer_tok] {
                let (status, body) = call(&app, &docs_a, Some(tok)).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert_eq!(body["code"], "forbidden");
            }
            let (status, body) = call(&app, &docs_a, Some(&outsider_tok)).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body["code"], "not_found");

            let takeover_a = format!("/projects/{project_a}/takeover");
            for tok in [&owner_tok, &arch_tok, &dev_tok] {
                assert_eq!(call(&app, &takeover_a, Some(tok)).await.0, StatusCode::OK);
            }
            let (status, body) = call(&app, &takeover_a, Some(&viewer_tok)).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(body["code"], "forbidden");
            let (status, body) = call(&app, &takeover_a, Some(&outsider_tok)).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body["code"], "not_found");

            assert_eq!(
                call(&app, &format!("/self/{dev_id}"), Some(&dev_tok))
                    .await
                    .0,
                StatusCode::OK
            );
            let (status, body) = call(&app, &format!("/self/{arch_id}"), Some(&dev_tok)).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(body["code"], "forbidden");
            assert_eq!(
                call(&app, &format!("/self/{dev_id}"), Some(&owner_tok))
                    .await
                    .0,
                StatusCode::OK
            );

            let (status, allowed) = call(&app, "/allowed", Some(&dev_tok)).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(allowed, json!([project_a]));
        });
    }

    #[test]
    fn disabled_users_are_blocked_from_passkey_login_pairing_and_registration() {
        let sim = Sim::new(SimConfig::default());
        let engine = sim.engine();
        let alice = UserId(Uuid::from_u128(4001));
        let cred_id = CredentialId(Uuid::from_u128(4002));
        let now = engine.now();

        let mut batch = Batch::new(now);
        batch.new_users.push(User {
            id: alice,
            handle: "alice".into(),
            display_name: "Alice".into(),
            instance_role: InstanceRole::Member,
            disabled_at: None,
            created_at: now,
            updated_at: now,
        });
        batch.new_credentials.push(NewCredential {
            credential: Credential {
                id: cred_id,
                user_id: alice,
                name: "Alice Key".into(),
                created_at: now,
                last_used_at: None,
                revoked_at: None,
            },
            passkey: "{}".into(),
        });
        engine.store().commit(&batch).unwrap();

        let cause = engine.cause("operator:local");
        let issued = engine
            .create_pairing(PairingPurpose::Token, Some(alice), &cause, None)
            .unwrap();

        engine
            .store()
            .transact(|tx| {
                tx.execute(
                    "UPDATE user SET disabled_at = created_at + 1 WHERE id = ?1",
                    [alice.to_string()],
                )?;
                Ok(())
            })
            .unwrap();

        assert!(engine.passkeys().unwrap().is_empty());
        assert_eq!(engine.unrevoked_passkeys().unwrap().len(), 1);
        assert!(matches!(
            engine.check_pairing_code(issued.code.expose(), &[PairingPurpose::Token]),
            Err(EngineError::Rejected(Rejection::UserDisabled))
        ));
        assert!(matches!(
            engine.login(cred_id, None, 60_000, Uuid::now_v7()),
            Err(EngineError::Rejected(Rejection::UserDisabled))
        ));
        assert!(matches!(
            engine.redeem_device_pairing(issued.code.expose(), "Phone", Uuid::now_v7()),
            Err(EngineError::Rejected(Rejection::UserDisabled))
        ));
        assert!(matches!(
            engine.register_credential(
                "New Key",
                &json!({}),
                None,
                Some(alice),
                60_000,
                Uuid::now_v7()
            ),
            Err(EngineError::Rejected(Rejection::UserDisabled))
        ));
        assert_eq!(engine.first_owner_id().unwrap(), FIRST_OWNER_ID);
    }

    #[test]
    fn reissuing_local_cli_token_rebinds_to_remaining_active_owner() {
        let sim = Sim::new(SimConfig::default());
        let engine = sim.engine();
        let first_token = engine.issue_local_cli_token().unwrap().expose().to_string();
        let p1 = engine.authenticate_token(&first_token).unwrap().unwrap();
        assert_eq!(p1.user_id, FIRST_OWNER_ID);
        assert_eq!(p1.instance_role, InstanceRole::Owner);

        let owner2 = UserId(Uuid::from_u128(5001));
        let now = engine.now();
        let mut batch = Batch::new(now);
        batch.new_users.push(User {
            id: owner2,
            handle: "owner2".into(),
            display_name: "Second Owner".into(),
            instance_role: InstanceRole::Owner,
            disabled_at: None,
            created_at: now,
            updated_at: now,
        });
        batch.disabled_users.push(FIRST_OWNER_ID);
        engine.store().commit(&batch).unwrap();

        assert!(engine.authenticate_token(&first_token).unwrap().is_none());

        let reissued = engine.issue_local_cli_token().unwrap().expose().to_string();
        let p2 = engine.authenticate_token(&reissued).unwrap().unwrap();
        assert_eq!(p2.user_id, owner2);
        assert_eq!(p2.instance_role, InstanceRole::Owner);
        assert_eq!(p2.device_kind, Some(DeviceKind::LocalCli));
    }
}
