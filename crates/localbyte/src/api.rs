use crate::operations::Manager;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::sync::Arc;

type ApiError = (StatusCode, Json<serde_json::Value>);
fn error(code: StatusCode, message: impl Into<String>) -> ApiError {
    (code, Json(serde_json::json!({"error": message.into()})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    version: Option<String>,
    model: Option<String>,
}
pub fn router(manager: Arc<Manager>) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    include_str!("../../../web/dist/index.html"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../../../web/dist/app.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../../../web/dist/style.css"),
                )
            }),
        )
        .route("/api/v1/local/snapshot", get(snapshot))
        .route("/api/v1/local/environments/{id}/start", post(start))
        .route("/api/v1/local/environments/{id}/stop", post(stop))
        .route("/api/v1/local/operations/{id}", get(operation))
        .layer(DefaultBodyLimit::max(1024))
        .layer(middleware::from_fn_with_state(manager.clone(), guard))
        .with_state(manager)
}
async fn guard(State(m): State<Arc<Manager>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !m
        .config
        .node
        .allowed_hosts
        .iter()
        .any(|allowed| allowed == host)
    {
        return error(StatusCode::FORBIDDEN, "Host not allowed").into_response();
    }
    if req.method() != axum::http::Method::GET && req.method() != axum::http::Method::HEAD {
        let origin_ok = h
            .get(header::ORIGIN)
            .is_none_or(|o| o.to_str().ok() == Some(format!("http://{host}").as_str()));
        let content = h
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if !origin_ok
            || h.get("sec-fetch-site").is_some_and(|v| v == "cross-site")
            || h.get("x-localbyte-request").is_none_or(|v| v != "1")
            || content != "application/json"
        {
            return error(
                StatusCode::FORBIDDEN,
                "same-origin JSON and X-Localbyte-Request: 1 required",
            )
            .into_response();
        }
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert("content-security-policy", HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"));
    response
}
async fn snapshot(
    State(m): State<Arc<Manager>>,
) -> Result<Json<crate::operations::Snapshot>, ApiError> {
    tokio::task::spawn_blocking(move || Json(m.snapshot()))
        .await
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "status task failed"))
}
fn submit(
    m: Arc<Manager>,
    id: String,
    action: &str,
) -> Result<(StatusCode, Json<crate::operations::Operation>), ApiError> {
    if id != m.config.environment.id {
        return Err(error(
            StatusCode::NOT_FOUND,
            "unknown configured environment",
        ));
    }
    m.submit(action)
        .map(|op| (StatusCode::ACCEPTED, Json(op)))
        .map_err(|e| error(StatusCode::CONFLICT, e))
}
async fn start(
    State(m): State<Arc<Manager>>,
    Path(id): Path<String>,
    Json(input): Json<Start>,
) -> Result<impl IntoResponse, ApiError> {
    if id != m.config.environment.id {
        return Err(error(
            StatusCode::NOT_FOUND,
            "unknown configured environment",
        ));
    }
    let selection = match (input.version, input.model) {
        (Some(version), Some(model)) => Some(crate::operations::Selection { version, model }),
        (None, None) => None,
        _ => {
            return Err(error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "version and model required together",
            ));
        }
    };
    m.submit_selection("start", selection)
        .map(|op| (StatusCode::ACCEPTED, Json(op)))
        .map_err(|e| {
            error(
                if e == "environment busy" {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::UNPROCESSABLE_ENTITY
                },
                e,
            )
        })
}
async fn stop(
    State(m): State<Arc<Manager>>,
    Path(id): Path<String>,
    Json(_): Json<Empty>,
) -> Result<impl IntoResponse, ApiError> {
    submit(m, id, "stop")
}
async fn operation(
    State(m): State<Arc<Manager>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    m.operation(&id).map(Json).ok_or_else(|| {
        error(
            StatusCode::NOT_FOUND,
            "unknown/expired operation (records are in-memory)",
        )
    })
}
