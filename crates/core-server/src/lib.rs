#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod engine;
pub mod error;
pub mod events;
pub mod http;
pub mod mcp_bridge;
pub mod router;
pub mod service;
pub mod tls;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use proto::telemetry_service_server::TelemetryServiceServer;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tonic::transport::Server;
use tracing::info;

use crate::error::ServerError;
use crate::router::AgentSessionRegistry;
use crate::service::{CoreTelemetryService, IngestedFrame};
use crate::tls::{build_mtls_server_config, spawn_mtls_incoming};

pub const DEFAULT_INGEST_CHANNEL_CAPACITY: usize = 128;
pub const DEFAULT_BACKPRESSURE_THRESHOLD_PCT: u32 = 80;
pub const DEFAULT_SUGGESTED_JITTER_MS: u32 = 1_000;
pub const DEFAULT_OUTBOUND_STREAM_CAPACITY: usize = 64;
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_MAX_CONCURRENT_HANDSHAKES: usize = 256;
pub const DEFAULT_ACCEPTED_QUEUE_CAPACITY: usize = 128;

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub ca_cert_path: PathBuf,
    pub server_cert_path: PathBuf,
    pub server_key_path: PathBuf,
    pub ingest_channel_capacity: usize,
    pub backpressure_threshold_pct: u32,
    pub suggested_jitter_ms: u32,
    pub outbound_stream_capacity: usize,
    pub handshake_timeout: Duration,
    pub max_concurrent_handshakes: usize,
    pub accepted_queue_capacity: usize,
}

impl ServerConfig {
    pub fn new(
        bind_addr: SocketAddr,
        ca_cert_path: PathBuf,
        server_cert_path: PathBuf,
        server_key_path: PathBuf,
    ) -> Self {
        Self {
            bind_addr,
            ca_cert_path,
            server_cert_path,
            server_key_path,
            ingest_channel_capacity: DEFAULT_INGEST_CHANNEL_CAPACITY,
            backpressure_threshold_pct: DEFAULT_BACKPRESSURE_THRESHOLD_PCT,
            suggested_jitter_ms: DEFAULT_SUGGESTED_JITTER_MS,
            outbound_stream_capacity: DEFAULT_OUTBOUND_STREAM_CAPACITY,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            max_concurrent_handshakes: DEFAULT_MAX_CONCURRENT_HANDSHAKES,
            accepted_queue_capacity: DEFAULT_ACCEPTED_QUEUE_CAPACITY,
        }
    }
}

/// Handle to a running gRPC mTLS `core-server` instance.
pub struct RunningServer {
    pub local_addr: SocketAddr,
    pub sessions: Arc<AgentSessionRegistry>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: JoinHandle<Result<(), ServerError>>,
}

impl RunningServer {
    /// Signals graceful shutdown and awaits the server task.
    pub async fn shutdown(mut self) -> Result<(), ServerError> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        match self.handle.await {
            Ok(result) => result,
            Err(join_err) => Err(ServerError::InvalidConfig(format!(
                "server task join error: {join_err}"
            ))),
        }
    }
}

/// Starts the HTTP/2 gRPC server with mandatory TLS 1.3 mTLS, bounded ingestion channels,
/// and connected agent session registry for diagnostic dispatch.
pub async fn start_server(
    config: ServerConfig,
) -> Result<(RunningServer, mpsc::Receiver<IngestedFrame>), ServerError> {
    if config.ingest_channel_capacity == 0 {
        return Err(ServerError::InvalidConfig(
            "ingest_channel_capacity must be greater than zero".to_owned(),
        ));
    }
    if config.backpressure_threshold_pct == 0 || config.backpressure_threshold_pct > 100 {
        return Err(ServerError::InvalidConfig(
            "backpressure_threshold_pct must be between 1 and 100".to_owned(),
        ));
    }

    let tls_config = build_mtls_server_config(
        &config.ca_cert_path,
        &config.server_cert_path,
        &config.server_key_path,
    )?;

    let listener = TcpListener::bind(config.bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let (ingest_tx, ingest_rx) = mpsc::channel::<IngestedFrame>(config.ingest_channel_capacity);
    let sessions = Arc::new(AgentSessionRegistry::new());
    let service = CoreTelemetryService::new(
        ingest_tx,
        Arc::clone(&sessions),
        config.backpressure_threshold_pct,
        config.suggested_jitter_ms,
        config.outbound_stream_capacity,
    );

    let incoming = spawn_mtls_incoming(
        listener,
        tls_config,
        config.handshake_timeout,
        config.max_concurrent_handshakes,
        config.accepted_queue_capacity,
    );

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    info!(
        %local_addr,
        ingest_capacity = config.ingest_channel_capacity,
        backpressure_threshold_pct = config.backpressure_threshold_pct,
        "core-server listening over HTTP/2 with mandatory TLS 1.3 mTLS"
    );

    let handle = tokio::spawn(async move {
        Server::builder()
            .add_service(TelemetryServiceServer::new(service))
            .serve_with_incoming_shutdown(incoming, async move {
                let _ = shutdown_rx.await;
            })
            .await
            .map_err(ServerError::from)
    });

    Ok((
        RunningServer {
            local_addr,
            sessions,
            shutdown_tx: Some(shutdown_tx),
            handle,
        },
        ingest_rx,
    ))
}
