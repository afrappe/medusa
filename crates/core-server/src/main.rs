#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use core_server::engine::{
    spawn_topology_engine, DEFAULT_PRUNE_INTERVAL, DEFAULT_RCA_DEBOUNCE_WINDOW,
};
use core_server::http::{
    start_http_server, HttpServerConfig, DEFAULT_HTTP_BIND_ADDR, DEFAULT_UI_CORS_ORIGIN,
};
use core_server::mcp_bridge::CoreMcpBackend;
use core_server::router::DEFAULT_DIAGNOSTIC_TIMEOUT;
use core_server::{
    start_server, ServerConfig, DEFAULT_BACKPRESSURE_THRESHOLD_PCT,
    DEFAULT_INGEST_CHANNEL_CAPACITY, DEFAULT_SUGGESTED_JITTER_MS,
};
use mcp::McpServer;
use tokio::io::BufReader;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "core-server",
    about = "Medusa gRPC mTLS core server, HTTP/SSE API & MCP gateway"
)]
struct Cli {
    #[arg(long, env = "MEDUSA_BIND_ADDR", default_value = "127.0.0.1:50051")]
    bind_addr: SocketAddr,

    #[arg(
        long,
        env = "MEDUSA_HTTP_BIND_ADDR",
        default_value = DEFAULT_HTTP_BIND_ADDR
    )]
    http_bind_addr: SocketAddr,

    #[arg(
        long,
        env = "MEDUSA_UI_CORS_ORIGIN",
        default_value = DEFAULT_UI_CORS_ORIGIN
    )]
    ui_cors_origin: String,

    #[arg(long, env = "MEDUSA_CA_CERT", default_value = ".dev-certs/ca.crt")]
    ca_cert: PathBuf,

    #[arg(
        long,
        env = "MEDUSA_SERVER_CERT",
        default_value = ".dev-certs/server.crt"
    )]
    server_cert: PathBuf,

    #[arg(
        long,
        env = "MEDUSA_SERVER_KEY",
        default_value = ".dev-certs/server.key"
    )]
    server_key: PathBuf,

    #[arg(
        long,
        env = "MEDUSA_INGEST_CAPACITY",
        default_value_t = DEFAULT_INGEST_CHANNEL_CAPACITY
    )]
    ingest_capacity: usize,

    #[arg(
        long,
        env = "MEDUSA_BACKPRESSURE_THRESHOLD_PCT",
        default_value_t = DEFAULT_BACKPRESSURE_THRESHOLD_PCT
    )]
    backpressure_threshold_pct: u32,

    #[arg(
        long,
        env = "MEDUSA_SUGGESTED_JITTER_MS",
        default_value_t = DEFAULT_SUGGESTED_JITTER_MS
    )]
    suggested_jitter_ms: u32,

    #[arg(
        long,
        env = "MEDUSA_RCA_DEBOUNCE_MS",
        default_value_t = DEFAULT_RCA_DEBOUNCE_WINDOW.as_millis() as u64
    )]
    rca_debounce_ms: u64,

    #[arg(
        long,
        env = "MEDUSA_PRUNE_INTERVAL_SECS",
        default_value_t = DEFAULT_PRUNE_INTERVAL.as_secs()
    )]
    prune_interval_secs: u64,

    #[arg(
        long,
        env = "MEDUSA_DIAGNOSTIC_TIMEOUT_SECS",
        default_value_t = DEFAULT_DIAGNOSTIC_TIMEOUT.as_secs()
    )]
    diagnostic_timeout_secs: u64,

    /// Expose the Model Context Protocol (MCP) JSON-RPC 2.0 server over stdio
    /// (redirects ALL tracing logs strictly to stderr to preserve stdout framing).
    #[arg(long, env = "MEDUSA_MCP_STDIO", default_value_t = false)]
    mcp_stdio: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if cli.mcp_stdio {
        // Critical rule for MCP stdio: all tracing logs MUST go exclusively to stderr.
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .with_env_filter(env_filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    }

    let mut config = ServerConfig::new(cli.bind_addr, cli.ca_cert, cli.server_cert, cli.server_key);
    config.ingest_channel_capacity = cli.ingest_capacity;
    config.backpressure_threshold_pct = cli.backpressure_threshold_pct;
    config.suggested_jitter_ms = cli.suggested_jitter_ms;

    let (running, ingest_rx) = start_server(config).await?;
    info!(local_addr = %running.local_addr, mcp_stdio = cli.mcp_stdio, "core-server started");

    let engine = spawn_topology_engine(
        ingest_rx,
        Duration::from_millis(cli.rca_debounce_ms.max(1)),
        Duration::from_secs(cli.prune_interval_secs.max(1)),
        None,
    )?;

    let mut http_cfg = HttpServerConfig::new(cli.http_bind_addr);
    http_cfg.cors_origin = cli.ui_cors_origin;
    let http_server = start_http_server(
        http_cfg,
        Arc::clone(&engine.topology),
        engine.events.clone(),
    )
    .await?;
    info!(http_addr = %http_server.local_addr, "HTTP/SSE API started");

    if cli.mcp_stdio {
        let backend = Arc::new(CoreMcpBackend::new(
            Arc::clone(&engine.topology),
            Arc::clone(&running.sessions),
            Duration::from_secs(cli.diagnostic_timeout_secs.max(1)),
        ));
        let mcp_server = McpServer::new(backend);
        info!("MCP stdio JSON-RPC gateway active (logging strictly to stderr)");

        tokio::select! {
            res = mcp_server.run_stdio(BufReader::new(tokio::io::stdin()), tokio::io::stdout()) => {
                res?;
            }
            sig = tokio::signal::ctrl_c() => {
                sig?;
                info!("shutdown signal received; stopping MCP stdio and core-server");
            }
        }
    } else {
        tokio::signal::ctrl_c().await?;
        info!("shutdown signal received; stopping core-server");
    }

    http_server.shutdown().await?;
    running.shutdown().await?;
    engine.shutdown().await;

    Ok(())
}
