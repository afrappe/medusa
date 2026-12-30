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
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use core_server::engine::{
    spawn_topology_engine, DEFAULT_PRUNE_INTERVAL, DEFAULT_RCA_DEBOUNCE_WINDOW,
};
use core_server::{
    start_server, ServerConfig, DEFAULT_BACKPRESSURE_THRESHOLD_PCT,
    DEFAULT_INGEST_CHANNEL_CAPACITY, DEFAULT_SUGGESTED_JITTER_MS,
};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "core-server", about = "Medusa gRPC mTLS core server")]
struct Cli {
    #[arg(long, env = "MEDUSA_BIND_ADDR", default_value = "127.0.0.1:50051")]
    bind_addr: SocketAddr,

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
}

#[tokio::main]
async fn main() -> Result<()> {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let cli = Cli::parse();

    let mut config = ServerConfig::new(cli.bind_addr, cli.ca_cert, cli.server_cert, cli.server_key);
    config.ingest_channel_capacity = cli.ingest_capacity;
    config.backpressure_threshold_pct = cli.backpressure_threshold_pct;
    config.suggested_jitter_ms = cli.suggested_jitter_ms;

    let (running, ingest_rx) = start_server(config).await?;
    info!(local_addr = %running.local_addr, "core-server started");

    let engine = spawn_topology_engine(
        ingest_rx,
        Duration::from_millis(cli.rca_debounce_ms.max(1)),
        Duration::from_secs(cli.prune_interval_secs.max(1)),
        None,
    )?;

    tokio::signal::ctrl_c().await?;
    info!("shutdown signal received; stopping core-server");

    running.shutdown().await?;
    engine.shutdown().await;

    Ok(())
}
