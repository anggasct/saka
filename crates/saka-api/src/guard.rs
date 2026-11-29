use std::sync::Arc;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use saka_core::identity::{Actor, FIRST_OWNER_ID};
use saka_core::vocab::InstanceRole;
use saka_engine::Principal;
use serde_json::json;
use tracing::Instrument;
use uuid::Uuid;

use crate::auth::{self, ACTOR, ANONYMOUS, Authenticator, Caller, ClientKey};
use crate::problem::{ApiError, CORRELATION};
use crate::state::AppState;

fn host_name(host: &str) -> &str {
    if host.starts_with('[') {
        return host.split_inclusive(']').next().unwrap_or(host);
    }
    host.rsplit_once(':').map_or(host, |(h, _)| h)
}

pub fn loopback_host(host: &str) -> bool {
    matches!(
        host_name(host).to_ascii_lowercase().as_str(),
        "127.0.0.1" | "[::1]" | "localhost"
    )
}

fn origin_allowed(headers: &HeaderMap, state: &AppState) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let own = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| format!("http://{h}"));
    own.as_deref() == Some(origin)
        || state
            .config()
            .allowed_origins
            .iter()
            .any(|o| o.trim_end_matches('/') == origin)
}

#[derive(Debug, Clone)]
struct Route(String);

pub async fn label(req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string());
    let mut response = next.run(req).await;
    if let Some(route) = route {
        response.extensions_mut().insert(Route(route));
    }
    response
}

struct Admitted {
    principal: Option<Principal>,
    limit: Option<(Arc<Authenticator>, ClientKey)>,
}

fn local_admission(state: &AppState, req: &Request) -> Result<Admitted, ApiError> {
    let headers = req.headers();
    let host_ok = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(loopback_host);
    if !host_ok {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "host_not_allowed",
            json!({}),
        ));
    }
    if auth::is_mutating(req.method()) && !origin_allowed(headers, state) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            json!({}),
        ));
    }
    let user_id = match state.engine_if_ready() {
        Some(engine) => engine.first_owner_id()?,
        None => FIRST_OWNER_ID,
    };
    Ok(Admitted {
        principal: Some(Principal {
            user_id,
            instance_role: InstanceRole::Owner,
            actor: Actor::Local,
            device_kind: None,
            session: None,
        }),
        limit: None,
    })
}

fn admission(state: &AppState, req: &Request) -> Result<Admitted, ApiError> {
    let Some(auth) = state.authenticator() else {
        return local_admission(state, req);
    };
    let principal = auth::admit(state, auth, req)?;
    let limit = auth::limited_path(req.uri().path())
        .then(|| (auth.clone(), ClientKey::of(auth::peer(req))));
    Ok(Admitted { principal, limit })
}

fn too_many(retry_after: u64) -> Response {
    let mut response = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "auth_rate_limited",
        json!({ "retry_after_secs": retry_after }),
    )
    .into_response();
    if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

async fn run_admitted(
    state: &AppState,
    mut req: Request,
    next: Next,
    admitted: Admitted,
) -> Response {
    let actor = admitted
        .principal
        .as_ref()
        .map_or_else(|| ANONYMOUS.to_string(), |p| p.actor.to_string());
    let now_ms = match (&admitted.limit, state.engine()) {
        (Some(_), Ok(engine)) => engine.now().0,
        (Some(_), Err(e)) => return e.into_response(),
        (None, _) => 0,
    };
    if let Some((auth, client)) = &admitted.limit
        && let Some(retry_after) = auth.blocked(*client, now_ms)
    {
        return too_many(retry_after);
    }
    req.extensions_mut().insert(Caller(admitted.principal));
    let response = ACTOR.scope(actor, next.run(req)).await;
    if let Some((auth, client)) = &admitted.limit
        && response.status().is_client_error()
    {
        auth.failed(*client, now_ms);
    }
    response
}

pub async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let id = Uuid::now_v7();
    let method = req.method().clone();
    let span = tracing::info_span!(
        "request",
        correlation_id = %id,
        method = %method,
        route = tracing::field::Empty,
    );
    let started = std::time::Instant::now();
    let admission = admission(&state, &req);
    let secret_path =
        state.authenticator().is_some() && req.uri().path().starts_with("/api/v1/auth/");
    let inner_state = state.clone();
    let mut response = CORRELATION
        .scope(id, async move {
            match admission {
                Err(e) => e.into_response(),
                Ok(admitted) => run_admitted(&inner_state, req, next, admitted).await,
            }
        })
        .instrument(span.clone())
        .await;
    if secret_path {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    let status = response.status().as_u16();
    let route = response
        .extensions()
        .get::<Route>()
        .map_or_else(|| "unmatched".to_string(), |r| r.0.clone());
    span.record("route", route.as_str());
    state.count_request(&route, status);
    span.in_scope(|| {
        tracing::info!(
            status,
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "request"
        );
    });
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_hosts_pass() {
        for ok in [
            "127.0.0.1",
            "127.0.0.1:7420",
            "localhost:5173",
            "[::1]:7420",
            "[::1]",
            "LOCALHOST",
        ] {
            assert!(loopback_host(ok), "{ok}");
        }
        for bad in [
            "example.com",
            "10.0.0.1:7420",
            "127.0.0.1.nip.io",
            "[::2]:1",
            "localhost.evil:80",
        ] {
            assert!(!loopback_host(bad), "{bad}");
        }
    }
}
