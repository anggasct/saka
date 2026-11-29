use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use saka_core::authz::Permission;
use saka_core::identity::{InvitePayload, InviteProject};
use saka_core::ids::{ProjectId, UserId};
use saka_engine::Produced;
use serde_json::{Map, json};

use super::{no_content, reply, unexpected};
use crate::authz::Authz;
use crate::dto;
use crate::http::{Mutation, Reveal, body, mutate, mutate_revealing, ok, path_id, require_key};
use crate::problem::ApiError;
use crate::state::AppState;

#[utoipa::path(
    get, path = "/api/v1/auth/me", tag = "auth",
    responses(
        (status = 200, body = dto::AuthMe),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn auth_me(State(s): State<AppState>, authz: Authz) -> Response {
    let engine = tri!(s.engine());
    let Some(user) = tri!(engine.user(authz.user_id())) else {
        return ApiError::not_found().into_response();
    };
    let memberships = tri!(engine.user_memberships(authz.user_id()));
    ok(
        StatusCode::OK,
        &dto::AuthMe {
            user: dto::User::from(&user),
            projects: memberships
                .into_iter()
                .map(|m| dto::ProjectMembershipRef {
                    project_id: m.project_id.0,
                    role: m.role.into(),
                })
                .collect(),
        },
    )
}

#[utoipa::path(
    get, path = "/api/v1/users", tag = "users",
    responses((status = 200, body = dto::UserList))
)]
pub async fn list_users(State(s): State<AppState>, authz: Authz) -> Response {
    tri!(authz.require_global(Permission::ReadUsers));
    let engine = tri!(s.engine());
    let users = if authz.is_owner() {
        tri!(engine.users())
    } else {
        tri!(engine.teammates(authz.user_id()))
    };
    ok(
        StatusCode::OK,
        &dto::UserList {
            items: users.iter().map(dto::User::from).collect(),
        },
    )
}

#[utoipa::path(
    post, path = "/api/v1/users/invites", tag = "users",
    params(("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    request_body = dto::CreateInviteBody,
    responses(
        (status = 201, body = dto::InviteCreated),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn create_invite(
    State(s): State<AppState>,
    authz: Authz,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    tri!(authz.require_global(Permission::ManageInvites));
    let key = tri!(require_key(&headers));
    let req: dto::CreateInviteBody = tri!(body(&raw));
    let payload = InvitePayload {
        handle: req.handle,
        display_name: req.display_name,
        instance_role: req.instance_role.into(),
        projects: req
            .projects
            .into_iter()
            .map(|p| InviteProject {
                project_id: ProjectId(p.project_id),
                role: p.role.into(),
            })
            .collect(),
    };
    let engine = tri!(s.engine().cloned());
    let respond = |p: Produced<'_>| match p {
        Produced::Pairing(v) => match dto::InviteCreated::from_core(v) {
            Some(created) => reply(StatusCode::CREATED, &created),
            None => unexpected(),
        },
        _ => unexpected(),
    };
    let m = Mutation {
        name: "user.invite.create",
        target_type: "pairing",
        target_id: None,
        reason: None,
    };
    let reveal = Reveal::default();
    let slot = &reveal;
    mutate_revealing(
        &s,
        key,
        &method,
        uri.path(),
        &raw,
        m,
        &respond,
        slot,
        |cause, action| async move {
            let issued = engine
                .create_invite(payload, &cause, Some(&action))
                .map_err(|e| (e, None))?;
            if let Ok(mut held) = slot.lock() {
                let mut fields = Map::new();
                fields.insert("code".into(), json!(issued.code.expose()));
                *held = Some(fields);
            }
            Ok(None)
        },
    )
    .await
}

#[utoipa::path(
    patch, path = "/api/v1/users/{user_id}", tag = "users",
    params(("user_id" = uuid::Uuid, Path), ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    request_body = dto::UpdateUserBody,
    responses(
        (status = 200, body = dto::User),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn update_user(
    State(s): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    tri!(authz.require_global(Permission::ManageUsers));
    let key = tri!(require_key(&headers));
    let user_id = UserId(tri!(path_id(&id)));
    let req: dto::UpdateUserBody = tri!(body(&raw));
    let engine = tri!(s.engine().cloned());
    let respond = |p: Produced<'_>| match p {
        Produced::User(u) => reply(StatusCode::OK, &dto::User::from(u)),
        _ => unexpected(),
    };
    let m = Mutation {
        name: "user.update",
        target_type: "user",
        target_id: Some(user_id.0),
        reason: None,
    };
    mutate(
        &s,
        key,
        &method,
        uri.path(),
        &raw,
        m,
        &respond,
        |cause, action| async move {
            engine
                .update_user(
                    user_id,
                    req.display_name,
                    req.instance_role.map(Into::into),
                    &cause,
                    Some(&action),
                )
                .map(|_| None)
                .map_err(|e| (e, None))
        },
    )
    .await
}

#[utoipa::path(
    post, path = "/api/v1/users/{user_id}/actions/disable", tag = "users",
    params(("user_id" = uuid::Uuid, Path), ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    responses(
        (status = 200, body = dto::User),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn disable_user(
    State(s): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    tri!(authz.require_global(Permission::ManageUsers));
    let key = tri!(require_key(&headers));
    let user_id = UserId(tri!(path_id(&id)));
    let engine = tri!(s.engine().cloned());
    let respond = |p: Produced<'_>| match p {
        Produced::User(u) => reply(StatusCode::OK, &dto::User::from(u)),
        _ => unexpected(),
    };
    let m = Mutation {
        name: "user.disable",
        target_type: "user",
        target_id: Some(user_id.0),
        reason: None,
    };
    mutate(
        &s,
        key,
        &method,
        uri.path(),
        &raw,
        m,
        &respond,
        |cause, action| async move {
            engine
                .disable_user(user_id, &cause, Some(&action))
                .map(|_| None)
                .map_err(|e| (e, None))
        },
    )
    .await
}

#[utoipa::path(
    post, path = "/api/v1/users/{user_id}/actions/enable", tag = "users",
    params(("user_id" = uuid::Uuid, Path), ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    responses(
        (status = 200, body = dto::User),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn enable_user(
    State(s): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    tri!(authz.require_global(Permission::ManageUsers));
    let key = tri!(require_key(&headers));
    let user_id = UserId(tri!(path_id(&id)));
    let engine = tri!(s.engine().cloned());
    let respond = |p: Produced<'_>| match p {
        Produced::User(u) => reply(StatusCode::OK, &dto::User::from(u)),
        _ => unexpected(),
    };
    let m = Mutation {
        name: "user.enable",
        target_type: "user",
        target_id: Some(user_id.0),
        reason: None,
    };
    mutate(
        &s,
        key,
        &method,
        uri.path(),
        &raw,
        m,
        &respond,
        |cause, action| async move {
            engine
                .enable_user(user_id, &cause, Some(&action))
                .map(|_| None)
                .map_err(|e| (e, None))
        },
    )
    .await
}

#[utoipa::path(
    get, path = "/api/v1/projects/{project_id}/members", tag = "users",
    params(("project_id" = uuid::Uuid, Path)),
    responses(
        (status = 200, body = dto::ProjectMemberList),
        (status = 404, body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn list_project_members(
    State(s): State<AppState>,
    authz: Authz,
    Path(project): Path<String>,
) -> Response {
    let engine = tri!(s.engine());
    let project_id = ProjectId(tri!(path_id(&project)));
    tri!(authz.require_project(Permission::ReadProjectMembers, project_id));
    match tri!(engine.project_members(project_id)) {
        Some(list) => ok(
            StatusCode::OK,
            &dto::ProjectMemberList {
                items: list
                    .iter()
                    .map(|(m, u)| dto::ProjectMember::from_pair(m, u))
                    .collect(),
            },
        ),
        None => ApiError::not_found().into_response(),
    }
}

#[utoipa::path(
    put, path = "/api/v1/projects/{project_id}/members/{user_id}", tag = "users",
    params(
        ("project_id" = uuid::Uuid, Path),
        ("user_id" = uuid::Uuid, Path),
        ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters"),
    ),
    request_body = dto::SetProjectMemberBody,
    responses(
        (status = 200, body = dto::ProjectMember),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn set_project_member(
    State(s): State<AppState>,
    authz: Authz,
    Path((project, user)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    tri!(authz.require_global(Permission::ManageProjectMembers));
    let key = tri!(require_key(&headers));
    let project_id = ProjectId(tri!(path_id(&project)));
    let user_id = UserId(tri!(path_id(&user)));
    let req: dto::SetProjectMemberBody = tri!(body(&raw));
    let engine = tri!(s.engine().cloned());
    let respond = |p: Produced<'_>| match p {
        Produced::ProjectMember(m, u) => {
            reply(StatusCode::OK, &dto::ProjectMember::from_pair(m, u))
        }
        _ => unexpected(),
    };
    let m = Mutation {
        name: "project_member.set",
        target_type: "project_member",
        target_id: Some(user_id.0),
        reason: None,
    };
    mutate(
        &s,
        key,
        &method,
        uri.path(),
        &raw,
        m,
        &respond,
        |cause, action| async move {
            engine
                .set_project_member(project_id, user_id, req.role.into(), &cause, Some(&action))
                .map(|_| Some(project_id))
                .map_err(|e| (e, Some(project_id)))
        },
    )
    .await
}

#[utoipa::path(
    delete, path = "/api/v1/projects/{project_id}/members/{user_id}", tag = "users",
    params(
        ("project_id" = uuid::Uuid, Path),
        ("user_id" = uuid::Uuid, Path),
        ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters"),
    ),
    responses(
        (status = 204, description = "Membership removed, or did not exist"),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn remove_project_member(
    State(s): State<AppState>,
    authz: Authz,
    Path((project, user)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    tri!(authz.require_global(Permission::ManageProjectMembers));
    let key = tri!(require_key(&headers));
    let project_id = ProjectId(tri!(path_id(&project)));
    let user_id = UserId(tri!(path_id(&user)));
    let engine = tri!(s.engine().cloned());
    let m = Mutation {
        name: "project_member.remove",
        target_type: "project_member",
        target_id: Some(user_id.0),
        reason: None,
    };
    mutate(
        &s,
        key,
        &method,
        uri.path(),
        &raw,
        m,
        &no_content,
        |cause, action| async move {
            engine
                .remove_project_member(project_id, user_id, &cause, Some(&action))
                .map(|()| Some(project_id))
                .map_err(|e| (e, Some(project_id)))
        },
    )
    .await
}
