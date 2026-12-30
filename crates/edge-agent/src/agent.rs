use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proto::agent_frame::Payload as AgentPayload;
use proto::server_frame::Payload as ServerPayload;
use proto::{AgentFrame, AgentHello, Heartbeat};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tracing::{debug, info, warn};

use crate::backoff::FullJitterBackoff;
use crate::error::AgentError;
use crate::tls::{connect_telemetry_client, AgentTlsConfig};

pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
pub const DEFAULT_OUTBOUND_CHANNEL_CAPACITY: usize = 64;

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub server_uri: String,
    pub tls: AgentTlsConfig,
    pub agent_version: String,
    pub config_sha256: String,
    pub labels: HashMap<String, String>,
    pub heartbeat_interval: Duration,
    pub backoff: FullJitterBackoff,
    pub outbound_channel_capacity: usize,
}

/// Runs the resilient edge-agent loop with Exponential Backoff + Full Jitter reconnection.
pub async fn run_agent(
    config: AgentConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), AgentError> {
    if config.outbound_channel_capacity == 0 {
        return Err(AgentError::InvalidConfig(
            "outbound_channel_capacity must be greater than zero".to_owned(),
        ));
    }

    let mut attempt: u32 = 0;

    loop {
        if *shutdown_rx.borrow() {
            info!("edge-agent stopping due to shutdown signal");
            return Ok(());
        }

        match run_session(&config, &mut shutdown_rx).await {
            Ok(SessionOutcome::Shutdown) => {
                info!("edge-agent session closed cleanly on shutdown");
                return Ok(());
            }
            Ok(SessionOutcome::Disconnected { established }) => {
                if established {
                    attempt = 0;
                }
                let delay = config.backoff.next_delay(attempt);
                warn!(
                    attempt,
                    delay_ms = delay.as_millis(),
                    server_uri = %config.server_uri,
                    "stream disconnected; scheduling reconnect with exponential backoff + full jitter"
                );
                attempt = attempt.saturating_add(1);
                if wait_or_shutdown(delay, &mut shutdown_rx).await {
                    return Ok(());
                }
            }
            Err(err) => {
                let delay = config.backoff.next_delay(attempt);
                warn!(
                    attempt,
                    delay_ms = delay.as_millis(),
                    server_uri = %config.server_uri,
                    error = %err,
                    "session failed; scheduling reconnect with exponential backoff + full jitter"
                );
                attempt = attempt.saturating_add(1);
                if wait_or_shutdown(delay, &mut shutdown_rx).await {
                    return Ok(());
                }
            }
        }
    }
}

enum SessionOutcome {
    Shutdown,
    Disconnected { established: bool },
}

async fn run_session(
    config: &AgentConfig,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<SessionOutcome, AgentError> {
    info!(
        server_uri = %config.server_uri,
        server_name = %config.tls.server_name,
        "connecting to core-server over TLS 1.3 mTLS"
    );

    let mut client = connect_telemetry_client(&config.server_uri, &config.tls).await?;

    let (outbound_tx, outbound_rx) = mpsc::channel::<AgentFrame>(config.outbound_channel_capacity);
    let mut seq_id: u64 = 1;

    let hello_frame = AgentFrame {
        sequence_id: seq_id,
        timestamp_unix_ms: now_unix_ms(),
        payload: Some(AgentPayload::Hello(AgentHello {
            agent_version: config.agent_version.clone(),
            config_sha256: config.config_sha256.clone(),
            labels: config.labels.clone(),
            position: None,
        })),
    };

    outbound_tx
        .send(hello_frame)
        .await
        .map_err(|_| AgentError::OutboundChannelClosed)?;

    let response = client
        .connect(ReceiverStream::new(outbound_rx))
        .await
        .map_err(Box::new)?;
    let mut inbound = response.into_inner();
    info!("bidirectional mTLS telemetry stream established; AgentHello queued");

    let mut heartbeat_ticker = tokio::time::interval(config.heartbeat_interval);
    // First tick fires immediately; consume it so heartbeats start after one interval.
    heartbeat_ticker.tick().await;

    let mut established = false;
    let mut low_priority_paused = false;
    let mut dropped_low_prio_events: u32 = 0;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    return Ok(SessionOutcome::Shutdown);
                }
            }
            maybe_frame = inbound.next() => {
                match maybe_frame {
                    Some(Ok(server_frame)) => {
                        established = true;
                        debug!(
                            ack_sequence_id = server_frame.ack_sequence_id,
                            "received ServerFrame ack"
                        );
                        if let Some(payload) = server_frame.payload {
                            match payload {
                                ServerPayload::Backpressure(bp) => {
                                    if bp.pause_low_priority {
                                        low_priority_paused = true;
                                        warn!(
                                            server_queue_load_pct = bp.server_queue_load_pct,
                                            suggested_jitter_ms = bp.suggested_jitter_ms,
                                            "backpressure active: temporarily suppressing low-priority events"
                                        );
                                    } else {
                                        low_priority_paused = false;
                                        info!(
                                            server_queue_load_pct = bp.server_queue_load_pct,
                                            "backpressure cleared: resuming low-priority events"
                                        );
                                    }
                                }
                                ServerPayload::ConfigPush(cfg) => {
                                    info!(sha256 = %cfg.sha256, "received CompiledConfigPush");
                                }
                                ServerPayload::PluginPush(plugin) => {
                                    info!(
                                        plugin_name = %plugin.plugin_name,
                                        version = %plugin.version,
                                        "received WasmPluginPush"
                                    );
                                }
                                ServerPayload::DiagnosticCmd(cmd) => {
                                    info!(
                                        request_id = %cmd.request_id,
                                        plugin_name = %cmd.plugin_name,
                                        "received DiagnosticCommand"
                                    );
                                }
                            }
                        }
                    }
                    Some(Err(status)) => {
                        return Err(AgentError::Status(Box::new(status)));
                    }
                    None => {
                        return Ok(SessionOutcome::Disconnected { established });
                    }
                }
            }
            _ = heartbeat_ticker.tick() => {
                if low_priority_paused {
                    dropped_low_prio_events = dropped_low_prio_events.saturating_add(1);
                    warn!(
                        dropped_low_prio_events,
                        "suppressing low-priority Heartbeat while server backpressure is active"
                    );
                    continue;
                }

                seq_id = seq_id.saturating_add(1);
                let hb_frame = AgentFrame {
                    sequence_id: seq_id,
                    timestamp_unix_ms: now_unix_ms(),
                    payload: Some(AgentPayload::Heartbeat(Heartbeat {
                        ring_buffer_usage_pct: 0,
                        dropped_low_prio_events,
                    })),
                };

                match outbound_tx.try_send(hb_frame) {
                    Ok(()) => {
                        debug!(sequence_id = seq_id, "sent Heartbeat");
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        dropped_low_prio_events = dropped_low_prio_events.saturating_add(1);
                        warn!(
                            dropped_low_prio_events,
                            "local outbound channel full; dropping low-priority Heartbeat"
                        );
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        return Ok(SessionOutcome::Disconnected { established });
                    }
                }
            }
        }
    }
}

async fn wait_or_shutdown(delay: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        changed = shutdown_rx.changed() => changed.is_err() || *shutdown_rx.borrow(),
    }
}

fn now_unix_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}
