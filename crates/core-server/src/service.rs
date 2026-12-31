use std::pin::Pin;
use std::sync::Arc;

use futures_core::Stream;
use proto::agent_frame::Payload as AgentPayload;
use proto::server_frame::Payload as ServerPayload;
use proto::telemetry_service_server::TelemetryService;
use proto::{AgentFrame, BackpressureControl, ServerFrame};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::{Request, Response, Status, Streaming};
use tracing::{debug, info, warn};

use crate::router::AgentSessionRegistry;
use crate::tls::MtlsConnectInfo;

/// An ingested frame tagged with the authenticated `node_id` extracted from the client's X.509 SAN.
#[derive(Clone, Debug)]
pub struct IngestedFrame {
    pub node_id: String,
    pub frame: AgentFrame,
}

/// gRPC implementation of `observability.v1.TelemetryService` using strictly bounded channels.
#[derive(Clone)]
pub struct CoreTelemetryService {
    ingest_tx: mpsc::Sender<IngestedFrame>,
    sessions: Arc<AgentSessionRegistry>,
    backpressure_threshold_pct: u32,
    suggested_jitter_ms: u32,
    outbound_stream_capacity: usize,
}

impl CoreTelemetryService {
    pub fn new(
        ingest_tx: mpsc::Sender<IngestedFrame>,
        sessions: Arc<AgentSessionRegistry>,
        backpressure_threshold_pct: u32,
        suggested_jitter_ms: u32,
        outbound_stream_capacity: usize,
    ) -> Self {
        Self {
            ingest_tx,
            sessions,
            backpressure_threshold_pct,
            suggested_jitter_ms,
            outbound_stream_capacity: outbound_stream_capacity.max(1),
        }
    }
}

#[tonic::async_trait]
impl TelemetryService for CoreTelemetryService {
    type ConnectStream = Pin<Box<dyn Stream<Item = Result<ServerFrame, Status>> + Send + 'static>>;

    async fn connect(
        &self,
        request: Request<Streaming<AgentFrame>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        let connect_info = request
            .extensions()
            .get::<MtlsConnectInfo>()
            .cloned()
            .ok_or_else(|| Status::unauthenticated("missing verified mTLS client identity"))?;

        let node_id = connect_info.node_id;
        let remote_addr = connect_info.remote_addr;

        info!(
            node_id = %node_id,
            remote_addr = %remote_addr,
            "agent connected via mTLS (TLS 1.3)"
        );

        let mut inbound = request.into_inner();
        let ingest_tx = self.ingest_tx.clone();
        let sessions = Arc::clone(&self.sessions);
        let threshold_pct = self.backpressure_threshold_pct;
        let suggested_jitter_ms = self.suggested_jitter_ms;

        let (outbound_tx, outbound_rx) =
            mpsc::channel::<Result<ServerFrame, Status>>(self.outbound_stream_capacity);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<ServerFrame>(self.outbound_stream_capacity);

        sessions
            .register_session(node_id.clone(), cmd_tx.clone())
            .await;

        tokio::spawn(async move {
            let mut backpressure_active = false;

            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        match maybe_cmd {
                            Some(cmd_frame) => {
                                if outbound_tx.send(Ok(cmd_frame)).await.is_err() {
                                    debug!(node_id = %node_id, "outbound stream closed while forwarding server command");
                                    break;
                                }
                            }
                            None => {
                                debug!(node_id = %node_id, "agent command channel closed");
                                break;
                            }
                        }
                    }
                    maybe_item = inbound.next() => {
                        let Some(item) = maybe_item else {
                            break;
                        };
                        let frame = match item {
                            Ok(frame) => frame,
                            Err(err) => {
                                warn!(
                                    node_id = %node_id,
                                    error = %err,
                                    "inbound agent stream error"
                                );
                                break;
                            }
                        };

                        let seq_id = frame.sequence_id;
                        log_received_frame(&node_id, &frame);

                        if let Some(AgentPayload::DiagnosticResult(ref diag)) = frame.payload {
                            sessions.complete_diagnostic(diag.clone());
                        }

                        let ingested = IngestedFrame {
                            node_id: node_id.clone(),
                            frame,
                        };

                        let server_frame = match ingest_tx.try_send(ingested) {
                            Ok(()) => {
                                let load_pct = compute_queue_load_pct(&ingest_tx);
                                if load_pct >= threshold_pct {
                                    backpressure_active = true;
                                    warn!(
                                        node_id = %node_id,
                                        sequence_id = seq_id,
                                        server_queue_load_pct = load_pct,
                                        threshold_pct,
                                        "ingestion queue above backpressure threshold; signaling agent"
                                    );
                                    ServerFrame {
                                        ack_sequence_id: seq_id,
                                        payload: Some(ServerPayload::Backpressure(BackpressureControl {
                                            pause_low_priority: true,
                                            suggested_jitter_ms,
                                            server_queue_load_pct: load_pct,
                                        })),
                                    }
                                } else if backpressure_active {
                                    backpressure_active = false;
                                    info!(
                                        node_id = %node_id,
                                        sequence_id = seq_id,
                                        server_queue_load_pct = load_pct,
                                        "ingestion queue below threshold; clearing agent backpressure"
                                    );
                                    ServerFrame {
                                        ack_sequence_id: seq_id,
                                        payload: Some(ServerPayload::Backpressure(BackpressureControl {
                                            pause_low_priority: false,
                                            suggested_jitter_ms: 0,
                                            server_queue_load_pct: load_pct,
                                        })),
                                    }
                                } else {
                                    ServerFrame {
                                        ack_sequence_id: seq_id,
                                        payload: None,
                                    }
                                }
                            }
                            Err(TrySendError::Full(_)) => {
                                backpressure_active = true;
                                warn!(
                                    node_id = %node_id,
                                    sequence_id = seq_id,
                                    "ingestion bounded channel full (100%); emitting BackpressureControl"
                                );
                                ServerFrame {
                                    ack_sequence_id: seq_id,
                                    payload: Some(ServerPayload::Backpressure(BackpressureControl {
                                        pause_low_priority: true,
                                        suggested_jitter_ms,
                                        server_queue_load_pct: 100,
                                    })),
                                }
                            }
                            Err(TrySendError::Closed(_)) => {
                                warn!(
                                    node_id = %node_id,
                                    sequence_id = seq_id,
                                    "ingestion channel closed; terminating stream"
                                );
                                let _ = outbound_tx
                                    .send(Err(Status::unavailable("server ingestion pipeline closed")))
                                    .await;
                                break;
                            }
                        };

                        if outbound_tx.send(Ok(server_frame)).await.is_err() {
                            debug!(node_id = %node_id, "outbound stream closed by agent");
                            break;
                        }
                    }
                }
            }

            sessions.unregister_session(&node_id, &cmd_tx).await;
            info!(node_id = %node_id, "agent stream disconnected");
        });

        let output_stream: Self::ConnectStream = Box::pin(ReceiverStream::new(outbound_rx));
        Ok(Response::new(output_stream))
    }
}

fn compute_queue_load_pct(tx: &mpsc::Sender<IngestedFrame>) -> u32 {
    let max_capacity = tx.max_capacity();
    if max_capacity == 0 {
        return 100;
    }
    let used = max_capacity.saturating_sub(tx.capacity());
    let pct = used.saturating_mul(100) / max_capacity;
    u32::try_from(pct.min(100)).unwrap_or(100)
}

fn log_received_frame(node_id: &str, frame: &AgentFrame) {
    match &frame.payload {
        Some(AgentPayload::Hello(hello)) => {
            info!(
                node_id = %node_id,
                sequence_id = frame.sequence_id,
                agent_version = %hello.agent_version,
                config_sha256 = %hello.config_sha256,
                "received AgentHello"
            );
        }
        Some(AgentPayload::Heartbeat(hb)) => {
            debug!(
                node_id = %node_id,
                sequence_id = frame.sequence_id,
                ring_buffer_usage_pct = hb.ring_buffer_usage_pct,
                dropped_low_prio_events = hb.dropped_low_prio_events,
                "received Heartbeat"
            );
        }
        Some(AgentPayload::StateDelta(delta)) => {
            info!(
                node_id = %node_id,
                sequence_id = frame.sequence_id,
                target_node_id = %delta.target_node_id,
                component_id = %delta.component_id,
                current_state = delta.current_state,
                "received StateDelta"
            );
        }
        Some(AgentPayload::Discovery(discovery)) => {
            info!(
                node_id = %node_id,
                sequence_id = frame.sequence_id,
                edges = discovery.edges.len(),
                "received TopologyDiscovery"
            );
        }
        Some(AgentPayload::DiagnosticResult(diag)) => {
            info!(
                node_id = %node_id,
                sequence_id = frame.sequence_id,
                request_id = %diag.request_id,
                success = diag.success,
                "received DiagnosticResult"
            );
        }
        None => {
            warn!(
                node_id = %node_id,
                sequence_id = frame.sequence_id,
                "received AgentFrame with empty payload"
            );
        }
    }
}
