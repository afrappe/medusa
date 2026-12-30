#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use edge_agent::agent::{
    run_agent, AgentConfig, DEFAULT_HEARTBEAT_INTERVAL, DEFAULT_OUTBOUND_CHANNEL_CAPACITY,
};
use edge_agent::backoff::{FullJitterBackoff, DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP};
use edge_agent::tls::AgentTlsConfig;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "edge-agent", about = "Medusa edge telemetry agent")]
struct Cli {
    #[arg(
        long,
        env = "MEDUSA_SERVER_URI",
        default_value = "https://127.0.0.1:50051"
    )]
    server_uri: String,

    #[arg(long, env = "MEDUSA_SERVER_NAME", default_value = "localhost")]
    server_name: String,

    #[arg(long, env = "MEDUSA_CA_CERT", default_value = ".dev-certs/ca.crt")]
    ca_cert: PathBuf,

    #[arg(
        long,
        env = "MEDUSA_CLIENT_CERT",
        default_value = ".dev-certs/agent-01.crt"
    )]
    client_cert: PathBuf,

    #[arg(
        long,
        env = "MEDUSA_CLIENT_KEY",
        default_value = ".dev-certs/agent-01.key"
    )]
    client_key: PathBuf,

    #[arg(
        long,
        env = "MEDUSA_HEARTBEAT_SECS",
        default_value_t = DEFAULT_HEARTBEAT_INTERVAL.as_secs()
    )]
    heartbeat_secs: u64,

    #[arg(
        long,
        env = "MEDUSA_BACKOFF_BASE_SECS",
        default_value_t = DEFAULT_BACKOFF_BASE.as_secs()
    )]
    backoff_base_secs: u64,

    #[arg(
        long,
        env = "MEDUSA_BACKOFF_CAP_SECS",
        default_value_t = DEFAULT_BACKOFF_CAP.as_secs()
    )]
    backoff_cap_secs: u64,

    #[arg(
        long,
        env = "MEDUSA_OUTBOUND_CAPACITY",
        default_value_t = DEFAULT_OUTBOUND_CHANNEL_CAPACITY
    )]
    outbound_capacity: usize,
}

#[tokio::main]
async fn main() -> Result<()> {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let cli = Cli::parse();

    let config = AgentConfig {
        server_uri: cli.server_uri,
        tls: AgentTlsConfig {
            server_name: cli.server_name,
            ca_cert_path: cli.ca_cert,
            client_cert_path: cli.client_cert,
            client_key_path: cli.client_key,
        },
        agent_version: env!("CARGO_PKG_VERSION").to_owned(),
        config_sha256: "dev-uncompiled".to_owned(),
        labels: HashMap::new(),
        heartbeat_interval: Duration::from_secs(cli.heartbeat_secs.max(1)),
        backoff: FullJitterBackoff::new(
            Duration::from_secs(cli.backoff_base_secs.max(1)),
            Duration::from_secs(cli.backoff_cap_secs.max(1)),
        ),
        outbound_channel_capacity: cli.outbound_capacity,
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let agent_task = tokio::spawn(async move { run_agent(config, shutdown_rx).await });

    tokio::signal::ctrl_c().await?;
    info!("shutdown signal received; stopping edge-agent");
    let _ = shutdown_tx.send(true);

    agent_task.await??;
    Ok(())
}
