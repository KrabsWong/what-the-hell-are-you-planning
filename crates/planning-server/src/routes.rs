//! HTTP + WebSocket/SSE routes for the Interface contract.

use crate::{
    attachments::{self as attachment_store, sniff_media_type},
    auth,
    config::TelegramMode,
    engine::{ProjectMutation, TopicMutation},
    error::ApiError,
    events::EventsHub,
    idempotency,
    runtime::AppState,
    telegram::{TelegramUpdate, secrets_match},
};
use agent_runtime::opencode;
use axum::{
    Json, Router,
    body::Body,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{
        IntoResponse, Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
    routing::{get, patch, post, put},
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use planning_core::server_protocol::{
    AgentDiscovery, CommandResponse, DiscoveryResult, RunBodyResponse, SettingsUpdate,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tower_http::trace::TraceLayer;

pub fn router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/v1/bootstrap", get(bootstrap))
        .route("/v1/runs/{id}/body", get(run_body))
        .route("/v1/runs/{id}/cancel", post(cancel_run))
        .route(
            "/v1/attachments/{sha256}",
            get(download_attachment)
                .put(upload_attachment)
                .head(head_attachment),
        )
        .route("/v1/projects", post(create_project))
        .route(
            "/v1/projects/{id}",
            patch(patch_project).delete(delete_project),
        )
        .route("/v1/topics", post(create_topic))
        .route("/v1/topics/{id}", patch(patch_topic).delete(delete_topic))
        .route("/v1/topics/{id}/copy", post(copy_topic))
        .route("/v1/topics/{id}/understand", post(understand_topic))
        .route("/v1/topics/{id}/refine", post(refine_topic))
        .route("/v1/topics/{id}/confirm-plan", post(confirm_plan))
        .route("/v1/topics/{id}/approve-goals", post(approve_goals))
        .route("/v1/topics/{id}/publish", post(publish_topic))
        .route("/v1/tasks/{id}/start", post(start_task))
        .route("/v1/tasks/{id}/cancel", post(cancel_task))
        .route("/v1/tasks/{id}/retry", post(retry_task))
        .route("/v1/tasks/{id}/regenerate-report", post(regenerate_report))
        .route("/v1/tasks/{id}/materials/add", post(add_task_materials))
        .route(
            "/v1/tasks/{id}/materials/remove",
            post(remove_task_material),
        )
        .route("/v1/goals/{id}/start", post(start_goal))
        .route("/v1/goals/{id}/pause", post(pause_goal))
        .route("/v1/goals/{id}/stop", post(stop_goal))
        .route("/v1/goals/{id}/archive", post(archive_goal))
        .route("/v1/publications/{id}/publish", post(publish))
        .route("/v1/notifications/{id}/retry", post(retry_notification))
        .route("/v1/settings", put(settings))
        .route("/v1/agents/discover", post(discover_agents))
        .route("/v1/events", get(events))
        // Authentication is the outer layer so an unauthenticated request can
        // never reach the idempotency cache (and therefore cannot replay a
        // cached mutating response without a valid bearer token).
        .layer(middleware::from_fn_with_state(
            state.clone(),
            idempotency::middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_bearer,
        ));

    let mut public = Router::new().route("/v1/health", get(health));
    if state.config.telegram.enabled && state.config.telegram.mode == TelegramMode::Webhook {
        public = public.route("/v1/telegram/webhook", post(telegram_webhook));
    }

    Router::new()
        .merge(public)
        .merge(protected)
        .layer(DefaultBodyLimit::max(
            attachment_store::MAX_BYTES as usize + 1024 * 1024,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Telegram webhook ingress. Exempt from bearer auth because Telegram cannot
/// send it; authenticated instead by the constant-time secret header.
async fn telegram_webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    if !state.config.telegram.enabled || state.config.telegram.mode != TelegramMode::Webhook {
        return Err(ApiError::not_found("Telegram webhook is not enabled."));
    }
    let Some(bot) = state.telegram.get().cloned() else {
        return Err(ApiError::internal("Telegram worker is not running."));
    };
    let expected = state
        .config
        .telegram
        .webhook_secret()
        .map_err(ApiError::internal)?;
    let provided = headers
        .get("X-Telegram-Bot-Api-Secret-Token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !secrets_match(&expected, provided) {
        return Err(ApiError::unauthorized("Invalid Telegram webhook secret."));
    }
    let update: TelegramUpdate = serde_json::from_slice(&body)
        .map_err(|error| ApiError::invalid(format!("Invalid Telegram update: {error}")))?;
    bot.handle_update(update).await;
    Ok(Json(json!({ "ok": true })))
}

async fn health(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let engine = Arc::clone(&state.engine);
    let health = tokio::task::spawn_blocking(move || {
        engine
            .lock()
            .map(|engine| engine.health())
            .map_err(|_| ApiError::internal("Server state is unavailable."))
    })
    .await
    .map_err(|error| ApiError::internal(format!("Health task failed: {error}")))??;
    Ok(Json(
        serde_json::to_value(health)
            .map_err(|error| ApiError::internal(error.to_string()))?,
    ))
}

async fn bootstrap(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    let accept_gzip = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("gzip"));
    let (bytes, gzipped) = state
        .run_engine(move |engine, _hub| Ok(engine.bootstrap_bytes(accept_gzip)))
        .await?;
    if gzipped {
        Ok((
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CONTENT_ENCODING, "gzip"),
            ],
            bytes,
        )
            .into_response())
    } else {
        Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
    }
}

async fn run_body(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<Value>, ApiError> {
    // Release the engine lock before a Cloudflare body fetch. SQLite mode has
    // already resolved the body locally inside `local_run_body`.
    let local = state
        .run_engine(move |engine, _hub| engine.local_run_body(id))
        .await?;
    let output = match local.output {
        Some(output) => Some(output),
        None => {
            let attachments = Arc::clone(&state.attachments);
            let remote = tokio::task::spawn_blocking(move || attachments.remote_run_body(id))
                .await
                .map_err(|error| ApiError::internal(format!("Run body task failed: {error}")))?;
            match remote {
                Some(result) => result.map_err(ApiError::internal)?,
                None => None,
            }
        }
    };
    let response = RunBodyResponse { run_id: id, output };
    Ok(Json(
        serde_json::to_value(response).map_err(|error| ApiError::internal(error.to_string()))?,
    ))
}

async fn cancel_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.cancel_run(hub, id)?;
            Ok(engine.command_response(json!({ "run_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn head_attachment(
    State(state): State<Arc<AppState>>,
    Path(sha): Path<String>,
) -> Result<StatusCode, ApiError> {
    let attachments = Arc::clone(&state.attachments);
    let exists = tokio::task::spawn_blocking(move || attachments.exists(&sha))
        .await
        .map_err(|error| ApiError::internal(format!("Attachment probe failed: {error}")))??;
    Ok(if exists {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    })
}

async fn upload_attachment(
    State(state): State<Arc<AppState>>,
    Path(sha): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let size = body.len();
    let attachments = Arc::clone(&state.attachments);
    let written = sha.clone();
    tokio::task::spawn_blocking(move || {
        let (media_type, extension) = sniff_media_type(&body);
        attachments.write(&written, &body, media_type, extension)
    })
    .await
    .map_err(|error| ApiError::internal(format!("Attachment upload failed: {error}")))??;
    Ok(Json(json!({
        "sha256": sha,
        "size": size,
    })))
}

async fn download_attachment(
    State(state): State<Arc<AppState>>,
    Path(sha): Path<String>,
) -> Result<Response, ApiError> {
    let attachments = Arc::clone(&state.attachments);
    let bytes = tokio::task::spawn_blocking(move || attachments.read(&sha))
        .await
        .map_err(|error| ApiError::internal(format!("Attachment download failed: {error}")))??;
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct CreateProject {
    name: String,
    #[serde(default)]
    directory: Option<String>,
}

#[derive(Deserialize)]
struct PatchProject {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    directory: Option<String>,
    #[serde(default)]
    research_brief: Option<String>,
}

async fn create_project(
    State(state): State<Arc<AppState>>,
    Json(input): Json<CreateProject>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let (id, directory) = engine.create_project(hub, input.name, input.directory)?;
            Ok(engine.command_response(json!({
                "project_id": id,
                "directory": directory,
            })))
        })
        .await?;
    Ok(Json(response))
}

async fn patch_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<PatchProject>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.patch_project(
                hub,
                id,
                ProjectMutation {
                    name: input.name,
                    directory: input.directory,
                    research_brief: input.research_brief,
                },
            )?;
            Ok(engine.command_response(json!({ "project_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn delete_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.delete_project(hub, id)?;
            Ok(engine.command_response(json!({ "project_id": id })))
        })
        .await?;
    Ok(Json(response))
}

#[derive(Deserialize)]
struct CreateTopic {
    project_id: u64,
    name: String,
}

#[derive(Deserialize)]
struct PatchTopic {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct CopyTopic {
    #[serde(default)]
    name: Option<String>,
}

async fn create_topic(
    State(state): State<Arc<AppState>>,
    Json(input): Json<CreateTopic>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let id = engine.create_topic(hub, input.project_id, input.name)?;
            Ok(engine.command_response(json!({ "topic_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn patch_topic(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<PatchTopic>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.patch_topic(
                hub,
                id,
                TopicMutation {
                    name: input.name,
                    archived: input.archived,
                },
            )?;
            Ok(engine.command_response(json!({ "topic_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn copy_topic(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<CopyTopic>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let copy = engine.copy_topic(hub, id, input.name)?;
            Ok(engine.command_response(json!({ "topic_id": copy })))
        })
        .await?;
    Ok(Json(response))
}

async fn delete_topic(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.delete_topic(hub, id)?;
            Ok(engine.command_response(json!({ "topic_id": id })))
        })
        .await?;
    Ok(Json(response))
}

#[derive(Deserialize, Default)]
struct UnderstandRequest {
    #[serde(default)]
    input: Option<String>,
}

#[derive(Deserialize)]
struct RefineRequest {
    feedback: String,
}

async fn understand_topic(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<UnderstandRequest>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let run_id = engine.understand_topic(hub, id, input.input)?;
            Ok(engine.command_response(json!({ "run_id": run_id })))
        })
        .await?;
    Ok(Json(response))
}

async fn refine_topic(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<RefineRequest>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let run_id = engine.refine_topic(hub, id, input.feedback)?;
            Ok(engine.command_response(json!({ "run_id": run_id })))
        })
        .await?;
    Ok(Json(response))
}

async fn confirm_plan(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let run_id = engine.confirm_plan(hub, id)?;
            Ok(engine.command_response(json!({ "run_id": run_id })))
        })
        .await?;
    Ok(Json(response))
}

async fn approve_goals(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let goals = engine.approve_goals(hub, id)?;
            Ok(engine.command_response(json!({ "goal_ids": goals })))
        })
        .await?;
    Ok(Json(response))
}

async fn start_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            // Joining an in-flight attempt is a success, not a conflict. Report
            // it so the client can show live-run feedback instead of an error.
            let joined_existing =
                engine.live_run_for_task(id).is_some() || engine.live_run_for_goal(id).is_some();
            let run_id = engine.start_task(hub, id)?;
            Ok(engine.command_response(
                json!({ "run_id": run_id, "joined_existing": joined_existing }),
            ))
        })
        .await?;
    Ok(Json(response))
}

async fn cancel_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.cancel_task(hub, id)?;
            Ok(engine.command_response(json!({ "task_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn retry_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let joined_existing = engine.live_run_for_task(id).is_some();
            let run_id = engine.retry_task(hub, id)?;
            Ok(engine.command_response(
                json!({ "run_id": run_id, "joined_existing": joined_existing }),
            ))
        })
        .await?;
    Ok(Json(response))
}

#[derive(Deserialize, Default)]
struct RegenerateRequest {
    #[serde(default)]
    run_id: Option<u64>,
    #[serde(default)]
    style: Option<String>,
}

async fn regenerate_report(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<RegenerateRequest>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let run_id = engine.regenerate_report(hub, id, input.run_id, input.style)?;
            Ok(engine.command_response(json!({ "run_id": run_id })))
        })
        .await?;
    Ok(Json(response))
}

#[derive(Deserialize)]
struct AddMaterialsRequest {
    attachments: Vec<planning_core::attachments::Attachment>,
}

#[derive(Deserialize)]
struct RemoveMaterialRequest {
    index: usize,
}

async fn add_task_materials(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<AddMaterialsRequest>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.add_task_materials(hub, id, input.attachments)?;
            Ok(engine.command_response(json!({ "task_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn remove_task_material(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(input): Json<RemoveMaterialRequest>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.remove_task_material(hub, id, input.index)?;
            Ok(engine.command_response(json!({ "task_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn start_goal(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let joined_existing = engine.live_run_for_goal(id).is_some();
            engine.start_goal(hub, id)?;
            Ok(engine.command_response(
                json!({ "goal_id": id, "joined_existing": joined_existing }),
            ))
        })
        .await?;
    Ok(Json(response))
}

async fn pause_goal(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.pause_goal(hub, id)?;
            Ok(engine.command_response(json!({ "goal_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn stop_goal(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.stop_goal(hub, id)?;
            Ok(engine.command_response(json!({ "goal_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn archive_goal(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.archive_goal(hub, id)?;
            Ok(engine.command_response(json!({ "goal_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn publish(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<CommandResponse>, ApiError> {
    let publication = state
        .run_engine({
            let id = id.clone();
            move |engine, hub| engine.publication_for_retry(hub, &id)
        })
        .await?;
    spawn_publisher(&state, publication)?;
    let response = state
        .run_engine(move |engine, _hub| {
            Ok(engine.command_response(json!({ "publication_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn publish_topic(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<CommandResponse>, ApiError> {
    let publication = state
        .run_engine(move |engine, hub| engine.publish_topic(hub, id))
        .await?;
    let publication_id = publication.id.clone();
    spawn_publisher(&state, publication)?;
    let response = state
        .run_engine(move |engine, _hub| {
            Ok(engine.command_response(json!({
                "topic_id": id,
                "publication_id": publication_id,
            })))
        })
        .await?;
    Ok(Json(response))
}

fn spawn_publisher(
    state: &Arc<AppState>,
    publication: planning_core::report_publish::Publication,
) -> Result<(), ApiError> {
    let publication_id = publication.id.clone();
    let state_for_thread = state.clone();
    let hub = state.hub.clone();
    std::thread::Builder::new()
        .name(format!("publish-{publication_id}"))
        .spawn(move || {
            let (tx, _rx) = std::sync::mpsc::channel();
            let outcome = agent_runtime::report_publish::publish(
                state_for_thread.config.report_git_dir(),
                publication,
                &tx,
            );
            if let Ok(mut engine) = state_for_thread.engine.lock() {
                let _ = engine.finish_publication(&hub, &publication_id, outcome);
            }
        })
        .map_err(|error| ApiError::internal(format!("Cannot start publisher: {error}")))?;
    Ok(())
}

async fn retry_notification(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            engine.notification_for_retry(hub, &id)?;
            Ok(engine.command_response(json!({ "notification_id": id })))
        })
        .await?;
    Ok(Json(response))
}

async fn settings(
    State(state): State<Arc<AppState>>,
    Json(update): Json<SettingsUpdate>,
) -> Result<Json<CommandResponse>, ApiError> {
    let response = state
        .run_engine(move |engine, hub| {
            let result = engine.apply_settings(hub, update)?;
            Ok(engine.command_response(result))
        })
        .await?;
    Ok(Json(response))
}

async fn discover_agents(
    State(state): State<Arc<AppState>>,
) -> Result<Json<CommandResponse>, ApiError> {
    let (opencode_path, codex_path, directory) = state
        .run_engine(|engine, _hub| Ok(engine.discovery_paths()))
        .await?;
    let result = tokio::task::spawn_blocking(move || {
        let opencode = match opencode::discover(std::path::Path::new(&opencode_path), &directory) {
            Ok((version, models)) => DiscoveryResult {
                available: true,
                version,
                models,
                status: "Ready".into(),
            },
            Err(error) => DiscoveryResult {
                available: false,
                version: String::new(),
                models: vec![],
                status: error,
            },
        };
        let codex = match agent_runtime::codex::discover(std::path::Path::new(&codex_path)) {
            Ok(discovery) => DiscoveryResult {
                available: true,
                version: discovery.version,
                models: discovery.models,
                status: discovery.status,
            },
            Err(error) => DiscoveryResult {
                available: false,
                version: String::new(),
                models: vec![],
                status: error,
            },
        };
        AgentDiscovery { opencode, codex }
    })
    .await
    .map_err(|error| ApiError::internal(format!("Discovery task failed: {error}")))?;
    state.hub.agent_discovery(result.clone());
    let response = state
        .run_engine(move |engine, _hub| {
            let value = serde_json::to_value(result)
                .map_err(|error| ApiError::internal(error.to_string()))?;
            Ok(engine.command_response(value))
        })
        .await?;
    Ok(Json(response))
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    since_rev: u64,
}

async fn events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<EventsQuery>,
    request: axum::extract::Request,
) -> Response {
    let wants_websocket = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if wants_websocket {
        let (mut parts, _body) = request.into_parts();
        if let Ok(ws) = <WebSocketUpgrade as axum::extract::FromRequestParts<Arc<AppState>>>::from_request_parts(&mut parts, &state).await
        {
            let live = state.hub.subscribe();
            let replay = state.hub.replay_since(query.since_rev);
            let hub = state.hub.clone();
            return ws.on_upgrade(move |socket| websocket_loop(socket, replay, live, hub));
        }
    }
    sse_response(&state.hub, query.since_rev)
}

async fn websocket_loop(
    socket: WebSocket,
    replay: Vec<planning_core::server_protocol::ServerEvent>,
    mut live: tokio::sync::broadcast::Receiver<planning_core::server_protocol::ServerEvent>,
    hub: Arc<EventsHub>,
) {
    let (mut sender, mut receiver) = socket.split();
    let mut last_rev = replay
        .iter()
        .filter_map(|event| match event {
            planning_core::server_protocol::ServerEvent::StorePatched(patch) => {
                Some(patch.server_rev)
            }
            _ => None,
        })
        .max()
        .unwrap_or(0);
    for event in replay {
        let Ok(text) = serde_json::to_string(&event) else {
            continue;
        };
        if sender.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            event = live.recv() => {
                match event {
                    Ok(event) => {
                        if let planning_core::server_protocol::ServerEvent::StorePatched(patch) = &event
                            && patch.server_rev <= last_rev
                        {
                            continue;
                        }
                        if let planning_core::server_protocol::ServerEvent::StorePatched(patch) = &event {
                            last_rev = patch.server_rev;
                        }
                        let Ok(text) = serde_json::to_string(&event) else { continue };
                        if sender.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let server_rev = hub.current_rev();
                        if server_rev <= last_rev {
                            continue;
                        }
                        last_rev = server_rev;
                        let snapshot = planning_core::server_protocol::ServerEvent::SnapshotRequired {
                            server_rev,
                            reason: "Live events were dropped; reload the snapshot.".into(),
                        };
                        let Ok(text) = serde_json::to_string(&snapshot) else { continue };
                        if sender.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = sender.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

fn sse_response(hub: &Arc<EventsHub>, since_rev: u64) -> Response {
    let live = hub.subscribe();
    let replay = hub.replay_since(since_rev);
    let hub = hub.clone();
    let (tx, rx) = mpsc::channel::<planning_core::server_protocol::ServerEvent>(256);
    tokio::spawn(async move {
        let mut last_rev = replay
            .iter()
            .filter_map(|event| match event {
                planning_core::server_protocol::ServerEvent::StorePatched(patch) => {
                    Some(patch.server_rev)
                }
                _ => None,
            })
            .max()
            .unwrap_or(0);
        for event in replay {
            if tx.send(event).await.is_err() {
                return;
            }
        }
        let mut live = live;
        loop {
            match live.recv().await {
                Ok(event) => {
                    if let planning_core::server_protocol::ServerEvent::StorePatched(patch) = &event
                    {
                        if patch.server_rev <= last_rev {
                            continue;
                        }
                        last_rev = patch.server_rev;
                    }
                    if tx.send(event).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let server_rev = hub.current_rev();
                    if server_rev <= last_rev {
                        continue;
                    }
                    last_rev = server_rev;
                    let snapshot = planning_core::server_protocol::ServerEvent::SnapshotRequired {
                        server_rev,
                        reason: "Live events were dropped; reload the snapshot.".into(),
                    };
                    if tx.send(snapshot).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let stream = ReceiverStream::new(rx).map(|event| {
        let data = serde_json::to_string(&event).unwrap_or_else(|_| "{}".into());
        Ok::<_, Infallible>(SseEvent::default().data(data))
    });
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response()
}
