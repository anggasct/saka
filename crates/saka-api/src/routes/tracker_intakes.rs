use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use saka_core::authz::Permission;
use saka_core::ids::{IssueIntakeId, ProjectId};
use saka_engine::{CreateTrackerIntake, Produced};

use super::{reply, unexpected};
use crate::authz::Authz;
use crate::dto;
use crate::http::{Mutation, body, encode_cursor, mutate, ok, page, path_id, require_key, states};
use crate::problem::ApiError;
use crate::state::AppState;

const INTAKE_STATES: &[&str] = &[
    "accepted",
    "drafting",
    "awaiting_decision",
    "awaiting_approval",
    "approved",
    "in_progress",
    "in_review",
    "done",
    "dismissed",
    "closed",
    "failed",
];

#[utoipa::path(
    get, path = "/api/v1/projects/{project_id}/tracker-intakes", tag = "tracker-intakes",
    params(("project_id" = uuid::Uuid, Path), dto::TrackerIntakeQuery),
    responses(
        (status = 200, body = dto::Page<dto::TrackerIntake>),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn list_tracker_intakes(
    State(s): State<AppState>,
    authz: Authz,
    Path(project): Path<String>,
    Query(q): Query<dto::TrackerIntakeQuery>,
) -> Response {
    let engine = tri!(s.engine());
    let project = ProjectId(tri!(path_id(&project)));
    tri!(authz.require_project(Permission::ReadProject, project));
    let wanted = tri!(states(q.state.as_deref(), INTAKE_STATES));
    let integration_id = q
        .integration_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let key = format!(
        "tracker_intakes:{project}:{}:{}",
        wanted.join(","),
        integration_id.unwrap_or("")
    );
    let p = tri!(page(q.cursor.as_deref(), q.limit, &key));
    let paged = tri!(engine.tracker_intakes(project, &wanted, integration_id, &p));
    ok(
        StatusCode::OK,
        &dto::Page {
            items: paged
                .items
                .iter()
                .map(dto::TrackerIntake::from_view)
                .collect(),
            next_cursor: paged.next.map(|k| encode_cursor(k, &key)),
        },
    )
}

#[utoipa::path(
    get, path = "/api/v1/tracker-intakes/{intake_id}", tag = "tracker-intakes",
    params(("intake_id" = uuid::Uuid, Path)),
    responses(
        (status = 200, body = dto::TrackerIntake),
        (status = 404, body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn get_tracker_intake(
    State(s): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Response {
    let engine = tri!(s.engine());
    let id = IssueIntakeId(tri!(path_id(&id)));
    let view = tri!(engine.tracker_intake_view(id));
    tri!(authz.require_project(Permission::ReadProject, view.intake.project_id));
    ok(StatusCode::OK, &dto::TrackerIntake::from_view(&view))
}

#[utoipa::path(
    post, path = "/api/v1/projects/{project_id}/tracker-intakes", tag = "tracker-intakes",
    params(("project_id" = uuid::Uuid, Path), ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    request_body = dto::CreateTrackerIntakeBody,
    responses(
        (status = 201, body = dto::TrackerIntake),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
        (status = 502, body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn create_tracker_intake(
    State(s): State<AppState>,
    authz: Authz,
    Path(project): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    let project = ProjectId(tri!(path_id(&project)));
    tri!(authz.require_project(Permission::ManageDrafts, project));
    let key = tri!(require_key(&headers));
    let req: dto::CreateTrackerIntakeBody = tri!(body(&raw));
    if req.external_id.trim().is_empty() {
        return ApiError::validation("external_id", "invalid").into_response();
    }
    let engine = tri!(s.engine().cloned());
    let respond = move |p: Produced<'_>| match p {
        Produced::TrackerIntake(v) => reply(StatusCode::CREATED, &dto::TrackerIntake::from_view(v)),
        _ => unexpected(),
    };
    let m = Mutation {
        name: "tracker_intake.create",
        target_type: "project",
        target_id: Some(project.0),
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
                .create_tracker_intake_with(
                    project,
                    CreateTrackerIntake {
                        integration_id: req.integration_id.as_deref(),
                        container_id: req.container_id.as_deref(),
                        external_id: &req.external_id,
                    },
                    &cause,
                    Some(&action),
                )
                .await
                .map(|_| Some(project))
                .map_err(|e| (e, Some(project)))
        },
    )
    .await
}

#[utoipa::path(
    post, path = "/api/v1/tracker-intakes/{intake_id}/actions/dismiss", tag = "tracker-intakes",
    params(("intake_id" = uuid::Uuid, Path), ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    request_body = dto::DismissTrackerIntakeBody,
    responses(
        (status = 200, body = dto::TrackerIntake),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn dismiss_tracker_intake(
    State(s): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    let id = IssueIntakeId(tri!(path_id(&id)));
    let engine = tri!(s.engine().cloned());
    let project = engine
        .tracker_intake_view(id)
        .ok()
        .map(|v| v.intake.project_id);
    if let Some(pid) = project {
        tri!(authz.require_project(Permission::ManageDrafts, pid));
    } else if !authz.is_owner() {
        return ApiError::not_found().into_response();
    }
    let key = tri!(require_key(&headers));
    let req: dto::DismissTrackerIntakeBody = tri!(body(&raw));
    let respond = |p: Produced<'_>| match p {
        Produced::TrackerIntake(v) => reply(StatusCode::OK, &dto::TrackerIntake::from_view(v)),
        _ => unexpected(),
    };
    let m = Mutation {
        name: "tracker_intake.dismiss",
        target_type: "tracker_intake",
        target_id: Some(id.0),
        reason: req.reason.clone(),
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
                .dismiss_tracker_intake_with(id, req.reason, &cause, Some(&action))
                .await
                .map(|_| project)
                .map_err(|e| (e, project))
        },
    )
    .await
}

#[utoipa::path(
    post, path = "/api/v1/tracker-intakes/{intake_id}/actions/retry", tag = "tracker-intakes",
    params(("intake_id" = uuid::Uuid, Path), ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    request_body = dto::RetryTrackerIntakeBody,
    responses(
        (status = 202, body = dto::TrackerIntake),
        (status = "4XX", body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn retry_tracker_intake(
    State(s): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    let id = IssueIntakeId(tri!(path_id(&id)));
    let engine = tri!(s.engine().cloned());
    let project = engine
        .tracker_intake_view(id)
        .ok()
        .map(|v| v.intake.project_id);
    if let Some(pid) = project {
        tri!(authz.require_project(Permission::ManageDrafts, pid));
    } else if !authz.is_owner() {
        return ApiError::not_found().into_response();
    }
    let key = tri!(require_key(&headers));
    let _: dto::RetryTrackerIntakeBody = tri!(body(&raw));
    let respond = |p: Produced<'_>| match p {
        Produced::TrackerIntake(v) => {
            reply(StatusCode::ACCEPTED, &dto::TrackerIntake::from_view(v))
        }
        _ => unexpected(),
    };
    let m = Mutation {
        name: "tracker_intake.retry",
        target_type: "tracker_intake",
        target_id: Some(id.0),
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
                .retry_tracker_intake_with(id, &cause, Some(&action))
                .map(|_| project)
                .map_err(|e| (e, project))
        },
    )
    .await
}
