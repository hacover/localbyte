use crate::{
    events::EventBus,
    operations::{Manager, Operation, Selection, SubmitError},
    peers::{self, NodeSummary, PeerRegistry, PeerSnapshotResponse, PeerStatus},
    workstation::{Fleet, LocalSnapshot},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio_stream::{Stream, StreamExt};

pub struct Coordinator {
    pub fleet: Arc<Fleet>,
    pub peers: Arc<PeerRegistry>,
    pub events: Arc<EventBus>,
    pub listen_port: u16,
}

type ApiError = (StatusCode, Json<serde_json::Value>);

fn error(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    (
        status,
        Json(serde_json::json!({
            "error": message.into(),
            "code": code,
        })),
    )
}

fn submit_error(err: SubmitError) -> ApiError {
    let status = match &err {
        SubmitError::NotFound(_) => StatusCode::NOT_FOUND,
        SubmitError::Busy(_) | SubmitError::Conflict(_) => StatusCode::CONFLICT,
        SubmitError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        SubmitError::Storage(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    error(status, err.code(), err.into_message())
}

fn forward_error(err: peers::ForwardError) -> ApiError {
    error(err.status, err.code, err.message)
}

fn validate_segment(seg: &str) -> Result<(), ApiError> {
    if seg.is_empty() || seg == "." || seg == ".." || seg.contains(['/', '\\', '?', '#', '\0']) {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_selection",
            "invalid resource identifier",
        ));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequestBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Start {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

#[derive(Serialize)]
struct NodesPayload {
    local_node_id: String,
    boot_id: String,
    revision: u64,
    nodes: Vec<NodeSummary>,
}

pub fn router(manager: Arc<Manager>) -> Router {
    fleet_router(Fleet::single(manager))
}

pub fn fleet_router(fleet: Arc<Fleet>) -> Router {
    let events = fleet.events().clone();
    let peers = PeerRegistry::new(
        fleet.node_id().to_owned(),
        fleet.node.name.clone(),
        events.clone(),
    );
    let listen_port = fleet.node.listen.port();
    coordinator_router(Arc::new(Coordinator {
        fleet,
        peers,
        events,
        listen_port,
    }))
}

pub fn coordinator_router(coordinator: Arc<Coordinator>) -> Router {
    coordinator_router_with_distribution(coordinator, crate::distribution::Distribution::current())
}

pub(crate) fn coordinator_router_with_distribution(
    coordinator: Arc<Coordinator>,
    distribution: Arc<crate::distribution::Distribution>,
) -> Router {
    Router::new()
        .route("/api/v1/distribution", get(crate::distribution::metadata))
        .route(
            "/api/v1/distribution/localbyte.tar.gz",
            get(crate::distribution::download),
        )
        .layer(axum::Extension(distribution))
        .route(
            "/install.sh",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "text/x-shellscript; charset=utf-8"),
                        (header::CACHE_CONTROL, "no-store"),
                    ],
                    include_str!("../../../scripts/install.sh"),
                )
            }),
        )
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
        .route("/api/v1/local/snapshot", get(local_snapshot))
        .route("/api/v1/local/environments/{id}/start", post(local_start))
        .route(
            "/api/v1/local/environments/{id}/ensure-ready",
            post(local_ensure_ready),
        )
        .route("/api/v1/local/environments/{id}/stop", post(local_stop))
        .route("/api/v1/local/projects/{id}/{action}", post(local_project))
        .route(
            "/api/v1/local/projects/{id}/services/{service}/{action}",
            post(local_service),
        )
        .route("/api/v1/local/operations/{id}", get(local_operation))
        .route("/api/v1/local/requests/{request_id}", get(local_request))
        .route("/api/v1/nodes", get(list_nodes))
        .route("/api/v1/nodes/{node}/snapshot", get(node_snapshot))
        .route(
            "/api/v1/nodes/{node}/environments/{id}/start",
            post(node_start),
        )
        .route(
            "/api/v1/nodes/{node}/environments/{id}/stop",
            post(node_stop),
        )
        .route(
            "/api/v1/nodes/{node}/projects/{id}/{action}",
            post(node_project),
        )
        .route(
            "/api/v1/nodes/{node}/projects/{id}/services/{service}/{action}",
            post(node_service),
        )
        .route("/api/v1/nodes/{node}/operations/{id}", get(node_operation))
        .route(
            "/api/v1/nodes/{node}/requests/{request_id}",
            get(node_request),
        )
        .route("/api/v1/events", get(sse_events))
        .layer(DefaultBodyLimit::max(1024))
        .layer(middleware::from_fn_with_state(coordinator.clone(), guard))
        .with_state(coordinator)
}

async fn guard(State(c): State<Arc<Coordinator>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let allowed = peers::allowed_authorities(&c.fleet.node, c.listen_port);
    if !allowed.iter().any(|allowed_host| allowed_host == host) {
        return error(StatusCode::FORBIDDEN, "forbidden", "Host not allowed").into_response();
    }
    let origin_ok = h
        .get(header::ORIGIN)
        .is_none_or(|o| o.to_str().ok() == Some(format!("http://{host}").as_str()));
    let cross_site = h.get("sec-fetch-site").is_some_and(|v| v == "cross-site");
    if req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD {
        if req.uri().path().starts_with("/api/") && (!origin_ok || cross_site) {
            return error(
                StatusCode::FORBIDDEN,
                "forbidden",
                "cross-origin API reads are forbidden",
            )
            .into_response();
        }
    } else {
        let content = h
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if !origin_ok
            || cross_site
            || h.get("x-localbyte-request").is_none_or(|v| v != "1")
            || content != "application/json"
        {
            return error(
                StatusCode::FORBIDDEN,
                "forbidden",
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
    response.headers_mut().insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    );
    response
}

async fn local_snapshot(
    State(c): State<Arc<Coordinator>>,
) -> Result<Json<LocalSnapshot>, ApiError> {
    let fleet = c.fleet.clone();
    tokio::task::spawn_blocking(move || Json(fleet.snapshot()))
        .await
        .map_err(|_| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "status task failed",
            )
        })
}

fn submit_local_start(
    fleet: &Fleet,
    id: &str,
    input: Start,
) -> Result<(StatusCode, Json<Operation>), ApiError> {
    if fleet.environment(id).is_none() {
        return Err(error(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown configured environment",
        ));
    }
    let selection = match (input.version, input.model) {
        (Some(version), Some(model)) => Some(Selection { version, model }),
        (None, None) => None,
        _ => {
            return Err(error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_selection",
                "version and model required together",
            ));
        }
    };
    fleet
        .submit_environment_with_request(id, "start", selection, input.request_id.as_deref())
        .map(|op| (StatusCode::ACCEPTED, Json(op)))
        .map_err(submit_error)
}

fn submit_local_ensure_ready(
    fleet: &Fleet,
    id: &str,
    input: Start,
) -> Result<(StatusCode, Json<Operation>), ApiError> {
    if fleet.environment(id).is_none() {
        return Err(error(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown configured environment",
        ));
    }
    let selection = match (input.version, input.model) {
        (Some(version), Some(model)) => Some(Selection { version, model }),
        (None, None) => None,
        _ => {
            return Err(error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_selection",
                "version and model required together",
            ));
        }
    };
    fleet
        .submit_environment_with_request(id, "ensure-ready", selection, input.request_id.as_deref())
        .map(|op| (StatusCode::ACCEPTED, Json(op)))
        .map_err(submit_error)
}

fn submit_local_stop(
    fleet: &Fleet,
    id: &str,
    input: RequestBody,
) -> Result<(StatusCode, Json<Operation>), ApiError> {
    fleet
        .submit_environment_with_request(id, "stop", None, input.request_id.as_deref())
        .map(|op| (StatusCode::ACCEPTED, Json(op)))
        .map_err(submit_error)
}

async fn local_start(
    State(c): State<Arc<Coordinator>>,
    Path(id): Path<String>,
    Json(input): Json<Start>,
) -> Result<impl IntoResponse, ApiError> {
    submit_local_start(&c.fleet, &id, input)
}

async fn local_ensure_ready(
    State(c): State<Arc<Coordinator>>,
    Path(id): Path<String>,
    Json(input): Json<Start>,
) -> Result<impl IntoResponse, ApiError> {
    submit_local_ensure_ready(&c.fleet, &id, input)
}

async fn local_stop(
    State(c): State<Arc<Coordinator>>,
    Path(id): Path<String>,
    Json(input): Json<RequestBody>,
) -> Result<impl IntoResponse, ApiError> {
    submit_local_stop(&c.fleet, &id, input)
}

async fn local_project(
    State(c): State<Arc<Coordinator>>,
    Path((id, action)): Path<(String, String)>,
    Json(input): Json<RequestBody>,
) -> Result<impl IntoResponse, ApiError> {
    c.fleet
        .submit_with_request(&id, None, &action, input.request_id.as_deref())
        .map(|op| (StatusCode::ACCEPTED, Json(op)))
        .map_err(submit_error)
}

async fn local_service(
    State(c): State<Arc<Coordinator>>,
    Path((id, service, action)): Path<(String, String, String)>,
    Json(input): Json<RequestBody>,
) -> Result<impl IntoResponse, ApiError> {
    c.fleet
        .submit_with_request(&id, Some(&service), &action, input.request_id.as_deref())
        .map(|op| (StatusCode::ACCEPTED, Json(op)))
        .map_err(submit_error)
}

async fn local_operation(
    State(c): State<Arc<Coordinator>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    c.fleet.operation(&id).map(Json).ok_or_else(|| {
        error(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown/expired operation",
        )
    })
}

async fn local_request(
    State(c): State<Arc<Coordinator>>,
    Path(request_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    c.fleet
        .operation_by_request_id(&request_id)
        .map(Json)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "unknown request_id"))
}

async fn list_nodes(State(c): State<Arc<Coordinator>>) -> Json<NodesPayload> {
    Json(NodesPayload {
        local_node_id: c.fleet.node_id().to_owned(),
        boot_id: c.events.boot_id().to_owned(),
        revision: c.events.revision(),
        nodes: c.peers.list_nodes(),
    })
}

async fn node_snapshot(
    State(c): State<Arc<Coordinator>>,
    Path(node): Path<String>,
) -> Result<Json<PeerSnapshotResponse>, ApiError> {
    if node == c.fleet.node_id() {
        let fleet = c.fleet.clone();
        let snapshot = tokio::task::spawn_blocking(move || fleet.snapshot())
            .await
            .map_err(|_| {
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "status task failed",
                )
            })?;
        return Ok(Json(PeerSnapshotResponse {
            node_id: snapshot.node_id.clone(),
            name: c.fleet.node.name.clone(),
            is_local: true,
            status: PeerStatus::Online,
            stale: false,
            last_seen: Some(snapshot.observed_at),
            error: None,
            snapshot: Some(snapshot),
        }));
    }
    c.peers
        .peer_snapshot(&node)
        .map(Json)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "unknown peer node"))
}

async fn node_start(
    State(c): State<Arc<Coordinator>>,
    Path((node, id)): Path<(String, String)>,
    Json(input): Json<Start>,
) -> Result<Response, ApiError> {
    validate_segment(&id)?;
    if node == c.fleet.node_id() {
        return submit_local_start(&c.fleet, &id, input).map(|r| r.into_response());
    }
    let body = serde_json::to_value(&input).map_err(|e| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            e.to_string(),
        )
    })?;
    c.peers
        .forward_post(&node, &format!("environments/{id}/start"), body)
        .await
        .map(|(status, payload)| (status, Json(payload)).into_response())
        .map_err(forward_error)
}

async fn node_stop(
    State(c): State<Arc<Coordinator>>,
    Path((node, id)): Path<(String, String)>,
    Json(input): Json<RequestBody>,
) -> Result<Response, ApiError> {
    validate_segment(&id)?;
    if node == c.fleet.node_id() {
        return submit_local_stop(&c.fleet, &id, input).map(|r| r.into_response());
    }
    let body = serde_json::to_value(&input).map_err(|e| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            e.to_string(),
        )
    })?;
    c.peers
        .forward_post(&node, &format!("environments/{id}/stop"), body)
        .await
        .map(|(status, payload)| (status, Json(payload)).into_response())
        .map_err(forward_error)
}

async fn node_project(
    State(c): State<Arc<Coordinator>>,
    Path((node, id, action)): Path<(String, String, String)>,
    Json(input): Json<RequestBody>,
) -> Result<Response, ApiError> {
    validate_segment(&id)?;
    validate_segment(&action)?;
    if node == c.fleet.node_id() {
        return c
            .fleet
            .submit_with_request(&id, None, &action, input.request_id.as_deref())
            .map(|op| (StatusCode::ACCEPTED, Json(op)).into_response())
            .map_err(submit_error);
    }
    let body = serde_json::to_value(&input).map_err(|e| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            e.to_string(),
        )
    })?;
    c.peers
        .forward_post(&node, &format!("projects/{id}/{action}"), body)
        .await
        .map(|(status, payload)| (status, Json(payload)).into_response())
        .map_err(forward_error)
}

async fn node_service(
    State(c): State<Arc<Coordinator>>,
    Path((node, id, service, action)): Path<(String, String, String, String)>,
    Json(input): Json<RequestBody>,
) -> Result<Response, ApiError> {
    validate_segment(&id)?;
    validate_segment(&service)?;
    validate_segment(&action)?;
    if node == c.fleet.node_id() {
        return c
            .fleet
            .submit_with_request(&id, Some(&service), &action, input.request_id.as_deref())
            .map(|op| (StatusCode::ACCEPTED, Json(op)).into_response())
            .map_err(submit_error);
    }
    let body = serde_json::to_value(&input).map_err(|e| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            e.to_string(),
        )
    })?;
    c.peers
        .forward_post(
            &node,
            &format!("projects/{id}/services/{service}/{action}"),
            body,
        )
        .await
        .map(|(status, payload)| (status, Json(payload)).into_response())
        .map_err(forward_error)
}

async fn node_operation(
    State(c): State<Arc<Coordinator>>,
    Path((node, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    validate_segment(&id)?;
    if node == c.fleet.node_id() {
        return c
            .fleet
            .operation(&id)
            .map(|op| Json(op).into_response())
            .ok_or_else(|| {
                error(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "unknown/expired operation",
                )
            });
    }
    c.peers
        .forward_get(&node, &format!("operations/{id}"))
        .await
        .map(|(status, payload)| (status, Json(payload)).into_response())
        .map_err(forward_error)
}

async fn node_request(
    State(c): State<Arc<Coordinator>>,
    Path((node, request_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    validate_segment(&request_id)?;
    if node == c.fleet.node_id() {
        return c
            .fleet
            .operation_by_request_id(&request_id)
            .map(|op| Json(op).into_response())
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "unknown request_id"));
    }
    c.peers
        .forward_get(&node, &format!("requests/{request_id}"))
        .await
        .map(|(status, payload)| (status, Json(payload)).into_response())
        .map_err(forward_error)
}

async fn sse_events(
    State(c): State<Arc<Coordinator>>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let sub = c
        .events
        .subscribe()
        .map_err(|msg| error(StatusCode::SERVICE_UNAVAILABLE, "sse_limit_reached", msg))?;
    let stream = sub.into_stream().map(|ev| {
        let sse_event = Event::default()
            .event(ev.event.clone())
            .id(ev.revision.to_string())
            .json_data(&ev)
            .unwrap_or_else(|_| Event::default().event("resync_required").data("{}"));
        Ok::<_, Infallible>(sse_event)
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
