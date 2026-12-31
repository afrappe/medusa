use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_core::Stream;
use query::{QueryEngine, QueryError, QueryLimits};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use topology::{EdgeSnapshot, NodeSnapshot, RcaReport, SuperNodeSnapshot};
use tower_http::cors::CorsLayer;
use tracing::{debug, info, warn};

use crate::engine::SharedTopology;
use crate::error::ServerError;
use crate::events::{EventBroadcaster, GraphDeltaEvent};

pub const DEFAULT_HTTP_BIND_ADDR: &str = "127.0.0.1:8080";
pub const DEFAULT_UI_CORS_ORIGIN: &str = "http://localhost:5173";
pub const DEFAULT_SSE_KEEP_ALIVE: Duration = Duration::from_secs(15);
pub const DEFAULT_SSE_CLIENT_BUFFER: usize = 64;

#[derive(Clone, Debug)]
pub struct HttpServerConfig {
    pub bind_addr: SocketAddr,
    pub cors_origin: String,
    pub keep_alive_interval: Duration,
    pub sse_client_buffer: usize,
}

impl HttpServerConfig {
    pub fn new(bind_addr: SocketAddr) -> Self {
        Self {
            bind_addr,
            cors_origin: DEFAULT_UI_CORS_ORIGIN.to_owned(),
            keep_alive_interval: DEFAULT_SSE_KEEP_ALIVE,
            sse_client_buffer: DEFAULT_SSE_CLIENT_BUFFER,
        }
    }
}

#[derive(Clone)]
struct HttpState {
    topology: SharedTopology,
    events: EventBroadcaster,
    query_engine: QueryEngine,
    keep_alive_interval: Duration,
    sse_client_buffer: usize,
}

/// Complete JSON snapshot returned by `GET /api/v1/topology/snapshot`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphSnapshotResponse {
    pub nodes: Vec<NodeSnapshot>,
    pub edges: Vec<EdgeSnapshot>,
    pub supernodes: Vec<SuperNodeSnapshot>,
    pub rca: RcaReport,
}

#[derive(Clone, Debug, Deserialize)]
pub struct QueryRequest {
    pub dsl: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryErrorResponse {
    pub error: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

/// Handle to the running Axum HTTP + SSE server for the UI console.
pub struct RunningHttpServer {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: JoinHandle<Result<(), ServerError>>,
}

impl RunningHttpServer {
    pub async fn shutdown(mut self) -> Result<(), ServerError> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        match self.handle.await {
            Ok(res) => res,
            Err(join_err) => Err(ServerError::InvalidConfig(format!(
                "HTTP server task join error: {join_err}"
            ))),
        }
    }
}

/// Builds the Axum router with `/api/v1/topology/snapshot`, `/api/v1/stream/deltas`,
/// `/api/v1/query`, and configurable CORS for local UI development.
pub fn build_http_router(
    topology: SharedTopology,
    events: EventBroadcaster,
    cors_origin: &str,
    keep_alive_interval: Duration,
    sse_client_buffer: usize,
) -> Result<Router, ServerError> {
    let origin_header = HeaderValue::from_str(cors_origin).map_err(|err| {
        ServerError::InvalidConfig(format!("invalid CORS origin '{cors_origin}': {err}"))
    })?;

    let cors = CorsLayer::new()
        .allow_origin(origin_header)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE, header::ACCEPT, header::CACHE_CONTROL]);

    let state = HttpState {
        topology,
        events,
        query_engine: QueryEngine::new(QueryLimits::default()),
        keep_alive_interval,
        sse_client_buffer: sse_client_buffer.max(1),
    };

    Ok(Router::new()
        .route("/api/v1/topology/snapshot", get(get_topology_snapshot))
        .route("/api/v1/stream/deltas", get(stream_deltas_sse))
        .route("/api/v1/query", post(post_dsl_query))
        .layer(cors)
        .with_state(state))
}

/// Starts the Axum HTTP/SSE server bound to `config.bind_addr` (supports ephemeral `:0`).
pub async fn start_http_server(
    config: HttpServerConfig,
    topology: SharedTopology,
    events: EventBroadcaster,
) -> Result<RunningHttpServer, ServerError> {
    let router = build_http_router(
        topology,
        events,
        &config.cors_origin,
        config.keep_alive_interval,
        config.sse_client_buffer,
    )?;

    let listener = TcpListener::bind(config.bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    info!(
        %local_addr,
        cors_origin = %config.cors_origin,
        "UI HTTP/SSE API listening"
    );

    let handle = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
            .map_err(ServerError::from)
    });

    Ok(RunningHttpServer {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
        handle,
    })
}

async fn get_topology_snapshot(State(state): State<HttpState>) -> Json<GraphSnapshotResponse> {
    let engine = state.topology.read().await;
    let snapshot = engine.graph.snapshot();
    let rca = engine.graph.analyze_rca_ref();

    Json(GraphSnapshotResponse {
        nodes: snapshot.nodes,
        edges: snapshot.edges,
        supernodes: snapshot.supernodes,
        rca,
    })
}

async fn post_dsl_query(State(state): State<HttpState>, Json(req): Json<QueryRequest>) -> Response {
    let engine = state.topology.read().await;
    match state
        .query_engine
        .execute(&req.dsl, &engine.graph, &engine.index)
    {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(err) => {
            let (line, column) = match &err {
                QueryError::Lex { line, column, .. }
                | QueryError::Syntax { line, column, .. }
                | QueryError::MaxRecursionDepth { line, column, .. } => {
                    (Some(*line), Some(*column))
                }
                QueryError::NodeNotFound(_) => (None, None),
            };
            (
                StatusCode::BAD_REQUEST,
                Json(QueryErrorResponse {
                    error: err.to_string(),
                    line,
                    column,
                }),
            )
                .into_response()
        }
    }
}

async fn stream_deltas_sse(
    State(state): State<HttpState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.events.subscribe();
    let (tx, stream_rx) = mpsc::channel::<Result<Event, Infallible>>(state.sse_client_buffer);

    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(delta) => {
                    let event_name = delta.event_name();
                    let payload = match serde_json::to_string(&delta) {
                        Ok(json) => json,
                        Err(err) => {
                            warn!(error = %err, "failed to serialize GraphDeltaEvent for SSE");
                            continue;
                        }
                    };
                    let sse_event = Event::default().event(event_name).data(payload);
                    if tx.send(Ok(sse_event)).await.is_err() {
                        debug!("SSE client disconnected");
                        break;
                    }
                }
                Err(RecvError::Lagged(missed_events)) => {
                    warn!(
                        missed_events,
                        "SSE UI subscriber lagged broadcast channel; sending resync_required"
                    );
                    let resync = GraphDeltaEvent::ResyncRequired {
                        missed_events,
                        reason: format!(
                            "client lagged behind live stream by {missed_events} events"
                        ),
                    };
                    if let Ok(payload) = serde_json::to_string(&resync) {
                        let sse_event = Event::default().event("resync_required").data(payload);
                        if tx.send(Ok(sse_event)).await.is_err() {
                            debug!("SSE client disconnected during resync_required");
                            break;
                        }
                    }
                }
                Err(RecvError::Closed) => {
                    debug!("event broadcast channel closed; ending SSE stream");
                    break;
                }
            }
        }
    });

    Sse::new(ReceiverStream::new(stream_rx)).keep_alive(
        KeepAlive::new()
            .interval(state.keep_alive_interval)
            .text("keep-alive"),
    )
}
