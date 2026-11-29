use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use saka_core::authz::Permission;
use saka_core::ids::{InboxItemId, ProjectId, UserId};
use saka_engine::{InboxFilter, Produced};

use super::tasks::opt_id;
use super::{reply, unexpected};
use crate::authz::Authz;
use crate::dto;
use crate::http::{Mutation, body, encode_cursor, mutate, page, path_id, require_key, tagged};
use crate::problem::ApiError;
use crate::state::AppState;

#[utoipa::path(
    get, path = "/api/v1/inbox", tag = "inbox", params(dto::InboxQuery),
    responses(
        (status = 200, body = dto::Page<dto::InboxItem>, headers(("ETag" = String, description = "A digest of the page; send it back as If-None-Match"))),
        (status = 304, description = "The page is unchanged"),
        (status = 422, body = dto::Problem, content_type = "application/problem+json"),
    )
)]
pub async fn list_inbox(
    State(s): State<AppState>,
    authz: Authz,
    headers: HeaderMap,
    Query(q): Query<dto::InboxQuery>,
) -> Response {
    let engine = tri!(s.engine());
    let kind = match q.kind.as_deref().filter(|v| !v.is_empty()) {
        None => None,
        Some(v) => Some(tri!(
            v.parse()
                .map_err(|_| ApiError::validation("kind", "invalid"))
        )),
    };
    let closed = match q.state.as_deref().filter(|v| !v.is_empty()) {
        None | Some("open") => false,
        Some("closed") => true,
        Some(_) => return ApiError::validation("state", "invalid").into_response(),
    };
    let project = tri!(opt_id(q.project_id.as_deref(), "project_id")).map(ProjectId);
    if let Some(pid) = project {
        tri!(authz.require_project(Permission::ReadProject, pid));
    }
    let assignee = match q.assignee.as_deref().filter(|v| !v.is_empty()) {
        None => None,
        Some("me") => Some(authz.user_id()),
        Some(raw) => {
            Some(UserId(tri!(uuid::Uuid::parse_str(raw).map_err(|_| {
                ApiError::validation("assignee", "not_a_uuid")
            }))))
        }
    };
    let allowed_projects = tri!(authz.allowed_projects());
    let filter = InboxFilter {
        project,
        kind,
        closed,
        assignee,
        allowed_projects,
    };
    let key = format!(
        "inbox:{}:{:?}:{:?}:{}:{:?}",
        authz.user_id(),
        filter.project,
        filter.kind,
        closed,
        filter.assignee
    );
    let p = tri!(page(q.cursor.as_deref(), q.limit, &key));
    let paged = tri!(engine.inbox(&filter, &p));
    tagged(
        &headers,
        &dto::Page {
            items: paged.items.iter().map(dto::InboxItem::from).collect(),
            next_cursor: paged.next.map(|k| encode_cursor(k, &key)),
        },
    )
}

#[utoipa::path(
    get, path = "/api/v1/inbox/summary", tag = "inbox",
    responses(
        (status = 200, body = dto::InboxSummary, headers(("ETag" = String, description = "A digest of the summary; send it back as If-None-Match"))),
        (status = 304, description = "The summary is unchanged"),
    )
)]
pub async fn inbox_summary(
    State(s): State<AppState>,
    authz: Authz,
    headers: HeaderMap,
) -> Response {
    let engine = tri!(s.engine());
    let allowed = tri!(authz.allowed_projects());
    let summary = tri!(engine.inbox_summary_for(allowed.as_deref()));
    tagged(&headers, &dto::InboxSummary::from(&summary))
}

#[utoipa::path(
    post, path = "/api/v1/inbox/{inbox_item_id}/actions/assign", tag = "inbox",
    params(("inbox_item_id" = uuid::Uuid, Path), ("Idempotency-Key" = String, Header, description = "1 to 128 printable ASCII characters")),
    request_body = dto::AssignInboxBody,
    responses((status = 200, body = dto::InboxItem), (status = "4XX", body = dto::Problem, content_type = "application/problem+json"))
)]
pub async fn assign_inbox_item(
    State(s): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    let key = tri!(require_key(&headers));
    let item_id = InboxItemId(tri!(path_id(&id)));
    let req: dto::AssignInboxBody = tri!(body(&raw));
    let engine = tri!(s.engine().cloned());
    let existing = tri!(engine.inbox_item(item_id));
    let project = existing.as_ref().map(|i| i.project_id);
    match project {
        Some(pid) => tri!(authz.require_project(Permission::AssignInbox, pid)),
        None => return ApiError::not_found().into_response(),
    }
    let assignee = req.assignee_user_id.map(UserId);
    let respond = |p: Produced<'_>| match p {
        Produced::Inbox(i) => reply(StatusCode::OK, &dto::InboxItem::from(i)),
        _ => unexpected(),
    };
    let m = Mutation {
        name: "inbox_item.assign",
        target_type: "inbox_item",
        target_id: Some(item_id.0),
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
                .assign_inbox_item_with(item_id, assignee, &cause, Some(&action))
                .map(|i| Some(i.project_id))
                .map_err(|e| (e, project))
        },
    )
    .await
}
